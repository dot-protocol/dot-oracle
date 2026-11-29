//! The author chain, read side: a seat's chain head and its chained records in order (`GET /chain/:author`,
//! `GET /chain/:author/head`).
//!
//! Owns: reading the `prev` links the write path stored. Never: decides whether a write may extend a chain; that
//! compare-and-swap runs in `Store::write` (write.rs), inside the write's own transaction. Doc: docs/CHAIN.md.
use super::*;

impl Store {
    /// An author's chain head (docs/CHAIN.md): `(link, Some((seq, id)))`, or genesis with no record.
    pub fn chain_head(&self, author: &str) -> Result<(String, Option<(i64, String)>)> {
        chain_head_in(&*self.conn()?, author)
    }
    /// An author's native observations after `after_seq`, oldest first, each as the envelope it was signed as with the
    /// key that verified it: the chain's face (docs/CHAIN.md).
    pub fn chain(&self, author: &str, after_seq: i64, limit: usize) -> Result<Vec<oracle_proto::ChainRecord>> {
        let c = self.conn()?;
        let mut st = c.prepare_cached(&format!(
            "SELECT seq,id,pubkey,{ENVELOPE_COLS} FROM observations WHERE author=?1 AND envelope=2 AND seq>?2 ORDER BY seq LIMIT ?3"
        ))?;
        let rows = st.query_map(params![author, after_seq, limit as i64], |r| {
            let seq: i64 = r.get(0)?;
            let id: String = r.get(1)?;
            let pubkey: String = r.get(2)?;
            Ok((seq, id, pubkey, envelope_at(r, 3)?.0))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (seq, id, pubkey, env) = row?;
            out.push(oracle_proto::ChainRecord { seq, id, pubkey, envelope: env?, withheld: false });
        }
        Ok(out)
    }
}
