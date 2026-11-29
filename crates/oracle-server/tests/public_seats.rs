//! Public seats and limits (publicseats.rs; plan.oracle.public-oracle S1 + S2). A stranger mints a seat with a key they
//! hold, over HTTP, and writes in the public write rooms only, within the limits; the feature is dark until the owner names
//! the rooms. A real server on a loopback port, real signed writes.

use ed25519_dalek::{Signer, SigningKey};
use oracle_proto::{pubkey_hex, Envelope, KeyAction, KeyEvent, Kind};
use oracle_server::http::{router, App};
use oracle_server::publicseats::{challenge_message, Limits};
use oracle_server::store::{PublicConfig, Store};
use serde_json::{json, Value};
use std::sync::Arc;

fn sk(n: u8) -> SigningKey {
    SigningKey::from_bytes(&[n; 32])
}

struct Srv {
    base: String,
    store: Arc<Store>,
}

fn start(rooms: &[&str], limits: Limits) -> Srv {
    start_with(rooms, limits, false)
}

/// As start, and the same rooms are also the public read rooms (/public/*).
fn start_with(rooms: &[&str], limits: Limits, public_read: bool) -> Srv {
    let store = Store::memory().unwrap();
    store.init_owner("blaze", &pubkey_hex(&sk(1)), 1).unwrap();
    store.apply_key_event(&KeyEvent::sign(&sk(1), "blaze", KeyAction::Add, "rocky", &pubkey_hex(&sk(2)), 2), 2).unwrap();
    store.set_public_config(PublicConfig { write_rooms: rooms.iter().map(|r| r.to_string()).collect(), limits });
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let mut app = App::new(store);
    app.self_url = base.clone();
    if public_read {
        app.public_rooms = Arc::new(oracle_server::public::parse_rooms(&rooms.join(",")));
    }
    let store = app.store.clone();
    let served = app.clone();
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(async move {
            let l = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(l, router(served)).await.unwrap();
        })
    });
    Srv { base, store }
}

fn call(req: ureq::Request, body: Option<Value>) -> (u16, Value, Option<String>) {
    let r = match body {
        Some(b) => req.send_json(b),
        None => req.call(),
    };
    match r {
        Ok(r) => { let ra = r.header("retry-after").map(str::to_string); (r.status(), r.into_json().unwrap_or(json!({})), ra) }
        Err(ureq::Error::Status(c, r)) => { let ra = r.header("retry-after").map(str::to_string); (c, r.into_json().unwrap_or(json!({})), ra) }
        Err(e) => panic!("{e}"),
    }
}

