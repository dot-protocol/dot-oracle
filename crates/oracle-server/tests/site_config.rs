//! What an operator sets for one Oracle lives in its home (`<home>/site.json`, docs/running.md "Site settings"), never in
//! the code: the thread roots a digest uses when a caller names none, the seats whose annotations may address a message,
//! the machine seats whose state is live, the room of the owner's queue and the scoreboard's probe text. A fresh home sets
//! none of them, and then a digest's roots are the registry's owner, and an Oracle with no single owner refuses rather
//! than answering an empty digest.
use ed25519_dalek::SigningKey;
use oracle_proto::{pubkey_hex, Envelope, KeyAction, KeyEvent, Kind};
use oracle_server::http::{router, App};
use oracle_server::store::{Principal, Scope, Store};
use serde_json::Value;
use std::path::{Path, PathBuf};

fn sk(n: u8) -> SigningKey {
    SigningKey::from_bytes(&[n; 32])
}

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("oracle-site-{tag}-{}-{}", std::process::id(), oracle_proto::random_hex(4)));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// An Oracle in `dir` with owner `stranger` (key 1) and seats `agent` (2) and `sam` (3); a root by each in #r.
fn oracle(dir: &Path, owner: bool) -> (Store, String) {
    let s = Store::open(dir.join("oracle.db").to_str().unwrap()).unwrap();
    let now = oracle_server::http::now_ms();
    if owner {
        s.init_owner("stranger", &pubkey_hex(&sk(1)), now - 10_000).unwrap();
        for (h, k) in [("agent", 2), ("sam", 3)] {
            s.apply_key_event(&KeyEvent::sign(&sk(1), "stranger", KeyAction::Add, h, &pubkey_hex(&sk(k)), now - 9_000), now - 9_000).unwrap();
        }
        for (h, k, text) in [("stranger", 1, "what ships first?"), ("sam", 3, "the schema is ready for review")] {
            let e = Envelope::sign(&sk(k), "r", h, Kind::Say, text, None, vec![], now - 5_000);
            s.write(&Principal { handle: h.into(), scope: Scope::Write }, &e, now - 5_000).unwrap();
        }
    }
    let token = if owner { s.mint_token("agent", Scope::Write, "test", now).unwrap() } else { String::new() };
    (s, token)
}

fn serve(s: Store) -> String {
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    let url = format!("http://{}", socket.local_addr().unwrap());
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(async move {
            let l = tokio::net::TcpListener::from_std(socket).unwrap();
            axum::serve(l, router(App::new(s))).await.unwrap();
        });
    });
    url
}

fn get(url: &str, token: &str) -> (u16, Value) {
    let r = ureq::get(url).set("Authorization", &format!("Bearer {token}")).call();
    match r {
        Ok(r) => (r.status(), r.into_json().unwrap_or(Value::Null)),
        Err(ureq::Error::Status(c, r)) => (c, r.into_json().unwrap_or(Value::Null)),
        Err(e) => panic!("{e}"),
    }
}

fn roots_of(digest: &Value) -> Vec<String> {
    let mut r: Vec<String> = digest["roots"].as_array().cloned().unwrap_or_default().iter().filter_map(|v| v.as_str().map(str::to_owned)).collect();
    r.sort();
    r
}

#[test]
fn a_digest_with_no_roots_takes_the_registry_owner_on_a_fresh_home() {
    let dir = scratch("fresh");
    let (s, token) = oracle(&dir, true);
    let url = serve(s);
    let (code, d) = get(&format!("{url}/threads?view=digest&channel=r"), &token);
    assert_eq!(code, 200, "{d}");
    assert_eq!(roots_of(&d), vec!["stranger".to_string()], "{d}");
    // The explicit list still wins.
    let (_, d) = get(&format!("{url}/threads?view=digest&channel=r&roots=stranger,sam"), &token);
    assert_eq!(roots_of(&d), vec!["sam".to_string(), "stranger".to_string()], "{d}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_site_file_sets_the_default_roots_and_the_operator_lists() {
    let dir = scratch("site");
    std::fs::write(dir.join("site.json"), r#"{"schema": "oracle-site/1", "thread_roots": ["stranger", "sam"], "observer_seats": ["watcher"],
        "machine_seats": ["meter"], "queue_room": "ops", "scoreboard_probe": "a probe of our own"}"#).unwrap();
    let (s, token) = oracle(&dir, true);
    let site = oracle_server::site::current();
    assert_eq!((site.observer_seats.clone(), site.machine_seats.clone(), site.queue_room.clone()),
        (vec!["watcher".to_string()], vec!["meter".to_string()], Some("ops".to_string())));
    assert_eq!(oracle_server::scoreboard::probe_text(), "a probe of our own");
    let url = serve(s);
    let (code, d) = get(&format!("{url}/threads?view=digest&channel=r"), &token);
    assert_eq!(code, 200, "{d}");
    assert_eq!(roots_of(&d), vec!["sam".to_string(), "stranger".to_string()], "{d}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_site_file_with_an_unknown_field_is_refused_when_the_store_opens() {
    let dir = scratch("typo");
    std::fs::write(dir.join("site.json"), r#"{"schema": "oracle-site/1", "thread_root": ["sam"]}"#).unwrap();
    let e = Store::open(dir.join("oracle.db").to_str().unwrap()).err().expect("a typo in site.json must not be ignored");
    assert!(e.to_string().contains("site.json"), "{e}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn with_no_owner_and_no_roots_the_default_is_an_error_not_an_empty_list() {
    let s = Store::memory().unwrap();
    let e = oracle_server::site::default_thread_roots(&s).expect_err("no owner and no site roots must be an error");
    assert!(e.to_string().contains("owner"), "{e}");
}
