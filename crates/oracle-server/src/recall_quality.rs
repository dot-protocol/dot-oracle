//! The recall-quality gauge in `/health` (a seat, 8 Nov 2026, tools/use-bench/RECALL-QUALITY.md; the owner: parity with the
//! memory field, docs/ROADMAP.md M4). Latency says how fast recall answers; this says how well it served the asker, as one
//! standing line per build: `recall{<set>@<commit>}: cov 0.89 ndcg 0.63 (k10; multi-seed excluded, page-limited)`.
//!
//! The number is never computed by the server itself (a live recompute would move with the store and be comparable to
//! nothing): `tools/use-bench/rq_score.py --out <file> --commit <sha>` writes it from a frozen single-seed set against a
//! named build, and the server only reads the file's last `_agg` line (`ORACLE_RECALL_QUALITY_FILE`, default
//! `<ORACLE_HOME>/recall-quality.jsonl`). `stale` says the measured commit is not this one.
//!
//! The frozen run (`oracle recall-quality`, Lens, 8 Nov 2026): a snapshot cut by tools/use-bench/freeze-store.sh is loaded
//! into a fresh home, every case of a set is asked of the same `Store::search_in` that `GET /search?q=&limit=k` runs, the
//! ranked ids go to a hits file (one header line, one line per case; field names agreed with Gauge, who scores it with
//! rq_score.py and owns the receipt), and the same arithmetic as rq_score.py's `score()` is applied here, held to it by
//! tests/data/recall-quality/golden.jsonl. A baseline of that output is the rank-1 guard: a change that moves a case off
//! rank 1, or lowers cov or nDCG, fails.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Agg {
    pub set: String,
    pub cases: u32,
    pub k: u32,
    pub cov: f64,
    pub ndcg: f64,
    #[serde(default)]
    pub density: f64,
    pub rq: f64,
    #[serde(default)]
    pub hit_at_1: f64,
    #[serde(default)]
    pub any_found: f64,
    #[serde(default)]
    pub commit: Option<String>,
    #[serde(default)]
    pub measured_at: Option<String>,
    /// The frozen store measured (freeze-store.sh); absent for a live-store number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
    /// The receipt's name for the build measured (Gauge's `recall-quality-receipt/1`); `commit` when only that is given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_commit: Option<String>,
}

impl Agg {
    /// The build this was measured at: `server_commit`, else `commit`, without a `+dirty` mark.
    pub fn measured(&self) -> Option<&str> {
        self.server_commit.as_deref().or(self.commit.as_deref()).map(|c| c.trim_end_matches("+dirty"))
    }
}

/// The last `{"_agg": {...}}` line of a scorer file, or None when the file is missing or holds no aggregate.
pub fn parse(text: &str) -> Option<Agg> {
    text.lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find_map(|v| v.get("_agg").cloned())
        .and_then(|a| serde_json::from_value(a).ok())
}

/// The one standing line: set and commit, the recall gauge and the ranking gauge, the caveat in the line.
pub fn line(a: &Agg) -> String {
    let set = a.set.trim_end_matches(".jsonl");
    let at = a.measured().map(|c| format!("@{}", &c[..c.len().min(7)])).unwrap_or_default();
    let store = a.snapshot_id.as_deref().map(|s| format!(" frozen {s}")).unwrap_or_else(|| " live store".into());
    format!("recall{{{set}{at}}}: cov {:.2} ndcg {:.2} (k{}; {} cases;{store}; multi-seed excluded, page-limited)", a.cov, a.ndcg, a.k, a.cases)
}

