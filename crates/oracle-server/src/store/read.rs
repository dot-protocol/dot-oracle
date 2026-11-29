//! Reading the log: records by id, room, author or tag, threads and their members, resolvers, and read marks.
//!
//! Owns: the plain reads every listing builds on. Never: judges what a record is or whether it still matters; that is
//! src/projection.rs on read, and the room index (src/roomindex.rs, src/roomread.rs) for paged rooms.
//! Doc: docs/ROOM-INDEX.md.
use super::*;

/// Everything the records under some tags can change by, cheap to read (the claims fold cache, claims.rs `FoldCache`).
/// Not the newest seq of the whole log: that moves on every write anywhere, and a cache keyed on it hit 660 times in
/// 61,009 folds (a seat, 22 Nov 2026). Instead, what moves exactly when the tagged records can:
/// - per tag, how many records carry it, the newest seq and the sum of seqs (a new record raises the newest, since seqs
///   only grow; a swept, deleted or retagged one moves a count or a sum);
/// - the newest room operation (rooms.rs `move_room` rewrites `channel` in place, which a claim's room is read from);
/// - how many repair records the imported ones among them have (legacy.rs rewrites an imported record in place and
///   keeps what it was in `legacy_sources`).
///
/// Index reads only: the tags primary key (name, seq), `room_ops`' rowid, and per record its id (the head of its row, so
/// no overflow page is read) and a primary-key probe of `legacy_sources` (a native record has no rows there).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimsKey {
    tags: Vec<(String, i64, i64, i64)>,
    room_ops: i64,
    repairs: i64,
}