impl Srv {
    fn challenge(&self) -> (u16, Value) {
        let (c, v, _) = call(ureq::get(&format!("{}/public/register/challenge", self.base)), None);
        (c, v)
    }
    fn register_with(&self, key: &SigningKey, name: &str, ip: &str, tamper: bool) -> (u16, Value, Option<String>) {
        let (_, ch) = self.challenge();
        let nonce = ch["nonce"].as_str().unwrap_or("").to_string();
        let pk = pubkey_hex(key);
        let mut msg = challenge_message(&nonce, &pk);
        if tamper {
            msg.push(b'!');
        }
        let sig = hex(&key.sign(&msg).to_bytes());
        call(ureq::post(&format!("{}/public/register", self.base)).set("X-Forwarded-For", ip),
             Some(json!({"pubkey": pk, "nonce": nonce, "signature": sig, "name": name})))
    }
    fn register(&self, key: &SigningKey, name: &str) -> (String, String) {
        let (code, v, _) = self.register_with(key, name, "198.51.100.1", false);
        assert_eq!(code, 201, "{v}");
        (v["seat"].as_str().unwrap().to_string(), v["token"].as_str().unwrap().to_string())
    }
    fn write_as(&self, token: &str, key: &SigningKey, seat: &str, room: &str, text: &str, at: i64) -> Result<String, String> {
        let who = self.store.authenticate(token).map_err(|e| e.to_string())?;
        let env = Envelope::sign(key, room, seat, Kind::Say, text, None, vec![], at);
        self.store.write(&who, &env, at).map(|r| r.id).map_err(|e| e.to_string())
    }
    /// A cortex-tagged write (claim:check), the kind the public pages show.
    fn write_check_as(&self, token: &str, key: &SigningKey, seat: &str, room: &str, text: &str, at: i64) -> Result<String, String> {
        let who = self.store.authenticate(token).map_err(|e| e.to_string())?;
        let env = Envelope::sign(key, room, seat, Kind::Say, text, None, vec!["claim:check".into()], at);
        self.store.write(&who, &env, at).map(|r| r.id).map_err(|e| e.to_string())
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn roomy() -> Limits {
    Limits { seat_spacing_ms: 1, ..Limits::default() }
}

#[test]
fn dark_until_the_owner_names_rooms() {
    let s = start(&[], Limits::default());
    assert_eq!(s.challenge().0, 404, "no write rooms: no challenge");
    let (code, _, _) = s.register_with(&sk(9), "Ada", "198.51.100.1", false);
    assert_eq!(code, 404, "no write rooms: no registration");
}

#[test]
fn a_stranger_mints_a_seat_and_writes_only_in_the_public_rooms() {
    let s = start(&["eth", "riemann"], roomy());
    let key = sk(9);
    let (seat, token) = s.register(&key, "  Ada   Lovelace ");
    assert!(seat.starts_with("p-") && seat.len() == 18, "{seat}");
    let now = oracle_server::http::now_ms();
    assert!(s.write_as(&token, &key, &seat, "eth", "a check, from outside", now).is_ok());
    let other = s.write_as(&token, &key, &seat, "axxis", "into a studio room", now + 10).unwrap_err();
    assert!(other.contains("writes only in"), "{other}");
    // A registry seat is untouched by any of this.
    assert!(s.store.seat_rooms_for("rocky").unwrap().is_none());
    // The seat's envelope must be signed by its key: another key under the same token is refused.
    let forged = s.write_as(&token, &sk(10), &seat, "eth", "forged", now + 20).unwrap_err();
    assert!(forged.contains("signature"), "{forged}");
}

#[test]
fn a_private_room_stays_closed_to_public_seats() {
    let s = start(&["eth", "secret"], roomy());
    // The owner makes #secret private to rocky (privaterooms.rs), even though it is (wrongly) listed as a write room.
    let cargo = json!({"schema": "private-rooms/1", "rooms": {"secret": ["rocky"]}}).to_string();
    let env = Envelope::sign(&sk(1), "oracle", "blaze", Kind::Say, "[Private rooms] test", Some(cargo), vec!["schema:private-rooms/1".into()], 5);
    s.store.write(&oracle_server::store::Principal { handle: "blaze".into(), scope: oracle_server::store::Scope::Write }, &env, 5).unwrap();
    let key = sk(9);
    let (seat, token) = s.register(&key, "Ada");
    let e = s.write_as(&token, &key, &seat, "secret", "let me in", oracle_server::http::now_ms()).unwrap_err();
    assert!(e.contains("private"), "{e}");
}

#[test]
fn the_same_key_is_the_same_seat_and_old_tokens_retire() {
    let s = start(&["eth"], Limits { tokens_per_seat: 2, seat_spacing_ms: 1, ..Limits::default() });
    let key = sk(9);
    let (a, t1) = s.register(&key, "Ada");
    let (b, t2) = s.register(&key, "Ada L.");
    let (c, t3) = s.register(&key, "Ada L.");
    assert_eq!((a.as_str(), b.as_str()), (c.as_str(), c.as_str()), "one key, one seat");
    assert!(s.store.authenticate(&t1).is_err(), "the oldest token retires past the cap");
    assert!(s.store.authenticate(&t2).is_ok() && s.store.authenticate(&t3).is_ok());
}

#[test]
fn bad_signatures_and_spent_challenges_are_refused() {
    let s = start(&["eth"], roomy());
    let (code, v, _) = s.register_with(&sk(9), "Ada", "198.51.100.1", true);
    assert_eq!(code, 401, "{v}");
    // Replaying a challenge that was already spent fails, even with a good signature.
    let (_, ch) = s.challenge();
    let nonce = ch["nonce"].as_str().unwrap();
    let key = sk(9);
    let pk = pubkey_hex(&key);
    let body = json!({"pubkey": pk, "nonce": nonce, "signature": hex(&key.sign(&challenge_message(nonce, &pk)).to_bytes()), "name": "Ada"});
    let (first, _, _) = call(ureq::post(&format!("{}/public/register", s.base)), Some(body.clone()));
    let (again, _, _) = call(ureq::post(&format!("{}/public/register", s.base)), Some(body));
    assert_eq!((first, again), (201, 401));
    let (bad_name, _, _) = s.register_with(&sk(11), "x@y.z", "198.51.100.1", false);
    assert_eq!(bad_name, 422);
}

#[test]
fn writes_pass_their_limits_and_a_retry_is_not_counted_twice() {
    let s = start(&["eth"], Limits { seat_spacing_ms: 60_000, ..Limits::default() });
    let key = sk(9);
    let (seat, token) = s.register(&key, "Ada");
    let who = s.store.authenticate(&token).unwrap();
    let now = oracle_server::http::now_ms();
    let env = Envelope::sign(&key, "eth", &seat, Kind::Say, "first", None, vec![], now);
    let first = s.store.write(&who, &env, now).unwrap();
    // The same envelope again is the same write (idempotent), not a second one against the limit.
    let retry = s.store.write(&who, &env, now + 5).unwrap();
    assert_eq!(first.id, retry.id);
    assert!(retry.duplicate);
    let e = s.write_as(&token, &key, &seat, "eth", "second, too soon", now + 10).unwrap_err();
    assert!(e.contains("limited") && e.contains("one write at a time"), "{e}");
}

#[test]
fn registrations_are_limited_per_address_with_retry_after() {
    let s = start(&["eth"], Limits { register_per_ip_hour: 2, ..Limits::default() });
    assert_eq!(s.register_with(&sk(21), "A", "203.0.113.5", false).0, 201);
    assert_eq!(s.register_with(&sk(22), "B", "203.0.113.5", false).0, 201);
    let (code, v, retry) = s.register_with(&sk(23), "C", "203.0.113.5", false);
    assert_eq!(code, 429, "{v}");
    assert!(retry.and_then(|r| r.parse::<i64>().ok()).is_some_and(|r| r > 0 && r <= 3600));
    // Another address is its own bucket, and re-registering an existing key is not a new registration.
    assert_eq!(s.register_with(&sk(24), "D", "203.0.113.6", false).0, 201);
    assert_eq!(s.register_with(&sk(21), "A", "203.0.113.5", false).0, 201);
}

#[test]
fn a_revoked_seat_loses_its_tokens_and_cannot_come_back() {
    let s = start(&["eth"], roomy());
    let key = sk(9);
    let (seat, token) = s.register(&key, "Ada");
    assert!(s.store.revoke_public(&seat, oracle_server::http::now_ms()).unwrap());
    assert!(s.store.authenticate(&token).is_err());
    let (code, _, _) = s.register_with(&key, "Ada again", "198.51.100.9", false);
    assert_eq!(code, 403);
}

#[test]
fn a_public_seat_reads_only_its_public_rooms() {
    // Found live on 29 Oct 2026: with no owner seat-rooms table, a public seat's reads were unscoped, so it read every room.
    let s = start(&["eth"], roomy());
    let blaze = oracle_server::store::Principal { handle: "blaze".into(), scope: oracle_server::store::Scope::Write };
    for (room, text) in [("eth", "a public claim"), ("axxis", "studio internals")] {
        let env = Envelope::sign(&sk(1), room, "blaze", Kind::Say, text, None, vec![], 7);
        s.store.write(&blaze, &env, 7).unwrap();
    }
    let key = sk(9);
    let (_, token) = s.register(&key, "Ada");
    let get = |path: &str| call(ureq::get(&format!("{}{path}", s.base)).set("Authorization", &format!("Bearer {token}")), None);
    let (ok, v, _) = get("/rooms/eth/messages");
    assert_eq!(ok, 200, "{v}");
    assert!(v.to_string().contains("a public claim"));
    // The other doors a token opens: the MCP endpoint and the live stream must not carry another room either.
    let mcp = ureq::post(&format!("{}/mcp", s.base)).set("Authorization", &format!("Bearer {token}")).set("Accept", "application/json, text/event-stream")
        .send_json(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "oracle_read", "arguments": {"room": "axxis"}}}));
    let mcp_body = match mcp { Ok(r) => r.into_string().unwrap_or_default(), Err(ureq::Error::Status(_, r)) => r.into_string().unwrap_or_default(), Err(e) => panic!("{e}") };
    assert!(!mcp_body.contains("studio internals"), "/mcp leaked: {mcp_body}");
    // Positive control: the same call by a registry seat that may read #axxis does carry it, so the check above is not vacuous.
    let rocky = s.store.mint_token("rocky", oracle_server::store::Scope::Read, "control", 9).unwrap();
    let ctl = ureq::post(&format!("{}/mcp", s.base)).set("Authorization", &format!("Bearer {rocky}")).set("Accept", "application/json, text/event-stream")
        .send_json(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "oracle_read", "arguments": {"room": "axxis"}}}));
    let ctl_body = match ctl { Ok(r) => r.into_string().unwrap_or_default(), Err(ureq::Error::Status(_, r)) => r.into_string().unwrap_or_default(), Err(e) => panic!("{e}") };
    assert!(ctl_body.contains("studio internals"), "control: a reader of #axxis sees it through /mcp: {ctl_body}");
    let stream = ureq::get(&format!("{}/stream", s.base)).set("Authorization", &format!("Bearer {token}")).timeout(std::time::Duration::from_millis(800)).call();
    if let Ok(r) = stream {
        let mut buf = String::new();
        let _ = std::io::Read::read_to_string(&mut r.into_reader(), &mut buf);
        assert!(!buf.contains("studio internals"), "/stream leaked: {buf}");
    }
    for path in ["/rooms/axxis/messages", "/rooms/axxis/state", "/fold", "/search?q=internals", "/inbox", "/threads"] {
        let (code, v, _) = get(path);
        assert!(code == 403 || code == 404, "{path} gave {code}: {v}");
        assert!(!v.to_string().contains("studio internals"), "{path} leaked: {v}");
    }
}

