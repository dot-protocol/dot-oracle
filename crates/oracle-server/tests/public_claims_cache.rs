//! The public room's one shared claims fold, kept until a claim record changes (claims.rs `FoldCache`; Gilfoyle's load
//! report, 22 Nov 2026: the quarantine folded every claim of every room on every anonymous request). The kept fold must
//! never change what a stranger sees: a claim write, a room move or a legacy repair folds again, a revocation needs no
//! fold and still changes the held set, and many requests at once fold once.
use oracle_proto::{pubkey_hex, Envelope, Kind};
use oracle_server::claims::FoldCache;
use oracle_server::http::{router, App};
use oracle_server::store::{LegacyRow, Principal, Scope, Store};
use serde_json::{json, Value};
use std::sync::Arc;

const BAD: &str = "p-0000000000000bad";

fn sk(n: u8) -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&[n; 32])
}

struct Srv {
    base: String,
    store: Arc<Store>,
    cache: Arc<FoldCache>,
}

fn serve(store: Store, rooms: &str) -> Srv {
    let mut app = App::new(store);
    app.public_rooms = Arc::new(oracle_server::public::parse_rooms(rooms));
    let (store, cache) = (app.store.clone(), app.claims.clone());
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(async move {
            axum::serve(tokio::net::TcpListener::from_std(listener).unwrap(), router(app)).await.unwrap();
        })
    });
    Srv { base, store, cache }
}

fn owned() -> Store {
    let s = Store::memory().unwrap();
    s.init_owner("blaze", &pubkey_hex(&sk(1)), 1).unwrap();
    s
}

/// A public seat, not yet revoked.
fn seat(s: &Store) {
    s.with_conn(|c| {
        c.execute("INSERT INTO public_seats (handle, pubkey, name, created_ms) VALUES (?1, 'aa', 'probe', 1)", [BAD])?;
        Ok(())
    })
    .unwrap();
}

impl Srv {
    fn room(&self, room: &str) -> Value {
        let r = ureq::get(&format!("{}/public/room/{room}", self.base)).call().unwrap();
        assert_eq!(r.status(), 200);
        r.into_json().unwrap()
    }
    fn statements(&self, room: &str) -> Vec<String> {
        let mut x: Vec<String> = self.room(room)["claims"].as_array().unwrap().iter().filter_map(|c| c["statement"].as_str().map(str::to_owned)).collect();
        x.sort();
        x
    }
    fn put(&self, room: &str, tags: &[&str], cargo: Option<Value>, at: i64) {
        let env = Envelope::sign(&sk(1), room, "blaze", Kind::Say, "a record", cargo.map(|c| c.to_string()), tags.iter().map(|t| t.to_string()).collect(), at);
        self.store.write(&Principal { handle: "blaze".into(), scope: Scope::Write }, &env, at).unwrap();
    }
}

fn legacy(id: &str, room: &str, author: &str, tag: &str, cargo: Value, at: i64) -> LegacyRow {
    serde_json::from_value(json!({"id": id, "channel": room, "author": author, "content": format!("{tag} {id}"),
        "cargo": cargo.to_string(), "tags": [tag], "created_ms": at, "source": {"id": id}})).unwrap()
}

fn mint(statement: &str) -> Value {
    json!({"statement": statement, "type": "external", "status": "open"})
}

#[test]
fn two_requests_with_no_claim_write_between_fold_once_and_a_claim_write_folds_again() {
    let s = serve(owned(), "eth");
    let t = oracle_server::http::now_ms();
    s.put("eth", &["claim:mint"], Some(mint("The first claim.")), t);
    let first = s.room("eth");
    let again = s.room("eth");
    assert_eq!(s.cache.folds(), 1, "two requests, nothing written between: one fold");
    assert_eq!(first["claims"], again["claims"]);
    // What the route shows is exactly the uncached fold of the room, byte for byte.
    let direct: Vec<Value> = oracle_server::claims::read(&s.store, Some("eth"), None, None).unwrap().claims.iter().map(|c| serde_json::to_value(c).unwrap()).collect();
    assert_eq!(serde_json::to_string(&first["claims"]).unwrap(), serde_json::to_string(&direct).unwrap());
    // A write that is not a claim moves the log's newest seq and not the fold.
    s.put("eth", &[], None, t + 1);
    s.put("axxis", &["claim:check"], None, t + 2);
    s.room("eth");
    assert_eq!(s.cache.folds(), 1, "a write that no claim reads must not fold again");
    // A claim write folds again, and the next request shows it.
    let cid = oracle_server::claims::cid_of("The first claim.");
    s.put("eth", &["claim:status"], Some(json!({"cid": &cid[..12], "status": "verified"})), t + 3);
    let after = s.room("eth");
    assert_eq!(s.cache.folds(), 2);
    assert_eq!(after["claims"][0]["status"], "verified", "{after}");
    s.put("eth", &["claim:mint"], Some(mint("A second claim.")), t + 4);
    assert_eq!(s.statements("eth"), vec!["A second claim.", "The first claim."]);
    assert_eq!(s.cache.folds(), 3);
}

