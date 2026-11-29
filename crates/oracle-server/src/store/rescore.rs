//! The lexical re-score over the first `RESCORE_POOL` search candidates, off unless the query asks (`rescore=`).
//!
//! Owns: reordering an already ranked pool. Never: adds or drops a candidate. Doc: tools/use-bench/RECALL-QUALITY.md.
// store/rescore.rs: the lexical re-score over the candidate pool (plan.oracle.search, Lens, 8 Nov 2026).
//
// Why: on the frozen gold set Oracle finds the needed record and buries it two or three lines down
// (tools/use-bench/RECALL-QUALITY.md: 33 of 58 found needs sit below rank 1). This stage re-reads the first
// RESCORE_POOL candidates, after every other stage and before the page is cut, and orders them by how much of the query
// each one holds: the share of the query's content words (held), how close together they stand (proximity) and whether
// they are in the record's first line (field). Relevance is quantised into BANDS; inside a band a seat's
// S(h) = 4C + 2A + G orders (R is left out, records carry no valid-time field), then the
// fused order. S never crosses a band: a probe of the 65 gold needs on 8 Nov found the gold record's evidence class lower
// than a hit above it in 47 pairs and higher in 2, so S is a tie-break, never a sort key.
//
// What stays: exact-id aliases and the graph's named leads are pinned at the front; the fused first keeps its place
// unless a candidate holds the query better by LEAD_MARGIN (the rank-1 guard inside the engine; the gauge's own guard is
// `oracle recall-quality --guard`). Off by default: `rescore=lexical` (with S) or `rescore=lexical-nos` (without).
use super::*;

/// How many candidates the re-score reads, whatever the page: a pool of 50 covered every re-rankable need as measured,
/// 100 leaves room (RECALL-QUALITY.md "The regression set").
pub const RESCORE_POOL: usize = 100;
/// Relevance in [0, 1] cut into this many bands; S orders only inside one.
const BANDS: f64 = 5.0;
/// How much better than the fused first a candidate must hold the query to take rank 1 from it (one band).
const LEAD_MARGIN: f64 = 0.2;

/// Which re-score a search runs (`rescore=` on `/search`, `--rescore` on `oracle recall-quality`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rescore {
    Off,
    /// Bands of lexical relevance; S, then the fused order, inside a band.
    Lexical,
    /// The same without S: the control that says what S adds.
    LexicalNoS,
}
impl Rescore {
    pub fn parse(s: Option<&str>) -> Rescore {
        match s {
            Some("lexical") => Rescore::Lexical,
            Some("lexical-nos") => Rescore::LexicalNoS,
            _ => Rescore::Off,
        }
    }
    pub fn name(self) -> Option<&'static str> {
        match self {
            Rescore::Off => None,
            Rescore::Lexical => Some("lexical"),
            Rescore::LexicalNoS => Some("lexical-nos"),
        }
    }
}

fn tokens(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric()).filter(|w| w.chars().count() >= 3).map(str::to_lowercase).collect()
}

/// A token holds a query word when it starts with the word's first five letters ("punching" holds "punch").
fn holds(token: &str, word: &str) -> bool {
    let stem: String = word.chars().take(5).collect();
    token.starts_with(&stem)
}

/// Lexical relevance of a record to the query's content words, in [0, 1]: 0.6 held + 0.25 proximity + 0.15 field.
pub fn relevance(content: &str, words: &[String]) -> f64 {
    if words.is_empty() {
        return 0.0;
    }
    let toks = tokens(content);
    let at: Vec<Vec<usize>> = words.iter().map(|w| toks.iter().enumerate().filter(|(_, t)| holds(t, w)).map(|(i, _)| i).collect()).collect();
    let present: Vec<usize> = (0..words.len()).filter(|&i| !at[i].is_empty()).collect();
    let held = present.len() as f64 / words.len() as f64;
    let prox = if words.len() == 1 {
        held
    } else if present.len() < 2 {
        0.0
    } else {
        // The shortest stretch of tokens that holds every present word once: the classic minimum window.
        let mut ev: Vec<(usize, usize)> = present.iter().flat_map(|&w| at[w].iter().map(move |&p| (p, w))).collect();
        ev.sort_unstable();
        let mut count = std::collections::HashMap::<usize, usize>::new();
        let (mut lo, mut best) = (0, usize::MAX);
        for hi in 0..ev.len() {
            *count.entry(ev[hi].1).or_default() += 1;
            while count.len() == present.len() {
                best = best.min(ev[hi].0 - ev[lo].0 + 1);
                let e = count.get_mut(&ev[lo].1).expect("counted");
                *e -= 1;
                if *e == 0 {
                    count.remove(&ev[lo].1);
                }
                lo += 1;
            }
        }
        (present.len() as f64 / best as f64).min(1.0)
    };
    let first: Vec<String> = tokens(content.lines().next().unwrap_or("").chars().take(200).collect::<String>().as_str());
    let field = words.iter().filter(|w| first.iter().any(|t| holds(t, w))).count() as f64 / words.len() as f64;
    0.6 * held + 0.25 * prox + 0.15 * field
}