/// What `/health` carries: the aggregate, its line, and whether it was measured at this build.
pub fn health(path: &std::path::Path, this_commit: &str) -> serde_json::Value {
    match std::fs::read_to_string(path).ok().and_then(|t| parse(&t)) {
        Some(a) => {
            let stale = a.measured().map(|c| !this_commit.starts_with(c) && !c.starts_with(this_commit)).unwrap_or(true);
            serde_json::json!({"state": if stale { "stale" } else { "measured" }, "line": line(&a), "agg": a, "file": path.display().to_string()})
        }
        None => serde_json::json!({"state": "not measured", "line": serde_json::Value::Null, "file": path.display().to_string(),
            "how": "tools/use-bench/rq_score.py tools/use-bench/gold100-single.jsonl --out <file> --commit <sha>, with an eval seat (OX_HOME)"}),
    }
}

// ---- The frozen run: the set, the arithmetic (rq_score.py's, ported), the snapshot, the run, the guard ----

/// One case of a pinned set: `{"q": ..., "expect": [ids], "code": ...}` (`seed_ids` is read as `expect`, as rq_score.py does).
#[derive(Debug, Clone, PartialEq)]
pub struct Case {
    pub code: String,
    pub q: String,
    pub expect: Vec<String>,
}

/// The cases of a set file; every case needs a unique `code` (the hits file and the guard join on it).
pub fn read_set(text: &str) -> Result<Vec<Case>, String> {
    let mut out: Vec<Case> = Vec::new();
    for (n, line) in text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
        let v: serde_json::Value = serde_json::from_str(line).map_err(|e| format!("line {}: {e}", n + 1))?;
        let ids = |k: &str| v[k].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect::<Vec<_>>());
        let expect = ids("expect").filter(|e| !e.is_empty()).or_else(|| ids("seed_ids")).unwrap_or_default();
        if expect.is_empty() {
            continue; // rq_score.py skips a case with no need: it cannot be scored
        }
        let code = v["code"].as_str().ok_or_else(|| format!("line {}: no code", n + 1))?.to_owned();
        if out.iter().any(|c| c.code == code) {
            return Err(format!("line {}: code {code} repeats", n + 1));
        }
        let q = v["q"].as_str().ok_or_else(|| format!("line {}: no q", n + 1))?.to_owned();
        out.push(Case { code, q, expect });
    }
    Ok(out)
}

/// One case scored: rq_score.py's `score()` field for field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Score {
    pub need: usize,
    pub page: usize,
    pub found: usize,
    pub cov: f64,
    pub ndcg: f64,
    pub density: f64,
    pub rq: f64,
    pub first_rank: Option<usize>,
}

fn w(rank: usize) -> f64 {
    1.0 / ((rank + 1) as f64).log2()
}

/// rq_score.py `score(ids, need, k)`: coverage-to-page, nDCG-of-need, density and their harmonic mean. A page is
/// de-duplicated by id first, the first place kept (golden v2, 8 Nov 2026: a repeated id counted twice gave cov 2.0).
pub fn score(ids: &[String], need: &[String], k: usize) -> Score {
    let mut seen = std::collections::HashSet::new();
    let ids: Vec<&String> = ids.iter().filter(|x| seen.insert(x.as_str())).collect();
    let needset: std::collections::BTreeSet<&str> = need.iter().map(String::as_str).collect();
    let ranks: Vec<usize> = ids.iter().enumerate().filter(|(_, x)| needset.contains(x.as_str())).map(|(i, _)| i + 1).collect();
    let nf = ranks.len();
    let cov = if needset.is_empty() { 0.0 } else { nf as f64 / needset.len() as f64 };
    let sig: f64 = ranks.iter().map(|&r| w(r)).sum();
    let ideal: f64 = (0..needset.len().min(k)).map(|j| w(j + 1)).sum();
    let ndcg = if ideal > 0.0 { sig / ideal } else { 0.0 };
    let density = if ids.is_empty() { 0.0 } else { nf as f64 / ids.len() as f64 };
    let rq = if cov + ndcg > 0.0 { 2.0 * cov * ndcg / (cov + ndcg) } else { 0.0 };
    Score { need: needset.len(), page: ids.len(), found: nf, cov, ndcg, density, rq, first_rank: ranks.first().copied() }
}

