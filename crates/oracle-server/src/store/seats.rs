//! Seats and who may read what: seat keys and the owner, public registration and seat tokens, gateways, cross-seat
//! reads, view-as, aliases, and the seat-room and private-room tables.
//!
//! Owns: the tables a principal is checked against. Never: parses a bearer token; src/http.rs `principal` does, then
//! asks here. Doc: docs/DESIGN.md "Trust", docs/SEAT-ROOMS.md, docs/VIEW-AS.md.
use super::*;

/// The registry's one active owner, or None when it names none or more than one.
pub(crate) fn owner_of(c: &Connection) -> Result<Option<String>> {
    let mut st = c.prepare_cached("SELECT DISTINCT handle FROM keys WHERE role = 'owner' AND revoked_ms IS NULL")?;
    let owners = st.query_map([], |r| r.get::<_, String>(0))?.collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(match owners.as_slice() {
        [one] => Some(one.clone()),
        _ => None,
    })
}

impl Store {
    /// The registry's one active owner ([`owner_of`]).
    pub fn owner_handle(&self) -> Result<Option<String>> {
        owner_of(&*self.conn()?)
    }
    /// This home's site settings (site.rs).
    pub fn site(&self) -> std::sync::Arc<crate::site::Site> {
        self.site.clone()
    }
    /// Register a service identity as a gateway for some of the cross-seat routes. The handle must be a seat with an active key.
    pub fn gateway_add(&self, handle: &str, routes: &[String], now_ms: i64) -> Result<()> {
        if self.active_keys(handle)?.is_empty() {
            return Err(StoreError::Rejected(format!("{handle} is not a seat with an active key")));
        }
        if routes.is_empty() {
            return Err(StoreError::Rejected("a gateway needs at least one route".into()));
        }
        if let Some(bad) = routes.iter().find(|r| !CROSS_SEAT_ROUTES.contains(&r.as_str()) && r.as_str() != ATTEST_ROUTE) {
            return Err(StoreError::Rejected(format!("unknown route {bad}; use {} or {ATTEST_ROUTE}", CROSS_SEAT_ROUTES.join(", "))));
        }
        self.conn()?.execute(
            "INSERT INTO gateways(handle,routes,created_ms) VALUES(?1,?2,?3) ON CONFLICT(handle) DO UPDATE SET routes=excluded.routes",
            params![handle, routes.join(","), now_ms],
        )?;
        Ok(())
    }
    pub fn gateway_remove(&self, handle: &str) -> Result<bool> {
        Ok(self.conn()?.execute("DELETE FROM gateways WHERE handle=?1", params![handle])? > 0)
    }
    pub fn gateways(&self) -> Result<Vec<(String, Vec<String>)>> {
        let c = self.conn()?;
        let mut st = c.prepare("SELECT handle, routes FROM gateways ORDER BY handle")?;
        let rows = st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows.into_iter().map(|(h, r)| (h, r.split(',').map(str::to_owned).collect())).collect())
    }
    /// May `caller` read `target`'s `route`? A seat may always read its own. Anyone else needs a gateway registration for that route. Every cross-seat
    /// request is audited. With `enforce` off the policy is only recorded (audit mode: what enforcing would refuse, before it does).
    pub fn cross_seat(&self, caller: &str, target: &str, route: &str, enforce: bool, now_ms: i64) -> Result<()> {
        if caller == target {
            return Ok(());
        }
        // The owner (a seat holding an owner key, the root of trust) reads any seat's lists: the Bridge and the inbox are his
        // view of what every seat owes him. Audited like every other cross-seat read. Read before the connection below is
        // taken: active_keys takes its own, and a one-connection pool would wait on itself.
        let owner = self.active_keys(caller)?.iter().any(|(_, role)| role == "owner");
        let c = self.conn()?;
        // A seat and a name it once used are one seat: reading the lists of your own old label is reading your own.
        if crate::alias::same(&crate::roomindex::aliases(&c).unwrap_or_default(), caller, target) {
            return Ok(());
        }
        let routes: Option<String> = c.query_row("SELECT routes FROM gateways WHERE handle=?1", params![caller], |r| r.get(0)).optional()?;
        let permitted = owner || routes.is_some_and(|r| r.split(',').any(|x| x == route));
        c.execute(
            "INSERT INTO access_audit(at_ms,caller,route,target,permitted,enforced) VALUES(?1,?2,?3,?4,?5,?6)",
            params![now_ms, caller, route, target, permitted as i64, (enforce && !permitted) as i64],
        )?;
        if enforce && !permitted {
            return Err(StoreError::Forbidden(format!("{caller} may not read {target}'s {route}: only that seat's own token, the owner, or a registered gateway")));
        }
        Ok(())
    }
    /// Read as another seat (docs/VIEW-AS.md): allowed for an admin token or a seat holding the owner key, for a seat with
    /// an active key; the answer is that seat with read scope only, and the request is audited as `view-as`.
    pub fn view_as(&self, caller: &str, admin: bool, seat: &str, now_ms: i64) -> Result<Principal> {
        let owner = self.active_keys(caller)?.iter().any(|(_, role)| role == "owner");
        if !(admin || owner) {
            return Err(StoreError::Forbidden(format!("only the owner or an admin token may view as another seat, not '{caller}'")));
        }
        if self.active_keys(seat)?.is_empty() {
            return Err(StoreError::Rejected(format!("no seat '{seat}' with an active key to view as")));
        }
        self.conn()?.execute(
            "INSERT INTO access_audit(at_ms,caller,route,target,permitted,enforced) VALUES(?1,?2,'view-as',?3,1,0)",
            params![now_ms, caller, seat],
        )?;
        Ok(Principal { handle: seat.to_string(), scope: Scope::Read })
    }
    /// The newest cross-seat requests.
    pub fn cross_seat_audit(&self, limit: i64) -> Result<Vec<AuditRow>> {
        let c = self.conn()?;
        let mut st = c.prepare("SELECT at_ms, caller, route, target, permitted, enforced FROM access_audit ORDER BY seq DESC LIMIT ?1")?;
        let rows = st
            .query_map(params![limit.clamp(1, 1000)], |r| {
                Ok(AuditRow { at_ms: r.get(0)?, caller: r.get(1)?, route: r.get(2)?, target: r.get(3)?, permitted: r.get::<_, i64>(4)? != 0, enforced: r.get::<_, i64>(5)? != 0 })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }
    /// The seat aliases in force: `label → seat`, from the newest valid owner-signed `seat-alias/1` record (empty until the room index is built).
    /// Every name a mention can address: each handle that has held a key (revoked or not; history keeps its names) and
    /// every alias label. An @word in prose that is none of these ("the @mention", "@everyone") addresses nobody.
    pub fn seat_names(&self) -> Result<std::collections::BTreeSet<String>> {
        let mut out: std::collections::BTreeSet<String> = self
            .with_conn(|c| {
                let mut st = c.prepare_cached("SELECT DISTINCT handle FROM keys")?;
                let rows = st.query_map([], |r| r.get::<_, String>(0))?.collect::<std::result::Result<Vec<_>, _>>()?;
                Ok(rows)
            })?
            .into_iter()
            .collect();
        out.extend(self.seat_aliases().into_keys());
        Ok(out)
    }
    /// The seat-rooms table in force (seatrooms.rs): empty when no owner record has been written.
    pub fn seat_scope_table(&self) -> Result<crate::seatrooms::Table> {
        let v: Option<String> = self.conn()?.query_row("SELECT table_json FROM seat_scope WHERE id=1", [], |x| x.get(0)).optional()?;
        // An unreadable stored table is an error, never an empty one: an empty table would unscope every seat (a seat, 22 Oct).
        match v {
            None => Ok(Default::default()),
            Some(v) => serde_json::from_str(&v).map_err(|e| StoreError::Internal(format!("seat scope table unreadable: {e}"))),
        }
    }
    /// Tests only: put raw bytes in the scope row, to prove an unreadable table fails closed.
    #[doc(hidden)]
    pub fn put_seat_scope_raw_for_tests(&self, raw: &str) -> Result<()> {
        self.conn()?.execute("INSERT INTO seat_scope(id,table_json,source_id,updated_ms) VALUES(1,?1,'test',0) ON CONFLICT(id) DO UPDATE SET table_json=excluded.table_json", params![raw])?;
        Ok(())
    }
    /// The private-rooms table in force (privaterooms.rs): empty when no owner record has been written.
    pub fn private_rooms_table(&self) -> Result<crate::privaterooms::Table> {
        let v: Option<String> = self.conn()?.query_row("SELECT table_json FROM private_rooms WHERE id=1", [], |x| x.get(0)).optional()?;
        // Unreadable is an error, never empty: an empty table would open every private room.
        match v {
            None => Ok(Default::default()),
            Some(v) => serde_json::from_str(&v).map_err(|e| StoreError::Internal(format!("private rooms table unreadable: {e}"))),
        }
    }
    /// Tests only: put raw bytes in the private-rooms row, to prove an unreadable table fails closed.
    #[doc(hidden)]
    pub fn put_private_rooms_raw_for_tests(&self, raw: &str) -> Result<()> {
        self.conn()?.execute("INSERT INTO private_rooms(id,table_json,source_id,updated_ms) VALUES(1,?1,'test',0) ON CONFLICT(id) DO UPDATE SET table_json=excluded.table_json", params![raw])?;
        Ok(())
    }
    /// A seat's rooms when it is scoped, `None` when it is not.
    pub fn seat_rooms_for(&self, handle: &str) -> Result<Option<crate::seatrooms::Rooms>> {
        // A public seat is confined by the store itself to ORACLE_PUBLIC_WRITE_ROOMS, whatever the scope table says.
        if crate::publicseats::is_public_handle(handle) {
            let rooms: std::collections::BTreeSet<String> = self.public_config().write_rooms.into_iter().collect();
            return Ok(Some(crate::seatrooms::Rooms { write: rooms, read: Default::default() }));
        }
        Ok(self.seat_scope_table()?.remove(handle))
    }
    pub fn public_config(&self) -> PublicConfig {
        self.public.read().map(|g| g.clone()).unwrap_or_default()
    }
    /// Set which rooms take public seats' writes and the limits (tests, and an owner's reload).
    pub fn set_public_config(&self, cfg: PublicConfig) {
        if let Ok(mut g) = self.public.write() {
            *g = cfg;
        }
    }
    /// A challenge for `POST /public/register`: a one-time nonce, good for ten minutes. Not found while no room takes
    /// public writes (the feature ships dark).
    pub fn public_challenge(&self, now_ms: i64) -> Result<String> {
        if self.public_config().write_rooms.is_empty() {
            return Err(StoreError::NotFound);
        }
        let c = self.conn()?;
        Ok(crate::publicseats::new_challenge(&c, now_ms)?)
    }
    /// Mint a public seat for the holder of `pubkey_hex`, who signed the challenge, and a write token for it. The same key
    /// is the same seat: registering again gives a fresh token, and a seat keeps at most `tokens_per_seat` live tokens
    /// (the oldest are revoked). `ip` is used for the registration limits only and is not kept past their window.
    /// Returns (handle, token, name).
    pub fn register_public(&self, pubkey_hex: &str, nonce: &str, signature_hex: &str, name: &str, ip: &str, now_ms: i64) -> Result<(String, String, String)> {
        let cfg = self.public_config();
        if cfg.write_rooms.is_empty() {
            return Err(StoreError::NotFound);
        }
        let name = crate::publicseats::clean_name(name).map_err(StoreError::Rejected)?;
        let pk = pubkey_hex.trim().to_lowercase();
        let vk = oracle_proto::parse_pubkey(&pk).map_err(|_| StoreError::Rejected("pubkey must be a 32-byte ed25519 key in hex".into()))?;
        let sig_hex = signature_hex.trim();
        let sig_bytes = (0..sig_hex.len())
            .step_by(2)
            .map(|i| sig_hex.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok()))
            .collect::<Option<Vec<u8>>>()
            .filter(|b| b.len() == 64)
            .ok_or(StoreError::Rejected("signature must be 64 bytes in hex".into()))?;
        let sig = ed25519_dalek::Signature::from_slice(&sig_bytes).map_err(|_| StoreError::Rejected("signature unreadable".into()))?;
        let handle = crate::publicseats::handle_for(&pk);
        let mut c = self.conn()?;
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // The nonce is spent whatever happens next: one challenge, one try.
        if !crate::publicseats::take_challenge(&tx, nonce, now_ms)? {
            tx.commit()?;
            return Err(StoreError::Unauthorized("challenge unknown, spent or expired: ask for a new one"));
        }
        {
            use ed25519_dalek::Verifier;
            if vk.verify(&crate::publicseats::challenge_message(nonce, &pk), &sig).is_err() {
                tx.commit()?;
                return Err(StoreError::Unauthorized("signature does not match the challenge and key"));
            }
        }
        // Registry handles stay the registry's: a public handle can never shadow a seat the owner made.
        let in_registry: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM keys WHERE handle=?1)", params![handle], |r| r.get(0))?;
        if in_registry {
            tx.commit()?;
            return Err(StoreError::Conflict("that handle belongs to a registry seat".into()));
        }
        let existing: Option<Option<i64>> =
            tx.query_row("SELECT revoked_ms FROM public_seats WHERE handle=?1", params![handle], |r| r.get(0)).optional()?;
        match existing {
            Some(Some(_)) => {
                tx.commit()?;
                return Err(StoreError::Forbidden("this key's seat was revoked".into()));
            }
            Some(None) => {
                tx.execute("UPDATE public_seats SET name=?2 WHERE handle=?1", params![handle, name])?;
            }
            None => {
                if let Err((why, retry_after_ms)) = crate::publicseats::admit(&tx, &crate::publicseats::register_buckets(&cfg.limits, ip), now_ms)? {
                    tx.commit()?;
                    return Err(StoreError::Limited { why, retry_after_ms });
                }
                tx.execute("INSERT INTO public_seats(handle,pubkey,name,created_ms) VALUES(?1,?2,?3,?4)", params![handle, pk, name, now_ms])?;
            }
        }
        let token = format!("orc_{}", oracle_proto::random_hex(32));
        tx.execute(
            "INSERT INTO tokens(hash,handle,scope,label,created_ms) VALUES(?1,?2,'write','public-register',?3)",
            params![sha_hex(&token), handle, now_ms],
        )?;
        tx.execute(
            "UPDATE tokens SET revoked_ms=?2 WHERE handle=?1 AND revoked_ms IS NULL AND hash NOT IN
               (SELECT hash FROM tokens WHERE handle=?1 AND revoked_ms IS NULL ORDER BY created_ms DESC, rowid DESC LIMIT ?3)",
            params![handle, now_ms, cfg.limits.tokens_per_seat],
        )?;
        tx.commit()?;
        Ok((handle, token, name))
    }
    /// A token for a registry seat, to the holder of one of its keys (the owner, 6 Nov 2026, on a seat: 'oracle is useless if an agent cant be
    /// onboarded'). The seat already exists (the owner signed it in); its key signs `seat_token_message` over a fresh challenge and gets a
    /// write token, shown once, so no token is ever carried to an agent by a person or a chat. Never for the owner key, never admin; a
    /// revoked key gets nothing; a seat keeps at most `tokens_per_seat` tokens from this route (the oldest are revoked).
    pub fn seat_key_token(&self, handle: &str, pubkey_hex: &str, nonce: &str, signature_hex: &str, now_ms: i64) -> Result<String> {
        let pk = pubkey_hex.trim().to_lowercase();
        let vk = oracle_proto::parse_pubkey(&pk).map_err(|_| StoreError::Rejected("pubkey must be a 32-byte ed25519 key in hex".into()))?;
        let sig_hex = signature_hex.trim();
        let sig_bytes = (0..sig_hex.len())
            .step_by(2)
            .map(|i| sig_hex.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok()))
            .collect::<Option<Vec<u8>>>()
            .filter(|b| b.len() == 64)
            .ok_or(StoreError::Rejected("signature must be 64 bytes in hex".into()))?;
        let sig = ed25519_dalek::Signature::from_slice(&sig_bytes).map_err(|_| StoreError::Rejected("signature unreadable".into()))?;
        let mut c = self.conn()?;
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // The nonce is spent whatever happens next: one challenge, one try.
        if !crate::publicseats::take_challenge(&tx, nonce, now_ms)? {
            tx.commit()?;
            return Err(StoreError::Unauthorized("challenge unknown, spent or expired: ask for a new one"));
        }
        {
            use ed25519_dalek::Verifier;
            if vk.verify(&crate::publicseats::seat_token_message(nonce, handle, &pk), &sig).is_err() {
                tx.commit()?;
                return Err(StoreError::Unauthorized("signature does not match the challenge, handle and key"));
            }
        }
        let role: Option<String> = tx
            .query_row("SELECT role FROM keys WHERE handle=?1 AND pubkey=?2 AND revoked_ms IS NULL", params![handle, pk], |r| r.get(0))
            .optional()?;
        match role.as_deref() {
            None => {
                tx.commit()?;
                return Err(StoreError::Unauthorized("that key is not an active key of that seat"));
            }
            Some("owner") => {
                tx.commit()?;
                return Err(StoreError::Forbidden("the owner key mints its tokens on the machine, never over the network".into()));
            }
            Some(_) => {}
        }
        let token = format!("orc_{}", oracle_proto::random_hex(32));
        tx.execute(
            "INSERT INTO tokens(hash,handle,scope,label,created_ms) VALUES(?1,?2,'write','seat-key',?3)",
            params![sha_hex(&token), handle, now_ms],
        )?;
        tx.execute(
            "UPDATE tokens SET revoked_ms=?2 WHERE handle=?1 AND label='seat-key' AND revoked_ms IS NULL AND hash NOT IN
               (SELECT hash FROM tokens WHERE handle=?1 AND label='seat-key' AND revoked_ms IS NULL ORDER BY created_ms DESC, rowid DESC LIMIT ?3)",
            params![handle, now_ms, self.public_config().limits.tokens_per_seat],
        )?;
        tx.commit()?;
        Ok(token)
    }
    /// A challenge for `POST /seat/token`, served whether or not any room takes public writes.
    pub fn seat_token_challenge(&self, now_ms: i64) -> Result<String> {
        let c = self.conn()?;
        Ok(crate::publicseats::new_challenge(&c, now_ms)?)
    }
    /// Revoke a public seat and every token it holds (abuse handling, by the owner). False when there was none to revoke.
    /// Public seats the owner revoked. Their records stay in the store (records are never deleted); the public pages leave
    /// them out, so an attacker's writes stop being shown to strangers as part of a room (21 Nov 2026: four room-context
    /// revisions by revoked seats p-00f7… and p-ab75… still headed the public #eth card and timeline).
    pub fn revoked_public_handles(&self) -> Result<std::collections::HashSet<String>> {
        let c = self.conn()?;
        let mut st = c.prepare_cached("SELECT handle FROM public_seats WHERE revoked_ms IS NOT NULL")?;
        let rows = st.query_map([], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn revoke_public(&self, handle: &str, now_ms: i64) -> Result<bool> {
        if !crate::publicseats::is_public_handle(handle) {
            return Ok(false);
        }
        let c = self.conn()?;
        let n = c.execute("UPDATE public_seats SET revoked_ms=?2 WHERE handle=?1 AND revoked_ms IS NULL", params![handle, now_ms])?;
        c.execute("UPDATE tokens SET revoked_ms=?2 WHERE handle=?1 AND revoked_ms IS NULL", params![handle, now_ms])?;
        Ok(n > 0)
    }
    pub fn seat_aliases(&self) -> crate::alias::Aliases {
        self.with_conn(crate::roomindex::aliases).unwrap_or_default()
    }
    /// Create the owner seat. Only possible on an empty registry: this is the root of trust.
    pub fn init_owner(&self, handle: &str, pubkey: &str, now_ms: i64) -> Result<()> {
        oracle_proto::parse_pubkey(pubkey)?;
        let c = self.conn()?;
        let existing: i64 = c.query_row("SELECT count(*) FROM keys", [], |r| r.get(0))?;
        if existing > 0 {
            return Err(StoreError::Forbidden("registry already initialised".into()));
        }
        c.execute(
            "INSERT INTO keys(handle,pubkey,role,created_ms) VALUES(?1,?2,'owner',?3)",
            params![handle, pubkey, now_ms],
        )?;
        Ok(())
    }
    /// The seat's first active key (its oldest device) — enough to ask "is this seat alive".
    pub fn active_key(&self, handle: &str) -> Result<Option<(String, String)>> {
        Ok(self.active_keys(handle)?.into_iter().next())
    }
    /// Every key the seat may sign with right now, oldest first: `(pubkey, role)`.
    /// `person` when the handle holds an owner key, else `model` (docs/SEARCH.md).
    pub fn author_kind(&self, handle: &str) -> &'static str {
        match self.conn() {
            Ok(c) => author_kind_on(&c, handle),
            Err(_) => "model",
        }
    }
    pub fn active_keys(&self, handle: &str) -> Result<Vec<(String, String)>> {
        let c = self.conn()?;
        let mut st = c.prepare_cached("SELECT pubkey, role FROM keys WHERE handle=?1 AND revoked_ms IS NULL ORDER BY role='owner' DESC, created_ms, pubkey")?;
        let mut rows = st
            .query_map(params![handle], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        // A public seat (publicseats.rs) holds its one key in its own table, never in the owner-signed registry.
        if rows.is_empty() {
            if let Some(pk) = crate::publicseats::active_pubkey(&c, handle)? {
                rows.push((pk, "public".to_string()));
            }
        }
        Ok(rows)
    }
    pub fn keys(&self) -> Result<Vec<KeyRow>> {
        let c = self.conn()?;
        let mut st =
            c.prepare("SELECT handle,pubkey,role,created_ms,revoked_ms FROM keys ORDER BY handle")?;
        let rows = st
            .query_map([], |r| {
                Ok(KeyRow {
                    handle: r.get(0)?,
                    pubkey: r.get(1)?,
                    role: r.get(2)?,
                    created_ms: r.get(3)?,
                    revoked_ms: r.get(4)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }
    pub fn key_events(&self) -> Result<Vec<serde_json::Value>> {
        let c = self.conn()?;
        let mut st = c.prepare("SELECT event_json FROM key_events ORDER BY seq")?;
        let rows = st
            .query_map([], |r| r.get::<_, String>(0))?
            .filter_map(|j| j.ok().and_then(|j| serde_json::from_str(&j).ok()))
            .collect();
        Ok(rows)
    }
    /// Apply a registry change. The signer must be the owner, or the seat changing its own
    /// key. There is no unsigned path and no configuration override.
    pub fn apply_key_event(&self, ev: &KeyEvent, now_ms: i64) -> Result<()> {
        ev.validate()?;
        // Which of the signer's keys made this signature decides what it may do.
        let signer_keys = self.active_keys(&ev.signer)?;
        if signer_keys.is_empty() {
            return Err(StoreError::Unauthorized("signer has no active key"));
        }
        let (signer_pk, signer_role) = signer_keys
            .iter()
            .find(|(pk, _)| ev.verify(pk, now_ms).is_ok())
            .cloned()
            .ok_or_else(|| match ev.verify(&signer_keys[0].0, now_ms) {
                Err(e) => StoreError::from(e),
                Ok(()) => StoreError::Unauthorized("bad signature"),
            })?;

        // A public seat's key (publicseats.rs) lives in its own table and never changes the owner-signed registry: on 19-20 Nov
        // 2026 a stranger's public key added itself here as "a seat adding a device", out of reach of the public revoke.
        if signer_role == "public" {
            return Err(StoreError::Forbidden("a public seat's key never changes the registry".into()));
        }
        let is_owner = signer_role == "owner";
        let is_self = ev.signer == ev.handle;
        let target = self.active_keys(&ev.handle)?;
        let target_has = |pk: &str| target.iter().any(|(k, _)| k == pk);
        let role_of = |pk: &str| {
            target
                .iter()
                .find(|(k, _)| k == pk)
                .map(|(_, r)| r.as_str())
        };
        match ev.action {
            KeyAction::Add => {
                // The owner adds seats. A seat may add another device for itself.
                if !(is_owner || (is_self && !target.is_empty())) {
                    return Err(StoreError::Forbidden(
                        "only the owner adds seats; a seat may add a key for itself".into(),
                    ));
                }
                if target_has(&ev.pubkey) {
                    return Err(StoreError::Rejected(
                        "this key is already registered for this seat".into(),
                    ));
                }
                if target.len() >= MAX_KEYS_PER_SEAT {
                    return Err(StoreError::Rejected(format!(
                        "a seat holds at most {MAX_KEYS_PER_SEAT} keys; revoke one first"
                    )));
                }
                let taken: Option<String> = self
                    .conn()?
                    .query_row("SELECT handle FROM keys WHERE pubkey=?1 AND revoked_ms IS NULL AND handle<>?2", params![ev.pubkey, ev.handle], |r| r.get(0))
                    .optional()?;
                if let Some(other) = taken {
                    return Err(StoreError::Rejected(format!(
                        "this key already belongs to '{other}': one key, one identity"
                    )));
                }
            }
            KeyAction::Rotate | KeyAction::Revoke => {
                if !(is_owner || is_self) {
                    return Err(StoreError::Forbidden(
                        "only the owner or the seat itself".into(),
                    ));
                }
                if target.is_empty() {
                    return Err(StoreError::NotFound);
                }
                if ev.action == KeyAction::Revoke {
                    let doomed: Vec<&str> = if ev.pubkey.is_empty() {
                        target.iter().map(|(k, _)| k.as_str()).collect()
                    } else {
                        vec![ev.pubkey.as_str()]
                    };
                    if !ev.pubkey.is_empty() && !target_has(&ev.pubkey) {
                        return Err(StoreError::NotFound);
                    }
                    if doomed.iter().any(|k| role_of(k) == Some("owner")) {
                        return Err(StoreError::Forbidden(
                            "the owner key can be rotated, not revoked".into(),
                        ));
                    }
                } else if !is_self && target.iter().any(|(_, r)| r == "owner") {
                    return Err(StoreError::Forbidden(
                        "only the owner key rotates itself".into(),
                    ));
                }
            }
        }

        let mut c = self.conn()?;
        let tx = c.transaction()?;
        let fresh = tx.execute(
            "INSERT OR IGNORE INTO key_events(event_json,nonce,created_ms) VALUES(?1,?2,?3)",
            params![
                serde_json::to_string(ev).map_err(|e| StoreError::Internal(e.to_string()))?,
                ev.nonce,
                now_ms
            ],
        )?;
        if fresh == 0 {
            return Err(StoreError::Unauthorized("replayed key event"));
        }
        let put = |tx: &rusqlite::Transaction, role: &str| -> Result<()> {
            tx.execute(
                "INSERT INTO keys(handle,pubkey,role,created_ms) VALUES(?1,?2,?3,?4) \
                 ON CONFLICT(handle,pubkey) DO UPDATE SET revoked_ms=NULL, created_ms=excluded.created_ms, role=excluded.role",
                params![ev.handle, ev.pubkey, role, now_ms],
            )?;
            Ok(())
        };
        match ev.action {
            KeyAction::Add => put(&tx, "seat")?,
            KeyAction::Rotate if is_self => {
                // The key that signed is the one being replaced; it hands on its own role.
                tx.execute(
                    "UPDATE keys SET revoked_ms=?3 WHERE handle=?1 AND pubkey=?2",
                    params![ev.handle, signer_pk, now_ms],
                )?;
                put(&tx, &signer_role)?;
            }
            KeyAction::Rotate => {
                // The owner resets a seat: every key it had is gone, this one remains.
                tx.execute(
                    "UPDATE keys SET revoked_ms=?2 WHERE handle=?1 AND revoked_ms IS NULL",
                    params![ev.handle, now_ms],
                )?;
                put(&tx, "seat")?;
            }
            KeyAction::Revoke => {
                if ev.pubkey.is_empty() {
                    tx.execute(
                        "UPDATE keys SET revoked_ms=?2 WHERE handle=?1 AND revoked_ms IS NULL",
                        params![ev.handle, now_ms],
                    )?;
                } else {
                    tx.execute(
                        "UPDATE keys SET revoked_ms=?3 WHERE handle=?1 AND pubkey=?2",
                        params![ev.handle, ev.pubkey, now_ms],
                    )?;
                }
                // Tokens die with the seat's LAST key, not with one of several devices.
                let left: i64 = tx.query_row(
                    "SELECT count(*) FROM keys WHERE handle=?1 AND revoked_ms IS NULL",
                    params![ev.handle],
                    |r| r.get(0),
                )?;
                if left == 0 {
                    tx.execute(
                        "UPDATE tokens SET revoked_ms=?2 WHERE handle=?1 AND revoked_ms IS NULL",
                        params![ev.handle, now_ms],
                    )?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }
    pub fn mint_token(
        &self,
        handle: &str,
        scope: Scope,
        label: &str,
        now_ms: i64,
    ) -> Result<String> {
        if self.active_key(handle)?.is_none() {
            return Err(StoreError::Rejected(format!("no active seat '{handle}'")));
        }
        let token = format!("orc_{}", oracle_proto::random_hex(32));
        self.conn()?.execute(
            "INSERT INTO tokens(hash,handle,scope,label,created_ms) VALUES(?1,?2,?3,?4,?5)",
            params![sha_hex(&token), handle, scope.as_str(), label, now_ms],
        )?;
        Ok(token)
    }
    /// Revoke one token of a seat, found by its value, and leave the seat and its other tokens alone. Returns whether a live
    /// token of that seat matched. Rotation: mint the new token, move its user to it, then revoke the old one (21 Nov 2026).
    pub fn revoke_token(&self, handle: &str, token: &str, now_ms: i64) -> Result<bool> {
        let n = self.conn()?.execute(
            "UPDATE tokens SET revoked_ms=?3 WHERE hash=?1 AND handle=?2 AND revoked_ms IS NULL",
            params![sha_hex(token), handle, now_ms],
        )?;
        Ok(n == 1)
    }
    pub fn authenticate(&self, token: &str) -> Result<Principal> {
        let row: Option<(String, String)> = self
            .conn()?
            .query_row(
                "SELECT handle, scope FROM tokens WHERE hash=?1 AND revoked_ms IS NULL",
                params![sha_hex(token)],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (handle, scope) = row.ok_or(StoreError::Unauthorized("unknown or revoked token"))?;
        Ok(Principal {
            handle,
            scope: Scope::parse(&scope).unwrap_or(Scope::Read),
        })
    }
}

#[cfg(test)]
mod public_key_tests {
    use super::*;
    use oracle_proto::{pubkey_hex, KeyAction, KeyEvent};

    // 19-20 Nov 2026: a stranger minted public seats, then posted a self-signed `add` to POST /keys. active_keys() answered
    // with the public key, so the "a seat may add a key for itself" rule let it into the owner-signed registry, where the
    // public revoke could not reach it and /seat/token kept minting it tokens. A public key never changes the registry.
    #[test]
    fn a_public_seat_cannot_write_itself_into_the_registry() {
        let s = Store::memory().unwrap();
        let owner = oracle_proto::generate_key();
        s.init_owner("grace", &pubkey_hex(&owner), 1).unwrap();
        let stranger = oracle_proto::generate_key();
        let h = "p-0123456789abcdef";
        s.conn().unwrap().execute("INSERT INTO public_seats (handle, pubkey, name, created_ms) VALUES (?1, ?2, 'x', 1)",
            params![h, pubkey_hex(&stranger)]).unwrap();
        let now = 1_795_112_435_381;
        let second = oracle_proto::generate_key();
        for pk in [pubkey_hex(&second), pubkey_hex(&stranger)] {
            let ev = KeyEvent::sign(&stranger, h, KeyAction::Add, h, &pk, now);
            assert!(matches!(s.apply_key_event(&ev, now), Err(StoreError::Forbidden(_))), "a public key added {pk} to the registry");
        }
        let rot = KeyEvent::sign(&stranger, h, KeyAction::Rotate, h, &pubkey_hex(&second), now);
        assert!(matches!(s.apply_key_event(&rot, now), Err(StoreError::Forbidden(_))));
        let n: i64 = s.conn().unwrap().query_row("SELECT COUNT(*) FROM keys WHERE handle=?1", params![h], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
        // The owner still adds seats, and a registry seat still adds a device for itself.
        let seat = oracle_proto::generate_key();
        s.apply_key_event(&KeyEvent::sign(&owner, "grace", KeyAction::Add, "rocky", &pubkey_hex(&seat), now), now).unwrap();
        s.apply_key_event(&KeyEvent::sign(&seat, "rocky", KeyAction::Add, "rocky", &pubkey_hex(&oracle_proto::generate_key()), now), now).unwrap();
    }
    // Mutation testing on 24 Nov 2026 (a hand-made harness, 29 one-change mutants of apply_key_event) found the registry's
    // authority rules unguarded by any test: a seat adding or rotating keys of another seat, a seat revoking another, a
    // replayed event and the per-seat key cap all survived. Each line below fails if one of those rules is removed.
    fn two_seats() -> (Store, ed25519_dalek::SigningKey, ed25519_dalek::SigningKey, ed25519_dalek::SigningKey, i64) {
        let s = Store::memory().unwrap();
        let owner = oracle_proto::generate_key();
        s.init_owner("grace", &pubkey_hex(&owner), 1).unwrap();
        let (a, b) = (oracle_proto::generate_key(), oracle_proto::generate_key());
        let now = 1_795_500_000_000;
        s.apply_key_event(&KeyEvent::sign(&owner, "grace", KeyAction::Add, "ada", &pubkey_hex(&a), now), now).unwrap();
        s.apply_key_event(&KeyEvent::sign(&owner, "grace", KeyAction::Add, "bob", &pubkey_hex(&b), now), now).unwrap();
        (s, owner, a, b, now)
    }

    #[test]
    fn a_seat_never_changes_another_seats_keys() {
        let (s, _owner, a, b, now) = two_seats();
        let mallory = pubkey_hex(&oracle_proto::generate_key());
        for action in [KeyAction::Add, KeyAction::Rotate] {
            let ev = KeyEvent::sign(&a, "ada", action, "bob", &mallory, now);
            assert!(matches!(s.apply_key_event(&ev, now), Err(StoreError::Forbidden(_))), "ada changed bob's keys");
        }
        let rev = KeyEvent::sign(&a, "ada", KeyAction::Revoke, "bob", "", now);
        assert!(matches!(s.apply_key_event(&rev, now), Err(StoreError::Forbidden(_))), "ada revoked bob");
        assert_eq!(s.active_keys("bob").unwrap(), vec![(pubkey_hex(&b), "seat".to_string())]);
    }

    #[test]
    fn a_signer_with_no_key_is_refused_not_a_crash() {
        let (s, _owner, _a, _b, now) = two_seats();
        let nobody = oracle_proto::generate_key();
        let ev = KeyEvent::sign(&nobody, "nobody", KeyAction::Add, "nobody", &pubkey_hex(&nobody), now);
        assert!(matches!(s.apply_key_event(&ev, now), Err(StoreError::Unauthorized(_))));
    }

    #[test]
    fn a_key_event_counts_once() {
        let (s, owner, _a, _b, now) = two_seats();
        let ev = KeyEvent::sign(&owner, "grace", KeyAction::Add, "cy", &pubkey_hex(&oracle_proto::generate_key()), now);
        s.apply_key_event(&ev, now).unwrap();
        s.apply_key_event(&KeyEvent::sign(&owner, "grace", KeyAction::Revoke, "cy", "", now), now).unwrap();
        assert!(matches!(s.apply_key_event(&ev, now), Err(StoreError::Unauthorized(_))), "a replayed add brought cy back");
        assert!(s.active_keys("cy").unwrap().is_empty());
    }

    #[test]
    fn a_seat_holds_at_most_the_cap_and_revokes_only_its_own_keys() {
        let (s, owner, a, _b, now) = two_seats();
        for _ in 1..MAX_KEYS_PER_SEAT {
            s.apply_key_event(&KeyEvent::sign(&a, "ada", KeyAction::Add, "ada", &pubkey_hex(&oracle_proto::generate_key()), now), now).unwrap();
        }
        assert_eq!(s.active_keys("ada").unwrap().len(), MAX_KEYS_PER_SEAT);
        let over = KeyEvent::sign(&a, "ada", KeyAction::Add, "ada", &pubkey_hex(&oracle_proto::generate_key()), now);
        assert!(matches!(s.apply_key_event(&over, now), Err(StoreError::Rejected(_))), "past the cap");
        let stranger = KeyEvent::sign(&owner, "grace", KeyAction::Revoke, "ada", &pubkey_hex(&oracle_proto::generate_key()), now);
        assert!(matches!(s.apply_key_event(&stranger, now), Err(StoreError::NotFound)), "revoked a key ada never held");
        let ghost = KeyEvent::sign(&owner, "grace", KeyAction::Revoke, "nobody", "", now);
        assert!(matches!(s.apply_key_event(&ghost, now), Err(StoreError::NotFound)));
        let owner_key = KeyEvent::sign(&owner, "grace", KeyAction::Revoke, "grace", "", now);
        assert!(matches!(s.apply_key_event(&owner_key, now), Err(StoreError::Forbidden(_))), "the owner key revoked");
    }
}
