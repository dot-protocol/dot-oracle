//! The write path: `Store::write`, the one way a signed observation enters the log; read-mark acks; and the room State
//! answer at a sequence (`room_state_at`).
//!
//! Owns, before the transaction: the secret and personal-data refusals and the signature check against the seat's keys.
//! Inside one IMMEDIATE transaction: idempotency by `client_op`, public-seat limits, nonce replay, the author-chain
//! compare-and-swap, room State and native task checks, the insert, and `index_stored` (full text, tags, state heads,
//! room index). Never: keeps a record that failed a check, or reports one stored before the commit.
//! Doc: docs/DESIGN.md "Storage", docs/CHAIN.md, docs/GUARDS.md.
use super::*;

impl Store {
    /// A room's State below `as_of_seq` (an exclusive cursor: only rows with seq < as_of_seq; `None` is now, and the answer says which seq that was), from the same fold
    /// the write guard uses (`room_revisions`): one validated head selection, so a reader and the guard cannot disagree.
    /// SQL coverage and trust are separate: `coverage.sql_complete` says every tagged row below the cursor was enumerated (a SQL read, not a page); `trustworthy` is
    /// false when a tagged row carries cargo that is not a trustworthy revision (`bad`) or its status could not be established (`unknown`: always empty here, since
    /// a failed read is an error, never a partial answer); `complete` = both. `state`: `empty` (no revision), `alive` (one head, trustworthy), `degraded` (several heads,
    /// or not trustworthy); `fields` only when alive. `evidence` carries, for every counted revision, the signed envelope and the registered key, so a client can
    /// verify signatures itself instead of taking the server's word. Trust boundary: a native revision counts if its key is registered to its author (revoked keys
    /// included, as the reader counts them) and its stored envelope verifies with this cargo; keys are read as of now; archive marks only below the cursor.
    pub fn room_state_at(&self, room: &str, as_of_seq: Option<i64>) -> Result<serde_json::Value> {
        let c = self.conn()?;
        // One snapshot for the whole answer: the cursor, the revisions and the evidence all read the same database state.
        let tx = c.unchecked_transaction()?;
        let read_through: i64 = tx.query_row("SELECT COALESCE(MAX(seq),0) FROM observations", [], |r| r.get(0))?;
        let latest = read_through.checked_add(1).ok_or_else(|| StoreError::Unavailable("the log has no representable exclusive cursor".into()))?;
        if as_of_seq.is_some_and(|cursor| cursor < 1 || cursor > latest) {
            return Err(StoreError::Rejected(format!("as_of_seq must be a positive exclusive cursor no later than {latest}")));
        }
        let effective = as_of_seq.unwrap_or(latest);
        let rv = room_revisions(&tx, room, Some(effective))?;
        let heads = rv.heads();
        let unknown: Vec<serde_json::Value> = Vec::new();
        let trustworthy = rv.bad.is_empty() && unknown.is_empty();
        let state = if !trustworthy || heads.len() > 1 {
            "degraded"
        } else if heads.is_empty() {
            "empty"
        } else {
            "alive"
        };
        let head_rows: Vec<&RoomRevision> = rv.revisions.iter().filter(|r| heads.contains(&r.id)).collect();
        let known: std::collections::HashSet<&String> = rv.revisions.iter().map(|r| &r.id).collect();
        let missing_parents: Vec<&String> = rv.revisions.iter().flat_map(|r| &r.parents).filter(|p| !known.contains(p)).collect();
        let mut evidence = Vec::new();
        for r in &rv.revisions {
            let e = envelope_in(&tx, &r.id).ok();
            let key: Option<(String, i64)> = e.as_ref().and_then(|_| {
                tx.query_row("SELECT o.pubkey, EXISTS(SELECT 1 FROM keys k WHERE k.handle=o.author AND k.pubkey=o.pubkey) FROM observations o WHERE o.id=?1", params![r.id], |x| Ok((x.get(0)?, x.get(1)?))).ok()
            });
            // The stored row itself, read in this same snapshot, for native AND imported revisions, so a verifier needs no second lookup.
            let row = Self::load(&tx, "WHERE o.id=?1", &[&r.id.as_str()])?.into_iter().next().and_then(|o| serde_json::to_value(o).ok());
            evidence.push(serde_json::json!({
                "row": row, "parents": r.parents, "fields": r.fields, "adopts": r.adopts,
                "id": r.id, "seq": r.seq, "author": r.author, "received_ms": r.created_ms, "signed_ms": r.ts_ms, "native": e.is_some(),
                "envelope": e, "pubkey": key.as_ref().map(|k| k.0.clone()), "registered": key.map(|k| k.1 == 1),
            }));
        }
        Ok(serde_json::json!({
            "schema": "room-context/1", "channel": room, "state": state,
            "as_of_seq": effective, "as_of": effective, "as_of_requested": as_of_seq, "read_through_seq": read_through,
            "coverage": {"sql_complete": true, "revisions": rv.revisions.len(), "bad": rv.bad.len(), "skipped": rv.skipped.len()},
            "trustworthy": trustworthy, "complete": trustworthy,
            "heads": heads,
            "head_seqs": head_rows.iter().map(|r| serde_json::json!({"id": r.id, "seq": r.seq, "author": r.author, "received_ms": r.created_ms, "signed_ms": r.ts_ms})).collect::<Vec<_>>(),
            "fields": if state == "alive" { head_rows[0].fields.clone() } else { serde_json::Value::Null },
            "revisions": rv.revisions.len(),
            "bad": rv.bad.iter().map(|(id, why)| serde_json::json!({"id": id, "why": why})).collect::<Vec<_>>(),
            "unknown": unknown,
            "skipped": rv.skipped.iter().map(|(id, why)| serde_json::json!({"id": id, "why": why})).collect::<Vec<_>>(),
            "adoptions": head_rows.iter().filter_map(|r| r.adopts.clone().map(|a| (r.id.clone(), a))).collect::<serde_json::Map<_, _>>(),
            "missing_parents": missing_parents,
            "evidence": evidence,
            "trust": "server-verified: key registered to the author, stored envelope verifies with this cargo; keys read as of now; archive marks only below as_of_seq",
        }))
    }
    /// The one write path. Verifies, then stores atomically.
    pub fn write(&self, who: &Principal, env: &Envelope, now_ms: i64) -> Result<WriteReceipt> {
        // An empty cargo is no cargo (a seat's N2, 6 Nov 2026): signing_bytes already
        // hashes None and Some("") alike, so the two were one signature naming two records. The canonical record has None, and
        // the signature still verifies, because the signed bytes are the same.
        let canonical;
        let env = if env.cargo.as_deref() == Some("") {
            canonical = Envelope { cargo: None, ..env.clone() };
            &canonical
        } else {
            env
        };
        if who.scope < Scope::Write {
            return Err(StoreError::Forbidden("token has no write scope".into()));
        }
        // A scoped seat (seatrooms.rs) writes in its write rooms only, whichever route the write came through.
        if let Some(rooms) = self.seat_rooms_for(&who.handle)? {
            if !rooms.may_write(&env.channel) {
                return Err(StoreError::Forbidden(format!("{} writes only in {}", who.handle, rooms.write.iter().map(|r| format!("#{r}")).collect::<Vec<_>>().join(", "))));
            }
        }
        // A public seat proposes State changes; it never advances a room's State itself (a seat, 21 Nov 2026, after the attacker's
        // public seats wrote four State revisions into #eth). One guard here covers every route (CLI, HTTP, MCP, raw envelopes):
        // a room-context revision from a public seat is refused, whatever else it carries. Adoption by a room maintainer is next.
        if crate::publicseats::is_public_handle(&who.handle) && env.tags.iter().any(|t| t == "room-context:v1") {
            return Err(StoreError::Forbidden(format!("{} is a public seat: it may propose a State change as a message; only a room maintainer revises #{}'s State", who.handle, env.channel)));
        }
        // A public field with its own limit (oracle_mcp::PUBLIC_LIMITS: headline, answer) is refused over it here too, for a
        // revision built past the shared builder: a stranger's page shows these as they are, so none is ever cut or stored long.
        if env.tags.iter().any(|t| t == "room-context:v1") {
            if let Some(fields) = env.cargo.as_deref().and_then(|c| serde_json::from_str::<serde_json::Value>(c).ok()).map(|c| c["fields"].clone()) {
                for (field, _) in oracle_mcp::PUBLIC_LIMITS {
                    if let Some(why) = fields[field].as_str().and_then(|v| oracle_mcp::public_field_too_long(field, v.trim())) {
                        return Err(StoreError::Rejected(why));
                    }
                }
            }
        }
        // A private room (privaterooms.rs) takes writes from its members only.
        if let Some(members) = self.private_rooms_table()?.get(&env.channel) {
            if !members.contains(&who.handle) {
                return Err(StoreError::Forbidden(format!("#{} is private to its members", env.channel)));
            }
        }
        // `signed:ok` and `cargo-signed:ok` are an importer's attestation on an imported row (envelope 1). A live message
        // is verified by its signature when it is stored, so it may not carry them: a reader would show it as attested.
        if let Some(t) = env.tags.iter().find(|t| ATTESTATION_TAGS.contains(&t.as_str())) {
            return Err(StoreError::Rejected(format!("{t} is an import attestation; a live message is verified by its own signature")));
        }
        // A secret is refused before anything else is read or stored (secrets.rs): a record is kept for good.
        if let Some(why) = crate::secrets::refusal(&env.content, env.cargo.as_deref(), &env.tags) {
            return Err(StoreError::Rejected(why));
        }
        // Personal data likewise (pii.rs): a card, Aadhaar, PAN, social security or phone number is refused, never stored.
        if let Some(why) = crate::pii::refusal(&env.content, env.cargo.as_deref(), &env.tags) {
            return Err(StoreError::Rejected(why));
        }
        if who.handle != env.author {
            return Err(StoreError::Forbidden(format!(
                "token belongs to '{}' but the envelope is authored by '{}'",
                who.handle, env.author
            )));
        }
        // Any of the seat's devices may have signed. The one that did is recorded with the row.
        let keys = self.active_keys(&env.author)?;
        if keys.is_empty() {
            return Err(StoreError::Unauthorized(
                "author has no active key in the registry",
            ));
        }
        let pubkey = match keys.iter().find(|(pk, _)| env.verify(pk, now_ms).is_ok()) {
            Some((pk, _)) => pk.clone(),
            None => {
                env.verify(&keys[0].0, now_ms)?; // the precise reason: stale, malformed, or bad signature
                return Err(StoreError::Unauthorized(
                    "signature matches none of this seat's keys",
                ));
            }
        };

        let state = if env.kind == Kind::State {
            Some(parse_state_cargo(env)?)
        } else {
            None
        };
        if env.kind == Kind::Annotate {
            self.check_annotation(env)?;
        }
        check_item_tags(env)?;
        self.check_ask_tags(env)?;

        let mut c = self.conn()?;
        // The write lock is taken up front: two writers that read the same State head queue behind each other (busy_timeout) and the second SEES the first,
        // instead of failing on a stale snapshot when a deferred transaction tries to upgrade.
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        // The owner never types an answer: an act or decide addressed to him offers options he can click (or says why it needs
        // words). Judged under the write lock, on this transaction, so the annotations it folds are the ones this write joins; a
        // retry of a write the same author stored in the same room passes inside it, so the idempotency below still answers it.
        self.check_owner_options(&tx, env)?;

        // Idempotency first: a retry of a delivered write is a success, not a replay.
        if let Some((id, seq, author, channel)) = tx
            .query_row(
                "SELECT id, seq, author, channel FROM observations WHERE client_op=?1",
                params![env.client_op],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)),
            )
            .optional()?
        {
            if author != env.author || channel != env.channel {
                return Err(StoreError::Conflict("operation ID already used outside this author and room".into()));
            }
            return Ok(WriteReceipt {
                id,
                seq,
                duplicate: true,
                signed: true,
            });
        }
        // A public seat's write passes its limits (publicseats.rs) after the idempotency check, so a retry never counts twice.
        if crate::publicseats::is_public_handle(&who.handle) {
            let limits = self.public_config().limits;
            let bytes = (env.content.len() + env.cargo.as_deref().map(str::len).unwrap_or(0)) as i64;
            if let Err((why, retry_after_ms)) = crate::publicseats::admit(&tx, &crate::publicseats::write_buckets(&limits, &who.handle, &env.channel, bytes), now_ms)? {
                return Err(StoreError::Limited { why, retry_after_ms });
            }
        }

        tx.execute("DELETE FROM nonces WHERE expires_ms < ?1", params![now_ms])?;
        let fresh = tx.execute(
            "INSERT OR IGNORE INTO nonces(nonce,expires_ms) VALUES(?1,?2)",
            params![env.nonce, env.ts_ms + 2 * MAX_SKEW_MS],
        )?;
        if fresh == 0 {
            return Err(StoreError::Unauthorized("replayed nonce"));
        }

        // The author chain (docs/CHAIN.md): a write that names a prev is stored only while that is the author's head, decided
        // here, under the write lock, so two devices of one seat queue into one line instead of forking it.
        if let Some(prev) = env.prev.as_deref() {
            let (head, _) = chain_head_in(&tx, &env.author)?;
            if prev != head {
                return Err(StoreError::Conflict(format!("prev is not {}'s chain head; the head is {head}", env.author)));
            }
        }

        // A Room State revision is compare-and-swapped here, in the transaction that stores it (the client's `head` is only a preflight).
        check_room_context(&tx, env)?;
        super::state::check_native_task(&tx, env, now_ms)?;

        let id = format!(
            "OBS-{}-{}-{}",
            env.channel,
            ymd(now_ms),
            &sha_hex(&env.sig)[..12]
        );
        // A record's own expires tag wins; else the room's retention rule (retention.rs) sets when it leaves the view.
        let expires = expires_of(&env.tags).or_else(|| retention_in(&tx).ok().and_then(|t| crate::retention::expires_for(&t, &env.channel, now_ms)));
        tx.execute(
            "INSERT INTO observations(id,channel,author,kind,content,cargo,tags_json,created_ms,ts_ms,nonce,client_op,pubkey,sig,authored_ms,prev,expires_ms) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
            params![
                id, env.channel, env.author, env.kind.as_str(), env.content, env.cargo,
                serde_json::to_string(&env.tags).map_err(|e| StoreError::Internal(e.to_string()))?,
                now_ms, env.ts_ms, env.nonce, env.client_op, pubkey, env.sig, env.authored_ms, env.prev, expires
            ],
        )?;
        let seq = tx.last_insert_rowid();
        index_stored(&tx, env, &id, seq, now_ms, state, HeadRule::Arrival)?;
        tx.commit()?;
        Ok(WriteReceipt {
            id,
            seq,
            duplicate: false,
            signed: true,
        })
    }
    /// A message to the owner that offers him a choice in prose (two or more numbered options with a recommendation or a
    /// question to pick) must be an `ask:decide`, or the Bridge shows him words and no buttons (the owner, 31 Oct 2026: "Oracle
    /// should tell them, send this in this schema if it contains an option or a recommendation, so that the owner can choose from
    /// the Bridge"). Refused at the door for every client (ox, the MCP, raw HTTP), and the refusal is the schema. The owner's
    /// own messages, an answer that picks (`choice:`), and the retry of a write already stored pass.
    pub(super) fn check_choice_in_prose(&self, env: &Envelope) -> Result<()> {
        if !offers_choice(&env.content) || env.tags.iter().any(|t| t.starts_with("choice:")) {
            return Ok(());
        }
        let c = self.conn()?;
        let owners: Vec<String> = c
            .prepare_cached("SELECT DISTINCT handle FROM keys WHERE role='owner' AND revoked_ms IS NULL")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mentioned = mentions(&env.content);
        let Some(owner) = owners.iter().find(|o| {
            *o != &env.author && (env.tags.iter().any(|t| t.strip_prefix("to:") == Some(o.as_str())) || mentioned.iter().any(|m| m.strip_prefix("mention:") == Some(o.as_str())))
        }) else {
            return Ok(());
        };
        let stored: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM observations WHERE client_op=?1 AND author=?2)", params![env.client_op, env.author], |r| r.get(0))?;
        if stored {
            return Ok(());
        }
        Err(StoreError::Rejected(format!(
            "this message to @{owner} offers a choice (numbered options with a recommendation or a question to pick), so it must be a decide, or {owner} sees words with no buttons on the Bridge. \
             Send it as a decide. ox: ox tell \"<the question, under 40 words>\" --ask decide --option \"<label, at most 80 characters>\" (2 to 6 times) --recommend <n> --why \"<one sentence>\" --by <YYYY-MM-DD>. \
             MCP oracle_say: ask \"decide\", options [2 to 6 labels], recommend <n>, why \"<one sentence>\". \
             Raw: tags to:{owner} ask:decide, cargo {{\"options\": [...], \"recommendation\": {{\"option\": n, \"why\": \"...\"}}}} (docs/BRIDGE-CONTRACT.md). \
             If you are not asking {owner} to choose, write it without numbered options."
        )))
    }
    /// The owner never types an answer (the owner, 22 Nov 2026: "why can't it be options... where I can click"; a seat's spec;
    /// docs/BRIDGE-CONTRACT.md § Owner asks). A NEWLY written `ask:act` or `ask:decide` addressed
    /// to the active owner (`to:`, `@owner`, an alias of his, an @mention) offers 2 to 6 distinct, non-blank options of at most 80
    /// characters, so the Bridge draws buttons. An act that really needs words says so: cargo `text_reason`, one non-blank sentence
    /// of at most 240 characters, and then carries no options. A decide has no text mode. The owner's own messages are exempt (they
    /// are not asks to him), as is the retry of a write already stored by the same author in the same room.
    /// Any write carrying `annotates:<id>` with `set:ask=` or `set:to=` is judged as the message the subject would become, whatever its
    /// kind (the projection reads annotation tags on any kind; a seat's review of 2eeceb4): the subject's own tags, every annotation
    /// already stored on it, and this one, folded conservatively. Any `set:ask=` among them (or the subject's own ask) may be the one
    /// that wins, and any `set:to=` may address it, so the gate refuses if ANY of those combinations would leave the owner an ask with
    /// nothing to click. That is stricter than the projection's precedence (a seat's review of dd831ad).
    /// Every `annotates:` target is judged, not only the first, and an annotating write is judged whatever its own `ask:` says
    /// (a valid decide envelope cannot carry an optionless act onto its subject). Every stored annotation is read, uncapped.
    /// It runs on the writer's own connection inside the IMMEDIATE transaction that stores the write (Store::write), so no
    /// other writer can commit a complementary annotation between this judgement and the insert.
    /// This is the one write door, so ox, the MCP and raw HTTP are refused alike.
    pub(super) fn check_owner_options(&self, c: &rusqlite::Connection, env: &Envelope) -> Result<()> {
        use crate::projection::Ask;
        let tag = |p: &str| env.tags.iter().find_map(|t| t.strip_prefix(p));
        let annotating = tag("annotates:").is_some() && (tag("set:ask=").is_some() || tag("set:to=").is_some());
        if annotating {
            for subject_id in env.tags.iter().filter_map(|t| t.strip_prefix("annotates:")) {
                let Some(subject) = Self::load(c, "WHERE o.id=?1", &[&subject_id])?.into_iter().next() else {
                    continue;
                };
                // The subject's own tags, then every stored annotation on it, then this write.
                let mut notes: Vec<Vec<String>> = Self::load(
                    c,
                    "JOIN tags t ON t.obs_seq=o.seq WHERE t.name=?1 ORDER BY t.obs_seq",
                    &[&format!("annotates:{}", subject.id)],
                )?
                .into_iter()
                .filter(|o| o.id != subject.id)
                .map(|o| o.tags)
                .collect();
                notes.push(env.tags.clone());
                let mut asks: Vec<Ask> = subject.tags.iter().find_map(|t| t.strip_prefix("ask:")).and_then(Ask::parse).into_iter().collect();
                let mut to: Vec<String> = subject.tags.iter().filter_map(|t| t.strip_prefix("to:")).flat_map(|v| v.split(',')).map(str::to_owned).collect();
                for tags in &notes {
                    asks.extend(tags.iter().filter_map(|t| t.strip_prefix("set:ask=")).filter_map(Ask::parse));
                    to.extend(tags.iter().filter_map(|t| t.strip_prefix("set:to=")).flat_map(|v| v.split(',')).map(str::to_owned));
                }
                for ask in asks {
                    self.owner_options_for(c, env, ask, AskSubject { cargo: subject.cargo.as_deref(), author: &subject.author, content: &subject.content }, &to)?;
                }
            }
            if env.kind == Kind::Annotate {
                return Ok(());
            }
            // A Say that annotates is also a message of its own: its own ask is judged below as well.
        }
        let to: Vec<String> = env.tags.iter().filter_map(|t| t.strip_prefix("to:")).flat_map(|v| v.split(',')).map(str::to_owned).collect();
        let Some(ask) = tag("ask:").and_then(Ask::parse) else {
            return Ok(());
        };
        self.owner_options_for(c, env, ask, AskSubject { cargo: env.cargo.as_deref(), author: &env.author, content: &env.content }, &to)
    }

    /// One prospective owner ask: refused if it is an act or decide addressed to the owner with nothing to click.
    fn owner_options_for(&self, c: &rusqlite::Connection, env: &Envelope, ask: crate::projection::Ask, subject: AskSubject<'_>, to_tags: &[String]) -> Result<()> {
        let AskSubject { cargo, author: subject_author, content } = subject;
        use crate::projection::Ask;
        if !matches!(ask, Ask::Act | Ask::Decide) {
            return Ok(());
        }
        // Tick boxes are a decide's alone, for everyone and before any owner exemption or addressing (a seat's review of 890313c:
        // an annotation turning a non-owner's multi message into an act recreated the act-with-picks the projection lacks).
        if ask == Ask::Act && crate::asks::is_multi(cargo) {
            return Err(StoreError::Rejected("tick boxes (multi) are for a decide; an act offers one choice (ox say --ask decide --multi)".into()));
        }
        let Some(problem) = owner_options_problem(ask, cargo) else {
            return Ok(());
        };
        let aliases = crate::roomindex::aliases(c).unwrap_or_default();
        let owners: Vec<String> = c
            .prepare_cached("SELECT DISTINCT handle FROM keys WHERE role='owner' AND revoked_ms IS NULL")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let is_owner = |name: &str| {
            let name = name.trim().trim_start_matches('@');
            name == "owner" || owners.iter().any(|o| o == crate::alias::canon(&aliases, name))
        };
        if is_owner(&env.author) || is_owner(subject_author) {
            return Ok(());
        }
        let mentioned = mentions(&crate::asks::addressing_text(content));
        let addressed = to_tags.iter().any(|n| is_owner(n)) || mentioned.iter().filter_map(|m| m.strip_prefix("mention:")).any(|m| m != subject_author && is_owner(m));
        if !addressed {
            return Ok(());
        }
        let stored: bool = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM observations WHERE client_op=?1 AND author=?2 AND channel=?3)",
            params![env.client_op, env.author, env.channel],
            |r| r.get(0),
        )?;
        if stored {
            return Ok(());
        }
        Err(StoreError::Rejected(format!(
            "an {} to the owner needs options he can click: {problem}. \
             ox: --option \"<label, at most 80 characters>\" (2 to 6 times); MCP oracle_say: options [2 to 6 labels]; raw: cargo {{\"options\": [...]}}. \
             If the answer really cannot be a choice (a name, a number, a secret), an act says why in cargo {{\"text_reason\": \"<one sentence, at most 240 characters>\"}} and carries no options (docs/BRIDGE-CONTRACT.md § Owner asks).",
            ask.as_str()
        )))
    }
    /// An `annotate` write is a state update on ONE message of the same room: exactly one
    /// `annotates:<id>` naming a message that exists there, at least one `set:k=v`, and no link
    /// that would make it a reply or a resolution — it moves derived fields, never a thread.
    /// Layer 1 of docs/ASKS-AND-EVENTS.md, refused at the door so a list can trust what it reads:
    /// `ask:decide` carries 2 to 6 short, distinct options in its cargo; `ask:review` points at a `ref:`;
    /// `choice:<n>` answers a message that offers at least n options.
    pub(super) fn check_ask_tags(&self, env: &Envelope) -> Result<()> {
        use crate::projection::{Ask, MAX_MULTI_OPTIONS, MAX_OPTIONS, MAX_OPTION_LEN, MIN_OPTIONS};
        let no = |m: String| Err(StoreError::Rejected(m));
        let ask = env.tags.iter().find_map(|t| t.strip_prefix("ask:")).and_then(Ask::parse);
        match ask {
            Some(Ask::Decide) => {
                let Some(list) = crate::asks::options_of(env.cargo.as_deref()) else {
                    return no("ask:decide needs cargo {\"options\": [...]}: 2 to 6 short labels".into());
                };
                // Tick boxes (cargo `multi: true`): a list to tick, so it may be longer; answered with `picks:`.
                let multi = crate::asks::is_multi(env.cargo.as_deref());
                let most = if multi { MAX_MULTI_OPTIONS } else { MAX_OPTIONS };
                if !(MIN_OPTIONS..=most).contains(&list.len()) {
                    return no(format!("ask:decide needs 2 to {most} options, got {}{}", list.len(), if multi { "" } else { " (a tick-box decide, cargo multi:true, takes up to 12)" }));
                }
                let mut seen = std::collections::HashSet::new();
                for o in &list {
                    if o.trim().is_empty() {
                        return no("an option is empty".into());
                    }
                    if o.chars().count() > MAX_OPTION_LEN {
                        return no(format!("an option is longer than {MAX_OPTION_LEN} characters"));
                    }
                    if !seen.insert(o.trim().to_lowercase()) {
                        return no("options must be distinct".into());
                    }
                }
                // Every decide carries the asker's own pick, whoever asks and from whichever room or client (the owner, 27 Oct: "the
                // schema should be made in a way" that any message asking him to decide shows its options and the recommendation
                // on the Bridge). docs/BRIDGE-CONTRACT.md: cargo.recommendation = {option (1-based), why}.
                // A retry of a write already stored (same client_op) answers as the original did, before this rule existed (a seat's
                // review of e1428bb): the rule binds new decides, never the receipt of an old one. It runs after the signature and author
                // checks, and the stored row must be the same author's.
                let stored: bool = self.conn()?.query_row("SELECT EXISTS(SELECT 1 FROM observations WHERE client_op=?1 AND author=?2)", params![env.client_op, env.author], |r| r.get(0))?;
                let cargo: serde_json::Value = env.cargo.as_deref().and_then(|c| serde_json::from_str(c).ok()).unwrap_or_default();
                let rec = &cargo["recommendation"];
                if stored {
                    return Ok(());
                }
                if multi {
                    // The asker's pick on a tick-box decide is the set of boxes they would tick; it may be empty ("keep all").
                    let ticks: Option<Vec<u64>> = rec["options"].as_array().and_then(|a| a.iter().map(|n| n.as_u64()).collect());
                    let ok = ticks.as_ref().is_some_and(|t| t.iter().all(|n| *n >= 1 && *n as usize <= list.len()) && t.windows(2).all(|w| w[0] < w[1]));
                    if !ok {
                        return no(format!("a tick-box decide needs cargo.recommendation.options: the boxes you would tick, ascending numbers from 1 to {} (ox say --multi --tick <n>...; none is an empty list)", list.len()));
                    }
                } else if !rec["option"].as_u64().is_some_and(|n| n >= 1 && n as usize <= list.len()) {
                    return no(format!("ask:decide needs cargo.recommendation.option: the option you recommend, numbered 1 to {} (ox say --recommend <n>)", list.len()));
                }
                let why = rec["why"].as_str().map(str::trim).unwrap_or("");
                if why.is_empty() || why.chars().count() > 240 {
                    return no("ask:decide needs cargo.recommendation.why: one plain sentence, at most 240 characters (ox say --why)".into());
                }
            }
            Some(Ask::Review) if !env.tags.iter().any(|t| t.strip_prefix("ref:").is_some_and(|r| !r.is_empty())) => {
                return no("ask:review needs a ref:<id|sha|url> to look at".into());
            }
            _ => {}
        }
        // Tick boxes are a decide's alone, whoever is asked (a seat's review of dd831ad): picks are projected for decides only, so a
        // multi act to anyone would lose its answer.
        if matches!(ask, Some(Ask::Act)) && crate::asks::is_multi(env.cargo.as_deref()) {
            return no("tick boxes (multi) are for a decide; an act offers one choice (ox say --ask decide --multi)".into());
        }
        // The owner-options rule (check_owner_options) runs later, inside the write's IMMEDIATE transaction, on its connection.
        // An act whose cargo carries valid options already draws buttons (2eeceb4), so numbered words in it are fine (a seat's review).
        let act_with_options = matches!(ask, Some(Ask::Act)) && owner_options_problem(Ask::Act, env.cargo.as_deref()).is_none() && crate::asks::options_of(env.cargo.as_deref()).is_some_and(|l| l.len() >= MIN_OPTIONS);
        if !matches!(ask, Some(Ask::Decide)) && !act_with_options {
            self.check_choice_in_prose(env)?;
        }
        if let Some(raw) = env.tags.iter().find_map(|t| t.strip_prefix("choice:")) {
            let n = raw.parse::<usize>().ok().filter(|n| (1..=MAX_OPTIONS).contains(n));
            let Some(n) = n else {
                return no(format!("choice:{raw} is not an option number from 1 to {MAX_OPTIONS}"));
            };
            let Some(parent) = points_at_of(env) else {
                return no(format!("choice:{n}: this message points at nothing to choose from"));
            };
            if let Ok(p) = self.get(&parent) {
                match crate::asks::options_of(p.cargo.as_deref()) {
                    None => return no(format!("choice:{n}: {parent} offers no options")),
                    Some(list) if n > list.len() => return no(format!("choice:{n}: {parent} offers only {} options", list.len())),
                    Some(_) if crate::asks::is_multi(p.cargo.as_deref()) => return no(format!("choice:{n}: {parent} is a tick-box decide; answer it with picks:<a,b,…> or picks:none (ox say --reply <id> --picks 1,3)")),
                    _ => {}
                }
            }
        }
        // `picks:` answers a tick-box decide: ascending option numbers it offers, or `none`.
        if let Some(raw) = env.tags.iter().find_map(|t| t.strip_prefix("picks:")) {
            if env.tags.iter().filter(|t| t.starts_with("picks:")).count() > 1 {
                return no("picks: one tag, the numbers joined by commas".into());
            }
            let Some(list) = crate::projection::picks_of(&env.tags) else {
                return no(format!("picks:{raw} is not a list of ascending option numbers (1 to {MAX_MULTI_OPTIONS}) or none"));
            };
            let Some(parent) = points_at_of(env) else {
                return no("picks: this message points at nothing to tick".into());
            };
            if let Ok(p) = self.get(&parent) {
                match crate::asks::options_of(p.cargo.as_deref()) {
                    Some(offered) if crate::asks::is_multi(p.cargo.as_deref()) => {
                        if let Some(n) = list.iter().find(|n| **n as usize > offered.len()) {
                            return no(format!("picks:{raw}: {parent} offers only {} options, not {n}", offered.len()));
                        }
                    }
                    _ => return no(format!("picks:{raw}: {parent} is not a tick-box decide; pick one with choice:<n>")),
                }
            }
        }
        Ok(())
    }
    pub(super) fn check_annotation(&self, env: &Envelope) -> Result<()> {
        let bad = |m: &str| Err(StoreError::Rejected(format!("annotate: {m}")));
        let subjects: Vec<&str> = env.tags.iter().filter_map(|t| t.strip_prefix("annotates:")).collect();
        let [subject] = subjects.as_slice() else {
            return bad("needs exactly one annotates:<id> tag");
        };
        if !env.tags.iter().any(|t| t.strip_prefix("set:").is_some_and(|kv| kv.split_once('=').is_some_and(|(k, v)| !k.is_empty() && !v.is_empty()))) {
            return bad("needs at least one set:k=v tag");
        }
        if env.tags.iter().any(|t| ["re:", "reply:", "in_reply_to:", "closes:", "supersedes:", "react:"].iter().any(|p| t.starts_with(p))) {
            // `archives:` stays allowed: it is how a seat withdraws its own mark.
            return bad("a state update is not a reply, a resolution or a reaction");
        }
        match self.get(subject) {
            Ok(o) if o.channel == env.channel => Ok(()),
            Ok(_) => bad("the message it annotates is in another room"),
            Err(_) => bad("the message it annotates does not exist"),
        }
    }
    /// Advance cursors. Marks only ever move forward unless `rewind` is set.
    pub fn ack(&self, agent: &str, marks: &BTreeMap<String, i64>, rewind: bool) -> Result<()> {
        let mut c = self.conn()?;
        let tx = c.transaction()?;
        for (ch, seq) in marks {
            let sql = if rewind {
                "INSERT INTO cursors(agent,channel,mark_seq) VALUES(?1,?2,?3) \
                 ON CONFLICT(agent,channel) DO UPDATE SET mark_seq=excluded.mark_seq"
            } else {
                "INSERT INTO cursors(agent,channel,mark_seq) VALUES(?1,?2,?3) \
                 ON CONFLICT(agent,channel) DO UPDATE SET mark_seq=max(mark_seq, excluded.mark_seq)"
            };
            tx.execute(sql, params![agent, ch, seq])?;
        }
        tx.commit()?;
        Ok(())
    }
    /// Ranked full-text search. Precise first: all terms must match (small candidate set,
    /// fast, and what the asker meant). Only when that finds too little does it widen to
    /// any-term, so a broad query never pays to rank half the corpus for nothing.
    /// Mark everything read: every room's cursor moves to that room's head.
    pub fn ack_all(&self, agent: &str) -> Result<usize> {
        let n = self.conn()?.execute(
            "INSERT INTO cursors(agent,channel,mark_seq) SELECT ?1, channel, max_seq FROM channel_heads WHERE true \
             ON CONFLICT(agent,channel) DO UPDATE SET mark_seq=max(mark_seq, excluded.mark_seq)",
            params![agent],
        )?;
        Ok(n)
    }
}