/// Python's `round(x, 4)`: both round the exact binary value to the nearest 4-decimal number.
fn round4(x: f64) -> f64 {
    format!("{x:.4}").parse().unwrap_or(x)
}

/// rq_score.py's aggregate over the scored cases (means of the per-case values, then hit@1 and any_found).
pub fn aggregate(set: &str, k: u32, scores: &[Score]) -> Agg {
    let n = scores.len();
    let mean = |f: fn(&Score) -> f64| if n == 0 { 0.0 } else { round4(scores.iter().map(f).sum::<f64>() / n as f64) };
    let share = |f: fn(&Score) -> bool| if n == 0 { 0.0 } else { round4(scores.iter().filter(|s| f(s)).count() as f64 / n as f64) };
    Agg {
        set: set.to_owned(),
        cases: n as u32,
        k,
        cov: mean(|s| s.cov),
        ndcg: mean(|s| s.ndcg),
        density: mean(|s| s.density),
        rq: mean(|s| s.rq),
        hit_at_1: share(|s| s.first_rank == Some(1)),
        any_found: share(|s| s.found > 0),
        commit: None,
        measured_at: None,
        snapshot_id: None,
        server_commit: None,
    }
}

/// What a frozen home says about itself (MANIFEST.json from freeze-store.sh), checked before the store is opened:
/// `Store::open` writes schema and backfills, so the hashes are read first or they would describe a changed file.
#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub snapshot_id: String,
    pub manifest_sha256: String,
    pub snapshot_bytes: u64,
    pub cut_at: Option<String>,
    pub records: Option<u64>,
    pub vectors: Option<u64>,
    pub embedder: serde_json::Value,
    pub verified: bool,
    pub mismatched: Vec<String>,
}

