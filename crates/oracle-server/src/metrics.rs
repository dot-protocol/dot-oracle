//! Which endpoints are used, by whom, and how fast — kept in memory since the process started.
//! No request body, query or token is kept: the caller is the handle a token authenticated as,
//! found again by the first 8 bytes of the token's SHA-256.

use axum::{
    extract::{MatchedPath, Request, State},
    http::header,
    middleware::Next,
    response::Response,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::Instant,
};

/// Latency samples kept per route; percentiles are over the most recent WINDOW calls.
const WINDOW: usize = 512;

/// Request-local helper timings. The blocking closure gets an explicit clone: Tokio task
/// locals do not propagate into spawn_blocking. No request data is captured here.
#[derive(Clone, Copy)]
pub(crate) enum Phase { HeavyWait, LaneWait, BlockingQueue, Run }
const PHASES: [&str; 4] = ["heavy_wait", "lane_wait", "blocking_queue", "run"];
#[derive(Default, Clone)]
pub(crate) struct Timings { nanos: [u64; 4], operations: [u64; 4] }
tokio::task_local! { static TIMINGS: Arc<Mutex<Timings>>; }

pub(crate) fn current_timings() -> Option<Arc<Mutex<Timings>>> {
    TIMINGS.try_with(Arc::clone).ok()
}
pub(crate) struct PhaseTimer {
    timings: Option<Arc<Mutex<Timings>>>, phase: Phase, start: Instant,
}
impl PhaseTimer {
    pub(crate) fn start(phase: Phase) -> Self { Self::with(current_timings(), phase) }
    pub(crate) fn with(timings: Option<Arc<Mutex<Timings>>>, phase: Phase) -> Self {
        Self { timings, phase, start: Instant::now() }
    }
}
impl Drop for PhaseTimer {
    fn drop(&mut self) {
        if let Some(t) = &self.timings {
            if let Ok(mut t) = t.lock() {
                let i = self.phase as usize;
                t.nanos[i] = t.nanos[i].saturating_add(self.start.elapsed().as_nanos().min(u64::MAX as u128) as u64);
                t.operations[i] = t.operations[i].saturating_add(1);
            }
        }
    }
}
#[derive(Default)]
struct PhaseStat { operations: u64, recent: VecDeque<u32> }
impl PhaseStat {
    fn snapshot(&self) -> Value {
        let mut sorted: Vec<u32> = self.recent.iter().copied().collect();
        sorted.sort_unstable();
        json!({"operations": self.operations, "samples": sorted.len(),
            "p50_ms": (!sorted.is_empty()).then(|| percentile(&sorted, 0.5)),
            "p95_ms": (!sorted.is_empty()).then(|| percentile(&sorted, 0.95)),
            "max_ms": sorted.last()})
    }
}

#[derive(Default)]
struct Stat {
    calls: u64,
    abandoned: u64,
    phases: [PhaseStat; 4],
    client_errors: u64,
    server_errors: u64,
    recent: VecDeque<u32>,
    last_ms: i64,
    callers: BTreeMap<String, u64>,
}

pub struct Metrics {
    started_ms: i64,
    routes: Mutex<HashMap<(String, String), Stat>>,
    handles: Mutex<HashMap<[u8; 8], String>>,
    /// Each seat's last authenticated request: (when, calls since start, which route). The heartbeat behind
    /// `GET /presence` (the owner, 2026-09-29: "which agent is working, which is not … who takes on their responsibility").
    seen: Mutex<HashMap<String, (i64, u64, String)>>,
}

/// One row per registered seat: (handle, retired). A seat is retired only when every key it has ever had is revoked; a
/// seat with two devices that lost one is still a seat.
pub fn seat_rows(keys: &[crate::store::KeyRow]) -> Vec<(String, bool)> {
    let mut seats: Vec<(String, bool)> = Vec::new();
    for k in keys {
        let live_key = k.revoked_ms.is_none();
        match seats.iter_mut().find(|(h, _)| *h == k.handle) {
            Some(e) => e.1 = e.1 && !live_key,
            None => seats.push((k.handle.clone(), !live_key)),
        }
    }
    seats
}

