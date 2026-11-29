//! Search over the log: the hybrid ranker (full-text bm25 fused with meaning search by reciprocal rank, then the
//! re-rank stages), recall strength and prior, what a search left out (archived rooms), and the index maintenance
//! entry points (`reindex`, live-state compaction).
//!
//! Owns: the unpaged `GET /search?q=` answer, search-result/1 (`search_in`). Never: the paged room search; that is
//! src/roomread.rs `search_with`, a second engine still to be merged into this one (ARCHITECTURE.md, Known debt).
//! Doc: docs/SEARCH.md.
use super::*;

impl Store {
    /// Has the room index been built (see `oracle reindex`)?
    pub fn index_ready(&self) -> bool {
        self.with_conn(crate::roomindex::ready).unwrap_or(false)
    }
    /// Apply the live-state rule to the rows these rooms already have (`oracle compact-live`); with `dry`, only count.
    pub fn compact_live(&self, rooms: &[String], dry: bool) -> Result<Vec<crate::livestate::Compacted>> {
        let mut c = self.conn()?;
        crate::livestate::compact(&mut c, rooms, dry)
    }
    /// Build the room index again from the log (`oracle reindex`).
    pub fn reindex(&self) -> Result<crate::roomindex::ReindexStats> {
        let mut c = self.conn()?;
        crate::roomindex::reindex(&mut c)
    }
    /// Every index row as text, for comparing two builds.
    pub fn index_dump(&self) -> Result<Vec<(String, Vec<String>)>> {
        crate::roomindex::dump(&*self.conn()?)
    }
    /// Ranked search. Keyword: every word first, then any word, by bm25. With meaning search on, the any-word
    /// keyword list and the meaning list (each its best 50) are fused by reciprocal rank. Returns the hits and
    /// which engine produced them ("hybrid", "keyword", or "keyword (meaning search unavailable: why)").
    /// Keyword-only ranked search (see `search_with`).
    pub fn search(&self, query: &str, channel: Option<&str>, kind: Option<&str>, limit: i64) -> Result<Vec<SearchHit>> {
        Ok(self.search_with(query, channel, kind, limit, None)?.0)
    }
    /// How strongly the ledger holds a query, apart from the fused rank (whose score is flat: an earlier review measured 0.025 to
    /// 0.033 on every query, one with no prior at all). `all_words`: records holding every word (capped at 1000);
    /// `all_words_before`: those of them older than `before_ms`; `earliest_ms`: the oldest; `best_meaning`: the top
    /// meaning similarity, when meaning search is on. Read-only; one count and one embedding.
    /// Whether the record holds anything on `query` (an earlier review): an explicit answer instead of weak hits read as
    /// evidence. From [`Store::strength`]: `found` when some record older than a day holds all the words; `new` when only
    /// records from the last day do; `none` when no record holds all the words and the nearest meaning is below
    /// [`PRIOR_FLOOR`]; `unclear` when no record holds all the words but something is close in meaning.
    pub fn prior(strength: &serde_json::Value) -> serde_json::Value {
        let all = strength["all_words"].as_i64().unwrap_or(0);
        let before = strength["all_words_before"].as_i64().unwrap_or(0);
        let best = strength["best_meaning"].as_f64();
        let first = strength["earliest_ms"].as_i64().map(oracle_proto::iso_ms);
        let (verdict, says) = if before > 0 {
            ("found", format!("{all} records hold all these words, the first {}", first.as_deref().unwrap_or("?")))
        } else if all > 0 {
            ("new", format!("nothing before the last day: {all} records hold all these words, the first {}", first.as_deref().unwrap_or("?")))
        } else if best.is_none_or(|b| b < PRIOR_FLOOR) {
            ("none", match best {
                Some(b) => format!("no prior: no record holds all these words, and the nearest by meaning is weak ({b:.2} < {PRIOR_FLOOR})"),
                None => "no prior: no record holds all these words (meaning search not available)".into(),
            })
        } else {
            ("unclear", format!("no record holds all these words; the nearest by meaning is {:.2}, so read the hits before concluding", best.unwrap_or(0.0)))
        };
        serde_json::json!({"verdict": verdict, "says": says, "floor": PRIOR_FLOOR})
    }
    pub fn strength(&self, query: &str, channel: Option<&str>, before_ms: i64, sem: Option<&crate::semantic::Semantic>) -> Result<serde_json::Value> {
        let c = self.conn()?;
        let expr = fts_query(query, " AND ");
        let (all, before, earliest): (i64, i64, Option<i64>) = if expr.is_empty() {
            (0, 0, None)
        } else {
            c.query_row(
                "SELECT count(*), coalesce(sum(o.created_ms < ?3), 0), min(o.created_ms) FROM                  (SELECT f.rowid AS seq FROM obs_fts f WHERE obs_fts MATCH ?1 LIMIT 1000) m                  JOIN obs_live o ON o.seq=m.seq WHERE (?2 IS NULL OR o.channel=?2)",
                params![expr, channel, before_ms],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?
        };
        let best = sem.filter(|s| s.windows_loaded() > 0).and_then(|s| s.query_cached(query, 1)).and_then(|v| v.first().map(|x| x.1));
        Ok(serde_json::json!({"all_words": all, "all_words_before": before, "earliest_ms": earliest, "best_meaning": best}))
    }
    pub fn search_with(
        &self,
        query: &str,
        channel: Option<&str>,
        kind: Option<&str>,
        limit: i64,
        sem: Option<&crate::semantic::Semantic>,
    ) -> Result<(Vec<SearchHit>, String)> {
        self.search_ranked(query, channel, kind, limit, sem, Ranker::Rrf)
    }
    pub fn search_ranked(
        &self,
        query: &str,
        channel: Option<&str>,
        kind: Option<&str>,
        limit: i64,
        sem: Option<&crate::semantic::Semantic>,
        ranker: Ranker,
    ) -> Result<(Vec<SearchHit>, String)> {
        self.search_in(query, channel, kind, limit, sem, ranker, false)
    }
    /// Follow `ref:` pointers to their canonical records (a seat, 26 Nov 2026). A round's
    /// whole record lives in its home room; the topic rooms carry short pointers tagged `ref:<canonical id>`. For each hit
    /// whose refs name an observation not already in the answer, that record is fetched exactly as a recall for its id
    /// would fetch it (the id alias, the same archive rule) and placed right under the pointer with `reached_via` set.
    /// URLs and ids that resolve to nothing are left alone; at most `max` records are added.
    pub fn follow_refs(&self, hits: &mut Vec<SearchHit>, include_archived: bool, max: usize) -> Result<()> {
        let mut present: std::collections::HashSet<String> = hits.iter().map(|h| h.obs.id.clone()).collect();
        let mut out: Vec<SearchHit> = Vec::with_capacity(hits.len());
        let mut added = 0usize;
        for hit in hits.drain(..) {
            let wanted: Vec<String> = hit.edges.refs.iter().filter(|r| r.starts_with("OBS-") && !present.contains(*r)).cloned().collect();
            let (pointer, score) = (hit.obs.id.clone(), hit.score);
            out.push(hit);
            for id in wanted {
                if added >= max { break; }
                let (found, _) = self.search_in(&id, None, None, 1, None, Ranker::Rrf, include_archived)?;
                if let Some(mut canon) = found.into_iter().find(|h| h.obs.id == id) {
                    canon.score = score;
                    canon.reached_via = Some(pointer.clone());
                    present.insert(id);
                    out.push(canon);
                    added += 1;
                }
            }
        }
        *hits = out;
        Ok(())
    }
    /// How much an archive would have added (docs/ARCHIVE.md): archived rooms and the records in them.
    pub fn not_considered(&self) -> Result<(i64, i64)> {
        let c = self.conn()?;
        Ok(c.query_row(
            "SELECT count(*), coalesce(sum(h.total), 0) FROM room_archive a LEFT JOIN channel_heads h ON h.channel=a.room",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }
    /// The archived rooms: name → why.
    pub fn archived_rooms(&self) -> Result<std::collections::HashMap<String, String>> {
        let c = self.conn()?;
        let mut st = c.prepare_cached("SELECT room, why FROM room_archive")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<std::result::Result<Vec<(String, String)>, _>>()?;
        Ok(rows.into_iter().collect())
    }
    /// [`Store::search_ranked`] with `include_archived`: the archived rooms and expired records too.
    #[allow(clippy::too_many_arguments)]
    pub fn search_in(
        &self,
        query: &str,
        channel: Option<&str>,
        kind: Option<&str>,
        limit: i64,
        sem: Option<&crate::semantic::Semantic>,
        ranker: Ranker,
        include_archived: bool,
    ) -> Result<(Vec<SearchHit>, String)> {
        // Where a search spends its time, stage by stage (docs/SEARCH.md "Measured in use"); the handler returns it as timing_ms.
        let laps = std::cell::RefCell::new((std::time::Instant::now(), Vec::<(&'static str, u64)>::new()));
        let lap = |stage: &'static str| {
            let mut l = laps.borrow_mut();
            let ms = l.0.elapsed().as_millis() as u64;
            l.1.push((stage, ms));
            l.0 = std::time::Instant::now();
        };
        let out = self.search_in_timed(query, channel, kind, limit, sem, ranker, include_archived, &lap);
        SEARCH_LAPS.with(|t| *t.borrow_mut() = laps.into_inner().1);
        out
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn search_in_timed(
        &self,
        query: &str,
        channel: Option<&str>,
        kind: Option<&str>,
        limit: i64,
        sem: Option<&crate::semantic::Semantic>,
        ranker: Ranker,
        include_archived: bool,
        lap: &dyn Fn(&'static str),
    ) -> Result<(Vec<SearchHit>, String)> {
        let table = if include_archived { "observations" } else { "obs_live" };
        let limit = limit.clamp(1, 100);
        // Rank more than asked, so a page is still full after copies fold into one hit, and so spread_rooms has other
        // rooms within reach: at limit x 2 (20 for a page of 10), 17 of the 20 for "agents as dragons" were #cortex.
        let pool = (limit * 2).max(crate::semantic::SIDE as i64).min(200);
        // The lexical re-score reads a pool deeper than the page whatever the page is (store/rescore.rs).
        let rescore = SEARCH_TUNING.with(|t| t.borrow().rescore);
        let pool = if rescore == Rescore::Off { pool } else { pool.max(RESCORE_POOL as i64).min(200) };
        let c = self.conn()?;
        // An observation id, or the hex tail of one (people quote "3be83c3f82ba"), names records exactly:
        // those come first. Keyword search cannot find them: the id is not in the indexed text.
        let alias = id_alias(&c, query, channel, kind, limit)?;
        lap("alias");
        if fts_query(query, " AND ").is_empty() {
            let mut hits = Vec::with_capacity(alias.len());
            for seq in &alias {
                if let Some(obs) = Self::load(&c, "WHERE o.seq=?1", &[seq])?.into_iter().next() {
                    let edges = edges_of(&c, &obs)?;
                    let author_kind = author_kind_on(&c, &obs.author);
                    hits.push(SearchHit::build(obs, ALIAS_SCORE, None, vec![], None, edges, author_kind));
                }
            }
            let engine = if hits.is_empty() { "keyword" } else { "id alias" };
            return Ok((hits, engine.into()));
        }
        let keyword_sql = format!("SELECT f.rowid, bm25(obs_fts) * {w} AS r FROM obs_fts f JOIN {table} o ON o.seq=f.rowid \
                 WHERE obs_fts MATCH ?1 AND (?2 IS NULL OR o.channel=?2) AND (?3 IS NULL OR o.kind=?3) \
                 ORDER BY r LIMIT ?4", w = room_weight_sql("o.channel"));
        let keyword_on = |conn: &rusqlite::Connection, expr: &str, n: i64| -> Result<Vec<(i64, f64)>> {
            let mut st = conn.prepare_cached(&keyword_sql)?;
            let found = st
                .query_map(params![expr, channel, kind, n], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<Vec<(i64, f64)>, _>>()?;
            Ok(found)
        };
        let keyword = |expr: &str, n: i64| keyword_on(&c, expr, n);
        // The minds the query names (the owner, 3 Nov 2026, the 20 real moments: "can a seat start a context compaction on his own"
        // lost to February readings about context; a seat's own "I can't trigger compaction myself" never reached the first 50):
        // their own records, by the same words, are a third voice in the fusion. Oracle knows who signed every record.
        let minds = named_minds(self, &c, query);
        // On the search's own connection, after the parallel step: the mind arm takes no connection of its own.
        let by_mind = |expr: &str, n: i64| -> Result<Vec<i64>> {
            if minds.is_empty() { return Ok(vec![]); }
            let sql = format!("SELECT f.rowid, bm25(obs_fts) AS r FROM obs_fts f JOIN {table} o ON o.seq=f.rowid \
                 WHERE obs_fts MATCH ?1 AND (?2 IS NULL OR o.channel=?2) AND (?3 IS NULL OR o.kind=?3) \
                 AND o.author IN (SELECT value FROM json_each(?5)) ORDER BY r LIMIT ?4");
            let mut st = c.prepare_cached(&sql)?;
            let found = st.query_map(params![expr, channel, kind, n, serde_json::json!(minds).to_string()], |r| r.get::<_, i64>(0))?
                .collect::<std::result::Result<Vec<i64>, _>>()?;
            Ok(found)
        };
        let mut engine = match (sem, crate::semantic::OFF_REASON.get()) {
            (Some(s), _) if s.windows_loaded() == 0 => "keyword (meaning search unavailable: no indexed windows)".into(),
            (None, Some(why)) => format!("keyword (meaning search off: {why})"),
            _ => String::from("keyword"),
        };
        let mut match_expr = fts_query(query, " OR ");
        let mut ranked: Vec<(i64, f64)> = Vec::new();
        let mut engine_minds: Option<String> = None;
        if let Some(sem) = sem.filter(|s| s.windows_loaded() > 0) {
            // The meaning side (embed the query, scan the vectors) and the two keyword passes do not depend on each
            // other: run them at once (measured 25 Oct on a canary: ~0.35 s + ~0.25 s + ~0.25 s one after another).
            let side = crate::semantic::SIDE as i64;
            let all_expr = fts_query(query, " AND ");
            let (near, words, all_words) = std::thread::scope(|sc| {
                let meaning = sc.spawn(|| sem.query(query, 400));
                let every = sc.spawn(|| -> Result<Vec<(i64, f64)>> { let conn = self.conn()?;
                    keyword_on(&conn, &all_expr, side)
                });
                let any = keyword(&match_expr, side);
                (meaning.join().expect("meaning search thread"), any, every.join().expect("keyword thread"))
            });
            let mind_words = by_mind(&match_expr, side);
            lap("embed+vector+keyword");
            match near {
                Ok(near) => {
                    let mut ok = c.prepare_cached(
                        &format!("SELECT 1 FROM {table} WHERE seq=?1 AND (?2 IS NULL OR channel=?2) AND (?3 IS NULL OR kind=?3)"),
                    )?;
                    let mut meaning = Vec::new();
                    for (seq, _) in near {
                        if ok.exists(params![seq, channel, kind])? {
                            meaning.push(seq);
                            if meaning.len() == crate::semantic::SIDE {
                                break;
                            }
                        }
                    }
                    lap("meaning-filter");
                    let words: Vec<i64> = words?.into_iter().map(|h| h.0).collect();
                    let all_words: Vec<i64> = all_words?.into_iter().map(|h| h.0).collect();
                    let mind_words = mind_words?;
                    if !mind_words.is_empty() {
                        engine_minds = Some(minds.join(", "));
                    }
                    ranked = match ranker {
                        Ranker::Rrf => crate::semantic::rrf(&[words, meaning, mind_words], crate::semantic::RRF_K),
                        // Every word first, then any word: the keyword side the docstring always promised.
                        Ranker::AndFirst => {
                            let mut kw = all_words.clone();
                            kw.extend(words.into_iter().filter(|w| !all_words.contains(w)));
                            kw.truncate(side as usize);
                            crate::semantic::rrf(&[kw, meaning], crate::semantic::RRF_K)
                        }
                        // The every-word list as a third voice in the fusion.
                        Ranker::And3 => crate::semantic::rrf(&[words, meaning, all_words], crate::semantic::RRF_K),
                        Ranker::Keyword => {
                            let mut kw = all_words.clone();
                            kw.extend(words.into_iter().filter(|w| !all_words.contains(w)));
                            kw.iter().enumerate().map(|(i, s)| (*s, 1.0 / (i as f64 + 1.0))).collect()
                        }
                        Ranker::AndTop => {
                            let lead: Vec<i64> = all_words.iter().take(3).copied().collect();
                            let mut rest = crate::semantic::rrf(&[words, meaning], crate::semantic::RRF_K);
                            rest.retain(|(s, _)| !lead.contains(s));
                            let mut out: Vec<(i64, f64)> = lead.iter().map(|s| (*s, 1.0)).collect();
                            out.extend(rest);
                            out
                        }
                        Ranker::Wrrf => crate::semantic::rrf(&[words.clone(), words, meaning], crate::semantic::RRF_K),
                        Ranker::K10 => crate::semantic::rrf(&[words, meaning], 10.0),
                    };
                    reweigh(&c, &mut ranked)?;
                    lap("reweigh");
                    ranked.truncate(pool as usize);
                    engine = match &engine_minds { Some(m) => format!("hybrid + their own words ({m})"), None => "hybrid".into() };
                }
                Err(e) => engine = format!("keyword (meaning search unavailable: {e})"),
            }
        }
        if !engine.starts_with("hybrid") {
            // The whole candidate pool, as the hybrid side has, so spread_rooms has another room's hits to bring up.
            for joiner in [" AND ", " OR "] {
                for hit in keyword(&fts_query(query, joiner), pool)? {
                    if !ranked.iter().any(|(seq, _)| *seq == hit.0) {
                        ranked.push((hit.0, -hit.1)); // bm25() is lower-is-better
                    }
                }
                if ranked.len() as i64 >= pool {
                    break;
                }
            }
            if ranked.is_empty() && relaxed_query(query, " OR ") != match_expr {
                // A quoted phrase with no strict lexical hits has an explicit relaxed fallback.
                match_expr = relaxed_query(query, " OR ");
                for joiner in [" AND ", " OR "] {
                    for hit in keyword(&relaxed_query(query, joiner), limit)? {
                        if !ranked.iter().any(|(seq,_)| *seq == hit.0) { ranked.push((hit.0,-hit.1)); }
                    }
                    if ranked.len() as i64 >= limit { break }
                }
                engine.push_str(" (quoted phrase relaxed: no strict lexical matches)");
            }
            ranked.truncate(pool as usize);
        }
        if !alias.is_empty() {
            ranked.retain(|(seq, _)| !alias.contains(seq));
            let mut front: Vec<(i64, f64)> = alias.iter().map(|&s| (s, ALIAS_SCORE)).collect();
            front.append(&mut ranked);
            ranked = front;
            ranked.truncate(pool as usize);
            engine = format!("id alias + {engine}");
        }
        let tuning = SEARCH_TUNING.with(|t| *t.borrow());
        if tuning.recency > 0.0 {
            reweigh_recent(&c, &mut ranked, tuning.recency, now_ms_pub())?;
            engine = format!("{engine} + recent ({:.2})", tuning.recency);
        }
        // Valid in time (3 Nov 2026, the competitor map's temporal-facts row): as of a moment, what was written after it is not
        // on record yet and a fact replaced later still held; a fact whose valid-until has passed ranks as a replaced one does.
        let clock = tuning.as_of.unwrap_or_else(now_ms_pub);
        if let Some(at) = tuning.as_of {
            let mut st = c.prepare_cached("SELECT created_ms FROM observations WHERE seq=?1")?;
            let mut keep = Vec::with_capacity(ranked.len());
            for r in ranked.drain(..) {
                if st.query_row([r.0], |x| x.get::<_, i64>(0)).optional()?.is_some_and(|ms| ms <= at) {
                    keep.push(r);
                }
            }
            ranked = keep;
            engine = format!("{engine} + as of {}", oracle_proto::iso_ms(at));
        }
        let superseded = demote_superseded(&c, &mut ranked, tuning.as_of)?;
        let expired = demote_expired(&c, &mut ranked, clock)?;
        let invalid_since = |seq: &i64| superseded.get(seq).map(|(_, at)| *at).into_iter().chain(expired.get(seq).copied()).min().map(oracle_proto::iso_ms);
        // Tiers first, so the room cap orders first-hand records among themselves (with scaffolding counted in, two
        // mail answers in evals/judged-20261010-r2 canon-ox fell from 1 and 2 to 4 and 7 on the 26 Oct canary).
        let views = self.cortex_views(&c).ok();
        let verified = views.as_ref().map(|v| &v.concepts.approved);
        demote_synthetic(&c, &mut ranked, verified)?;
        if channel.is_none() {
            spread_rooms(&c, &mut ranked, limit)?;
            // Source quality is the final constraint: diversity must not lift graph scaffolding above an original
            // simply because the originals share a room. A stable partition, so this second pass changes nothing else;
            // exact-id aliases still lead inside demote_synthetic.
            demote_synthetic(&c, &mut ranked, verified)?;
        }
        lap("demote");
        // Every approved passage answers through its verified node, not its copies (docs/SEARCH.md "Approved first").
        if let Some(v) = views.as_ref() {
            let moved = collapse_copies(&c, &mut ranked, &v.concepts.quotes)?;
            if moved > 0 {
                engine = format!("{engine} + approved first ({moved})");
            }
        }
        lap("approved");
        // Through the graph last, so what the query names leads whatever the word match did; a failure leaves recall whole.
        let mut named_lead = Vec::new();
        match self.graph_lead(&c, query, channel, kind, table, &mut ranked, &mut named_lead) {
            Ok(Some(named)) => engine = format!("{engine} + graph ({named})"),
            Ok(None) => {}
            Err(e) => engine = format!("{engine} (graph unavailable: {e})"),
        }
        lap("graph");
        let words = content_words(query);
        let empty = std::collections::BTreeSet::new();
        let approved_set = views.as_ref().map_or(&empty, |v| &v.concepts.approved);
        let (held, led) = approved_first(&c, &mut ranked, &words, approved_set, &named_lead, tuning.approved)?;
        if led > 0 {
            engine = format!("{engine} + {} ({led})", match tuning.approved {
                ApprovedOrder::Lead => "approved about it first",
                ApprovedOrder::Boost => "approved about it raised",
                ApprovedOrder::Off => "approved strays lowered",
            });
        }
        lap("approved-first");
        // The lexical re-score, after every other stage and before the page is cut; aliases and named leads stay in front.
        if rescore != Rescore::Off {
            let pinned = ranked.iter().take_while(|(seq, sc)| *sc >= ALIAS_SCORE || named_lead.contains(seq)).count();
            let moved = rescore::rescore(&c, &mut ranked, &words, pinned, approved_set, rescore)?;
            engine = format!("{engine} + rescored {} ({moved} moved)", rescore.name().unwrap_or("off"));
            lap("rescore");
        }
        // Last, the cross-encoder reads the query with each of the first RERANK_DEPTH candidates and orders them (Hindsight's
        // order comes from the same model); an exact id stays first; a failure keeps the
        // fused order and says so.
        if let Some(sem) = sem.filter(|s| tuning.rerank && s.reranks()) {
            let start = ranked.iter().take_while(|(_, s)| *s >= ALIAS_SCORE).count();
            let end = (start + RERANK_DEPTH).min(ranked.len());
            if end > start + 1 {
                let mut texts = Vec::with_capacity(end - start);
                let mut st = c.prepare_cached("SELECT content FROM observations WHERE seq=?1")?;
                for (seq, _) in &ranked[start..end] {
                    let content: String = st.query_row(params![seq], |r| r.get(0)).unwrap_or_default();
                    texts.push(passage(&content, &words));
                }
                match sem.rerank(query, &texts) {
                    Ok(scores) => {
                        let mut slice: Vec<((i64, f64), f32)> = ranked[start..end].iter().copied().zip(scores).collect();
                        slice.sort_by(|a, b| b.1.total_cmp(&a.1));
                        for (i, (r, _)) in slice.into_iter().enumerate() {
                            ranked[start + i] = r;
                        }
                        engine = format!("{engine} + reranked ({})", end - start);
                    }
                    Err(e) => engine = format!("{engine} (rerank unavailable: {e})"),
                }
            }
            lap("rerank");
        }
        let mut kinds: std::collections::HashMap<String, &'static str> = std::collections::HashMap::new();
        // Approved means verified as the owner's (owner or attested), read from the cortex views, never a cargo field.
        let verified = self.cortex_views(&c).ok().map(|v| v.concepts.clone());
        let verified = verified.as_ref().map(|v| &v.approved);
        let mut hits: Vec<SearchHit> = Vec::with_capacity(limit as usize);
        let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        let mut like: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        // A record its author, the trust root or its room's owner withdrew (crate::withdraw) is out of recall unless the
        // archived were asked for; then it comes back with its standing saying so (member-mind's gap G1).
        let authority = crate::withdraw::Authority::new(&c)?;
        for (seq, score) in ranked {
            if hits.len() as i64 >= limit {
                break;
            }
            if let Some(obs) = Self::load(&c, "WHERE o.seq=?1", &[&seq])?
                .into_iter()
                .next()
            {
                let archived_by = authority.link_on(crate::withdraw::ARCHIVES, &obs.id, &obs.author, &obs.channel, tuning.as_of)?.map(|l| l.id);
                if archived_by.is_some() && !include_archived {
                    continue;
                }
                let key = same_body_key(&obs.content);
                if let Some(&k) = key.as_ref().and_then(|k| seen.get(k)) {
                    // The approved reading stands for its copies (the import, the extract, the context row): when a copy
                    // led and the approved observation comes later, the approved one takes the place and the copy folds in.
                    if hits[k].brain.is_none() && verified.as_ref().is_some_and(|v| v.contains(&obs.id)) {
                        if let Some(brain) = brain_of(&c, &obs)? {
                            let at = match_at(&c, seq, &match_expr)?;
                            let edges = edges_of(&c, &obs)?;
                            let author_kind = *kinds.entry(obs.author.clone()).or_insert_with(|| author_kind_on(&c, &obs.author));
                            let mut hit = SearchHit::build(obs, hits[k].score, at, vec![], superseded.get(&seq).map(|s| s.0.clone()), edges, author_kind);
                            hit.invalid_since = invalid_since(&seq);
                            hit.brain = Some(brain);
                            hit.approved = true;
                            hit.words = held.get(&seq).filter(|_| !words.is_empty()).map(|n| [*n, words.len()]);
                            let old = std::mem::replace(&mut hits[k], hit);
                            hits[k].same_as.push(old.obs.id.clone());
                            hits[k].same_as.extend(old.same_as);
                            continue;
                        }
                    }
                    hits[k].same_as.push(obs.id.clone());
                    continue;
                }
                let author_kind = *kinds.entry(obs.author.clone()).or_insert_with(|| author_kind_on(&c, &obs.author));
                // A machine's templated repeats take one place: a person's words, an approved reading and the cortex never fold.
                let blessed = verified.as_ref().is_some_and(|v| v.contains(&obs.id));
                let template = (author_kind != "person" && !blessed && obs.channel != "cortex")
                    .then(|| template_key(&obs.author, &obs.channel, &obs.content))
                    .flatten();
                if let Some(&k) = template.as_ref().and_then(|t| like.get(t)) {
                    hits[k].like.push(obs.id.clone());
                    continue;
                }
                if let Some(k) = key {
                    seen.insert(k, hits.len());
                }
                if let Some(t) = template {
                    like.insert(t, hits.len());
                }
                let at = match_at(&c, seq, &match_expr)?;
                let edges = edges_of(&c, &obs)?;
                let mut hit = SearchHit::build(obs, score, at, vec![], superseded.get(&seq).map(|s| s.0.clone()), edges, author_kind);
                hit.invalid_since = invalid_since(&seq);
                hit.brain = brain_of(&c, &hit.obs)?;
                hit.approved = verified.as_ref().is_some_and(|v| v.contains(&hit.obs.id));
                // The standing (docs/ROOM-INDEX.md "Standing"): the room index's marks and the claim's cargo are read here; a store
                // without the index (a fresh in-memory one) has no marks, so an error there is no go, not a failed search.
                let owner_go = crate::standing::owner_go(&c, seq).unwrap_or(None);
                let claim_status = if hit.class == "claim" { crate::standing::claim_status(&c, seq).unwrap_or(None) } else { None };
                hit.standing = Some(crate::standing::of(&crate::standing::Facts {
                    author: &hit.obs.author, author_kind: hit.author_kind, signed: hit.obs.envelope == 2, class: hit.class, kind: &hit.obs.kind,
                    tags: &hit.obs.tags, content: &hit.obs.content, claim_status: claim_status.as_deref(), approved: hit.approved,
                    owner_go: owner_go.as_deref(), superseded_by: hit.superseded_by.as_deref(), archived_by: archived_by.as_deref(),
                }));
                hit.words = held.get(&seq).filter(|_| !words.is_empty()).map(|n| [*n, words.len()]);
                hits.push(hit);
            }
        }
        lap("build-hits");
        Ok((hits, engine))
    }
    /// Every experiment in every room: the heads whose subject starts `exp.`, each with the fields of its cargo's
    /// `data` (schema experiment/1: title, track, stage, hypothesis, result, metric, evidence ...), newest first.
    /// The owner, 2026-10-08: "all the experiments across all the rooms should be linked and accounted for" and
    /// queryable by any seat, not only through the Mathematics room's Experiments view.
    pub fn experiments(&self) -> Result<Vec<serde_json::Value>> {
        let c = self.conn()?;
        let mut st = c.prepare_cached(
            "SELECT h.subject, h.owner, h.state, h.next_touch, o.channel, o.id, o.content, o.created_ms, o.cargo \
             FROM state_heads h JOIN observations o ON o.seq = h.obs_seq \
             WHERE h.subject LIKE 'exp.%' ORDER BY o.created_ms DESC, h.subject",
        )?;
        let rows = st
            .query_map([], |r| {
                let cargo: Option<String> = r.get(8)?;
                let data = cargo
                    .and_then(|c| serde_json::from_str::<serde_json::Value>(&c).ok())
                    .map(|v| v["data"].clone())
                    .filter(|d| d.is_object())
                    .unwrap_or(serde_json::Value::Null);
                let content: String = r.get(6)?;
                Ok(serde_json::json!({
                    "subject": r.get::<_, String>(0)?, "owner": r.get::<_, String>(1)?, "state": r.get::<_, String>(2)?,
                    "next_touch": r.get::<_, Option<String>>(3)?, "room": r.get::<_, String>(4)?, "id": r.get::<_, String>(5)?,
                    "note": content.lines().next().unwrap_or("").chars().take(200).collect::<String>(),
                    "at_ms": r.get::<_, i64>(7)?, "data": data,
                }))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }
}
