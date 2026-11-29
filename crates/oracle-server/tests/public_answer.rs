//! A public room's ANSWER and HEADLINE (the public rooms page, 22 Nov 2026): two more stranger-first State fields
//! (docs/PUBLIC-STATE.md). Set and read back through the API, the MCP door and the public route; kept across a
//! revision that changes another field; over their limits refused, by the shared builder and by the server itself; a
//! revoked seat's answer never shown publicly.
use ed25519_dalek::SigningKey;
use oracle_proto::{pubkey_hex, Envelope, Kind};
use oracle_server::store::{LegacyRow, Principal, Scope, Store};
use serde_json::{json, Value};
use std::sync::Arc;

const ANSWER: &str = "Verdict: open\nWhy: two gaps remain in the reduction (OBS-eth-20001122-000000000001)";
const HEADLINE: &str = "Is ETH false? Open: two gaps left.";

fn key() -> SigningKey {
    SigningKey::from_bytes(&[1; 32])
}

fn owner() -> Principal {
    Principal { handle: "blaze".into(), scope: Scope::Write }
}

fn revise(s: &Store, rev: Value, at: i64) -> Result<String, String> {
    let e = Envelope::sign(&key(), "eth", "blaze", Kind::Say, "State updated", Some(rev.to_string()), vec!["room-context:v1".into(), "intent:status".into()], at);
    s.write(&owner(), &e, at).map(|w| w.id).map_err(|e| e.to_string())
}

struct Served {
    base: String,
    auth: String,
}

fn serve(s: Store) -> Served {
    let at = oracle_server::http::now_ms();
    let token = s.mint_token("blaze", Scope::Read, "answer-test", at).unwrap();
    let mut app = oracle_server::http::App::new(s);
    app.public_rooms = Arc::new(oracle_server::public::parse_rooms("eth"));
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    let base = format!("http://{}", socket.local_addr().unwrap());
    app.self_url = base.clone();
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(async move {
            axum::serve(tokio::net::TcpListener::from_std(socket).unwrap(), oracle_server::http::router(app)).await.unwrap();
        })
    });
    Served { base, auth: format!("Bearer {token}") }
}