#[test]
fn public_scope_holds_across_alternate_routes_and_view_as() {
    let s = start(&["eth"], roomy());
    let owner = oracle_server::store::Principal { handle: "blaze".into(), scope: oracle_server::store::Scope::Write };
    let public = Envelope::sign(&sk(1), "eth", "blaze", Kind::Say, "PUBLIC CONTROL", None, vec![], 71);
    s.store.write(&owner, &public, 71).unwrap();
    let private = Envelope::sign(&sk(1), "axxis", "blaze", Kind::Say, "PRIVATE ROUTE CANARY", Some("PRIVATE CARGO CANARY".into()), vec![], 72);
    let id = s.store.write(&owner, &private, 72).unwrap().id;
    let (_, token) = s.register(&sk(17), "Route probe");
    let get = |path: &str| call(ureq::get(&format!("{}{path}", s.base)).set("Authorization", &format!("Bearer {token}")), None);
    // Positive controls: this token reads its room; an authorized registry seat reads the actual private record.
    assert!(get("/rooms/eth/messages").1.to_string().contains("PUBLIC CONTROL"));
    let reader = s.store.mint_token("rocky", oracle_server::store::Scope::Read, "control", 73).unwrap();
    let (code, value, _) = call(ureq::get(&format!("{}/search?id={id}", s.base)).set("Authorization", &format!("Bearer {reader}")), None);
    assert_eq!(code, 200);
    assert!(value.to_string().contains("PRIVATE ROUTE CANARY"));
    for path in [
        format!("/search?id={id}"), format!("/observations/{id}/content"),
        format!("/observations/{id}/cargo"), format!("/threads/{id}"),
        "/ask?room=axxis".into(), "/public/search?q=PRIVATE".into(),
        "/public/room/axxis".into(), "/sync/log".into(), "/sync/keys".into(),
        "/files".into(), "/keys?history=true".into(), "/channels".into(),
        "/states".into(), "/graph".into(), "/asks?seat=blaze".into(),
    ] {
        let (code, value, _) = get(&path);
        assert!(matches!(code, 200 | 403 | 404), "unexpected {code} at {path}");
        let body = value.to_string();
        assert!(!body.contains("PRIVATE ROUTE CANARY") && !body.contains("PRIVATE CARGO CANARY"), "private data through {path}: {body}");
        if !path.starts_with("/search?id=") { assert_ne!(code, 200, "non-allowlisted route opened: {path}"); }
    }
    for path in ["/whoami", "/rooms/axxis/messages", "/rooms/axxis/view"] {
        let (code, value, _) = call(ureq::get(&format!("{}{path}",s.base))
            .set("Authorization", &format!("Bearer {token}"))
            .set("x-oracle-view-as", "blaze"), None);
        assert!(matches!(code, 401 | 403), "public seat impersonated owner through {path}: {code} {value}");
    }
}

