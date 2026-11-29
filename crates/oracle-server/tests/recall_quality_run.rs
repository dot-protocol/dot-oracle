//! The frozen run's asking (src/recall_quality.rs `ask`): each case is asked as `GET /search?q=&limit=k` asks it, on a
//! real store of signed records, and a page is exactly what that search returns.

use ed25519_dalek::SigningKey;
use oracle_proto::{pubkey_hex, Envelope, KeyAction, KeyEvent, Kind};
use oracle_server::recall_quality::{ask, read_set, score};
use oracle_server::semantic::{normalise, Embedder, Semantic};
use oracle_server::store::{Principal, Ranker, Scope, Store, Tuning};

fn sk(n: u8) -> SigningKey {
    SigningKey::from_bytes(&[n; 32])
}

/// Words hashed into 16 buckets; a query vector takes longer than the search's own 2.5 s budget allows, as on a loaded
/// machine (8 Nov 2026: 7 of 65 gold queries fell to words alone while another process held five cores).
struct Slow;
impl Embedder for Slow {
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        Ok(texts
            .iter()
            .map(|t| {
                let mut v = vec![0f32; 16];
                for w in t.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| w.len() > 2) {
                    v[w.bytes().fold(7usize, |h, b| h.wrapping_mul(31).wrapping_add(b as usize)) % 16] += 1.0;
                }
                normalise(v)
            })
            .collect())
    }
    fn model(&self) -> &str {
        "slow-toy"
    }
    fn embed_query(&self, text: &str, budget: std::time::Duration) -> Result<Vec<f32>, String> {
        if budget < std::time::Duration::from_secs(3) {
            return Err("timed out".into());
        }
        Ok(self.embed(&[text.to_string()])?.remove(0))
    }
}

fn store_of(dir: &std::path::Path) -> (Store, Vec<String>) {
    let store = Store::open(dir.join("oracle.db").to_str().unwrap()).unwrap();
    let t0 = 1_780_000_000_000;
    store.init_owner("owner", &pubkey_hex(&sk(1)), t0).unwrap();
    store.apply_key_event(&KeyEvent::sign(&sk(1), "owner", KeyAction::Add, "ana", &pubkey_hex(&sk(2)), t0), t0).unwrap();
    let texts = [
        "the relay falls back to websockets when the direct path fails",
        "hole punching through NAT gives a direct path between two peers",
        "lunch is at noon on fridays",
        "the relay and the direct path are both QUIC",
    ];
    let mut ids = Vec::new();
    for (i, t) in texts.iter().enumerate() {
        let at = t0 + 60_000 * (i as i64 + 1);
        let env = Envelope::sign(&sk(2), "net", "ana", Kind::Say, t, None, vec![], at);
        ids.push(store.write(&Principal { handle: "ana".into(), scope: Scope::Write }, &env, at).unwrap().id);
    }
    (store, ids)
}

#[test]
fn a_case_is_asked_as_search_asks_it() {
    let dir = tempfile::tempdir().unwrap();
    let (store, ids) = store_of(dir.path());
    let set = format!("{}\n{}\n", serde_json::json!({"q": "direct path relay", "expect": [ids[3]], "code": "n1"}),
        serde_json::json!({"q": "nothing matches xyzzy", "expect": [ids[2]], "code": "n2"}));
    let cases = read_set(&set).unwrap();
    let asked = ask(&store, None, &cases, 2, 10, Tuning::DEFAULT);
    assert_eq!(asked.len(), 2);
    let direct: Vec<String> = store.search_in("direct path relay", None, None, 2, None, Ranker::Rrf, false).unwrap().0.iter().map(|h| h.obs.id.clone()).collect();
    assert_eq!(asked[0].page, direct, "the page is the search's own page");
    assert!(asked[0].ok && asked[0].page.len() == 2 && asked[0].pool.len() == 3, "{:?}", asked[0]);
    assert!(asked[0].pool.contains(&ids[3]), "the need is in the pool");
    assert_eq!(asked[0].engine["params"]["tuning"]["approved"], "lead");
    assert!(asked[1].ok && asked[1].page.is_empty(), "no words match: an empty page, not a failure");
    assert_eq!(score(&asked[1].page, &cases[1].expect, 2).cov, 0.0);
}

#[test]
fn a_slow_query_vector_is_waited_for_not_scored_as_words_only() {
    let dir = tempfile::tempdir().unwrap();
    let (store, ids) = store_of(dir.path());
    let sem = Semantic::open(dir.path().join("vec.db").to_str().unwrap(), Box::new(Slow)).unwrap();
    assert_eq!(sem.index_pass(dir.path().join("oracle.db").to_str().unwrap(), 100).unwrap(), ids.len());
    let q = "direct path relay";
    let (_, said) = store.search_in(q, None, None, 2, Some(&sem), Ranker::Rrf, false).unwrap();
    assert!(said.contains("meaning search unavailable"), "the search's own budget misses the slow vector: {said}");
    let cases = read_set(&format!("{}\n", serde_json::json!({"q": "relay direct path", "expect": [ids[3]], "code": "n1"}))).unwrap();
    let asked = ask(&store, Some(&sem), &cases, 2, 10, Tuning::DEFAULT);
    assert!(asked[0].ok, "{:?}", asked[0]);
    assert!(asked[0].engine["params"]["line"].as_str().unwrap().starts_with("hybrid"), "{}", asked[0].engine);
}

#[test]
fn the_lexical_rescore_only_reorders_the_pool_and_lifts_the_record_holding_the_query() {
    let dir = tempfile::tempdir().unwrap();
    let (store, ids) = store_of(dir.path());
    let q = "relay fallback websockets";
    let off: Vec<String> = store.search_in(q, None, None, 10, None, Ranker::Rrf, false).unwrap().0.iter().map(|h| h.obs.id.clone()).collect();
    for mode in ["lexical", "lexical-nos"] {
        oracle_server::store::SEARCH_TUNING.with(|t| *t.borrow_mut() = Tuning::DEFAULT.with_rescore(Some(mode)));
        let (hits, said) = store.search_in(q, None, None, 10, None, Ranker::Rrf, false).unwrap();
        oracle_server::store::SEARCH_TUNING.with(|t| *t.borrow_mut() = Tuning::DEFAULT);
        let on: Vec<String> = hits.iter().map(|h| h.obs.id.clone()).collect();
        assert!(said.contains(&format!("rescored {mode}")), "{said}");
        let (mut a, mut b) = (on.clone(), off.clone());
        a.sort();
        b.sort();
        assert_eq!(a, b, "{mode}: the same candidates, only their order may change");
        assert_eq!(on.first(), Some(&ids[0]), "{mode}: the record holding every word of the query leads");
    }
    let (_, said) = store.search_in(q, None, None, 10, None, Ranker::Rrf, false).unwrap();
    assert!(!said.contains("rescored"), "off by default: {said}");
}
