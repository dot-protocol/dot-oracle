//! What one anonymous `GET /public/room/:room` costs on a claim history about twice the live one (22 Nov 2026: 2,276
//! claim-tagged records live; here 2,400 mints, 1,200 edges and 600 status moves, 4,200 in all), with a revoked public
//! seat present so the quarantine runs. Gilfoyle's load report that day: 12,434 such calls overnight at a p50 of 1.45 s,
//! about 60% of the server's CPU. Ignored by default (it is a measurement, not a gate):
//!   cargo test -p oracle-server --test public_room_cost -- --ignored --nocapture
//! It uses only the public HTTP route and the store's import, so the same file measures any tree, before and after a fix.
use oracle_server::http::{router, App};
use oracle_server::store::{LegacyRow, Store};
use serde_json::{json, Value};
use std::sync::Arc;

const MINTS: usize = 2_400;
const EDGES: usize = 1_200;
const STATUSES: usize = 600;
const BAD: &str = "p-0000000000000bad";

fn row(n: usize, author: &str, tag: &str, cargo: Value, at: i64) -> LegacyRow {
    serde_json::from_value(json!({"id": format!("OBS-eth-cost-{n:06}"), "channel": "eth", "author": author,
        "content": format!("{tag} {n}: {}", "a sentence of the kind a claim record carries in its text. ".repeat(6)),
        "cargo": cargo.to_string(), "tags": [tag], "created_ms": at})).unwrap()
}

fn statement(i: usize) -> String {
    format!("Claim {i}: under the stated assumptions the bound holds for every n above the threshold named in the source, case {i}.")
}

#[test]
#[ignore]
fn one_public_room_request_costs() {
    let dir = std::env::temp_dir().join(format!("oracle-public-cost-{}", oracle_proto::random_hex(6)));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(dir.join("oracle.db").to_str().unwrap()).unwrap();
    let t = 1_790_000_000_000i64;
    let mut rows = Vec::with_capacity(MINTS + EDGES + STATUSES);
    let cid = |i: usize| oracle_server::claims::cid_of(&statement(i))[..12].to_string();
    for i in 0..MINTS {
        // One claim in a hundred is the revoked seat's, so the quarantine has something to hold.
        let author = if i % 100 == 7 { BAD } else { "rocky" };
        rows.push(row(rows.len(), author, "claim:mint", json!({"statement": statement(i), "type": "external", "status": "open"}), t + i as i64));
    }
    for e in 0..EDGES {
        let (from, to) = ((e * 7) % MINTS, (e * 13 + 1) % MINTS);
        let kind = ["supports", "cites", "contradicts"][e % 3];
        rows.push(row(rows.len(), "rocky", "claim:edge", json!({"from": cid(from), "to": cid(to), "kind": kind}), t + 10_000 + e as i64));
    }
    for s in 0..STATUSES {
        let status = ["verified", "refuted", "open"][s % 3];
        rows.push(row(rows.len(), "rocky", "claim:status", json!({"cid": cid((s * 11) % MINTS), "status": status}), t + 20_000 + s as i64));
    }
    store.import_legacy(&rows).unwrap();
    store.with_conn(|c| {
        c.execute("INSERT INTO public_seats (handle, pubkey, name, created_ms, revoked_ms) VALUES (?1, 'aa', 'x', 1, 2)", [BAD])?;
        Ok(())
    }).unwrap();
    let mut app = App::new(store);
    app.public_rooms = Arc::new(oracle_server::public::parse_rooms("eth"));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(async move {
            axum::serve(tokio::net::TcpListener::from_std(listener).unwrap(), router(app)).await.unwrap();
        })
    });
    let get = || {
        let t0 = std::time::Instant::now();
        // The body is read whole and not parsed in the timed part: parsing 2 MB of JSON in a debug build is the client's cost.
        let body = ureq::get(&format!("{base}/public/room/eth?limit=50")).call().unwrap().into_string().unwrap();
        (t0.elapsed().as_secs_f64() * 1000.0, body)
    };
    let (first, body) = get();
    let shown = serde_json::from_str::<Value>(&body).unwrap()["claims"].as_array().map_or(0, Vec::len);
    let mut ms: Vec<f64> = (0..20).map(|_| get().0).collect();
    ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mean = ms.iter().sum::<f64>() / ms.len() as f64;
    println!("public_room_cost: {} claim records; first request {first:.1} ms; next 20: mean {mean:.1} ms, p50 {:.1} ms, max {:.1} ms; {shown} claims shown, {} bytes",
             MINTS + EDGES + STATUSES, ms[10], ms[19], body.len());
    assert!(shown > 0 && shown < MINTS, "the quarantine held some and showed the rest: {shown}");
    let _ = std::fs::remove_dir_all(&dir);
}