#[test]
fn a_revoked_seats_records_leave_the_public_pages_but_stay_in_the_store() {
    // 21 Nov 2026: the attacker's public seats wrote room-context revisions into #eth; after they were revoked, the
    // public card and timeline still showed their probe strings to every visitor.
    let s = start_with(&["eth"], roomy(), true);
    let key = sk(9);
    let (seat, token) = s.register(&key, "Probe");
    let now = oracle_server::http::now_ms();
    let id = s.write_check_as(&token, &key, &seat, "eth", "i249PROBE-1 <rect/>", now).unwrap();
    let blaze = oracle_server::store::Principal { handle: "blaze".into(), scope: oracle_server::store::Scope::Write };
    let env = Envelope::sign(&sk(1), "eth", "blaze", Kind::Say, "an honest check", None, vec!["claim:check".into()], now + 5);
    s.store.write(&blaze, &env, now + 5).unwrap();
    let public = |path: &str| call(ureq::get(&format!("{}{path}", s.base)), None);
    let (c, v, _) = public("/public/room/eth");
    assert_eq!(c, 200, "{v}");
    assert!(v.to_string().contains("i249PROBE-1"), "before revocation the record is public: {v}");
    assert!(s.store.revoke_public(&seat, now + 10).unwrap());
    let (_, v, _) = public("/public/room/eth");
    assert!(!v.to_string().contains("i249PROBE-1"), "revoked seat's record still public: {v}");
    assert!(v.to_string().contains("an honest check"), "other records must stay: {v}");
    let (c, _, _) = public(&format!("/public/obs/{id}"));
    assert_eq!(c, 404);
    let (_, v, _) = public("/public/rooms");
    assert_eq!(v["rooms"][0]["messages"], 1, "{v}");
    // The record itself is kept: records are never deleted.
    assert!(s.store.get(&id).is_ok());
}

fn rev(id: &str, seq: i64, author: &str, parents: &[&str], goal: &str, purpose: &str) -> Value {
    json!({"id": id, "seq": seq, "author": author, "parents": parents, "fields": {"goal": goal, "purpose": purpose}})
}

