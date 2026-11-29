//! /health is a liveness probe: it must answer while the store lanes are full (Netops, 15 Nov 2026).

use oracle_proto::pubkey_hex;
use oracle_server::http::{router, App};
use oracle_server::store::{Scope, Store};
use std::time::{Duration, Instant};

fn sk(n: u8) -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&[n; 32])
}

fn start() -> (String, App, String) {
    let store = Store::memory().unwrap();
    store.init_owner("blaze", &pubkey_hex(&sk(1)), 1).unwrap();
    let token = store.mint_token("blaze", Scope::Read, "probe test", 2).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = App::new(store);
    let served = app.clone();
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(async move {
            let l = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(l, router(served)).await.unwrap();
        })
    });
    (base, app, token)
}

/// On a lab copy of the live store, two /asks walks held the two heavy lanes and a 19 s /cards read held the third; an
/// anonymous /health then took 6.4 s and answered 40 ms after one walk let its lane go. oracle-watch reads /health with a
/// 4 s deadline and logged ten outages that day that were this wait. Here every lane is held, as it was then.
#[test]
fn health_answers_while_every_store_lane_is_busy() {
    let (base, app, token) = start();
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(3)).build();
    // NEGATIVE CONTROL: with the lanes free it answers, and the stats it keeps for 30 s are taken now.
    assert_eq!(agent.get(&format!("{base}/health")).call().map(|r| r.status()).ok(), Some(200));
    let lanes = app.lanes.available_permits() as u32;
    let held = app.lanes.clone().try_acquire_many_owned(lanes).expect("every lane");
    let t = Instant::now();
    let answer = agent.get(&format!("{base}/health")).call();
    let took = t.elapsed();
    assert_eq!(answer.as_ref().map(|r| r.status()).ok(), Some(200), "/health with every lane held: {:?}", answer.err());
    assert!(took < Duration::from_secs(1), "it did not wait for a lane: {took:?}");
    // A route that needs the store still waits for a lane: only the probe has one of its own.
    let blocked = agent.get(&format!("{base}/channels")).set("Authorization", &format!("Bearer {token}")).call();
    assert!(matches!(blocked, Err(ureq::Error::Transport(_))), "a seat's read waits for its lane while every lane is held: {blocked:?}");
    drop(held);
}