/// Seen within this many seconds: live. Within IDLE_S: idle. Longer, or never since start: gone.
pub const LIVE_S: i64 = 180;
pub const IDLE_S: i64 = 1800;

fn token_key(token: &str) -> [u8; 8] {
    let digest = Sha256::digest(token.as_bytes());
    let mut key = [0u8; 8];
    key.copy_from_slice(&digest[..8]);
    key
}

fn percentile(sorted: &[u32], p: f64) -> u32 {
    if sorted.is_empty() {
        return 0;
    }
    sorted[((sorted.len() as f64 * p) as usize).min(sorted.len() - 1)]
}

impl Metrics {
    pub fn new(now_ms: i64) -> Metrics {
        Metrics { started_ms: now_ms, routes: Mutex::new(HashMap::new()), handles: Mutex::new(HashMap::new()), seen: Mutex::new(HashMap::new()) }
    }

    /// Called once a token has authenticated, so later calls with it are attributed to the seat.
    pub fn remember_handle(&self, token: &str, handle: &str) {
        if let Ok(mut map) = self.handles.lock() {
            if map.len() > 4096 {
                map.clear();
            }
            map.insert(token_key(token), handle.to_string());
        }
    }

    fn handle_for(&self, key: [u8; 8]) -> Option<String> {
        self.handles.lock().ok()?.get(&key).cloned()
    }

    pub fn record(&self, method: &str, path: &str, status: u16, ms: u32, caller: Option<String>, now_ms: i64) {
        self.record_outcome(method, path, Some(status), ms, caller, now_ms);
    }

    fn record_outcome(&self, method: &str, path: &str, status: Option<u16>, ms: u32, caller: Option<String>, now_ms: i64) {
        let Ok(mut routes) = self.routes.lock() else { return };
        let stat = routes.entry((method.to_string(), path.to_string())).or_default();
        stat.calls += 1;
        match status {
            None => stat.abandoned += 1,
            Some(400..=499) => stat.client_errors += 1,
            Some(500..=599) => stat.server_errors += 1,
            _ => {}
        }
        if stat.recent.len() == WINDOW {
            stat.recent.pop_front();
        }
        stat.recent.push_back(ms);
        stat.last_ms = now_ms;
        // 401 means it did not authenticate: the caller is only the handle this token had before it stopped working.
        if let (Some(h), true) = (caller.as_deref(), status.is_some_and(|s| s != 401)) {
            if let Ok(mut seen) = self.seen.lock() {
                let e = seen.entry(h.to_string()).or_insert((0, 0, String::new()));
                *e = (now_ms, e.1 + 1, format!("{method} {path}"));
            }
        }
        *stat.callers.entry(caller.unwrap_or_else(|| "anonymous".into())).or_default() += 1;
    }

    fn record_phases(&self, method: &str, path: &str, timings: &Timings) {
        let Ok(mut routes) = self.routes.lock() else { return };
        let stat = routes.entry((method.to_owned(), path.to_owned())).or_default();
        for (i, phase) in stat.phases.iter_mut().enumerate() {
            if timings.operations[i] == 0 { continue; }
            phase.operations = phase.operations.saturating_add(timings.operations[i]);
            if phase.recent.len() == WINDOW { phase.recent.pop_front(); }
            phase.recent.push_back((timings.nanos[i] / 1_000_000).min(u32::MAX as u64) as u32);
        }
    }

    /// Every registered seat with its liveness, then any other handle that called. `seats` is (handle, retired).
    /// Nothing is written anywhere: it is what this process has seen since it started (`since_ms`).
    /// When this process started (epoch ms): on /health, and in `delta` as the last restart.
    pub fn started_ms(&self) -> i64 {
        self.started_ms
    }