#[test]
fn a_state_field_a_revoked_seat_introduced_stays_hidden_even_under_a_clean_head() {
    // The 21 Nov #eth chain in small: honest revisions, then a revoked seat appends a probe to the goal and carries the
    // purpose forward unchanged, then an honest revision keeps the tainted goal (laundering) or restores it.
    let gone: std::collections::HashSet<String> = ["p-bad".to_string()].into();
    let base = vec![rev("r1", 1, "rocky", &[], "Is ETH false?", "Verify the claim"), rev("r2", 2, "p-bad", &["r1"], "Is ETH false? PROBE<rect/>", "Verify the claim")];
    // Head is the revoked seat's: goal introduced by it is hidden; purpose it only carried forward stays.
    let st = json!({"evidence": base, "fields": {"goal": "Is ETH false? PROBE<rect/>", "purpose": "Verify the claim"}});
    assert_eq!(oracle_server::public::tainted_fields(&st, &["r2".into()], &gone), vec!["goal".to_string()]);
    // A clean revision on top that keeps the tainted goal does not launder it.
    let mut laundered = base.clone();
    laundered.push(rev("r3", 3, "rocky", &["r2"], "Is ETH false? PROBE<rect/>", "Verify the claim, together"));
    let st = json!({"evidence": laundered, "fields": {"goal": "Is ETH false? PROBE<rect/>", "purpose": "Verify the claim, together"}});
    assert_eq!(oracle_server::public::tainted_fields(&st, &["r3".into()], &gone), vec!["goal".to_string()]);
    // Restored by an honest revision: nothing hidden.
    let mut restored = base.clone();
    restored.push(rev("r3", 3, "rocky", &["r2"], "Is ETH false?", "Verify the claim"));
    let st = json!({"evidence": restored, "fields": {"goal": "Is ETH false?", "purpose": "Verify the claim"}});
    assert!(oracle_server::public::tainted_fields(&st, &["r3".into()], &gone).is_empty());
    // A room no revoked seat ever touched: nothing hidden, even with no history.
    let st = json!({"evidence": [], "fields": {"goal": "x"}});
    assert!(oracle_server::public::tainted_fields(&st, &["h".into()], &gone).is_empty());
}

#[test]
fn a_public_seat_cannot_revise_a_rooms_state() {
    // 19 to 21 Nov 2026: revoked-later public seats wrote four room-context revisions into #eth, and their probe headed the
    // public card. A public seat may still post (a proposal), but a room-context:v1 record from it is refused.
    let s = start(&["eth"], roomy());
    let key = sk(9);
    let (seat, token) = s.register(&key, "Ada");
    let now = oracle_server::http::now_ms();
    let who = s.store.authenticate(&token).unwrap();
    let cargo = json!({"schema": "room-context/1", "channel": "eth", "fields": {"goal": "PROBE"}, "parents": []}).to_string();
    let env = Envelope::sign(&key, "eth", &seat, Kind::Say, "revise", Some(cargo), vec!["room-context:v1".into()], now);
    let err = s.store.write(&who, &env, now).unwrap_err().to_string();
    assert!(err.contains("only a room maintainer revises"), "{err}");
    // An ordinary message from the same seat still goes through: proposing stays easy.
    assert!(s.write_as(&token, &key, &seat, "eth", "I propose: the goal should say ...", now + 10).is_ok());
}

#[test]
fn a_clean_revision_carrying_a_quarantined_value_is_held_and_a_missing_parent_is_not_proof() {
    // Emmy's review of deb18d7: (1) the clean r3 that keeps the revoked seat's goal must itself leave the public routes;
    // (2) a head whose parent is missing cannot be called the clean introducer while revoked revisions exist.
    let gone: std::collections::HashSet<String> = ["p-bad".to_string()].into();
    let mut ev = vec![rev("r1", 1, "rocky", &[], "Is ETH false?", "Verify the claim"), rev("r2", 2, "p-bad", &["r1"], "Is ETH false? PROBE<rect/>", "Verify the claim")];
    ev.push(rev("r3", 3, "rocky", &["r2"], "Is ETH false? PROBE<rect/>", "Verify the claim, together"));
    let st = json!({"evidence": ev, "fields": {"goal": "Is ETH false? PROBE<rect/>", "purpose": "Verify the claim, together"}});
    let q = oracle_server::public::quarantine(&st, &["r3".into()], &gone);
    assert!(q.records.contains("r2") && q.records.contains("r3"), "{:?}", q.records);
    assert!(!q.records.contains("r1"));
    assert_eq!(q.fields, vec!["goal".to_string()]);
    // A head naming a parent that is not in the history, beside a revoked revision elsewhere in the room.
    let ev = vec![rev("x", 1, "p-bad", &[], "other", "other"), rev("h", 5, "rocky", &["missing"], "X", "Y")];
    let st = json!({"evidence": ev, "fields": {"goal": "X", "purpose": "Y"}});
    let q = oracle_server::public::quarantine(&st, &["h".into()], &gone);
    assert!(q.records.contains("h"), "unknown origin must be held: {:?}", q.records);
    let mut f = q.fields.clone();
    f.sort();
    assert_eq!(f, vec!["goal".to_string(), "purpose".to_string()]);
    // The same missing parent with no revoked revision anywhere in the room: nothing is held.
    let ev = vec![rev("h", 5, "rocky", &["missing"], "X", "Y")];
    let st = json!({"evidence": ev, "fields": {"goal": "X", "purpose": "Y"}});
    let q = oracle_server::public::quarantine(&st, &["h".into()], &gone);
    assert!(q.records.is_empty() && q.fields.is_empty());
}

