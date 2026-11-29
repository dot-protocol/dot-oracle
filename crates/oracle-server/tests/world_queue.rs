#![allow(clippy::too_many_arguments)] // the seed helpers take the record whole: who, key, room, kind, text, cargo, tags, time
//! WORLD STATE queue block (Pythia's review, 5 Nov 2026, via Rocky): the queue the page shows is the owner's newest
//! `queue/1`, so a queue written days ago used to read as current. Now each item carries its subject's state from the
//! subject's own head, and the block carries `age_ms` and `stale` (true after 24 h). A fresh queue with open subjects is
//! the negative control: it must read as before, not stale.
use ed25519_dalek::SigningKey;
use oracle_proto::{pubkey_hex, Envelope, KeyAction, KeyEvent, Kind};
use oracle_server::store::{Principal, Scope, Store};
use serde_json::{json, Value};

const DAY: i64 = 86_400_000;
const HOUR: i64 = 3_600_000;

fn key(n: u8) -> SigningKey {
    SigningKey::from_bytes(&[n; 32])
}

fn put(s: &Store, who: &str, n: u8, room: &str, kind: Kind, cargo: Value, tags: &[&str], at: i64) {
    say(s, who, n, room, kind, "x", cargo, tags, at)
}

fn say(s: &Store, who: &str, n: u8, room: &str, kind: Kind, text: &str, cargo: Value, tags: &[&str], at: i64) {
    let e = Envelope::sign(&key(n), room, who, kind, text, Some(cargo.to_string()), tags.iter().map(|t| t.to_string()).collect(), at);
    s.write(&Principal { handle: who.into(), scope: Scope::Write }, &e, at).unwrap();
}

fn head(s: &Store, room: &str, subject: &str, state: &str, at: i64) {
    let tag = format!("subject:{subject}");
    put(s, "rocky", 3, room, Kind::State, json!({"subject": subject, "state": state, "owner": "rocky", "next_touch": "2026-11-08"}), &[&tag], at);
}

/// A world with a private room, three subjects and a queue written `queue_age` ago naming them (and one with no head).
fn world(queue_age: i64) -> (Value, i64) {
    let now = oracle_server::http::now_ms();
    let s = Store::memory().unwrap();
    s.init_owner("blaze", &pubkey_hex(&key(1)), now - 20 * DAY).unwrap();
    s.apply_key_event(&KeyEvent::sign(&key(1), "blaze", KeyAction::Add, "rocky", &pubkey_hex(&key(3)), now - 19 * DAY), now - 19 * DAY).unwrap();
    say(&s, "blaze", 1, "oracle", Kind::Say, "[Private rooms]", json!({"schema": "private-rooms/1", "rooms": {"secret": ["blaze"]}}), &["schema:private-rooms/1"], now - 10 * DAY);
    head(&s, "board", "q.finished", "done", now - 2 * DAY);
    head(&s, "board", "q.active", "running", now - HOUR);
    put(&s, "blaze", 1, "secret", Kind::State, json!({"subject": "q.hidden", "state": "running", "owner": "blaze", "next_touch": "2026-11-08"}), &["subject:q.hidden"], now - HOUR);
    let items = json!([{"subject": "q.finished", "title": "finished one"}, {"subject": "q.active", "title": "active one"},
                       {"subject": "q.hidden", "title": "hidden one"}, {"subject": "q.nohead", "title": "no head"}]);
    put(&s, "rocky", 3, "rocky", Kind::Say, json!({"schema": "queue/1", "by": "rocky", "items": items}), &["queue"], now - queue_age);
    (oracle_server::world::compose(&s, now).unwrap(), now)
}

fn states(w: &Value) -> Vec<(String, Option<String>)> {
    w["now_section"]["queue"]["items"].as_array().unwrap().iter().map(|i| (i["subject"].as_str().unwrap().to_string(), i["state"].as_str().map(String::from))).collect()
}

#[test]
fn a_four_day_old_queue_is_stale_and_each_item_carries_its_subjects_state() {
    our_site();
    let (w, _) = world(4 * DAY);
    let q = &w["now_section"]["queue"];
    assert_eq!(q["stale"], json!(true), "{q}");
    let age = q["age_ms"].as_i64().unwrap();
    assert!((4 * DAY..4 * DAY + 60_000).contains(&age), "age_ms is now minus the record's time: {age}");
    let st = states(&w);
    assert_eq!(st[0], ("q.finished".into(), Some("done".into())), "the first item's subject is done, and the page says so: {st:?}");
    assert_eq!(st[1], ("q.active".into(), Some("running".into())));
}

#[test]
fn an_item_whose_subject_has_no_head_or_a_private_one_has_no_state_and_nothing_leaks() {
    our_site();
    let (w, _) = world(4 * DAY);
    let st = states(&w);
    assert_eq!(st[2], ("q.hidden".into(), None), "a head in a private room says nothing");
    assert_eq!(st[3], ("q.nohead".into(), None), "no head: no guess");
    assert!(!w.to_string().contains("secret"), "no private room name reaches the page");
}

#[test]
fn a_fresh_queue_with_open_subjects_is_not_stale() {
    our_site();
    let (w, _) = world(HOUR);
    let q = &w["now_section"]["queue"];
    assert_eq!(q["stale"], json!(false), "{q}");
    assert!(q["age_ms"].as_i64().unwrap() < 2 * HOUR);
    assert_eq!(q["items"].as_array().unwrap().len(), 4);
    assert_eq!(q["more"], json!(0));
    assert_eq!(states(&w)[1], ("q.active".into(), Some("running".into())));
}

#[test]
fn the_stale_line_is_twenty_four_hours() {
    our_site();
    assert_eq!(world(23 * HOUR).0["now_section"]["queue"]["stale"], json!(false), "23 h is still current");
    assert_eq!(world(25 * HOUR).0["now_section"]["queue"]["stale"], json!(true), "25 h is stale");
}

/// This home's site setting, as our own estate has it: the two machine seats and the world's queue room (site.rs; v0.1.1
/// moved them out of code, and a fresh home names none).
fn our_site() {
    oracle_server::site::set(oracle_server::site::Site {
        machine_seats: vec!["estate".into(), "hustler-book".into()],
        queue_room: Some("rocky".into()),
        ..Default::default()
    });
}