impl Served {
    fn get(&self, path: &str, auth: bool) -> Value {
        let mut r = ureq::get(&format!("{}{path}", self.base));
        if auth {
            r = r.set("Authorization", &self.auth);
        }
        r.call().unwrap().into_json().unwrap()
    }
    fn mcp(&self, tool: &str, args: Value) -> Value {
        let v: Value = ureq::post(&format!("{}/mcp", self.base)).set("Authorization", &self.auth)
            .send_json(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": args}}))
            .unwrap().into_json().unwrap();
        assert_ne!(v["result"]["isError"], true, "{tool}: {v}");
        v["result"].clone()
    }
}

fn store() -> Store {
    let s = Store::memory().unwrap();
    s.init_owner("blaze", &pubkey_hex(&key()), 1).unwrap();
    s
}

#[test]
fn an_answer_and_a_headline_are_set_kept_and_read_back_through_every_door() {
    let s = store();
    let t = oracle_server::http::now_ms();
    let first = oracle_mcp::state_revision("eth", &[], &json!({}), &["purpose=check one claim".into(), format!("answer={ANSWER}"), format!("headline={HEADLINE}")]).unwrap();
    let h1 = revise(&s, first.clone(), t).unwrap();
    // A later revision that names neither keeps both.
    let second = oracle_mcp::state_revision("eth", &[h1], &first["fields"], &["current=checking the second gap".into()]).unwrap();
    revise(&s, second, t + 1).unwrap();
    let srv = serve(s);
    let api = srv.get("/rooms/eth/state", true);
    assert_eq!((api["fields"]["answer"].as_str(), api["fields"]["headline"].as_str()), (Some(ANSWER), Some(HEADLINE)), "{api}");
    assert_eq!(api["fields"]["current"], "checking the second gap");
    let tool = srv.mcp("oracle_room_state", json!({"room": "eth", "fields": "answer,headline"}));
    assert_eq!(tool["structuredContent"]["fields"], json!({"answer": ANSWER, "headline": HEADLINE}), "{tool}");
    let public = srv.get("/public/room/eth", false);
    assert_eq!((public["state"]["fields"]["answer"].as_str(), public["state"]["fields"]["headline"].as_str()), (Some(ANSWER), Some(HEADLINE)), "{public}");
}

#[test]
fn over_their_limits_they_are_refused_by_the_builder_and_by_the_server_and_unknown_fields_still_are() {
    let refused = |k: &str, n: usize| oracle_mcp::state_revision("eth", &[], &json!({}), &[format!("{k}={}", "a".repeat(n))]).unwrap_err().to_string();
    let e = refused("answer", 1_501);
    assert!(e.contains("answer") && e.contains("1500"), "{e}");
    let e = refused("headline", 161);
    assert!(e.contains("headline") && e.contains("160"), "{e}");
    // Characters, not bytes: 1,500 two-byte letters fit.
    assert!(oracle_mcp::state_revision("eth", &[], &json!({}), &[format!("answer={}", "é".repeat(1_500)), format!("headline={}", "é".repeat(160))]).is_ok());
    let e = oracle_mcp::state_revision("eth", &[], &json!({}), &["answers=x".into()]).unwrap_err().to_string();
    assert!(e.contains("a State field is one of"), "an unknown field is still refused: {e}");
    // A revision built by hand, past the builder, is refused by the server with the same words; nothing is stored.
    let s = store();
    let t = oracle_server::http::now_ms();
    let raw = json!({"schema": "room-context/1", "channel": "eth", "parents": [], "fields": {"purpose": "p", "headline": "h".repeat(161)}});
    let e = revise(&s, raw, t).unwrap_err();
    assert!(e.contains("headline") && e.contains("160"), "{e}");
    let raw = json!({"schema": "room-context/1", "channel": "eth", "parents": [], "fields": {"purpose": "p", "answer": "a".repeat(1_501)}});
    assert!(revise(&s, raw, t + 1).unwrap_err().contains("1500"));
    assert!(s.room_state_at("eth", None).unwrap()["heads"].as_array().is_none_or(|h| h.is_empty()), "nothing was stored");
    // The control: at the limit, stored.
    let raw = json!({"schema": "room-context/1", "channel": "eth", "parents": [], "fields": {"purpose": "p", "headline": "h".repeat(160), "answer": "a".repeat(1_500)}});
    assert!(revise(&s, raw, t + 2).is_ok());
}

fn ctx_row(id: &str, author: &str, at: i64, parents: &[&str], fields: Value) -> LegacyRow {
    let cargo = json!({"schema": "room-context/1", "channel": "eth", "fields": fields, "parents": parents}).to_string();
    serde_json::from_value(json!({"id": id, "channel": "eth", "author": author, "content": format!("State revision {id}"),
        "cargo": cargo, "tags": ["room-context:v1", "signed:ok", "cargo-signed:ok"], "created_ms": at})).unwrap()
}

#[test]
fn a_revoked_seats_answer_and_headline_are_held_from_the_public_room() {
    // The 19-21 Nov shape (a revision by a public seat, revoked later), imported as history like public_seats.rs does.
    let s = store();
    let seat = "p-0000000000000bad";
    s.with_conn(|c| {
        c.execute("INSERT INTO public_seats (handle, pubkey, name, created_ms) VALUES (?1, 'aa', 'probe', 1)", [seat])?;
        Ok(())
    }).unwrap();
    let t = oracle_server::http::now_ms() - 60_000;
    s.import_legacy(&[
        ctx_row("OBS-eth-a1", "rocky", t, &[], json!({"purpose": "check one claim", "answer": ANSWER, "headline": HEADLINE})),
        ctx_row("OBS-eth-a2", seat, t + 1, &["OBS-eth-a1"], json!({"purpose": "check one claim", "answer": "PROBE answer<rect/>", "headline": "PROBE headline"})),
    ]).unwrap();
    assert!(s.revoke_public(seat, t + 10).unwrap());
    let srv = serve(s);
    let public = srv.get("/public/room/eth", false);
    let body = public.to_string();
    assert!(!body.contains("PROBE"), "a revoked seat's answer or headline on /public/room: {body}");
    // The control: the field the revoked seat only carried forward stays.
    assert_eq!(public["state"]["fields"]["purpose"], "check one claim", "{public}");
    // Kept in the store for investigators.
    assert!(srv.get("/rooms/eth/state", true)["fields"]["answer"].as_str().is_some_and(|a| a.contains("PROBE")));
}