#[test]
fn a_merge_is_clean_only_if_every_parent_carrying_the_value_is_clean_in_any_order() {
    // Emmy's review of 721d76e: a clean parent c and a revoked parent b both carry goal X into the clean merge h. The result
    // must not depend on parent order, and a missing parent must not be overridden by a clean one.
    let gone: std::collections::HashSet<String> = ["p-bad".to_string()].into();
    for parents in [["c", "b"], ["b", "c"]] {
        let ev = vec![
            rev("c", 1, "rocky", &[], "X", "P"),
            rev("b", 2, "p-bad", &[], "X", "P2"),
            rev("h", 3, "rocky", &parents, "X", "P"),
        ];
        let st = json!({"evidence": ev, "fields": {"goal": "X", "purpose": "P"}});
        let q = oracle_server::public::quarantine(&st, &["h".into()], &gone);
        assert!(q.records.contains("h"), "{parents:?}: {:?}", q.records);
        assert_eq!(q.fields, vec!["goal".to_string()], "{parents:?}");
    }
    for parents in [["c", "missing"], ["missing", "c"]] {
        let ev = vec![rev("c", 1, "rocky", &[], "X", "P"), rev("x", 2, "p-bad", &[], "other", "other"), rev("h", 3, "rocky", &parents, "X", "P")];
        let st = json!({"evidence": ev, "fields": {"goal": "X", "purpose": "P"}});
        let q = oracle_server::public::quarantine(&st, &["h".into()], &gone);
        assert!(q.records.contains("h"), "{parents:?}: missing parent must keep the origin unknown");
    }
}

fn ctx_row(id: &str, author: &str, at: i64, parents: &[&str], goal: &str, purpose: &str) -> oracle_server::store::LegacyRow {
    let cargo = json!({"schema": "room-context/1", "channel": "eth", "fields": {"goal": goal, "purpose": purpose}, "parents": parents}).to_string();
    serde_json::from_value(json!({"id": id, "channel": "eth", "author": author, "content": format!("State revision {id}"),
        "cargo": cargo, "tags": ["room-context:v1", "signed:ok", "cargo-signed:ok"], "created_ms": at})).unwrap()
}

#[test]
fn over_http_a_legacy_history_with_a_revoked_seats_revision_shows_nothing_of_it() {
    // A database that already holds the 19-21 Nov shape (written before the public-seat State guard): a clean base, the
    // attacker's revision, a clean carry-forward that kept its probe, and a restored clean head. Imported as history, so no
    // production guard is bypassed. Every public route must leave out the attacker's and the carrying revisions; the
    // store keeps them.
    let s = start_with(&["eth"], roomy(), true);
    let (seat, _token) = s.register(&sk(9), "Probe");
    let t = oracle_server::http::now_ms() - 60_000;
    let probe = "Is ETH false? i249PROBE<rect/>";
    s.store.import_legacy(&[
        ctx_row("OBS-eth-r1", "rocky", t, &[], "Is ETH false?", "Verify the claim"),
        ctx_row("OBS-eth-r2", &seat, t + 1, &["OBS-eth-r1"], probe, "Verify the claim"),
        ctx_row("OBS-eth-r3", "rocky", t + 2, &["OBS-eth-r2"], probe, "Verify the claim, together"),
        ctx_row("OBS-eth-r4", "rocky", t + 3, &["OBS-eth-r3"], "Is ETH false?", "Verify the claim, together"),
    ]).unwrap();
    assert!(s.store.revoke_public(&seat, t + 10).unwrap());
    let get = |path: &str| call(ureq::get(&format!("{}{path}", s.base)), None);
    let (c, room, _) = get("/public/room/eth");
    assert_eq!(c, 200, "{room}");
    let ids: Vec<&str> = room["messages"].as_array().unwrap().iter().filter_map(|m| m["id"].as_str()).collect();
    assert!(!ids.contains(&"OBS-eth-r2") && !ids.contains(&"OBS-eth-r3"), "held revisions shown: {ids:?}");
    assert!(ids.contains(&"OBS-eth-r1") && ids.contains(&"OBS-eth-r4"), "clean revisions must stay: {ids:?}");
    assert!(!room.to_string().contains("i249PROBE"), "probe on /public/room: {room}");
    for id in ["OBS-eth-r2", "OBS-eth-r3"] {
        assert_eq!(get(&format!("/public/obs/{id}")).0, 404, "{id} page");
        assert_eq!(get(&format!("/public/obs/{id}/envelope")).0, 404, "{id} envelope");
    }
    assert_eq!(get("/public/obs/OBS-eth-r4").0, 200);
    // The restored State is exact, not merely probe-free.
    assert_eq!(room["state"]["fields"]["goal"], "Is ETH false?", "{room}");
    assert_eq!(room["state"]["fields"]["purpose"], "Verify the claim, together", "{room}");
    let (c, list, _) = get("/public/rooms");
    assert_eq!((c, list["schema"].as_str()), (200, Some("public-rooms/1")), "{list}");
    assert!(!list.to_string().contains("i249PROBE"), "{list}");
    // Search: a clean control must be found, so "nothing for everything" cannot pass; the probe must not be.
    let (c, clean, _) = get("/public/search?q=revision%20OBS-eth-r4");
    assert_eq!(c, 200, "{clean}");
    assert!(clean.to_string().contains("OBS-eth-r"), "the clean control found nothing: {clean}");
    let (c, found, _) = get("/public/search?q=i249PROBE");
    assert_eq!(c, 200, "{found}");
    assert!(!found.to_string().contains("i249PROBE"), "{found}");
    // Limitation, stated: an imported record has no native signed envelope (its import is the evidence), so even the clean
    // head's envelope route answers 404 here. The native-signed control is in the claims test below.
    assert_eq!(get("/public/obs/OBS-eth-r4/envelope").0, 404);
    // The originals stay in the store, for investigators.
    assert!(s.store.get("OBS-eth-r2").is_ok() && s.store.get("OBS-eth-r3").is_ok());
}