#[test]
fn revoking_a_seat_between_two_requests_changes_the_held_set_with_no_claim_written() {
    let store = owned();
    seat(&store);
    let t = oracle_server::http::now_ms() - 60_000;
    let moved = oracle_server::claims::cid_of("A healthy claim the probe moved.");
    store.import_legacy(&[
        legacy("OBS-eth-c1", "eth", "blaze", "claim:mint", mint("A healthy claim nobody else touched."), t),
        legacy("OBS-eth-c2", "eth", "blaze", "claim:mint", mint("A healthy claim the probe moved."), t + 1),
        legacy("OBS-eth-c3", "eth", BAD, "claim:mint", mint("The probe's own claim."), t + 2),
        legacy("OBS-eth-c4", "eth", BAD, "claim:status", json!({"cid": &moved[..12], "status": "verified"}), t + 3),
    ]).unwrap();
    let s = serve(store, "eth");
    assert_eq!(s.statements("eth").len(), 3, "nobody revoked: every claim is public");
    assert!(s.store.revoke_public(BAD, t + 10).unwrap());
    assert_eq!(s.statements("eth"), vec!["A healthy claim nobody else touched."], "the held set is of the revoked set now");
    assert_eq!(s.cache.folds(), 1, "a revocation writes no claim record: the kept fold is held against the new revoked set");
}

#[test]
fn many_requests_at_once_fold_once() {
    let dir = std::env::temp_dir().join(format!("oracle-claims-cache-{}", oracle_proto::random_hex(6)));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(dir.join("oracle.db").to_str().unwrap()).unwrap();
    let t = 1_790_000_000_000i64;
    let rows: Vec<LegacyRow> = (0..400).map(|i| legacy(&format!("OBS-eth-m{i:04}"), "eth", "rocky", "claim:mint", mint(&format!("Claim number {i}.")), t + i)).collect();
    store.import_legacy(&rows).unwrap();
    let store = Arc::new(store);
    let cache = Arc::new(FoldCache::default());
    let at_once = |n: usize| -> Vec<Arc<oracle_server::claims::Claims>> {
        let gate = Arc::new(std::sync::Barrier::new(n));
        let threads: Vec<_> = (0..n)
            .map(|_| {
                let (store, cache, gate) = (store.clone(), cache.clone(), gate.clone());
                std::thread::spawn(move || {
                    gate.wait();
                    cache.all(&store).unwrap()
                })
            })
            .collect();
        threads.into_iter().map(|h| h.join().unwrap()).collect()
    };
    let got = at_once(12);
    assert_eq!(cache.folds(), 1, "twelve at once: one fold");
    assert!(got.iter().all(|g| Arc::ptr_eq(g, &got[0]) && g.claims.len() == 400));
    store.import_legacy(&[legacy("OBS-eth-m9999", "eth", "rocky", "claim:mint", mint("One more."), t + 9_999)]).unwrap();
    let got = at_once(12);
    assert_eq!(cache.folds(), 2, "one claim written, twelve at once: one more fold");
    assert!(got.iter().all(|g| g.claims.len() == 401));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_room_move_or_a_legacy_repair_rewrites_a_claim_in_place_and_folds_again() {
    let store = owned();
    let t = oracle_server::http::now_ms() - 60_000;
    store.import_legacy(&[legacy("OBS-old-c1", "old-eth", "rocky", "claim:mint", mint("A claim from the old room."), t)]).unwrap();
    let s = serve(store, "eth");
    assert!(s.statements("eth").is_empty());
    assert_eq!(s.cache.folds(), 1);
    // Moving an unsigned room rewrites `channel` on the same records: no tag changes, and the claim's room does.
    let report = s.store.move_room("old-eth", "eth", false, "blaze", t + 5).unwrap();
    assert_eq!(report.outcome, "moved", "{report:?}");
    assert_eq!(s.statements("eth"), vec!["A claim from the old room."]);
    assert_eq!(s.cache.folds(), 2);
    // A source-backed repair of an imported record rewrites its cargo in place, under the same tags.
    let mut fixed = legacy("OBS-old-c1", "eth", "rocky", "claim:mint", mint("A claim from the old room, repaired."), t);
    fixed.repair_legacy = true;
    s.store.import_legacy(&[fixed]).unwrap();
    assert_eq!(s.statements("eth"), vec!["A claim from the old room, repaired."]);
    assert_eq!(s.cache.folds(), 3);
}