fn sha256_file(path: &std::path::Path) -> std::io::Result<String> {
    use sha2::Digest;
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut h = sha2::Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// Read `<home>/MANIFEST.json` and recompute every file's sha256 against it.
pub fn snapshot_of(home: &std::path::Path) -> Result<Snapshot, String> {
    let mpath = home.join("MANIFEST.json");
    let bytes = std::fs::read(&mpath).map_err(|e| format!("{}: {e} (a frozen home is made by freeze-store.sh load)", mpath.display()))?;
    let m: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", mpath.display()))?;
    let manifest_sha256 = { use sha2::Digest; hex::encode(sha2::Sha256::digest(&bytes)) };
    let files = m["files"].as_object().ok_or("MANIFEST.json has no files")?;
    let mut mismatched = Vec::new();
    let mut total = 0u64;
    for (name, f) in files {
        total += f["bytes"].as_u64().unwrap_or(0);
        let got = sha256_file(&home.join(name)).map_err(|e| format!("{name}: {e}"))?;
        if Some(got.as_str()) != f["sha256"].as_str() {
            mismatched.push(name.clone());
        }
    }
    Ok(Snapshot {
        snapshot_id: manifest_sha256[..12].to_owned(),
        manifest_sha256,
        snapshot_bytes: total,
        cut_at: m["cut_at"].as_str().map(str::to_owned),
        records: m["store"]["observations"].as_u64(),
        vectors: m["vectors"]["windows"].as_u64(),
        embedder: m["vectors"]["meta"].clone(),
        verified: mismatched.is_empty(),
        mismatched,
    })
}

/// One case asked: the page (`limit = k`, what `GET /search?q=&limit=k` returns), the pool (the same search at
/// `limit = pool`: the candidates a re-ranker can still lift onto the page), how the engine answered, how long it took.
#[derive(Debug, Clone, Serialize)]
pub struct Asked {
    pub code: String,
    pub q: String,
    pub ok: bool,
    pub error: Option<String>,
    pub page: Vec<String>,
    pub pool: Vec<String>,
    pub engine: serde_json::Value,
    pub ms: u64,
}

/// The ranking options a run uses, said on every line (`engine.params`).
fn tuning_json(t: &crate::store::Tuning) -> serde_json::Value {
    let approved = match t.approved {
        crate::store::ApprovedOrder::Lead => "lead",
        crate::store::ApprovedOrder::Boost => "boost",
        crate::store::ApprovedOrder::Off => "off",
    };
    serde_json::json!({"approved": approved, "recency": t.recency, "rerank": t.rerank, "as_of": t.as_of, "rescore": t.rescore.name(),
                       "rescore_pool": (t.rescore != crate::store::Rescore::Off).then_some(crate::store::RESCORE_POOL)})
}

/// Ask every case of the set, as `GET /search` would with this tuning (default: none given), each query's vector embedded
/// first with a 60 s budget ([`crate::semantic::Semantic::warm`]). A meaning search configured
/// but not answered (`keyword (meaning search unavailable ...)`) is `ok: false`, never silently scored as a words-only run.
pub fn ask(store: &crate::store::Store, sem: Option<&crate::semantic::Semantic>, cases: &[Case], k: i64, pool: i64, tuning: crate::store::Tuning) -> Vec<Asked> {
    let ranker = crate::store::Ranker::Rrf;
    cases
        .iter()
        .map(|c| {
            let t = std::time::Instant::now();
            // The query's vector first, with room to wait (the search's own budget is 2.5 s, and a loaded machine misses it).
            let warmed = sem.map(|s| s.warm(&c.q, std::time::Duration::from_secs(60)));
            let search = |limit: i64, tuning: crate::store::Tuning| {
                crate::store::SEARCH_TUNING.with(|x| *x.borrow_mut() = tuning);
                store.search_in(&c.q, None, None, limit, sem, ranker, false)
            };
            let page = search(k, tuning);
            // The pool is the candidates before any re-score (Gauge: page after, pool before), at the pool's depth.
            let deep = search(pool, crate::store::Tuning { rescore: crate::store::Rescore::Off, ..tuning });
            let ms = t.elapsed().as_millis() as u64;
            let ids = |r: &crate::store::Result<(Vec<crate::store::SearchHit>, String)>| r.as_ref().map(|(h, _)| h.iter().map(|x| x.obs.id.clone()).collect::<Vec<_>>()).unwrap_or_default();
            let line = page.as_ref().map(|(_, e)| e.clone()).unwrap_or_default();
            let answered = sem.is_none() || line.contains("hybrid") || line.starts_with("id alias");
            let error = match (&page, &deep) {
                _ if matches!(warmed, Some(Err(_))) => warmed.as_ref().and_then(|w| w.as_ref().err()).map(|e| format!("query vector: {e}")),
                (Err(e), _) | (_, Err(e)) => Some(e.to_string()),
                _ if !answered => Some(format!("meaning search configured but not answered: {line}")),
                _ => None,
            };
            Asked {
                code: c.code.clone(),
                q: c.q.clone(),
                ok: error.is_none(),
                error,
                page: ids(&page),
                pool: ids(&deep),
                engine: serde_json::json!({"ranker": "rrf",
                                           "reranker": tuning.rescore.name().or(sem.filter(|s| tuning.rerank && s.reranks()).map(|_| "cross-encoder")),
                                           "params": {"tuning": tuning_json(&tuning), "line": line}}),
                ms,
            }
        })
        .collect()
}

/// The query embedder is the one the index was built with: each probe record, asked by its own whole text, comes back
/// first (a copy with the same vector may tie it). Nothing else catches a wrong `ORACLE_EMBED_URL`/`ORACLE_EMBED_MODEL`:
/// the vectors open whatever embeds the query. Probes are short (80 to 400 characters) so a query fits the search's own
/// embedding budget: the set's own needs when they are that short, else the store's first short records.
pub fn embedder_agrees(store: &crate::store::Store, sem: &crate::semantic::Semantic, ids: &[String]) -> Result<(usize, usize), String> {
    let c = store.conn().map_err(|e| e.to_string())?;
    let short = "length(content) BETWEEN 80 AND 400";
    let mut probes: Vec<(i64, String)> = Vec::new();
    let mut st = c.prepare(&format!("SELECT seq, content FROM observations WHERE id=?1 AND {short}")).map_err(|e| e.to_string())?;
    for id in ids {
        if probes.len() == 3 {
            break;
        }
        if let Ok(p) = st.query_row([id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))) {
            probes.push(p);
        }
    }
    if probes.len() < 3 {
        let mut st = c.prepare(&format!("SELECT seq, content FROM observations WHERE {short} ORDER BY seq LIMIT 3")).map_err(|e| e.to_string())?;
        let more = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))).map_err(|e| e.to_string())?;
        for p in more.flatten() {
            if probes.len() < 3 && !probes.iter().any(|(s, _)| *s == p.0) {
                probes.push(p);
            }
        }
    }
    let mut first = 0;
    for (seq, text) in &probes {
        sem.warm(text, std::time::Duration::from_secs(60))?;
        let top = sem.query(text, 5)?;
        let best = top.first().map(|x| x.1).unwrap_or(f32::MIN);
        if top.iter().any(|(s, v)| s == seq && *v >= best - 1e-4) {
            first += 1;
        }
    }
    Ok((first, probes.len()))
}

