//! Bulk import from an earlier Oracle (`oracle import`, `POST /admin/import`) and the shared row loader.
//!
//! Owns: writing `LegacyRow`s into the log and its indexes, and `load`/`load_rows`, the one SELECT that turns rows into
//! `Observation`s for every read (with per-thread counters the tests use to count queries; it lives here for history,
//! not because it is legacy). Never: signs a record for anyone; an imported signature is kept as evidence only.
//! Doc: docs/import.md.
use super::*;

impl Store {
    /// Bulk-load observations from an earlier Oracle. They are stored as `envelope = 1`:
    /// kept, searchable and attributable to the author they were recorded under, but never
    /// presented as verified under the current envelope. Ids and timestamps are preserved;
    /// re-running an import is a no-op.
    pub fn import_legacy(&self, rows: &[LegacyRow]) -> Result<usize> {
        // `recent` walks sequence numbers, so a batch is always inserted in time order.
        let mut rows: Vec<&LegacyRow> = rows.iter().collect();
        rows.sort_by(|a, b| (a.created_ms, &a.id).cmp(&(b.created_ms, &b.id)));
        let mut c = self.conn()?;
        let tx = c.transaction()?;
        let mut added = 0;
        for r in rows {
            let tags_json =
                serde_json::to_string(&r.tags).map_err(|e| StoreError::Internal(e.to_string()))?;
            type Stored = (i64, i64, String, String, String, String, Option<String>, String, i64, String, String);
            let existing: Option<Stored> = tx.query_row(
                "SELECT seq,envelope,channel,author,kind,content,cargo,tags_json,created_ms,pubkey,sig FROM observations WHERE id=?1",
                params![r.id], |x| Ok((x.get(0)?,x.get(1)?,x.get(2)?,x.get(3)?,x.get(4)?,x.get(5)?,x.get(6)?,x.get(7)?,x.get(8)?,x.get(9)?,x.get(10)?))
            ).optional()?;
            if let Some(ref old) = existing {
                let same = old.2 == r.channel
                    && old.3 == r.author
                    && old.4 == r.kind
                    && old.5 == r.content
                    && old.6 == r.cargo
                    && old.7 == tags_json
                    && old.8 == r.created_ms
                    && old.9 == r.pubkey
                    && old.10 == r.sig;
                if !same {
                    if !r.repair_legacy || old.1 != 1 || r.source.is_none() || old.2 != r.channel {
                        return Err(StoreError::Conflict(format!(
                            "import differs for {}; source-backed legacy repair required",
                            r.id
                        )));
                    }
                    let previous_tags: Vec<String> = serde_json::from_str(&old.7)
                        .map_err(|e| StoreError::Internal(e.to_string()))?;
                    let state_tags = |tags: &[String]| {
                        let mut result: Vec<String> = tags
                            .iter()
                            .filter(|t| {
                                *t == "live-state"
                                    || ["subject:", "state:", "owner:", "clock:"]
                                        .iter()
                                        .any(|p| t.starts_with(p))
                            })
                            .cloned()
                            .collect();
                        result.sort();
                        result
                    };
                    if (previous_tags.iter().any(|t| t == "live-state")
                        || r.tags.iter().any(|t| t == "live-state"))
                        && (state_tags(&previous_tags) != state_tags(&r.tags)
                            || old.8 != r.created_ms
                            || old.3 != r.author)
                    {
                        return Err(StoreError::Conflict(
                            "state-changing repair requires explicit head reconciliation".into(),
                        ));
                    }
                    // Keep the old projection in the audit trail before repairing it.
                    let previous = serde_json::json!({"projection_before_repair": {
                        "id":r.id,"channel":old.2,"author":old.3,"kind":old.4,"content":old.5,
                        "cargo":old.6,"tags_json":old.7,"created_ms":old.8,"pubkey":old.9,"sig":old.10}}).to_string();
                    tx.execute(
                        "INSERT OR IGNORE INTO legacy_sources VALUES(?1,?2,?3,?4)",
                        params![r.id, sha_hex(&previous), previous, oracle_proto::now_ms()],
                    )?;
                    tx.execute("UPDATE observations SET author=?2,kind=?3,content=?4,cargo=?5,tags_json=?6,created_ms=?7,ts_ms=?7,pubkey=?8,sig=?9 WHERE id=?1 AND envelope=1",
                        params![r.id,r.author,r.kind,r.content,r.cargo,tags_json,r.created_ms,r.pubkey,r.sig])?;
                    tx.execute("DELETE FROM tags WHERE obs_seq=?1", params![old.0])?;
                    let index_tags = legacy_index_tags(r);
                    for tag in &index_tags {
                        tx.execute(
                            "INSERT OR IGNORE INTO tags VALUES(?1,?2)",
                            params![tag, old.0],
                        )?;
                    }
                    let class = if r.news { crate::roomindex::class_parts(&r.kind, &r.tags, &r.content) } else { "history" };
                    fts_update(&tx, old.0, &r.content, &format!("{} {}", index_tags.join(" "), crate::roomindex::fts_tokens(&r.channel, class)), r.cargo.as_deref())?;
                }
            }
            if let Some(source) = &r.source {
                let payload = serde_json::to_string(source)
                    .map_err(|e| StoreError::Internal(e.to_string()))?;
                tx.execute(
                    "INSERT OR IGNORE INTO legacy_sources VALUES(?1,?2,?3,?4)",
                    params![r.id, sha_hex(&payload), payload, oracle_proto::now_ms()],
                )?;
            }
            let n = tx.execute(
                "INSERT OR IGNORE INTO observations(id,channel,author,kind,content,cargo,tags_json,created_ms,ts_ms,nonce,client_op,pubkey,sig,envelope,news) \
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?8,'',?9,?10,?11,1,?12)",
                params![
                    r.id, r.channel, r.author, r.kind, r.content, r.cargo,
                    serde_json::to_string(&r.tags).map_err(|e| StoreError::Internal(e.to_string()))?,
                    r.created_ms, format!("legacy:{}", r.id), r.pubkey, r.sig, r.news
                ],
            )?;
            if n == 0 {
                // Already here. Still offer it as a state head, so re-running an import
                // rebuilds the task board of an Oracle that was imported before heads were.
                if let Some(h) = legacy_state(r) {
                    let seq: i64 = tx.query_row(
                        "SELECT seq FROM observations WHERE id=?1",
                        params![r.id],
                        |x| x.get(0),
                    )?;
                    upsert_legacy_head(&tx, &h, seq)?;
                }
                continue;
            }
            added += 1;
            let seq = tx.last_insert_rowid();
            let mut replaced = None;
            if let Some(h) = legacy_state(r) {
                let prior = crate::livestate::prior_head(&tx, &h.subject)?;
                upsert_legacy_head(&tx, &h, seq)?;
                replaced = Some((prior, h.subject, h.state));
            }
            tx.execute(
                "INSERT INTO channel_heads(channel,max_seq,total) VALUES(?1,?2,1) \
                 ON CONFLICT(channel) DO UPDATE SET max_seq=max(max_seq,excluded.max_seq), total=total+1",
                params![r.channel, seq],
            )?;
            let index_tags = legacy_index_tags(r);
            for t in &index_tags {
                tx.execute(
                    "INSERT OR IGNORE INTO tags(name,obs_seq) VALUES(?1,?2)",
                    params![t, seq],
                )?;
            }
            let class = if r.news { crate::roomindex::class_parts(&r.kind, &r.tags, &r.content) } else { "history" };
            fts_insert(&tx, seq, &r.content, &format!("{} {}", index_tags.join(" "), crate::roomindex::fts_tokens(&r.channel, class)), r.cargo.as_deref())?;
            // Imported history (news = 0) is in the room as class `history`, never judged; imported live rows are folded like any.
            crate::roomindex::project_new(&tx, seq)?;
            // A live-state row (`live-state` tag) replaces the head it names the same word as (livestate.rs).
            if let Some((prior, subject, state)) = replaced {
                // legacy_state() answers only for rows tagged live-state, so every row here is live.
                crate::livestate::retire_prior(&tx, prior, &subject, seq, &state, true)?;
            }
        }
        tx.commit()?;
        Ok(added)
    }
    /// Full preserved legacy payloads; each digest is an immutable version.
    pub fn legacy_sources(&self, id: &str) -> Result<Vec<serde_json::Value>> {
        let c = self.conn()?;
        let mut q = c.prepare("SELECT digest,payload,recorded_ms FROM legacy_sources WHERE obs_id=?1 ORDER BY recorded_ms,digest")?;
        let rows = q.query_map(params![id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (digest, payload, at) = row?;
            out.push(serde_json::json!({"digest":digest,"source":serde_json::from_str::<serde_json::Value>(&payload).map_err(|e|StoreError::Internal(e.to_string()))?,"recorded_ms":at}));
        }
        Ok(out)
    }
    /// Observation-row loads made on this thread since it started: the query count behind a read path
    /// (the asks batching's before/after evidence, tests/asks.rs).
    pub fn loads() -> u64 {
        LOADS.with(|c| c.get())
    }
    /// Observation rows returned by this thread's loads since it started.
    pub fn rows_loaded() -> u64 {
        ROWS.with(|c| c.get())
    }
    pub(super) fn load(
        c: &Connection,
        where_order: &str,
        p: &[&dyn rusqlite::ToSql],
    ) -> Result<Vec<Observation>> {
        let rows = Self::load_rows(c, where_order, p)?;
        ROWS.with(|c| c.set(c.get() + rows.len() as u64));
        Ok(rows)
    }
    pub(super) fn load_rows(
        c: &Connection,
        where_order: &str,
        p: &[&dyn rusqlite::ToSql],
    ) -> Result<Vec<Observation>> {
        LOADS.with(|c| c.set(c.get() + 1));
        let sql = format!(
            "SELECT seq,id,channel,author,kind,content,cargo,tags_json,created_ms,pubkey,sig,envelope,authored_ms \
             FROM observations o {where_order}"
        );
        let mut st = c.prepare_cached(&sql)?;
        let rows = st
            .query_map(p, |r| {
                let tags_json: String = r.get(7)?;
                let cargo: Option<String> = r.get(6)?;
                let mut tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
                // An imported row's reply link lives in its legacy cargo (`replyTo`), not in its tags: the import
                // put it in the index (`legacy_index_tags`), and every reader that judges threads reads `tags`. So the
                // same derived `re:` is carried here, for imported rows only. Without it, an imported answer never
                // answered anything: 64 such links on 1 Oct, among them a seat's answer to.
                project_imported_reply(&mut tags, cargo.as_deref(), r.get(11)?);
                Ok(Observation {
                    seq: r.get(0)?,
                    id: r.get(1)?,
                    channel: r.get(2)?,
                    author: r.get(3)?,
                    kind: r.get(4)?,
                    content: r.get(5)?,
                    cargo,
                    tags,
                    created_ms: r.get(8)?,
                    pubkey: r.get(9)?,
                    sig: r.get(10)?,
                    envelope: r.get(11)?,
                    authored_ms: r.get(12)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }
}
