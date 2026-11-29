//! State heads: the current revision of every subject (`GET /states`), and the native task guard.
//!
//! Owns: `check_native_task`, run inside the write's IMMEDIATE transaction: task/1 ownership, receipt, capacity and
//! handoff rules, with the field rules shared from oracle-proto's task module. Never: a second task table, queue or
//! daemon; a task is a signed State record. Doc: docs/TASKS-LIFECYCLE.md.
use super::*;

/// Runs under the same IMMEDIATE transaction as the signed observation and head update.
pub(super) fn check_native_task(tx: &rusqlite::Transaction, env: &Envelope, now: i64) -> Result<()> {
    if env.kind != Kind::State { return Ok(()); }
    let next: serde_json::Value = serde_json::from_str(env.cargo.as_deref().unwrap_or("{}"))
        .map_err(|_| StoreError::Rejected("state cargo is not JSON".into()))?;
    let subject = next["subject"].as_str().unwrap_or("");
    let prior: Option<(String,String,String,String)> = tx.query_row(
        "SELECT o.id,o.channel,h.owner,coalesce(o.cargo,'{}') FROM state_heads h JOIN observations o ON o.seq=h.obs_seq WHERE h.subject=?1",
        params![subject], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
    let old: Option<serde_json::Value> = prior.as_ref().map(|(_,_,owner,cargo)| {
        let mut v: serde_json::Value = serde_json::from_str(cargo).unwrap_or(serde_json::json!({}));
        v["owner"] = serde_json::json!(owner); v
    });
    if !oracle_proto::task::native(&next) {
        if old.as_ref().is_some_and(oracle_proto::task::native) {
            return Err(StoreError::Rejected("a native task cannot be overwritten by a legacy state write".into()));
        }
        return Ok(());
    }
    oracle_proto::task::validate(&next, now).map_err(StoreError::Rejected)?;
    match &prior {
        Some((id,room,_,_)) => {
            if next["head"].as_str() != Some(id.as_str()) { return Err(StoreError::Conflict("task head changed; read it before retrying".into())); }
            if room != &env.channel { return Err(StoreError::Forbidden("task stays in its original room".into())); }
        }
        None if !next["head"].is_null() => return Err(StoreError::Conflict("task head does not exist".into())),
        None => (),
    }
    oracle_proto::task::transition(old.as_ref(), &next, &env.author).map_err(StoreError::Rejected)?;
    if let Some(to) = next["handoff_to"].as_str() {
        let exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM keys WHERE handle=?1 AND revoked_ms IS NULL)", params![to], |r|r.get(0))?;
        if !exists { return Err(StoreError::Rejected("handoff recipient has no active seat".into())); }
    }
    let owner = next["owner"].as_str().unwrap_or("");
    // Legacy heads remain readable until explicitly adopted; no historical row is rewritten.
    let count = |states: &str| -> Result<i64> {
        Ok(tx.query_row(&format!("SELECT count(*) FROM state_heads h JOIN observations o ON o.seq=h.obs_seq WHERE h.owner=?1 AND h.subject<>?2 AND json_valid(o.cargo) AND json_extract(o.cargo,'$.schema')='task/1' AND h.state IN ({states})"),params![owner,subject],|r|r.get(0))?)
    };
    if next["state"] == "working" && count("'working'")? > 0 {
        return Err(StoreError::Conflict("this seat already has a working task".into()));
    }
    if oracle_proto::task::active(next["state"].as_str().unwrap_or("")) && count("'open','working','stuck','handed'")? >= oracle_proto::task::MAX_ACTIVE {
        return Err(StoreError::Conflict("this seat already has five active native tasks".into()));
    }
    Ok(())
}

impl Store {
    pub fn state_head(&self, subject: &str) -> Result<StateHead> {
        let c = self.conn()?;
        let (seq, owner, state, next_touch): (i64, String, String, Option<String>) = c
            .query_row(
                "SELECT obs_seq, owner, state, next_touch FROM state_heads WHERE subject=?1",
                params![subject],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?
            .ok_or(StoreError::NotFound)?;
        let observation = Self::load(&c, "WHERE o.seq=?1", &[&seq])?
            .into_iter()
            .next()
            .ok_or(StoreError::NotFound)?;
        Ok(StateHead {
            subject: subject.to_string(),
            owner,
            state,
            next_touch,
            observation,
        })
    }
    pub fn state_heads(&self, owner: Option<&str>) -> Result<Vec<StateRow>> {
        self.state_heads_in(owner, None)
    }
    /// Heads by owner and/or room. Either filter may be absent; both absent is everyone's, everywhere.
    pub fn state_heads_in(&self, owner: Option<&str>, channel: Option<&str>) -> Result<Vec<StateRow>> {
        let c = self.conn()?;
        let mut st = c.prepare_cached(
            "SELECT h.subject, h.owner, h.state, h.next_touch, o.channel, o.id, o.content, o.created_ms, o.cargo \
             FROM state_heads h JOIN observations o ON o.seq = h.obs_seq \
             WHERE (?1 IS NULL OR h.owner=?1) AND (?2 IS NULL OR o.channel=?2) ORDER BY h.subject",
        )?;
        let rows = st
            .query_map(params![owner, channel], |r| {
                let content: String = r.get(6)?;
                let raw: Option<String> = r.get(8)?;
                let task = raw.and_then(|s|serde_json::from_str::<serde_json::Value>(&s).ok())
                    .filter(oracle_proto::task::native)
                    .map(|v|serde_json::json!({"schema":"task/1","goal":v["goal"],"handoff_to":v["handoff_to"]}));
                Ok(StateRow { task,
                    subject: r.get(0)?,
                    owner: r.get(1)?,
                    state: r.get(2)?,
                    next_touch: r.get(3)?,
                    channel: r.get(4)?,
                    id: r.get(5)?,
                    note: content.lines().next().unwrap_or("").chars().take(200).collect(),
                    at_ms: r.get(7)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }
    pub fn stats(&self) -> Result<serde_json::Value> {
        let c = self.conn()?;
        let n = |sql: &str| -> Result<i64> { Ok(c.query_row(sql, [], |r| r.get(0))?) };
        Ok(serde_json::json!({
            "observations": n("SELECT count(*) FROM observations")?,
            "channels": n("SELECT count(DISTINCT channel) FROM observations")?,
            "seats": n("SELECT count(DISTINCT handle) FROM keys WHERE revoked_ms IS NULL")?,
            "tags": n("SELECT count(*) FROM tags")?,
            "state_heads": n("SELECT count(*) FROM state_heads")?,
        }))
    }
}