/// A case's line in the scored file: rq_score.py's per-query fields, plus the code and the first need's place in the pool.
pub fn scored_line(a: &Asked, need: &[String], k: usize) -> serde_json::Value {
    let s = score(&a.page, need, k);
    let pool_rank = a.pool.iter().position(|x| need.contains(x)).map(|i| i + 1);
    let mut v = serde_json::to_value(&s).unwrap_or_default();
    // (rq_score.py's per-query line: `page` is the page's length there, the ids are in the hits file.)
    v["q"] = serde_json::json!(a.q);
    v["code"] = serde_json::json!(a.code);
    v["pool_rank"] = serde_json::json!(pool_rank);
    v["ok"] = serde_json::json!(a.ok);
    v
}

/// The scored file for a run: each case's line and the aggregate, or a refusal naming every failed case. A failed case
/// (no answer, or words alone where meaning search is configured) makes the run not a measurement; it is never scored
/// as a miss (Gauge's rule, 8 Nov 2026; rq_score.py --hits refuses the same file).
pub fn measure(asked: &[Asked], cases: &[Case], set: &str, k: u32) -> Result<(String, Agg), String> {
    let failed: Vec<&str> = asked.iter().filter(|a| !a.ok).map(|a| a.code.as_str()).collect();
    if !failed.is_empty() {
        return Err(format!("{} of {} cases failed ({}): not a measurement, nothing scored", failed.len(), asked.len(), failed.join(", ")));
    }
    let mut text = String::new();
    let mut scores = Vec::with_capacity(asked.len());
    for (a, c) in asked.iter().zip(cases) {
        text.push_str(&scored_line(a, &c.expect, k as usize).to_string());
        text.push('\n');
        scores.push(score(&a.page, &c.expect, k as usize));
    }
    Ok((text, aggregate(set, k, &scores)))
}

/// The rank-1 guard: against a baseline scored file (its per-case lines and `_agg`), what got worse. A case first in the
/// baseline that is not first now, a lower cov, a lower nDCG, a case missing, or a failed case each fail.
pub fn guard(baseline: &str, now: &str) -> Vec<String> {
    let lines = |t: &str| -> (std::collections::BTreeMap<String, serde_json::Value>, Option<Agg>) {
        let mut by = std::collections::BTreeMap::new();
        for v in t.lines().filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok()) {
            if let Some(code) = v["code"].as_str() {
                by.insert(code.to_owned(), v);
            }
        }
        (by, parse(t))
    };
    let ((base, ba), (cur, ca)) = (lines(baseline), lines(now));
    let mut out = Vec::new();
    for (code, b) in &base {
        match cur.get(code) {
            None => out.push(format!("{code}: in the baseline, not in this run")),
            Some(c) => {
                if c["ok"] == serde_json::json!(false) {
                    out.push(format!("{code}: the search failed in this run"));
                }
                if b["first_rank"] == 1 && c["first_rank"] != 1 {
                    out.push(format!("{code}: first in the baseline, now {}", c["first_rank"]));
                }
            }
        }
    }
    match (ba, ca) {
        (Some(b), Some(c)) => {
            if c.cov < b.cov {
                out.push(format!("cov fell: {:.4} (baseline {:.4})", c.cov, b.cov));
            }
            if c.ndcg < b.ndcg {
                out.push(format!("ndcg fell: {:.4} (baseline {:.4})", c.ndcg, b.ndcg));
            }
        }
        _ => out.push("no _agg line to compare".into()),
    }
    out
}

