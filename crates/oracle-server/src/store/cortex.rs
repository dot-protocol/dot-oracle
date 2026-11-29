//! The cortex as the store reads it: the approved-concept index, citations (`cited_by`), the cortex views and the
//! graph lead that search uses to lift approved records.
//!
//! Owns: the SQL behind the cortex fold. Never: stores a fold; claims, nodes and marks are folded on every read from
//! signed messages (src/cortex.rs, src/claims.rs). Doc: docs/CORTEX.md.
use super::*;

impl Store {
    /// Who cites each of `ids` (docs/CORTEX.md "Cited by") and the watermark it was read at. The cortex rows and the
    /// highest seq are read in one transaction, so links, node revisions, withdrawals and approvals all stand as of
    /// `through_seq`. A measured zero is absent from the map; an error is the caller's "unavailable", never a zero.
    /// The records minting observations whose approval verifies as the owner's ([`crate::cortex::ConceptIndex::approved`]),
    /// for a room read to mark its rows.
    pub fn approved_index(&self) -> Result<std::sync::Arc<crate::cortex::ConceptIndex>> {
        let conn = self.conn()?;
        let tx = conn.unchecked_transaction()?;
        let concepts = self.cortex_views(&tx)?.concepts;
        tx.commit()?;
        Ok(concepts)
    }
    pub fn citations(&self, ids: &[String]) -> Result<(std::collections::BTreeMap<String, serde_json::Value>, i64)> {
        let conn = self.conn()?;
        let tx = conn.unchecked_transaction()?;
        let through: i64 = tx.query_row("SELECT coalesce(max(seq), 0) FROM observations", [], |r| r.get(0))?;
        let cites = self.cortex_views(&tx)?.cites;
        tx.commit()?;
        let mut out = std::collections::BTreeMap::new();
        for id in ids {
            if let Some(mut v) = cites.of(id) {
                v["through_seq"] = through.into();
                out.insert(id.clone(), v);
            }
        }
        Ok((out, through))
    }
    /// The folded cortex and the attestation class of every approve verdict on an observation node, read in one
    /// transaction (the node list's "approval": the owner's own key, attested by a registered seat, an agent, or unverified).
    pub fn cortex_with_classes(&self) -> Result<(crate::cortex::Cortex, std::collections::BTreeMap<String, crate::cortex::Attestation>)> {
        let conn = self.conn()?;
        let tx = conn.unchecked_transaction()?;
        let cortex = crate::cortex::fold(&Self::live_tagged(&tx, &crate::cortex::TAGS)?);
        let class = Self::approval_classes(&tx, &cortex)?;
        tx.commit()?;
        Ok((cortex, class))
    }
    /// The cortex views as of the caller's snapshot, from the cache when the cortex has not changed since they were built
    /// (see [`CiteKey`]); one fold and one pass over the approvals build both.
    pub(super) fn cortex_views(&self, c: &Connection) -> Result<CortexViews> {
        let key = Self::cite_key(c)?;
        if let Some(v) = self.cites.lock().ok().and_then(|g| g.as_ref().filter(|(k, _)| *k == key).map(|(_, v)| v.clone())) {
            return Ok(v);
        }
        let rows = Self::live_tagged(c, &crate::cortex::TAGS)?;
        let cortex = crate::cortex::fold(&rows);
        let class = Self::approval_classes(c, &cortex)?;
        let built = CortexViews {
            cites: std::sync::Arc::new(crate::cortex::Citations::build(&cortex, &class, &super::seats::owner_of(c)?.unwrap_or_else(|| "owner".into()))),
            concepts: std::sync::Arc::new(crate::cortex::ConceptIndex::build(&cortex, &class)),
        };
        if let Ok(mut g) = self.cites.lock() {
            *g = Some((key, built.clone()));
        }
        Ok(built)
    }
    /// Recall through the graph (docs/SEARCH.md "Through the graph"): when the query names a concept, an entity or a form,
    /// up to [`GRAPH_LEAD`] of the approved observations it reaches go first, after exact ids, best first; the rest of the
    /// ranking keeps its order. Returns what the query named, for the engine line. A filtered search (one room other than
    /// #cortex, or one kind) is left as it is.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn graph_lead(&self, c: &Connection, query: &str, channel: Option<&str>, kind: Option<&str>, table: &str, ranked: &mut Vec<(i64, f64)>, named_lead: &mut Vec<i64>) -> Result<Option<String>> {
        if kind.is_some() || channel.is_some_and(|ch| ch != "cortex") {
            return Ok(None);
        }
        let reach = self.cortex_views(c)?.concepts.reach(query);
        if reach.records.is_empty() {
            return Ok(None);
        }
        let want = if reach.nodes.is_empty() { GRAPH_LEAD_FORM } else { GRAPH_LEAD };
        let mut st = c.prepare_cached(&format!("SELECT seq FROM {table} WHERE id=?1"))?;
        let mut reached: Vec<i64> = vec![];
        for r in &reach.records {
            if let Some(seq) = st.query_row(params![r], |row| row.get::<_, i64>(0)).optional()? {
                reached.push(seq);
            }
        }
        // Two voices fused (reciprocal rank, k = 60): the words' order among what the graph reached ("what is state" finds
        // its own observation that way) and the graph's own order (node and form both, then link weight, then later
        // citations: the mentor idea, cited by nine readings, for "personal agent that knows me").
        let words: Vec<i64> = ranked.iter().map(|(seq, _)| *seq).filter(|seq| reached.contains(seq)).collect();
        // A query that names a node but asks about more ("dot is 1 bit not 153 bytes" names DOT) keeps only the readings
        // its other words also match: on 30 Oct that query led with three unrelated readings about DOT.
        if reach.unnamed >= 2 {
            reached.retain(|seq| words.contains(seq));
        }
        let mut fused: Vec<(i64, f64)> = reached.iter().enumerate().map(|(g, seq)| {
            let w = words.iter().position(|x| x == seq).map_or(0.0, |p| 1.0 / (60.0 + p as f64 + 1.0));
            (*seq, w + 1.0 / (60.0 + g as f64 + 1.0))
        }).collect();
        fused.sort_by(|a, b| b.1.total_cmp(&a.1));
        let lead: Vec<i64> = fused.into_iter().take(want).map(|(seq, _)| seq).collect();
        if lead.is_empty() {
            return Ok(None);
        }
        // A query of names alone ("DOT", "Oracle-core design") asks for what the graph links to them: those are about it
        // even when their words differ. With other words too, [`approved_first`] judges them by the words.
        if reach.unnamed == 0 {
            named_lead.extend(lead.iter().copied());
        }
        let top = ranked.iter().filter(|(_, s)| *s < ALIAS_SCORE).map(|(_, s)| *s).fold(0.0, f64::max);
        let alias: Vec<(i64, f64)> = ranked.iter().copied().filter(|(_, s)| *s >= ALIAS_SCORE).collect();
        let mut rest: Vec<(i64, f64)> = ranked.drain(..).filter(|(seq, s)| *s < ALIAS_SCORE && !lead.contains(seq)).collect();
        // An approved reading the words put first keeps first place: it already answers in the record's own words.
        let mut first: Vec<(i64, f64)> = vec![];
        let approved = &self.cortex_views(c)?.concepts.approved;
        let mut id_of = c.prepare_cached("SELECT id FROM observations WHERE seq=?1")?;
        if rest.first().is_some_and(|(seq, _)| id_of.query_row(params![seq], |r| r.get::<_, String>(0)).optional().ok().flatten().is_some_and(|id| approved.contains(&id))) {
            first.push(rest.remove(0));
        }
        *ranked = alias.into_iter().chain(first).chain(lead.iter().map(|seq| (*seq, top))).chain(rest).collect();
        let mut named = reach.nodes.join(", ");
        if let Some(f) = reach.form {
            named = if named.is_empty() { format!("form {f}") } else { format!("{named}; form {f}") };
        }
        Ok(Some(named))
    }
    /// Each approved observation's [`crate::cortex::Attestation`], by verdict record, read on the caller's transaction
    /// so the registry, the gateways and the fold are one snapshot. The verdict's envelope must verify under the key its
    /// signer held when it was written; then an owner key naming its own handle is `owner`, a registered attester naming
    /// an owner handle and a page is `attested`, a seat naming itself is `agent`, and everything else is `unverified`.
    pub(super) fn approval_classes(c: &Connection, cortex: &crate::cortex::Cortex) -> Result<std::collections::BTreeMap<String, crate::cortex::Attestation>> {
        use crate::cortex::Attestation;
        let owners: std::collections::BTreeSet<String> = c.prepare("SELECT DISTINCT handle FROM keys WHERE role='owner' AND revoked_ms IS NULL")?
            .query_map([], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?;
        let attesters: std::collections::BTreeSet<String> = c.prepare("SELECT handle, routes FROM gateways")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?
            .into_iter()
            .filter(|(_, routes)| routes.split(',').any(|x| x == ATTEST_ROUTE))
            .map(|(h, _)| h)
            .collect();
        let mut out = std::collections::BTreeMap::new();
        for n in cortex.nodes.iter().filter(|n| n.kind == "observation") {
            let Some(v) = n.verdict.as_ref().filter(|v| v.verdict == "approve") else { continue };
            let row: Option<(String, String, Option<String>, i64)> = c
                .query_row("SELECT author, pubkey, cargo, created_ms FROM observations WHERE id=?1", params![v.message], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })
                .optional()?;
            let class = match row {
                None => Attestation::Unverified,
                Some((author, pubkey, cargo, written_ms)) => {
                    let (held, owner_key): (bool, bool) = c.query_row(
                        "SELECT EXISTS(SELECT 1 FROM keys WHERE handle=?1 AND pubkey=?2 AND created_ms<=?3 AND (revoked_ms IS NULL OR revoked_ms>?3)), \
                                EXISTS(SELECT 1 FROM keys WHERE handle=?1 AND pubkey=?2 AND created_ms<=?3 AND (revoked_ms IS NULL OR revoked_ms>?3) AND role='owner')",
                        params![author, pubkey, written_ms],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )?;
                    let verified = held && envelope_in(c, &v.message).is_ok_and(|e| e.verify_stored(&pubkey).is_ok() && e.author == author && e.cargo == cargo);
                    if !verified {
                        Attestation::Unverified
                    } else if v.by == author {
                        if owner_key { Attestation::Owner } else { Attestation::Agent }
                    } else if owners.contains(&v.by) && v.via.is_some() && attesters.contains(&author) {
                        Attestation::Attested
                    } else {
                        Attestation::Unverified
                    }
                }
            };
            out.insert(v.message.clone(), class);
        }
        Ok(out)
    }
    /// The inputs of the Cited by projection, read on the caller's transaction (see [`CiteKey`]).
    pub(super) fn cite_key(c: &Connection) -> Result<CiteKey> {
        let holes = vec!["?"; crate::cortex::TAGS.len()].join(",");
        let params: Vec<&dyn rusqlite::ToSql> = crate::cortex::TAGS.iter().map(|n| n as &dyn rusqlite::ToSql).collect();
        let cortex_seq: i64 = c.query_row(&format!("SELECT coalesce(max(obs_seq), 0) FROM tags WHERE name IN ({holes})"), params.as_slice(), |r| r.get(0))?;
        let archive_seq: i64 = c.query_row("SELECT coalesce(max(obs_seq), 0) FROM tags WHERE name LIKE 'archives:%'", [], |r| r.get(0))?;
        let room_archive: i64 = c.query_row("SELECT coalesce(max(obs_seq), 0) * 100000 + count(*) FROM room_archive", [], |r| r.get(0))?;
        let gateways: String = c.query_row("SELECT coalesce(group_concat(handle || '=' || routes, ';'), '') FROM (SELECT handle, routes FROM gateways ORDER BY handle)", [], |r| r.get(0))?;
        let keys: String = c.query_row(
            "SELECT count(*) || ':' || coalesce(max(created_ms), 0) || ':' || coalesce(max(revoked_ms), 0) || ':' || coalesce(sum(role = 'owner'), 0) FROM keys",
            [], |r| r.get(0))?;
        Ok(CiteKey { cortex_seq, archive_seq, room_archive, gateways, keys })
    }
    pub(super) fn live_tagged(c: &Connection, names: &[&str]) -> Result<Vec<Observation>> {
        let holes = vec!["?"; names.len()].join(",");
        let params: Vec<&dyn rusqlite::ToSql> = names.iter().map(|n| n as &dyn rusqlite::ToSql).collect();
        let rows = Self::load(
            c,
            &format!(
                "WHERE o.seq IN (SELECT DISTINCT obs_seq FROM tags WHERE name IN ({holes})) \
                 AND o.channel NOT IN (SELECT room FROM room_archive) ORDER BY o.seq ASC"
            ),
            &params,
        )?;
        // A record is out of the fold once it is withdrawn, and only its author, the trust root or the room's owner withdraws
        // it (crate::withdraw): the owner's archives count, another seat's archive of someone else's node does not.
        let mut archivers: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
        {
            let mut st = c.prepare_cached("SELECT substr(t.name, 10), o.author FROM tags t JOIN observations o ON o.seq=t.obs_seq WHERE t.name LIKE 'archives:%'")?;
            for r in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                let (target, by) = r?;
                archivers.entry(target).or_default().push(by);
            }
        }
        let authority = crate::withdraw::Authority::new(c)?;
        Ok(rows
            .into_iter()
            .filter(|o| !archivers.get(&o.id).is_some_and(|by| by.iter().any(|a| authority.may(a, &o.author, &o.channel))))
            .collect())
    }
}