    pub fn presence(&self, seats: &[(String, bool)], now_ms: i64) -> Value {
        let seen = self.seen.lock().map(|s| s.clone()).unwrap_or_default();
        let row = |h: &str, retired: bool| {
            let got = seen.get(h);
            let state = if retired {
                "retired"
            } else {
                match got {
                    Some((at, _, _)) if now_ms - at <= LIVE_S * 1000 => "live",
                    Some((at, _, _)) if now_ms - at <= IDLE_S * 1000 => "idle",
                    _ => "gone",
                }
            };
            json!({"handle": h, "state": state, "last_seen_ms": got.map(|g| g.0), "calls": got.map(|g| g.1).unwrap_or(0), "last_route": got.map(|g| g.2.clone())})
        };
        let mut rows: Vec<Value> = seats.iter().map(|(h, r)| row(h, *r)).collect();
        let mut others: Vec<&String> = seen.keys().filter(|h| !seats.iter().any(|(s, _)| s == *h)).collect();
        others.sort();
        rows.extend(others.into_iter().map(|h| row(h, false)));
        json!({"ok": true, "since_ms": self.started_ms, "now_ms": now_ms, "live_s": LIVE_S, "idle_s": IDLE_S, "seats": rows})
    }

    /// Every known route appears, used or not, so an unused endpoint is visible as zero calls.
    pub fn snapshot(&self, known: &[(&str, &str)], now_ms: i64) -> Value {
        let routes = match self.routes.lock() {
            Ok(r) => r,
            Err(_) => return json!({"ok": false, "error": "metrics unavailable"}),
        };
        let mut keys: Vec<(String, String)> = known.iter().map(|(m, p)| (m.to_string(), p.to_string())).collect();
        for k in routes.keys() {
            if !keys.contains(k) {
                keys.push(k.clone());
            }
        }
        let rows: Vec<Value> = keys
            .into_iter()
            .map(|(method, path)| match routes.get(&(method.clone(), path.clone())) {
                Some(s) => {
                    let mut sorted: Vec<u32> = s.recent.iter().copied().collect();
                    sorted.sort_unstable();
                    let mut callers: Vec<(&String, &u64)> = s.callers.iter().collect();
                    callers.sort_by(|a, b| b.1.cmp(a.1));
                    json!({
                        "method": method, "path": path, "calls": s.calls,
                        "phases": PHASES.iter().enumerate().map(|(i, name)| (name.to_string(), s.phases[i].snapshot())).collect::<serde_json::Map<String, Value>>(),
                        "client_errors": s.client_errors, "server_errors": s.server_errors, "abandoned": s.abandoned,
                        "p50_ms": percentile(&sorted, 0.5), "p95_ms": percentile(&sorted, 0.95),
                        "max_ms": sorted.last().copied().unwrap_or(0), "last_ms": s.last_ms,
                        "callers": callers.into_iter().map(|(h, n)| json!({"handle": h, "calls": n})).collect::<Vec<_>>(),
                    })
                }
                None => json!({"method": method, "path": path, "calls": 0}),
            })
            .collect();
        json!({"ok": true, "since_ms": self.started_ms, "now_ms": now_ms, "window": WINDOW, "routes": rows})
    }
}

/// Route layer: runs only for matched routes, so `path` is the route pattern (`/state/:subject`),
/// never a concrete id. For `/stream` the time is time-to-headers.
pub async fn track(State(app): State<crate::http::App>, req: Request, next: Next) -> Response {
    let method = req.method().as_str().to_string();
    let path = req.extensions().get::<MatchedPath>().map(|p| p.as_str().to_string()).unwrap_or_default();
    let key = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(token_key);
    observe(app.metrics, method, path, key, next.run(req)).await
}

/// Dropping this scope records exactly once, with no invented HTTP response status.
struct RouteGuard {
    metrics: Arc<Metrics>, method: String, path: String, key: Option<[u8; 8]>,
    start: Instant, timings: Arc<Mutex<Timings>>, status: Option<u16>,
}
impl Drop for RouteGuard {
    fn drop(&mut self) {
        let ms = self.start.elapsed().as_millis().min(u32::MAX as u128) as u32;
        let caller = self.key.and_then(|k| self.metrics.handle_for(k));
        self.metrics.record_outcome(&self.method, &self.path, self.status, ms, caller, crate::http::now_ms());
        if let Ok(t) = self.timings.lock() { self.metrics.record_phases(&self.method, &self.path, &t); }
    }
}

