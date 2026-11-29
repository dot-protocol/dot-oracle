//! Review of the native task lifecycle (b5924fd) against the seats that exist: many legacy heads, handoffs nobody answers,
//! a seat that is gone. Each test names what it proves; the store is driven with real signed writes.
use ed25519_dalek::SigningKey;
use oracle_proto::{pubkey_hex, Envelope, KeyAction, KeyEvent, Kind};
use oracle_server::store::{Principal, Scope, Store};
use serde_json::{json, Value};
const NOW: i64 = 1_790_000_000_000;
fn key(n: u8) -> SigningKey { SigningKey::from_bytes(&[n; 32]) }
fn n_of(who: &str) -> u8 { match who { "emmy" => 2, "rocky" => 3, _ => 1 } }
fn setup(p: &std::path::Path) -> Store {
    let s = Store::open(p.join("oracle.db").to_str().unwrap()).unwrap();
    s.init_owner("blaze", &pubkey_hex(&key(1)), NOW - 1000).unwrap();
    for name in ["emmy", "rocky"] {
        s.apply_key_event(&KeyEvent::sign(&key(1), "blaze", KeyAction::Add, name, &pubkey_hex(&key(n_of(name))), NOW - 1000), NOW - 1000).unwrap();
    }
    s
}
fn write(s: &Store, who: &str, room: &str, c: Value) -> Result<String, String> {
    let e = Envelope::sign(&key(n_of(who)), room, who, Kind::State, "work", Some(c.to_string()), vec![], NOW);
    s.write(&Principal { handle: who.into(), scope: Scope::Write }, &e, NOW).map(|r| r.id).map_err(|e| e.to_string())
}
fn legacy(subject: &str, state: &str, owner: &str) -> Value {
    json!({"subject": subject, "state": state, "owner": owner, "next_touch": "2026-12-01"})
}
fn native(subject: &str, state: &str, owner: &str, head: Option<&str>) -> Value {
    let mut v = json!({"schema": "task/1", "subject": subject, "owner": owner, "state": state, "goal": "g", "next_touch": "2026-09-22"});
    if let Some(h) = head { v["head"] = json!(h); }
    v
}

/// Rocky's seat today: ~53 running and ~130 active legacy heads. None of them counts against the native rules, and the legacy
/// `ox task <s> running|done` path is unchanged.
#[test]
fn a_seat_with_many_legacy_running_heads_still_writes_legacy_and_starts_one_native_task() {
    let d = tempfile::tempdir().unwrap();
    let s = setup(d.path());
    for i in 0..60 { write(&s, "rocky", "board", legacy(&format!("old.{i}"), "running", "rocky")).unwrap(); }
    for i in 60..140 { write(&s, "rocky", "board", legacy(&format!("old.{i}"), "open", "rocky")).unwrap(); }
    write(&s, "rocky", "board", legacy("old.0", "running", "rocky")).expect("a legacy running write still passes");
    write(&s, "rocky", "board", legacy("old.1", "done", "rocky")).expect("a legacy done still passes");
    write(&s, "rocky", "oracle", native("new.a", "working", "rocky", None)).expect("legacy heads do not count as working");
    let second = write(&s, "rocky", "oracle", native("new.b", "working", "rocky", None)).unwrap_err();
    assert!(second.contains("already has a working task"), "{second}");
    for i in 0..4 { write(&s, "rocky", "oracle", native(&format!("new.o{i}"), "open", "rocky", None)).unwrap(); }
    let sixth = write(&s, "rocky", "oracle", native("new.o9", "open", "rocky", None)).unwrap_err();
    assert!(sixth.contains("five active"), "the cap counts native heads only, and holds at five: {sixth}");
}

/// Adopting a subject makes it native for good: the seat's own scripts that still write it the legacy way are refused, with
/// a reason that says so.
#[test]
fn a_legacy_write_to_an_adopted_subject_is_refused_and_says_why() {
    let d = tempfile::tempdir().unwrap();
    let s = setup(d.path());
    let h = write(&s, "rocky", "board", legacy("swarm-x", "running", "rocky")).unwrap();
    write(&s, "rocky", "board", native("swarm-x", "working", "rocky", Some(&h))).expect("explicit adoption against the head");
    let e = write(&s, "rocky", "board", legacy("swarm-x", "running", "rocky")).unwrap_err();
    assert!(e.contains("native task cannot be overwritten by a legacy state write"), "{e}");
}

/// A handoff nobody answers: the giver may cancel it, may not end the work while it is pending, and a late accept against the
/// old head is refused.
#[test]
fn an_unanswered_handoff_is_cancelled_by_the_giver_and_a_late_accept_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let s = setup(d.path());
    let h1 = write(&s, "emmy", "oracle", native("h.x", "working", "emmy", None)).unwrap();
    let mut hand = native("h.x", "handed", "emmy", Some(&h1));
    hand["handoff_to"] = json!("rocky");
    let h2 = write(&s, "emmy", "oracle", hand).unwrap();
    let mut done = native("h.x", "done", "emmy", Some(&h2));
    done["evidence"] = json!(["OBS-x"]);
    assert!(write(&s, "emmy", "oracle", done).unwrap_err().contains("pending handoff"), "the giver cannot end a pending handoff");
    let h3 = write(&s, "emmy", "oracle", native("h.x", "open", "emmy", Some(&h2))).expect("the giver cancels the handoff");
    let mut late = native("h.x", "working", "rocky", Some(&h2));
    late["handoff_response"] = json!("accept");
    let e = write(&s, "rocky", "oracle", late).unwrap_err();
    assert!(e.contains("head changed"), "an accept of a cancelled handoff is refused: {e}");
    let mut now = native("h.x", "working", "rocky", Some(&h3));
    now["handoff_response"] = json!("accept");
    assert!(write(&s, "rocky", "oracle", now).is_err(), "and there is nothing left to accept");
}

/// FINDING (expected red): a native task whose owner is gone can never be moved by anyone. Only its owner may change it and
/// only its owner may hand it off, so a retired seat's working task holds its subject for good: not even the registry owner can
/// end it or give it to another seat.
#[test]
#[ignore = "finding F1 (15 Nov review of b5924fd): red today, 'only the current owner can change this task'; run with --ignored"]
fn the_registry_owner_can_end_a_task_its_owner_abandoned() {
    let d = tempfile::tempdir().unwrap();
    let s = setup(d.path());
    let h = write(&s, "emmy", "oracle", native("left.behind", "working", "emmy", None)).unwrap();
    let mut drop = native("left.behind", "dropped", "emmy", Some(&h));
    drop["reason"] = json!("emmy's seat retired; the registry owner closes her work");
    write(&s, "blaze", "oracle", drop).expect("the registry owner can close an abandoned task");
}
