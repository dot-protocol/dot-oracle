//! The code against its charts (src/lifecycle.rs). Random event sequences, from a fixed seed, run through the real
//! derivation: `asks::asks_for`, an ask as one seat sees it. After every event the
//! state is read again; a change the chart has no edge for fails, and so does an edge no sequence ever took. The SCXML
//! files beside the charts are checked to be what `lifecycle::scxml` writes, so the picture never drifts from the test.

use ed25519_dalek::SigningKey;
use oracle_proto::{pubkey_hex, Envelope, KeyAction, KeyEvent, Kind};
use oracle_server::asks::{asks_for, StateFilter};
use oracle_server::lifecycle::{scxml, Chart, Edge, ASK_FOR_SEAT, CHARTS};
use oracle_server::store::{Principal, Scope, Store};
use std::collections::BTreeSet;

/// A small deterministic generator (an LCG): the same sequences on every run and every machine.
struct Rng(u64);
impl Rng {
    fn pick(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 33) % n as u64) as usize
    }
}

fn check(chart: &Chart, from: &str, event: &str, to: &str, trail: &[String], used: &mut BTreeSet<Edge>) {
    if from == to {
        return;
    }
    match chart.edge(from, event, to) {
        Some(e) => {
            used.insert(*e);
        }
        None => panic!("{}: {from} --{event}--> {to} is not an edge of the chart\nafter: {}", chart.id, trail.join(" · ")),
    }
}

fn every_edge_taken(chart: &Chart, used: &BTreeSet<Edge>) {
    let missing: Vec<&Edge> = chart.edges.iter().filter(|e| !used.contains(e)).collect();
    assert!(missing.is_empty(), "{}: edges the code never took (the chart allows more than the code does): {missing:#?}", chart.id);
}

// ── ask, as one seat sees it ──────────────────────────────────────────────────────────────────────────────────────────

const NOW: i64 = 1_800_000_000_000;
const HOUR: i64 = 3_600_000;

fn sk(n: u8) -> SigningKey {
    SigningKey::from_bytes(&[n; 32])
}
fn oracle() -> Store {
    let s = Store::memory().unwrap();
    s.init_owner("blaze", &pubkey_hex(&sk(1)), NOW - 100 * HOUR).unwrap();
    for (h, k) in [("rocky", 2), ("dinesh", 3)] {
        s.apply_key_event(&KeyEvent::sign(&sk(1), "blaze", KeyAction::Add, h, &pubkey_hex(&sk(k)), NOW - 100 * HOUR), NOW - 100 * HOUR).unwrap();
    }
    s
}
fn say(s: &Store, who: &str, tags: Vec<String>, at: i64) -> String {
    let k = match who { "blaze" => 1, "rocky" => 2, _ => 3 };
    let env = Envelope::sign(&sk(k), "core", who, Kind::Say, "x", None, tags, at);
    s.write(&Principal { handle: who.into(), scope: Scope::Write }, &env, at).unwrap().id
}
fn list_of(s: &Store, q: &str) -> &'static str {
    let a = asks_for(s, "rocky", None, StateFilter::All, NOW).unwrap();
    let on = |l: &[oracle_server::asks::AskRow]| l.iter().any(|r| r.id == q);
    match (on(&a.waiting_on_me), on(&a.acked), on(&a.stuck), on(&a.later)) {
        (true, false, false, false) => "waiting",
        (false, true, false, false) => "acked",
        (false, false, true, false) => "stuck",
        (false, false, false, true) => "later",
        (false, false, false, false) => "off",
        other => panic!("one ask on two of rocky's lists at once: {other:?}"),
    }
}

const ASK_EVENTS: [&str; 15] = [
    "mark.seen", "mark.ack", "mark.go", "mark.stuck", "mark.later", "mark.later_past", "mark.later_untimed", "mark.done", "mark.no",
    "other.mark.done", "other.mark.ack", "deliver.seat", "deliver.other", "close.asker", "reply.other",
];

#[test]
fn an_ask_moves_between_a_seats_lists_only_along_its_chart() {
    let mut rng = Rng(0xa5c);
    let mut used = BTreeSet::new();
    for _ in 0..160 {
        let s = oracle();
        // blaze asks rocky and dinesh to act; rocky's inbox is the chart.
        let mut at = NOW - 50 * HOUR;
        let q = say(&s, "blaze", vec!["to:rocky".into(), "to:dinesh".into(), "ask:act".into()], at);
        let mut prev = list_of(&s, &q);
        assert_eq!(prev, ASK_FOR_SEAT.initial);
        let mut trail = vec!["act ask to rocky and dinesh".to_string()];
        for _ in 0..(3 + rng.pick(10)) {
            at += 60_000;
            let ev = ASK_EVENTS[rng.pick(ASK_EVENTS.len())];
            let mark = |m: &str| vec![format!("reply:{q}"), format!("react:{m}")];
            let (who, tags, chart_event): (&str, Vec<String>, &str) = match ev {
                "mark.seen" => ("rocky", mark("seen"), "mark.seen"),
                "mark.ack" => ("rocky", mark("ack"), "mark.ack"),
                "mark.go" => ("rocky", mark("go"), "mark.ack"),
                "mark.stuck" => ("rocky", mark("stuck"), "mark.stuck"),
                "mark.later" => ("rocky", [mark("later"), vec![format!("until:{}", NOW + 10 * HOUR)]].concat(), "mark.later"),
                "mark.later_past" => ("rocky", [mark("later"), vec![format!("until:{}", NOW - HOUR)]].concat(), "mark.later_past"),
                "mark.later_untimed" => ("rocky", mark("later"), "mark.later_untimed"),
                "mark.done" => ("rocky", mark("done"), "mark.done"),
                "mark.no" => ("rocky", mark("no"), "mark.done"),
                "other.mark.done" => ("dinesh", mark("done"), "other.mark"),
                "other.mark.ack" => ("dinesh", mark("ack"), "other.mark"),
                "deliver.seat" => ("rocky", vec![format!("reply:{q}"), "intent:result".into()], "deliver.seat"),
                "deliver.other" => ("dinesh", vec![format!("reply:{q}"), "intent:result".into()], "deliver.other"),
                "close.asker" => ("blaze", vec![format!("closes:{q}")], "close.asker"),
                "reply.other" => ("dinesh", vec![format!("reply:{q}")], "reply.other"),
                _ => unreachable!(),
            };
            say(&s, who, tags, at);
            trail.push(ev.to_string());
            let next = list_of(&s, &q);
            check(&ASK_FOR_SEAT, prev, chart_event, next, &trail, &mut used);
            prev = next;
        }
    }
    every_edge_taken(&ASK_FOR_SEAT, &used);
}

#[test]
fn the_scxml_files_are_what_the_charts_write() {
    for c in CHARTS {
        let path = format!("{}/statecharts/{}.scxml", env!("CARGO_MANIFEST_DIR"), c.id);
        let want = scxml(c);
        if std::env::var("ORACLE_WRITE_CHARTS").is_ok() {
            std::fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
            std::fs::write(&path, &want).unwrap();
        }
        let have = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e} (write it with ORACLE_WRITE_CHARTS=1 cargo test --test lifecycle)"));
        assert_eq!(have, want, "{path} drifted from src/lifecycle.rs: rewrite it with ORACLE_WRITE_CHARTS=1");
    }
}