/// Why a cargo does not give the owner something to click, or None when it does. Options win when there are two or more and they
/// are all valid; an act with fewer carries `text_reason` instead and no options; a decide has no text mode.
fn owner_options_problem(ask: crate::projection::Ask, cargo: Option<&str>) -> Option<String> {
    use crate::projection::{Ask, MAX_MULTI_OPTIONS, MAX_OPTIONS, MAX_OPTION_LEN, MIN_OPTIONS};
    let v: serde_json::Value = cargo.and_then(|c| serde_json::from_str(c).ok()).unwrap_or_default();
    // Tick boxes are a decide's alone: an act's answer is one choice (picks are projected for decides only; a seat's review).
    if ask == Ask::Act && crate::asks::is_multi(cargo) {
        return Some("tick boxes (multi) are for a decide; an act offers one choice".into());
    }
    let multi = ask == Ask::Decide && crate::asks::is_multi(cargo);
    let most = if multi { MAX_MULTI_OPTIONS } else { MAX_OPTIONS };
    let labels = |list: &serde_json::Value| -> std::result::Result<Vec<String>, String> {
        let arr = list.as_array().ok_or("options must be a list of labels")?;
        arr.iter().map(|o| o.as_str().map(str::to_owned).ok_or_else(|| "every option is a text label".to_owned())).collect()
    };
    let check = |list: &[String]| -> Option<String> {
        let mut seen = std::collections::HashSet::new();
        for o in list {
            if o.trim().is_empty() {
                return Some("an option is blank".into());
            }
            if o.chars().count() > MAX_OPTION_LEN {
                return Some(format!("an option is longer than {MAX_OPTION_LEN} characters"));
            }
            if !seen.insert(o.trim().to_lowercase()) {
                return Some("options must be distinct".into());
            }
        }
        None
    };
    let listed = match v.get("options") {
        None | Some(serde_json::Value::Null) => Vec::new(),
        Some(o) => match labels(o) {
            Ok(l) => l,
            Err(e) => return Some(e),
        },
    };
    if listed.len() >= MIN_OPTIONS {
        if listed.len() > most {
            return Some(format!("at most {most} options, got {}", listed.len()));
        }
        return check(&listed);
    }
    if ask == Ask::Decide {
        return Some(format!("a decide needs 2 to {MAX_OPTIONS} options, got {}", listed.len()));
    }
    if !listed.is_empty() {
        return Some("one option is not a choice: give 2 to 6, or no options and a text_reason".into());
    }
    match v.get("text_reason") {
        Some(serde_json::Value::String(r)) if !r.trim().is_empty() && r.chars().count() <= TEXT_REASON_MAX => None,
        Some(_) => Some(format!("text_reason must be one non-blank sentence of at most {TEXT_REASON_MAX} characters")),
        None => Some("it has fewer than 2 options and no text_reason".into()),
    }
}

/// The longest cargo `text_reason` of an owner act that asks for words.
pub const TEXT_REASON_MAX: usize = 240;

/// The record an owner ask is judged on: the envelope itself, or the message it reacts to.
#[derive(Clone, Copy)]
struct AskSubject<'a> {
    cargo: Option<&'a str>,
    author: &'a str,
    content: &'a str,
}
