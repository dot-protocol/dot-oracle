//! Noor, 26 Nov 2026: a round's canonical record lives in its home room and the topic
//! rooms carry short pointers tagged ref:<canonical id>. A recall that finds a pointer must bring the canonical record
//! with it, right under the pointer, saying which pointer reached it.
use ed25519_dalek::SigningKey;
use oracle_proto::{pubkey_hex, Envelope, KeyAction, KeyEvent, Kind};
use oracle_server::store::{Principal, Ranker, Scope, Store};

const NOW: i64 = 1_790_000_000_000;
fn sk(n: u8) -> SigningKey { SigningKey::from_bytes(&[n; 32]) }
fn oracle(dir: &std::path::Path) -> Store {
    let s = Store::open(dir.join("oracle.db").to_str().unwrap()).unwrap();
    s.init_owner("blaze", &pubkey_hex(&sk(1)), NOW - 1000).unwrap();
    s.apply_key_event(&KeyEvent::sign(&sk(1), "blaze", KeyAction::Add, "noor", &pubkey_hex(&sk(2)), NOW - 1000), NOW - 1000).unwrap();
    s
}
fn say(s: &Store, room: &str, text: &str, tags: Vec<String>, at: i64) -> String {
    let env = Envelope::sign(&sk(2), room, "noor", Kind::Say, text, None, tags, at);
    s.write(&Principal { handle: "noor".into(), scope: Scope::Write }, &env, at).unwrap().id
}

#[test]
fn a_pointer_brings_its_canonical_record_under_it() {
    let dir = tempfile::tempdir().unwrap();
    let s = oracle(dir.path());
    let canon = say(&s, "culture", "Round twenty two of the council: the whole transcript and its findings", vec!["series:council-of-minds".into()], NOW);
    let ptr = say(&s, "cryptography", "Lattice trapdoor pointer: see the council round", vec![format!("ref:{canon}")], NOW + 1);
    let (mut hits, _) = s.search_ranked("lattice trapdoor", None, None, 10, None, Ranker::Rrf).unwrap();
    assert!(hits.iter().all(|h| h.obs.id != canon), "keyword search alone does not reach the canonical record");
    s.follow_refs(&mut hits, false, 10).unwrap();
    let p = hits.iter().position(|h| h.obs.id == ptr).expect("the pointer is a hit");
    let c = hits.get(p + 1).expect("something follows the pointer");
    assert_eq!(c.obs.id, canon, "the canonical record comes right under its pointer");
    assert_eq!(c.reached_via.as_deref(), Some(ptr.as_str()));
    // Twice is the same answer: a record already present is not added again.
    let n = hits.len();
    s.follow_refs(&mut hits, false, 10).unwrap();
    assert_eq!(hits.len(), n);
}

#[test]
fn urls_and_missing_ids_are_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let s = oracle(dir.path());
    say(&s, "physics", "Gauge pointer to a web page and to a record that does not exist",
        vec!["ref:https://example.org/x".into(), "ref:OBS-nowhere-20000101-000000000000".into()], NOW);
    let (mut hits, _) = s.search_ranked("gauge pointer", None, None, 10, None, Ranker::Rrf).unwrap();
    let n = hits.len();
    s.follow_refs(&mut hits, false, 10).unwrap();
    assert_eq!(hits.len(), n);
}