impl ClaimsKey {
    fn read(c: &Connection, names: &[&str]) -> Result<ClaimsKey> {
        let holes = vec!["?"; names.len()].join(",");
        let params: Vec<&dyn rusqlite::ToSql> = names.iter().map(|n| n as &dyn rusqlite::ToSql).collect();
        let tags = c
            .prepare_cached(&format!("SELECT name, count(*), max(obs_seq), sum(obs_seq) FROM tags WHERE name IN ({holes}) GROUP BY name ORDER BY name"))?
            .query_map(params.as_slice(), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let room_ops: i64 = c.query_row("SELECT coalesce(max(rowid), 0) FROM room_ops", [], |r| r.get(0))?;
        let repairs: i64 = c.prepare_cached(&format!(
            "SELECT count(*) FROM legacy_sources WHERE obs_id IN \
             (SELECT o.id FROM observations o WHERE o.seq IN (SELECT obs_seq FROM tags WHERE name IN ({holes})))"
        ))?
        .query_row(params.as_slice(), |r| r.get(0))?;
        Ok(ClaimsKey { tags, room_ops, repairs })
    }
}

impl Store {
    /// The highest seq written, 0 when empty: a reader's default exclusive cursor is this + 1.
    pub fn newest_seq(&self) -> Result<i64> {
        self.with_conn(|c| Ok(c.query_row("SELECT COALESCE(MAX(seq),0) FROM observations", [], |r| r.get::<_, i64>(0))?))
    }
    /// Several records by id in one query per chunk (the asks view's batched walk to thread roots); absent
    /// ids are simply absent, as `get` would have been an error for them.
    pub fn get_many(&self, ids: &[String]) -> Result<Vec<Observation>> {
        let mut out = Vec::new();
        for chunk in ids.chunks(4_000) {
            let holes = vec!["?"; chunk.len()].join(",");
            let params: Vec<&dyn rusqlite::ToSql> = chunk.iter().map(|n| n as &dyn rusqlite::ToSql).collect();
            out.extend(Self::load(&*self.conn()?, &format!("WHERE o.id IN ({holes})"), &params)?);
        }
        Ok(out)
    }
    /// The full id a caller named. An `OBS-...` id (or any id with a dash) is taken as it is; six to sixty-four hex digits
    /// are a record's code (the owner, 31 Oct 2026: the short hash code is the id; old ids stay valid). The first twelve
    /// are matched against the id's tail, which is the first twelve of sha256(signature) on every node, and any longer
    /// code must also start the signature's whole hash. Several matches are refused with the candidates named.
    pub fn resolve_id(&self, named: &str) -> Result<String> {
        let code = named.trim().to_ascii_lowercase();
        if code.contains('-') || !(6..=64).contains(&code.len()) || !code.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(named.to_string());
        }
        let head = &code[..code.len().min(12)];
        let c = self.conn()?;
        let mut st = c.prepare_cached(
            "SELECT id, sig FROM observations WHERE substr(id, -12) >= ?1 AND substr(id, -12) < ?2 ORDER BY seq LIMIT 64",
        )?;
        let rows: Vec<(String, String)> = st
            .query_map(params![head, format!("{head}g")], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let found: Vec<String> = rows
            .into_iter()
            .filter(|(id, sig)| id.len() > 12 && (code.len() <= 12 || oracle_proto::sha_hex(sig.as_bytes()).starts_with(&code)))
            .map(|(id, _)| id)
            .collect();
        match found.as_slice() {
            [] => Err(StoreError::NotFound),
            [one] => Ok(one.clone()),
            many => Err(StoreError::Conflict(format!(
                "code {code} names {} records ({}); give more of it",
                many.len(),
                many.iter().take(5).map(String::as_str).collect::<Vec<_>>().join(", ")
            ))),
        }
    }
    pub fn get(&self, id: &str) -> Result<Observation> {
        Self::load(&*self.conn()?, "WHERE o.id=?1", &[&id])?
            .into_iter()
            .next()
            .ok_or(StoreError::NotFound)
    }
    /// The envelope exactly as it was signed, so anyone can re-verify an observation without
    /// trusting this server. Imported history (`envelope = 1`) has none under this scheme.
    pub fn envelope_of(&self, id: &str) -> Result<Envelope> {
        envelope_in(&*self.conn()?, id)
    }
    /// Every author with how many records they signed (envelope 2), their newest seq and when it was written (`GET /minds`): the
    /// counts are an index-only walk of the partial index obs_native_author (0.06 s over 500k records on core, 3 Nov 2026), the times one primary-key read each.
    pub fn author_counts(&self) -> Result<Vec<(String, i64, i64, i64)>> {
        let c = self.conn()?;
        let mut st = c.prepare_cached("SELECT author, count(*), max(seq) FROM observations WHERE envelope=2 GROUP BY author")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut at = c.prepare_cached("SELECT created_ms FROM observations WHERE seq=?1")?;
        let mut out = Vec::with_capacity(rows.len());
        for (author, n, seq) in rows {
            let ms: i64 = at.query_row(params![seq], |r| r.get(0))?;
            out.push((author, n, seq, ms));
        }
        Ok(out)
    }
    /// One author's records, newest first, keyset-paginated on `seq` (`GET /minds/:handle`): an index walk of obs_author_seq.
    pub fn authored(&self, author: &str, before_seq: Option<i64>, limit: i64) -> Result<Vec<Observation>> {
        let c = self.conn()?;
        let (before, limit) = (before_seq.unwrap_or(i64::MAX), limit.clamp(1, 500));
        Self::load(&c, "WHERE o.author=?1 AND o.seq<?2 ORDER BY o.seq DESC LIMIT ?3", &[&author, &before, &limit])
    }
    /// Newest first, keyset-paginated on `seq`. Always an index walk.
    pub fn recent(
        &self,
        channel: Option<&str>,
        limit: i64,
        before_seq: Option<i64>,
    ) -> Result<Vec<Observation>> {
        let limit = limit.clamp(1, 500);
        let before = before_seq.unwrap_or(i64::MAX);
        let c = self.conn()?;
        match channel {
            Some(ch) => Self::load(
                &c,
                "WHERE o.channel=?1 AND o.seq<?2 AND (o.expires_ms IS NULL OR o.expires_ms > CAST(strftime('%s','now') AS INTEGER) * 1000) ORDER BY o.seq DESC LIMIT ?3",
                &[&ch, &before, &limit],
            ),
            None => Self::load(
                &c,
                "WHERE o.seq<?1 ORDER BY o.seq DESC LIMIT ?2",
                &[&before, &limit],
            ),
        }
    }
    /// `recent`, narrowed: only observations carrying `tag`, and/or whose content starts with
    /// `starts`. A tag walk is an index walk; `starts` filters the walk it rides on.
    pub fn recent_filtered(
        &self,
        channel: Option<&str>,
        limit: i64,
        before_seq: Option<i64>,
        tag: Option<&str>,
        starts: Option<&str>,
    ) -> Result<Vec<Observation>> {
        if tag.is_none() && starts.is_none() {
            return self.recent(channel, limit, before_seq);
        }
        self.recent_filtered_after(channel, limit, before_seq, 0, tag, starts)
    }
    /// `recent_filtered` for the rows newer than `after_seq`: a reader that already holds everything up to a seq
    /// scans only what came since, instead of walking the whole channel again.
    pub fn recent_filtered_after(
        &self,
        channel: Option<&str>,
        limit: i64,
        before_seq: Option<i64>,
        after_seq: i64,
        tag: Option<&str>,
        starts: Option<&str>,
    ) -> Result<Vec<Observation>> {
        let limit = limit.clamp(1, 500);
        let before = before_seq.unwrap_or(i64::MAX);
        let starts_len = starts.map(|p| p.chars().count() as i64);
        // The channel test is spelled out only when there is a channel. `(?2 IS NULL OR o.channel=?2)`
        // looks equivalent, but SQLite plans it before binding, cannot use obs_channel_seq, and walks
        // every row in the store: 272 ms against 9 ms on the live ledger (2026-09-27), paid by every
        // room_roots() lookup.
        let sql = recent_filtered_sql(channel.is_some(), tag.is_some());
        Self::load(
            &*self.conn()?,
            &sql,
            &[&before, &channel, &starts, &starts_len, &tag, &limit, &after_seq],
        )
    }
    /// Latest visible exact-name lexical mention; no embedding service is called.
    pub fn entity_mentions(&self, name: &str, hidden: &std::collections::BTreeSet<String>, scope: Option<&crate::seatrooms::Rooms>) -> Result<Vec<Observation>> {
        let query = format!("content: \"{}\"", name.replace('"', "\"\""));
        let hidden = serde_json::to_string(hidden).unwrap();
        let allowed = scope.map(|r| serde_json::to_string(&r.read.union(&r.write).collect::<Vec<_>>()).unwrap());
        Self::load(&*self.conn()?, "WHERE o.seq IN (SELECT rowid FROM obs_fts WHERE obs_fts MATCH ?1) AND NOT EXISTS (SELECT 1 FROM tags t WHERE t.obs_seq=o.seq AND t.name IN ('cortex:node','cortex:link','cortex:mark','cortex:verdict')) AND o.channel NOT IN (SELECT value FROM json_each(?2)) AND (?3 IS NULL OR o.channel IN (SELECT value FROM json_each(?3))) ORDER BY o.seq DESC LIMIT 1", &[&query, &hidden, &allowed])
    }
    /// Everything stored after `after_seq`, oldest first, at most `limit` rows, in `rooms` when given: the replay of
    /// `GET /stream` (docs/STREAM.md). Each room is its own walk of obs_channel_seq; the walks are merged by seq.
    pub fn after_seq(&self, rooms: Option<&[String]>, after_seq: i64, limit: i64) -> Result<Vec<Observation>> {
        let c = self.conn()?;
        let Some(rooms) = rooms else {
            return Self::load(&c, "WHERE o.seq>?1 ORDER BY o.seq ASC LIMIT ?2", &[&after_seq, &limit]);
        };
        let mut out = Vec::new();
        for room in rooms {
            out.extend(Self::load(&c, "WHERE o.channel=?1 AND o.seq>?2 ORDER BY o.seq ASC LIMIT ?3", &[room, &after_seq, &limit])?);
        }
        out.sort_by_key(|o| o.seq);
        out.dedup_by_key(|o| o.seq);
        out.truncate(limit.max(0) as usize);
        Ok(out)
    }
    /// The newest messages in a room written by any of `authors`: the thread roots.
    pub fn by_authors(
        &self,
        channel: &str,
        authors: &[String],
        limit: i64,
        before_seq: Option<i64>,
    ) -> Result<Vec<Observation>> {
        if authors.is_empty() {
            return Ok(vec![]);
        }
        let limit = limit.clamp(1, 200);
        let before = before_seq.unwrap_or(i64::MAX);
        let holes = vec!["?"; authors.len()].join(",");
        let sql = format!(
            "WHERE o.channel=? AND o.seq<? AND o.author IN ({holes}) ORDER BY o.seq DESC LIMIT ?"
        );
        let mut params: Vec<&dyn rusqlite::ToSql> = vec![&channel, &before];
        params.extend(authors.iter().map(|a| a as &dyn rusqlite::ToSql));
        params.push(&limit);
        Self::load(&*self.conn()?, &sql, &params)
    }
    /// What was said in the room right after `root_seq`, up to `until_seq` or `window_ms`, by
    /// anyone. NOT replies: nothing links these to the root. It answers "did anyone react?" for
    /// history written before replies were linked, and callers must present it as unlinked.
    pub fn followed_by(
        &self,
        channel: &str,
        root_seq: i64,
        root_ms: i64,
        until_seq: Option<i64>,
        window_ms: i64,
        limit: i64,
    ) -> Result<Vec<Observation>> {
        let until = until_seq.unwrap_or(i64::MAX);
        let deadline = root_ms.saturating_add(window_ms);
        Self::load(
            &*self.conn()?,
            "WHERE o.channel=?1 AND o.seq>?2 AND o.seq<?3 AND o.created_ms<=?4 ORDER BY o.seq ASC LIMIT ?5",
            &[&channel, &root_seq, &until, &deadline, &limit.clamp(1, 200)],
        )
    }
    /// A room's deciders: the `roots` of its newest `room-members/1` record, which only an owner-key
    /// seat may write (anyone else's `[… members]` post is ignored, never trusted). No record, no
    /// roots: then only a seat a message names with `to:` can settle it.
    /// The newest `limit` rows of `channel` whose content begins with `face`, newest first: what
    /// `recent_filtered(channel, limit, None, None, Some(face))` returns, found through the search index instead
    /// of a scan of the room. Contract: the face has a word and ENDS WITH `]` OR ASCII WHITESPACE (as
    /// `[Room members]` ends with `]`), characters unicode61 never counts into a token; then a content that begins
    /// with the face carries the face's words as whole tokens, in order, from its start, so the phrase lookup
    /// (`obs_fts MATCH`, the face quoted, tokenized and stemmed as the index was) is a superset the exact prefix test
    /// then narrows to the scan's rows, row for row. Any other ending takes the scan: a face that ends inside a token
    /// (`alpha` against `alphabet soup`: the scan's prefix matches, the phrase's whole token does not; a seat),
    /// and an ending Rust calls non-alphanumeric that unicode61 still keeps in the
    /// token (a combining mark: `alpha\u{301}` against `alpha\u{301}bet soup`; a seat's patch and regression).
    /// A face without a word takes the scan too. Every stored row has its search row in the same transaction (`write` → `fts_insert`, the
    /// import path → `fts_insert`, a moved row → `fts_update`; the migrations rebuilt the older ones; the profile
    /// copy of 21 Oct: 0 of 108,165 missing). Measured on that copy: every room equal, 163/163; the scan read
    /// every row of a room that holds no such record, 20.6 s over the rooms with the pages evicted, the index 0.85 s.
    pub fn starting_with(&self, channel: &str, face: &str, limit: i64) -> Result<Vec<Observation>> {
        let boundary = face.chars().last().is_some_and(|c| matches!(c, ']' | ' ' | '\t' | '\r' | '\n'));
        if !boundary || !face.chars().any(char::is_alphanumeric) {
            return self.recent_filtered(Some(channel), limit, None, None, Some(face));
        }
        let limit = limit.clamp(1, 500);
        let phrase = format!("content: \"{}\"", face.replace('"', " "));
        let n = face.chars().count() as i64;
        Self::load(
            &*self.conn()?,
            "WHERE o.seq IN (SELECT rowid FROM obs_fts WHERE obs_fts MATCH ?1) AND o.channel=?2 AND substr(o.content,1,?3)=?4 \
             ORDER BY o.seq DESC LIMIT ?5",
            &[&phrase, &channel, &n, &face, &limit],
        )
    }
    pub fn room_roots(&self, channel: Option<&str>) -> Vec<String> {
        let Some(channel) = channel else { return Vec::new() };
        let mut name = channel.to_owned();
        if let Some(c) = name.get_mut(0..1) {
            c.make_ascii_uppercase();
        }
        let face = format!("[{name} members]");
        let Ok(rows) = self.starting_with(channel, &face, 20) else { return Vec::new() };
        for o in rows {
            let owner = self.active_keys(&o.author).is_ok_and(|k| k.iter().any(|(_, role)| role == "owner"));
            let Some(cargo) = o.cargo.as_deref().filter(|_| owner) else { continue };
            let Ok(v) = serde_json::from_str::<serde_json::Value>(cargo) else { continue };
            if v["schema"] == "room-members/1" {
                return v["roots"].as_array().map(|a| a.iter().filter_map(|r| r.as_str().map(str::to_owned)).collect()).unwrap_or_default();
            }
        }
        Vec::new()
    }
    /// Walk up from any message to the one that started its thread. Bounded by THREAD_HOPS, and a
    /// link that points nowhere (or back at itself) simply ends the walk where it stands.
    pub fn thread_root(&self, id: &str) -> Result<Observation> {
        let mut cur = self.get(id)?;
        let mut seen = std::collections::HashSet::from([cur.id.clone()]);
        for _ in 0..THREAD_HOPS {
            let Some(parent) = parent_of(&cur) else { break };
            if !seen.insert(parent.clone()) {
                break;
            }
            match self.get(&parent) {
                Ok(o) => cur = o,
                Err(_) => break,
            }
        }
        Ok(cur)
    }
    /// The thread any message is in: its root and up to `max` members (the newest), and always the
    /// message asked about, even in a thread longer than the cap: a buzz names it, and a reader who
    /// cannot find it concludes there is nothing new (a seat, 2026-10-16).
    pub fn thread_of(&self, id: &str, max: usize) -> Result<(Observation, Vec<Observation>)> {
        let root = self.thread_root(id)?;
        let mut all = self.thread_members(&root.id, max)?;
        if id != root.id && !all.iter().any(|o| o.id == id) {
            all.push(self.get(id)?);
            all.sort_by_key(|o| o.seq);
        }
        Ok((root, all))
    }
    /// Everything under `root`, to the end of the thread: replies, and replies to those, and what
    /// resolves them (a close or an annotation from another thread too). Oldest first; when there
    /// are more than `max`, the NEWEST `max` (a long exchange keeps what was said last; until
    /// 2026-10-16 this stopped 4 links deep and kept the first it found, so a sixth reply was not
    /// in its own thread). Bounded by THREAD_HOPS links and THREAD_SCAN members so one runaway
    /// thread cannot hold a request open.
    pub fn thread_members(&self, root: &str, max: usize) -> Result<Vec<Observation>> {
        let (mut seen, mut frontier, mut out) = (
            std::collections::HashSet::new(),
            vec![root.to_owned()],
            Vec::new(),
        );
        seen.insert(root.to_owned());
        'walk: for _depth in 0..THREAD_HOPS {
            if frontier.is_empty() {
                break;
            }
            let found = self.resolvers_of(&frontier)?;
            frontier = Vec::new();
            for o in found {
                if seen.insert(o.id.clone()) {
                    frontier.push(o.id.clone());
                    out.push(o);
                    if out.len() >= THREAD_SCAN {
                        break 'walk;
                    }
                }
            }
        }
        out.sort_by_key(|o| o.seq);
        if out.len() > max {
            out.drain(..out.len() - max);
        }
        Ok(out)
    }
    /// Every observation that points at one of `ids` with a resolving tag.
    ///
    /// A message can be closed, superseded or archived by something outside the page being read,
    /// so a page cannot judge itself. These tags are exact names in the tag index, so this is an
    /// index walk, not a scan.
    /// Every resolver of every id, newest first, each once: the same tags as `resolvers_of`, fetched in chunks
    /// with NO shared limit, so a caller walking many threads at once can apply each thread's own newest-2000
    /// selection in memory (`asks::per_frontier`) and get exactly what `resolvers_of` would have returned for
    /// that thread. A shared LIMIT would let one busy thread crowd out another (a seat's counterexample:
    /// two roots with 2,000 replies each, a shared query keeps only one).
    pub fn resolvers_of_all(&self, ids: &[String]) -> Result<Vec<Observation>> {
        let mut out: Vec<Observation> = Vec::new();
        for chunk in ids.chunks(4_000) {
            let names: Vec<String> = chunk
                .iter()
                .flat_map(|id| RESOLVER_PREFIXES.iter().map(move |p| format!("{p}{id}")))
                .collect();
            let holes = vec!["?"; names.len()].join(",");
            let params: Vec<&dyn rusqlite::ToSql> = names.iter().map(|n| n as &dyn rusqlite::ToSql).collect();
            let sql = format!("JOIN tags t ON t.obs_seq=o.seq WHERE t.name IN ({holes}) GROUP BY o.seq ORDER BY o.seq DESC");
            out.extend(Self::load(&*self.conn()?, &sql, &params)?);
        }
        out.sort_by_key(|o| std::cmp::Reverse(o.seq));
        out.dedup_by(|a, b| a.id == b.id);
        Ok(out)
    }
    pub fn resolvers_of(&self, ids: &[String]) -> Result<Vec<Observation>> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let names: Vec<String> = ids
            .iter()
            .flat_map(|id| RESOLVER_PREFIXES.iter().map(move |p| format!("{p}{id}")))
            .collect();
        let holes = vec!["?"; names.len()].join(",");
        let params: Vec<&dyn rusqlite::ToSql> =
            names.iter().map(|n| n as &dyn rusqlite::ToSql).collect();
        let sql = format!(
            "JOIN tags t ON t.obs_seq=o.seq WHERE t.name IN ({holes}) GROUP BY o.seq ORDER BY o.seq DESC LIMIT 2000"
        );
        Self::load(&*self.conn()?, &sql, &params)
    }
    /// Where every seat's cursor stands in one room: the time of the last observation it has
    /// acknowledged, and how many newer ones wait (capped, like the fold).
    pub fn read_marks(&self, channel: &str) -> Result<Vec<ReadMark>> {
        let c = self.conn()?;
        let mut st = c.prepare_cached(
            "SELECT k.agent, k.mark_seq, \
               (SELECT created_ms FROM observations WHERE channel=?1 AND seq<=k.mark_seq ORDER BY seq DESC LIMIT 1), \
               (SELECT count(*) FROM (SELECT 1 FROM observations WHERE channel=?1 AND seq>k.mark_seq AND news=1 AND author<>k.agent AND kind<>'annotate' AND NOT EXISTS(SELECT 1 FROM tags ta WHERE ta.obs_seq=observations.seq AND ta.name LIKE 'annotates:%') LIMIT ?2)) \
             FROM cursors k WHERE k.channel=?1 ORDER BY k.agent",
        )?;
        let rows = st
            .query_map(params![channel, PENDING_CAP], |r| {
                Ok(ReadMark {
                    agent: r.get(0)?,
                    mark_seq: r.get(1)?,
                    through_ms: r.get(2)?,
                    pending: r.get(3)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }
    /// Every observation carrying any of these tags, oldest first, uncapped (the claims fold reads its whole history).
    pub fn tagged_any(&self, names: &[&str]) -> Result<Vec<Observation>> {
        let holes = vec!["?"; names.len()].join(",");
        let params: Vec<&dyn rusqlite::ToSql> = names.iter().map(|n| n as &dyn rusqlite::ToSql).collect();
        Self::load(
            &*self.conn()?,
            &format!("WHERE o.seq IN (SELECT DISTINCT obs_seq FROM tags WHERE name IN ({holes})) ORDER BY o.seq ASC"),
            &params,
        )
    }
    /// What the claims fold reads, cheap to compare (see [`ClaimsKey`]).
    pub fn claims_key(&self, names: &[&str]) -> Result<ClaimsKey> {
        ClaimsKey::read(&*self.conn()?, names)
    }
    /// `tagged_any` and its [`ClaimsKey`] read in one read transaction: the rows are exactly the state the key names.
    pub fn tagged_any_keyed(&self, names: &[&str]) -> Result<(ClaimsKey, Vec<Observation>)> {
        let c = self.conn()?;
        let tx = c.unchecked_transaction()?;
        let key = ClaimsKey::read(&tx, names)?;
        let holes = vec!["?"; names.len()].join(",");
        let params: Vec<&dyn rusqlite::ToSql> = names.iter().map(|n| n as &dyn rusqlite::ToSql).collect();
        let rows = Self::load(&tx, &format!("WHERE o.seq IN (SELECT DISTINCT obs_seq FROM tags WHERE name IN ({holes})) ORDER BY o.seq ASC"), &params)?;
        tx.commit()?;
        Ok((key, rows))
    }
    /// `tagged_any` without the messages a later message archived (`archives:<id>`, `ox archive`): what is in the view.
    /// A withdrawn mark or node stays in the ledger and leaves the fold (docs/CORTEX.md; the owner, 18 Oct: drafts stay in the brain).
    pub fn tagged_any_live(&self, names: &[&str]) -> Result<Vec<Observation>> {
        Self::live_tagged(&*self.conn()?, names)
    }
    /// One page of `by_tag`, older than `before` (an observation seq): the caller walks a tag's whole history.
    pub fn by_tag_before(&self, tag: &str, before: i64, limit: i64) -> Result<Vec<Observation>> {
        let limit = limit.clamp(1, 500);
        Self::load(
            &*self.conn()?,
            "JOIN tags t ON t.obs_seq=o.seq WHERE t.name=?1 AND t.obs_seq<?2 ORDER BY t.obs_seq DESC LIMIT ?3",
            &[&tag, &before, &limit],
        )
    }
    pub fn by_tag(&self, tag: &str, limit: i64) -> Result<Vec<Observation>> {
        let limit = limit.clamp(1, 500);
        Self::load(
            &*self.conn()?,
            "JOIN tags t ON t.obs_seq=o.seq WHERE t.name=?1 ORDER BY t.obs_seq DESC LIMIT ?2",
            &[&tag, &limit],
        )
    }
    /// Rooms, newest activity first — from the head table, never a scan.
    pub fn channels(&self) -> Result<Vec<(String, i64, i64, i64)>> {
        let c = self.conn()?;
        let mut st = c.prepare_cached(
            "SELECT h.channel, h.total, o.created_ms, h.max_seq FROM channel_heads h \
             JOIN observations o ON o.seq = h.max_seq ORDER BY h.max_seq DESC",
        )?;
        let rows = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }
    /// Everything new for `agent` since its cursors, oldest first within a channel, shared
    /// fairly across channels, with the full pending counts. Read-only: call `ack` to advance.
    pub fn fold(&self, agent: &str, limit: i64, now_ms: i64) -> Result<Fold> {
        let limit = limit.clamp(1, 200);
        // A private room the seat is not a member of is neither news nor a name to it: it never enters the counts, the
        // cursors, the share or the unread list. The answer's scrub drops objects, not map keys, so `pending` and
        // `next_marks` named the room and its count to every non-member (S3, 15 Nov 2026 teardown). Read before the
        // connection is taken; an unreadable table is an error here as everywhere.
        let hidden = crate::privaterooms::hidden_for(&self.private_rooms_table()?, agent);
        let c = self.conn()?;
        // A channel never folded before starts 24h back, not at the beginning of time.
        // The floor is the first row at or after the cutoff IN TIME ORDER: one seek on the
        // created_ms index whether everything is recent or nothing is. (min(seq) over the
        // range scans it; max(seq) below the cutoff breaks when imported history carries old
        // timestamps at high sequence numbers.)
        let day_floor: i64 = c
            .query_row(
                "SELECT seq - 1 FROM observations INDEXED BY obs_created \
                 WHERE created_ms >= ?1 AND news = 1 ORDER BY created_ms LIMIT 1",
                params![now_ms - 86_400_000],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(i64::MAX / 2);
        let marks: BTreeMap<String, i64> = {
            let mut st =
                c.prepare_cached("SELECT channel, mark_seq FROM cursors WHERE agent=?1")?;
            let m = st
                .query_map(params![agent], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?;
            m
        };
        // Rooms with news come from channel_heads (one row per room), never from a scan of
        // observations. Counts are capped: past PENDING_CAP the honest answer is "a lot",
        // and an agent a million messages behind must not cost a million-row count per fold.
        let heads: Vec<(String, i64)> = {
            let mut st = c.prepare_cached("SELECT channel, max_seq FROM channel_heads")?;
            let v: Vec<(String, i64)> = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?;
            v.into_iter().filter(|(ch, _)| !hidden.contains(ch)).collect()
        };
        let mut pending: BTreeMap<String, i64> = BTreeMap::new();
        {
            let mut st = c.prepare_cached(
                &format!("SELECT count(*) FROM (SELECT 1 FROM observations \
                 WHERE channel=?1 AND seq>?2 AND author<>?3 AND news=1 AND kind<>'annotate' AND {LIVE} AND NOT EXISTS(SELECT 1 FROM tags ta WHERE ta.obs_seq=observations.seq AND (ta.name LIKE 'annotates:%' OR ta.name LIKE 'react:%')) LIMIT ?4)"),
            )?;
            for (ch, max_seq) in &heads {
                let mark = marks.get(ch).copied().unwrap_or(day_floor);
                if *max_seq <= mark {
                    continue;
                }
                let n: i64 =
                    st.query_row(params![ch, mark, agent, PENDING_CAP + 1], |r| r.get(0))?;
                if n > 0 {
                    pending.insert(ch.clone(), n);
                }
            }
        }

        let shares = fair_share(&pending, limit);
        let mut items = Vec::new();
        let mut next_marks: BTreeMap<String, i64> = marks.iter().filter(|(ch, _)| !hidden.contains(*ch)).map(|(k, v)| (k.clone(), *v)).collect();
        let (to_me, mention_me) = (format!("to:{agent}"), format!("mention:{agent}"));
        for (ch, share) in &shares {
            let mark = marks.get(ch).copied().unwrap_or(day_floor);
            let rows = Self::load(
                &c,
                // A state update is not news: it never rings, never waits unread (the owner, 2026-09-27). Nor is a mark
                // (Jobs, 2026-10-10: "a seen mark is not a new message").
                &format!("WHERE o.channel=?1 AND o.seq>?2 AND o.author<>?3 AND o.news=1 AND o.kind<>'annotate' AND {LIVE_O} \
                 AND NOT EXISTS(SELECT 1 FROM tags ta WHERE ta.obs_seq=o.seq AND (ta.name LIKE 'annotates:%' OR ta.name LIKE 'react:%')) ORDER BY o.seq ASC LIMIT ?4"),
                &[ch, &mark, &agent, share],
            )?;
            for obs in rows {
                next_marks.insert(ch.clone(), obs.seq);
                // For me: addressed to me, to everyone — or pointing at something I wrote
                // (a reply, a close, a supersede). A seat's answer to a seat's receipt carried
                // no @agent and rang nobody (2026-09-22); an answer is addressed by its target.
                // Resolved from the item's own tags: an exact (BINARY) relation prefix, then the target by its
                // id. The former join walked every record the seat ever authored for every item (21 Oct: 65 ms
                // an item for agent, 200 items a fold, the whole 16–40 s fold tail; a seat's exact-prefix form:
                // LIKE would have admitted REPLY:/Reply:/in-reply-to).
                let for_me: bool = c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM tags WHERE obs_seq=?1 AND name IN (?2,?3,'to:all'))
                     OR EXISTS(SELECT 1 FROM tags t WHERE t.obs_seq=?1
                               AND substr(t.name,1,instr(t.name,':')) COLLATE BINARY IN ('reply:','re:','in_reply_to:','closes:','supersedes:')
                               AND EXISTS(SELECT 1 FROM observations p WHERE p.id=substr(t.name,instr(t.name,':')+1) AND p.author=?4))",
                    params![obs.seq, to_me, mention_me, agent],
                    |r| r.get(0),
                )?;
                items.push(FoldItem { obs, for_me });
            }
        }
        items.sort_by_key(|i| i.obs.seq);
        let returned = items.len();
        let has_more = pending.values().sum::<i64>() > returned as i64;
        let pending_capped = pending.values().any(|n| *n > PENDING_CAP);
        for n in pending.values_mut() {
            *n = (*n).min(PENDING_CAP);
        }
        // Newest first among the latest 400 addressed rows (the tags primary key serves this as one range read).
        let unread_for_me: Vec<Observation> = Self::load(
            &c,
            &format!("WHERE o.seq IN (SELECT obs_seq FROM tags WHERE name IN (?1,?2) ORDER BY obs_seq DESC LIMIT 400) \
             AND o.author<>?3 AND o.news=1 AND o.kind<>'annotate' AND {LIVE_O} ORDER BY o.seq DESC"),
            &[&to_me, &mention_me, &agent],
        )?
        .into_iter()
        .filter(|o| !hidden.contains(&o.channel) && o.seq > marks.get(&o.channel).copied().unwrap_or(day_floor))
        .filter(|o| !o.tags.iter().any(|t| t.starts_with("annotates:") || t.starts_with("react:")))
        .take(UNREAD_FOR_ME_MAX)
        .collect();
        Ok(Fold {
            agent: agent.to_string(),
            items,
            pending,
            pending_capped,
            returned,
            has_more,
            next_marks,
            unread_for_me,
        })
    }
    /// Everything a room has said that names any of `terms`, newest first — time order, not
    /// relevance, because the use is a worldline: what was said about this thing, and when.
    /// Terms are matched as whole tokens (`AAVE` does not match `AAVEUSDT`; pass both).
    pub fn about(&self, channel: &str, terms: &[String], limit: i64) -> Result<Vec<Observation>> {
        let clean: Vec<String> = terms
            .iter()
            .filter(|t| (2..=24).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_alphanumeric()))
            .take(8)
            .map(|t| format!("\"{t}\""))
            .collect();
        if clean.is_empty() {
            return Ok(vec![]);
        }
        let query = format!("content : ({})", clean.join(" OR "));
        Self::load(
            &*self.conn()?,
            "WHERE o.seq IN (SELECT rowid FROM obs_fts WHERE obs_fts MATCH ?1) AND o.channel=?2 AND o.kind='say' \
             ORDER BY o.seq DESC LIMIT ?3",
            &[&query, &channel, &limit.clamp(1, 300)],
        )
    }
}