pub(crate) async fn observe(metrics: Arc<Metrics>, method: String, path: String, key: Option<[u8; 8]>, future: impl std::future::Future<Output = Response>) -> Response {
    let timings = Arc::new(Mutex::new(Timings::default()));
    let mut guard = RouteGuard { metrics, method, path, key, start: Instant::now(), timings: timings.clone(), status: None };
    let response = TIMINGS.scope(timings, future).await;
    guard.status = Some(response.status().as_u16());
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase_samples_are_bounded_request_sums_and_unused_is_unknown() {
        let m = Metrics::new(0);
        for i in 0..600 {
            let t = Timings { nanos: [0, i * 1_000_000, 0, 0], operations: [0, 2, 0, 0] };
            m.record_phases("GET", "/fold", &t);
        }
        let snap = m.snapshot(&[], 1);
        let p = &snap["routes"][0]["phases"];
        assert_eq!(p["lane_wait"]["operations"], 1200);
        assert_eq!(p["lane_wait"]["samples"], 512);
        assert_eq!(p["lane_wait"]["max_ms"], 599);
        assert_eq!(p["lane_wait"]["p50_ms"], 344);
        assert_eq!(p["heavy_wait"]["samples"], 0);
        assert!(p["heavy_wait"]["p95_ms"].is_null());
    }

    #[tokio::test]
    async fn concurrent_task_scopes_keep_their_own_blocking_timings() {
        let a = Arc::new(Mutex::new(Timings::default()));
        let b = Arc::new(Mutex::new(Timings::default()));
        tokio::join!(
            TIMINGS.scope(a.clone(), async {
                let t = PhaseTimer::start(Phase::HeavyWait);
                tokio::task::yield_now().await;
                drop(t);
            }),
            TIMINGS.scope(b.clone(), async {
                let t = current_timings();
                tokio::task::spawn_blocking(move || { let _run = PhaseTimer::with(t, Phase::Run); }).await.unwrap();
            })
        );
        assert_eq!(a.lock().unwrap().operations, [1, 0, 0, 0]);
        assert_eq!(b.lock().unwrap().operations, [0, 0, 0, 1]);
        assert!(current_timings().is_none());
    }

    #[test]
    fn counts_errors_percentiles_and_callers() {
        let m = Metrics::new(0);
        for ms in 1..=100 {
            m.record("GET", "/search", 200, ms, Some("rocky".into()), 5);
        }
        m.record("GET", "/search", 404, 7, None, 6);
        m.record("POST", "/observations", 500, 3, Some("bobby".into()), 7);
        let snap = m.snapshot(&[("GET", "/search"), ("GET", "/health")], 9);
        let rows = snap["routes"].as_array().unwrap();
        let recent = &rows[0];
        assert_eq!(recent["calls"], 101);
        assert_eq!(recent["client_errors"], 1);
        assert_eq!(recent["p50_ms"], 50);
        assert_eq!(recent["callers"][0]["handle"], "rocky");
        assert_eq!(recent["callers"][1]["handle"], "anonymous");
        assert_eq!(rows[1]["path"], "/health");
        assert_eq!(rows[1]["calls"], 0, "a known route that was never called still shows");
        assert_eq!(rows[2]["server_errors"], 1, "a route outside the known list is still reported");
    }

    #[test]
    fn a_token_is_attributed_without_being_kept() {
        let m = Metrics::new(0);
        m.remember_handle("secret-token", "taylor-core");
        assert_eq!(m.handle_for(token_key("secret-token")).as_deref(), Some("taylor-core"));
        assert_eq!(m.handle_for(token_key("other")), None);
        let kept = format!("{:?}", m.handles.lock().unwrap().keys().collect::<Vec<_>>());
        assert!(!kept.contains("secret"), "only a hash prefix is stored");
    }

    #[test]
    fn every_route_in_the_router_is_listed() {
        let source = include_str!("http.rs");
        let router = &source[source.find("pub fn router").unwrap()..];
        for line in router.lines().take_while(|l| !l.contains(".with_state")) {
            if let Some(rest) = line.trim().strip_prefix(".route(\"") {
                let path = &rest[..rest.find('"').unwrap()];
                for (verb, method) in [("get(", "GET"), ("post(", "POST")] {
                    if rest.contains(verb) {
                        assert!(
                            crate::http::ROUTES.contains(&(method, path)),
                            "{method} {path} is served but missing from ROUTES"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn presence_is_live_idle_gone_or_retired_from_requests_alone() {
        let m = Metrics::new(0);
        let min = 60_000;
        m.record("GET", "/fold", 200, 3, Some("rocky".into()), 100 * min);
        m.record("GET", "/search", 200, 3, Some("dinesh".into()), 80 * min);
        m.record("GET", "/search", 200, 3, Some("legacy-seat".into()), 10 * min);
        let seats = vec![("rocky".to_string(), false), ("dinesh".to_string(), false), ("taylor-core".to_string(), false), ("rocky-core".to_string(), true)];
        let p = m.presence(&seats, 101 * min);
        let st = |h: &str| p["seats"].as_array().unwrap().iter().find(|r| r["handle"] == h).unwrap()["state"].as_str().unwrap().to_string();
        assert_eq!(st("rocky"), "live", "seen a minute ago");
        assert_eq!(st("dinesh"), "idle", "seen 21 minutes ago");
        assert_eq!(st("taylor-core"), "gone", "never seen since start");
        assert_eq!(st("rocky-core"), "retired", "a revoked seat is retired, whatever it did");
        assert_eq!(st("legacy-seat"), "gone", "a caller outside the registry still shows, 91 minutes ago");
        assert_eq!(p["seats"][0]["last_route"], "GET /fold");
    }

    #[test]
    fn a_rejected_request_is_not_a_sign_of_life() {
        // A revoked or rotated-out token still maps to its old handle in the cache, and the server answers it 401.
        // A stale process retrying it is not the seat running.
        let m = Metrics::new(0);
        let min = 60_000;
        m.record("GET", "/fold", 200, 3, Some("rocky".into()), 10 * min);
        m.record("GET", "/fold", 401, 1, Some("rocky".into()), 100 * min);
        m.record("GET", "/fold", 401, 1, Some("dinesh".into()), 100 * min);
        m.record("POST", "/observations", 403, 1, Some("kin".into()), 100 * min); // authenticated, then refused: it is running
        let seats = vec![("rocky".to_string(), false), ("dinesh".to_string(), false), ("kin".to_string(), false)];
        let p = m.presence(&seats, 101 * min);
        let get = |h: &str| p["seats"].as_array().unwrap().iter().find(|r| r["handle"] == h).unwrap().clone();
        assert_eq!(get("rocky")["state"], "gone", "its last authenticated request was 91 minutes ago");
        assert_eq!(get("rocky")["last_seen_ms"], 10 * min);
        assert_eq!(get("dinesh")["state"], "gone", "a seat that has only ever been refused was never seen");
        assert_eq!(get("dinesh")["calls"], 0);
        assert_eq!(get("kin")["state"], "live", "a 403 comes after authentication");
    }

    #[test]
    fn a_seat_is_retired_only_when_every_key_it_ever_had_is_revoked() {
        let key = |h: &str, revoked: Option<i64>| crate::store::KeyRow { handle: h.into(), pubkey: "k".into(), role: "seat".into(), created_ms: 0, revoked_ms: revoked };
        let keys = vec![
            key("rocky", None), key("rocky", Some(5)), // two devices, one lost: still a seat
            key("old", Some(5)), key("old", Some(6)),  // every key revoked: retired
            key("laptop", Some(5)), key("laptop", None), // the revoked key comes first: still a seat
            key("solo", None),
        ];
        let rows = seat_rows(&keys);
        let get = |h: &str| rows.iter().find(|(n, _)| n == h).unwrap().1;
        assert!(!get("rocky") && !get("laptop") && !get("solo"));
        assert!(get("old"));
        assert_eq!(rows.len(), 4, "one row per seat");
    }
}