/// S(h) = 4C + 2A + G for one record: C its evidence class from its standing (record or synthesis 0, guess 1, verified 2,
/// a claim proven 3; superseded and withdrawn 0), A approved in the cortex, G a person's go on it.
fn s_of(c: &Connection, obs: &Observation, seq: i64, approved: bool) -> i64 {
    let synthetic = is_synthetic(&obs.channel, &obs.id, &obs.tags);
    let class = class_of(obs, synthetic);
    let owner_go = crate::standing::owner_go(c, seq).unwrap_or(None);
    let claim_status = if class == "claim" { crate::standing::claim_status(c, seq).unwrap_or(None) } else { None };
    let author_kind = author_kind_on(c, &obs.author);
    let st = crate::standing::of(&crate::standing::Facts {
        author: &obs.author, author_kind, signed: obs.envelope == 2, class, kind: &obs.kind, tags: &obs.tags, content: &obs.content,
        claim_status: claim_status.as_deref(), approved, owner_go: owner_go.as_deref(), superseded_by: None, archived_by: None,
    });
    let cls = match st.class {
        "verified" if claim_status.as_deref() == Some("proven") => 3,
        "verified" => 2,
        "guess" => 1,
        _ => 0,
    };
    4 * cls + 2 * approved as i64 + owner_go.is_some() as i64
}

/// Re-order `ranked[pinned..pinned+RESCORE_POOL]` by lexical relevance bands (and S inside a band with `Lexical`).
/// Returns how many candidates changed place.
pub(super) fn rescore(c: &Connection, ranked: &mut [(i64, f64)], words: &[String], pinned: usize, approved: &std::collections::BTreeSet<String>, mode: Rescore) -> Result<usize> {
    if mode == Rescore::Off || words.is_empty() || ranked.len() <= pinned + 1 {
        return Ok(0);
    }
    let end = (pinned + RESCORE_POOL).min(ranked.len());
    let mut rows: Vec<(usize, (i64, f64), f64, i64)> = Vec::with_capacity(end - pinned);
    for (i, r) in ranked[pinned..end].iter().enumerate() {
        let Some(obs) = Store::load(c, "WHERE o.seq=?1", &[&r.0])?.into_iter().next() else {
            rows.push((i, *r, 0.0, 0));
            continue;
        };
        let rel = relevance(&obs.content, words);
        let s = if mode == Rescore::Lexical { s_of(c, &obs, r.0, approved.contains(&obs.id)) } else { 0 };
        rows.push((i, *r, rel, s));
    }
    let band = |rel: f64| (rel * BANDS).floor().min(BANDS - 1.0) as i64;
    let first_rel = rows[0].2;
    rows.sort_by(|a, b| band(b.2).cmp(&band(a.2)).then(b.3.cmp(&a.3)).then(a.0.cmp(&b.0)));
    // The rank-1 guard: the fused first stays first unless the new first holds the query better by LEAD_MARGIN.
    if rows[0].0 != 0 && rows[0].2 < first_rel + LEAD_MARGIN {
        let at = rows.iter().position(|r| r.0 == 0).expect("the fused first is in the pool");
        let r = rows.remove(at);
        rows.insert(0, r);
    }
    let moved = rows.iter().enumerate().filter(|(i, r)| *i != r.0).count();
    for (i, r) in rows.into_iter().enumerate() {
        ranked[pinned + i] = r.1;
    }
    Ok(moved)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(q: &str) -> Vec<String> {
        content_words(q)
    }

    #[test]
    fn a_record_holding_every_word_close_together_and_in_its_first_line_ranks_highest() {
        let q = w("iroh hole punch relay");
        let all_close = relevance("iroh hole punching with relay fallback\nmore text", &q);
        let all_far = relevance(&format!("iroh {} hole {} punch {} relay", "filler ".repeat(40), "filler ".repeat(40), "filler ".repeat(40)), &q);
        let half = relevance("iroh relay notes", &q);
        let none = relevance("lunch at noon", &q);
        assert!(all_close > all_far && all_far > half && half > none, "{all_close} {all_far} {half} {none}");
        assert!((0.0..=1.0).contains(&all_close) && none == 0.0);
        assert_eq!(relevance("iroh hole punching relay", &q), 1.0, "every word, adjacent, in the first line");
    }

    #[test]
    fn stems_hold_and_short_words_need_a_prefix() {
        assert!(holds("punching", "punch") && holds("relays", "relay") && !holds("prelay", "relay"));
    }
}