/// Write `text` to `path` through a temporary file in the same directory and a rename: a reader (`/health`) sees the old
/// file or the new one, never half of one.
pub fn write_atomic(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
    let tmp = dir.join(format!(".{}.{}.tmp", path.file_name().and_then(|n| n.to_str()).unwrap_or("out"), std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_aggregate_wins_and_the_line_carries_the_caveat() {
        let t = "{\"q\":\"x\",\"cov\":1}\n{\"_agg\":{\"set\":\"old.jsonl\",\"cases\":1,\"k\":10,\"cov\":0.1,\"ndcg\":0.1,\"rq\":0.1}}\n{\"_agg\":{\"set\":\"gold100-single.jsonl\",\"cases\":65,\"k\":10,\"cov\":0.8923,\"ndcg\":0.6301,\"density\":0.11,\"rq\":0.74,\"hit_at_1\":0.385,\"any_found\":0.89,\"commit\":\"b55454de98\"}}\n";
        let a = parse(t).unwrap();
        assert_eq!(a.cases, 65);
        assert_eq!(line(&a), "recall{gold100-single@b55454d}: cov 0.89 ndcg 0.63 (k10; 65 cases; live store; multi-seed excluded, page-limited)");
    }

    #[test]
    fn missing_file_says_not_measured_and_names_the_how() {
        let v = health(std::path::Path::new("/nonexistent/recall-quality.jsonl"), "abc");
        assert_eq!(v["state"], "not measured");
        assert!(v["how"].as_str().unwrap().contains("rq_score.py"));
    }

    #[test]
    fn a_measurement_of_another_commit_is_stale() {
        let d = std::env::temp_dir().join(format!("rq-{}.jsonl", std::process::id()));
        std::fs::write(&d, "{\"_agg\":{\"set\":\"s\",\"cases\":2,\"k\":10,\"cov\":0.5,\"ndcg\":0.5,\"rq\":0.5,\"commit\":\"1111111\"}}\n").unwrap();
        assert_eq!(health(&d, "1111111deadbeef")["state"], "measured");
        assert_eq!(health(&d, "2222222")["state"], "stale");
        let _ = std::fs::remove_file(&d);
    }

    fn golden(name: &str) -> Vec<serde_json::Value> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/recall-quality/").join(name);
        std::fs::read_to_string(path).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    #[test]
    fn the_port_agrees_with_rq_score() {
        // golden-v2.jsonl is written from rq_score.py's own score() (tests/data/recall-quality/make_golden.py).
        let rows = golden("golden-v2.jsonl");
        let mut at_k10 = Vec::new();
        for r in rows.iter().filter(|r| r.get("ids").is_some()) {
            let ids: Vec<String> = serde_json::from_value(r["ids"].clone()).unwrap();
            let need: Vec<String> = serde_json::from_value(r["need"].clone()).unwrap();
            let k = r["k"].as_u64().unwrap() as usize;
            let got = score(&ids, &need, k);
            let want = &r["score"];
            for (name, v) in [("cov", got.cov), ("ndcg", got.ndcg), ("density", got.density), ("rq", got.rq)] {
                assert!((v - want[name].as_f64().unwrap()).abs() < 1e-12, "{ids:?} {need:?} k{k}: {name} {v} vs rq_score {}", want[name]);
            }
            assert_eq!((got.need, got.page, got.found), (want["need"].as_u64().unwrap() as usize, want["page"].as_u64().unwrap() as usize, want["found"].as_u64().unwrap() as usize));
            assert_eq!(got.first_rank, want["first_rank"].as_u64().map(|r| r as usize), "{ids:?}");
            if k == 10 {
                at_k10.push(got);
            }
        }
        let want = &rows.last().unwrap()["_agg"];
        let a = aggregate("golden", 10, &at_k10);
        assert_eq!(a.cases as u64, want["cases"].as_u64().unwrap());
        for (name, v) in [("cov", a.cov), ("ndcg", a.ndcg), ("density", a.density), ("rq", a.rq), ("hit_at_1", a.hit_at_1), ("any_found", a.any_found)] {
            assert_eq!(v, want[name].as_f64().unwrap(), "aggregate {name}");
        }
    }

    #[test]
    fn v2_differs_from_v1_only_where_a_page_repeats_an_id() {
        let (v1, v2) = (golden("golden.jsonl"), golden("golden-v2.jsonl"));
        assert_eq!(v1.len(), v2.len());
        for (a, b) in v1.iter().zip(&v2).filter(|(a, _)| a.get("ids").is_some()) {
            let ids: Vec<&str> = a["ids"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
            let repeats = ids.iter().collect::<std::collections::HashSet<_>>().len() < ids.len();
            assert_eq!(a["score"] != b["score"], repeats, "{ids:?}");
        }
        let one: Vec<String> = ["g0", "g0", "x"].map(String::from).to_vec();
        assert_eq!(score(&one, &["g0".into()], 10).cov, 1.0, "a repeated id counts once");
    }

    #[test]
    fn a_set_needs_unique_codes_and_skips_a_case_with_no_need() {
        let ok = read_set("{\"q\":\"a\",\"expect\":[\"x\"],\"code\":\"b1\"}\n{\"q\":\"b\",\"expect\":[],\"code\":\"b2\"}\n{\"q\":\"c\",\"seed_ids\":[\"y\"],\"code\":\"b3\"}\n").unwrap();
        assert_eq!(ok.iter().map(|c| c.code.as_str()).collect::<Vec<_>>(), ["b1", "b3"]);
        assert!(read_set("{\"q\":\"a\",\"expect\":[\"x\"],\"code\":\"b1\"}\n{\"q\":\"b\",\"expect\":[\"y\"],\"code\":\"b1\"}\n").unwrap_err().contains("repeats"));
        assert!(read_set("{\"q\":\"a\",\"expect\":[\"x\"]}\n").unwrap_err().contains("no code"));
    }

    fn scored(firsts: &[(&str, Option<usize>)]) -> String {
        let mut t = String::new();
        let mut scores = Vec::new();
        for (code, r) in firsts {
            let mut ids: Vec<String> = (0..10).map(|i| format!("x{i}")).collect();
            if let Some(r) = r {
                ids[r - 1] = "g".into();
            }
            let a = Asked { code: (*code).into(), q: "q".into(), ok: true, error: None, page: ids.clone(), pool: ids.clone(), engine: serde_json::json!({}), ms: 0 };
            t.push_str(&format!("{}\n", scored_line(&a, &["g".into()], 10)));
            scores.push(score(&ids, &["g".into()], 10));
        }
        format!("{t}{}\n", serde_json::json!({"_agg": aggregate("s", 10, &scores)}))
    }

    #[test]
    fn the_guard_fails_a_case_that_left_rank_one_and_passes_one_that_rose() {
        let base = scored(&[("a", Some(1)), ("b", Some(3)), ("c", None)]);
        assert!(guard(&base, &base).is_empty(), "a run is never worse than itself");
        // b rises from 3 to 1 and c onto the page: better on every count.
        assert!(guard(&base, &scored(&[("a", Some(1)), ("b", Some(1)), ("c", Some(4))])).is_empty());
        // The negative control: a lifted b that pushes a off rank 1 is refused, though nDCG is no lower.
        let swapped = guard(&base, &scored(&[("a", Some(2)), ("b", Some(1)), ("c", None)]));
        assert!(swapped.iter().any(|w| w.starts_with("a: first in the baseline, now 2")), "{swapped:?}");
        // A case that fell off the page lowers cov; a missing case is named.
        let fell = guard(&base, &scored(&[("a", Some(1)), ("b", None)]));
        assert!(fell.iter().any(|w| w.starts_with("cov fell")) && fell.iter().any(|w| w.starts_with("c: in the baseline")), "{fell:?}");
    }

    #[test]
    fn a_run_with_a_failed_case_is_refused_not_scored() {
        let cases = read_set("{\"q\":\"a\",\"expect\":[\"g\"],\"code\":\"b1\"}\n{\"q\":\"b\",\"expect\":[\"g\"],\"code\":\"b2\"}\n").unwrap();
        let one = |code: &str, ok: bool| Asked { code: code.into(), q: "q".into(), ok, error: (!ok).then(|| "timed out".into()), page: vec!["g".into()], pool: vec![], engine: serde_json::json!({}), ms: 0 };
        let (text, a) = measure(&[one("b1", true), one("b2", true)], &cases, "s", 10).unwrap();
        assert_eq!((text.lines().count(), a.cases, a.cov), (2, 2, 1.0));
        let e = measure(&[one("b1", true), one("b2", false)], &cases, "s", 10).unwrap_err();
        assert!(e.contains("1 of 2 cases failed (b2)"), "{e}");
    }

    #[test]
    fn a_frozen_home_is_checked_against_its_manifest() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("oracle.db"), b"store").unwrap();
        std::fs::write(d.path().join("vectors.db"), b"vectors").unwrap();
        let sha = |b: &[u8]| { use sha2::Digest; hex::encode(sha2::Sha256::digest(b)) };
        let m = serde_json::json!({"cut_at": "2026-11-08T08:13:15Z", "store": {"observations": 2}, "vectors": {"windows": 3, "meta": {"model": "m"}},
            "files": {"oracle.db": {"sha256": sha(b"store"), "bytes": 5}, "vectors.db": {"sha256": sha(b"vectors"), "bytes": 7}}});
        std::fs::write(d.path().join("MANIFEST.json"), m.to_string()).unwrap();
        let s = snapshot_of(d.path()).unwrap();
        assert!(s.verified && s.snapshot_bytes == 12 && s.records == Some(2) && s.vectors == Some(3));
        assert_eq!(s.snapshot_id, sha(m.to_string().as_bytes())[..12]);
        std::fs::write(d.path().join("vectors.db"), b"changed").unwrap();
        let s = snapshot_of(d.path()).unwrap();
        assert!(!s.verified && s.mismatched == ["vectors.db"]);
        assert!(snapshot_of(&d.path().join("nowhere")).unwrap_err().contains("freeze-store.sh"));
    }

    #[test]
    fn the_scored_file_is_written_whole_and_reads_as_frozen() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("recall-quality.jsonl");
        let mut a = aggregate("gold100-single.jsonl", 10, &[score(&["g".into()], &["g".into()], 10)]);
        a.server_commit = Some("184bd05ea9c7aaaa+dirty".into());
        a.snapshot_id = Some("184bd05ea9c7".into());
        write_atomic(&p, &format!("{}\n", serde_json::json!({"_agg": a}))).unwrap();
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1, "no temporary file left behind");
        let v = health(&p, "184bd05ea9c7aaaa");
        assert_eq!(v["state"], "measured", "{v}");
        assert!(v["line"].as_str().unwrap().contains("frozen 184bd05ea9c7"), "{v}");
    }
}
