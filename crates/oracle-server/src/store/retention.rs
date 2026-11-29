//! Expiry in the store: a record's `expires_ms`, the owner's retention table as stored, and the sweep that removes
//! expired rows.
//!
//! Owns: the delete half of retention. Never: decides a policy; the owner-signed `retention/1` record does
//! (src/retention.rs). One of three places that delete rows, with src/livestate.rs and src/rooms.rs.
//! Doc: docs/ARCHIVE.md "Expiring records".
use super::*;

impl Store {
    /// When a stored record leaves the view (retention.rs; docs/ARCHIVE.md), or None when it stays.
    pub fn expires_ms_of(&self, id: &str) -> Result<Option<i64>> {
        Ok(self.conn()?.query_row("SELECT expires_ms FROM observations WHERE id=?1", params![id], |r| r.get(0)).optional()?.flatten())
    }
    /// The retention table in force (retention.rs): empty when no owner record has been written.
    pub fn retention_table(&self) -> Result<crate::retention::Table> {
        let c = self.conn()?;
        retention_in(&c)
    }
    /// Expired records of the rooms with a retention rule: how many per room, and, with `apply`, removed from the store and its
    /// indexes (retention.rs). Rows that predate their room's rule are given their expiry first, so a rule covers the whole room.
    /// The work is done in short immediate transactions of a few hundred rows, each retried while the live server holds the write
    /// lock (27 Oct: one long transaction against the serving database answered "busy" five times and removed nothing).
    pub fn sweep_expired(&self, now_ms: i64, apply: bool) -> Result<Vec<(String, usize)>> {
        const BATCH: usize = 300;
        let mut c = self.conn()?;
        let table = retention_in(&c)?;
        let mut out = Vec::new();
        for (room, rule) in &table {
            let ttl = i64::from(rule.ttl_hours) * 3_600_000;
            let backfill = |c: &mut Connection| -> Result<()> {
                let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                tx.execute("UPDATE observations SET expires_ms = created_ms + ?2 WHERE channel = ?1 AND expires_ms IS NULL", params![room, ttl])?;
                tx.commit()?;
                Ok(())
            };
            retry_busy(|| backfill(&mut c))?;
            let count: usize = c
                .query_row("SELECT count(*) FROM observations WHERE channel = ?1 AND expires_ms IS NOT NULL AND expires_ms < ?2", params![room, now_ms], |r| r.get::<_, i64>(0))?
                as usize;
            if apply {
                let mut removed = 0usize;
                loop {
                    let n = retry_busy(|| sweep_batch(&mut c, room, now_ms, BATCH))?;
                    removed += n;
                    if n < BATCH {
                        break;
                    }
                }
                out.push((room.clone(), removed));
            } else {
                out.push((room.clone(), count));
            }
        }
        Ok(out)
    }
}