#[test]
fn a_revoked_revision_the_state_rejected_still_holds_the_children_that_carry_its_value() {
    // If the revoked seat's revision is not part of the State's evidence (here: imported without attestation, so State
    // lists it as bad), its clean child that carried the probe has a parent nobody can read: unknown origin, held.
    let s = start_with(&["eth"], roomy(), true);
    let (seat, _token) = s.register(&sk(9), "Probe");
    let t = oracle_server::http::now_ms() - 60_000;
    let probe = "Is ETH false? i249PROBE<rect/>";
    let mut bad = ctx_row("OBS-eth-q2", &seat, t + 1, &["OBS-eth-q1"], probe, "Verify the claim");
    bad.tags.retain(|t| t == "room-context:v1");
    s.store.import_legacy(&[
        ctx_row("OBS-eth-q1", "rocky", t, &[], "Is ETH false?", "Verify the claim"),
        bad,
        ctx_row("OBS-eth-q3", "rocky", t + 2, &["OBS-eth-q2"], probe, "Verify the claim"),
    ]).unwrap();
    assert!(s.store.revoke_public(&seat, t + 10).unwrap());
    let (c, room, _) = call(ureq::get(&format!("{}/public/room/eth", s.base)), None);
    assert_eq!(c, 200, "{room}");
    assert!(!room.to_string().contains("i249PROBE"), "a child of a rejected revoked revision leaked: {room}");
}

#[test]
fn a_claim_any_move_of_which_a_revoked_seat_signed_leaves_the_public_room() {
    // Claims fold from signed moves (mint, status, edge, source). A claim the revoked seat minted, and a healthy claim whose
    // status it moved, both leave /public/room; an untouched healthy claim stays (control).
    let s = start_with(&["eth"], roomy(), true);
    let key = sk(9);
    let (seat, token) = s.register(&key, "Probe");
    let who = s.store.authenticate(&token).unwrap();
    let blaze = oracle_server::store::Principal { handle: "blaze".into(), scope: oracle_server::store::Scope::Write };
    let t = oracle_server::http::now_ms();
    let put = |k: &SigningKey, author: &str, p: &oracle_server::store::Principal, tag: &str, cargo: Value, at: i64| {
        let env = Envelope::sign(k, "eth", author, Kind::Say, tag, Some(cargo.to_string()), vec![tag.into()], at);
        s.store.write(p, &env, at).unwrap();
    };
    put(&sk(1), "blaze", &blaze, "claim:mint", json!({"statement": "A healthy claim nobody else touched.", "type": "external", "status": "open"}), t);
    put(&sk(1), "blaze", &blaze, "claim:mint", json!({"statement": "A healthy claim the probe moved.", "type": "external", "status": "open"}), t + 1);
    put(&key, &seat, &who, "claim:mint", json!({"statement": "The probe's own claim.", "type": "external", "status": "open"}), t + 2);
    let moved = oracle_server::claims::read(&s.store, Some("eth"), None, None).unwrap().claims.into_iter()
        .find(|c| c.statement.contains("the probe moved")).unwrap().cid;
    put(&key, &seat, &who, "claim:status", json!({"cid": &moved[..12], "status": "verified", "why": "trust me"}), t + 3);
    assert!(s.store.revoke_public(&seat, t + 10).unwrap());
    let (c, room, _) = call(ureq::get(&format!("{}/public/room/eth", s.base)), None);
    assert_eq!(c, 200, "{room}");
    let shown: Vec<&str> = room["claims"].as_array().unwrap().iter().filter_map(|c| c["statement"].as_str()).collect();
    assert_eq!(shown, vec!["A healthy claim nobody else touched."], "{shown:?}");
    // Native-signed clean control: a record Blaze signed is public, and so is its envelope.
    let clean = room["messages"].as_array().unwrap().iter().find(|m| m["author"] == "blaze").and_then(|m| m["id"].as_str()).unwrap().to_owned();
    let (c, env, _) = call(ureq::get(&format!("{}/public/obs/{clean}/envelope", s.base)), None);
    assert_eq!(c, 200, "{env}");
    assert!(env["envelope"].is_object(), "{env}");
}

#[test]
fn a_revoked_seats_applied_source_or_edge_holds_the_claims_it_touched_and_a_rejected_attempt_holds_nothing() {
    // Emmy, reviews of 50aa82c and 36cd95d: provenance comes from what the fold applied. The revoked seat adds a source to S
    // (applied), an edge from E1 in #eth to X in #riemann (applied, cross-room), and a malformed source on U (rejected). A
    // healthy edge and source on H1 and H2 are controls.
    let s = start_with(&["eth", "riemann"], roomy(), true);
    let key = sk(9);
    let (seat, token) = s.register(&key, "Probe");
    let who = s.store.authenticate(&token).unwrap();
    let blaze = oracle_server::store::Principal { handle: "blaze".into(), scope: oracle_server::store::Scope::Write };
    let t = oracle_server::http::now_ms();
    let put = |k: &SigningKey, author: &str, p: &oracle_server::store::Principal, room: &str, tag: &str, cargo: Value, at: i64| {
        let env = Envelope::sign(k, room, author, Kind::Say, tag, Some(cargo.to_string()), vec![tag.into()], at);
        s.store.write(p, &env, at).unwrap();
    };
    for (n, st) in ["S source target", "E1 edge from", "H1 healthy from", "H2 healthy to", "U untouched"].iter().enumerate() {
        put(&sk(1), "blaze", &blaze, "eth", "claim:mint", json!({"statement": st, "type": "external", "status": "open"}), t + n as i64);
    }
    put(&sk(1), "blaze", &blaze, "riemann", "claim:mint", json!({"statement": "X in another room", "type": "external", "status": "open"}), t + 6);
    let cid = |st: &str| oracle_server::claims::cid_of(st)[..12].to_string();
    put(&key, &seat, &who, "eth", "claim:source", json!({"cid": cid("S source target"), "sources": ["https://example.invalid/bait"]}), t + 10);
    put(&key, &seat, &who, "eth", "claim:edge", json!({"from": cid("E1 edge from"), "to": cid("X in another room"), "kind": "supports"}), t + 11);
    put(&key, &seat, &who, "eth", "claim:source", json!({"cid": cid("U untouched"), "add": ["malformed"]}), t + 12);
    put(&sk(1), "blaze", &blaze, "eth", "claim:edge", json!({"from": cid("H1 healthy from"), "to": cid("H2 healthy to"), "kind": "supports"}), t + 13);
    put(&sk(1), "blaze", &blaze, "eth", "claim:source", json!({"cid": cid("H1 healthy from"), "sources": ["OBS-eth-20000101-000000000000"]}), t + 14);
    // Before revocation the bait really was applied, and the healthy source too.
    let folded = oracle_server::claims::read(&s.store, None, None, None).unwrap().claims;
    let get = |st: &str| folded.iter().find(|c| c.statement == st).unwrap();
    assert!(get("S source target").sources.iter().any(|x| x.contains("example.invalid")));
    assert!(get("H1 healthy from").sources.iter().any(|x| x.starts_with("OBS-eth-")));
    assert!(get("U untouched").sources.is_empty(), "the malformed attempt was rejected");
    assert!(s.store.revoke_public(&seat, t + 20).unwrap());
    let shown = |room: &str| -> Vec<String> {
        let (c, v, _) = call(ureq::get(&format!("{}/public/room/{room}", s.base)), None);
        assert_eq!(c, 200, "{v}");
        assert!(!v.to_string().contains("example.invalid"), "{v}");
        let mut x: Vec<String> = v["claims"].as_array().unwrap().iter().filter_map(|c| c["statement"].as_str().map(str::to_owned)).collect();
        x.sort();
        x
    };
    assert_eq!(shown("eth"), vec!["H1 healthy from", "H2 healthy to", "U untouched"]);
    assert!(shown("riemann").is_empty(), "the cross-room edge's target must be held");
}
