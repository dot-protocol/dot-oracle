//! Black-box acceptance for the default wake response, shared by ox MCP and HTTP MCP.
//! The 15 KiB gate is deliberately red on 6169c74. Do not weaken it to bless that
//! baseline: the task-first brief must satisfy it before this branch is integrated.
use oracle_mcp::{brief_compact, brief_render};
use serde_json::{json, Value};

const WAKE_BYTES: usize = 15 * 1024;

fn crowded_brief() -> Value {
    let rows: Vec<Value> = (0..200)
        .map(|n| {
            json!({"id": format!("OBS-offer-{n}"), "room": "oracle", "from": "rocky",
            "ask": "act", "card": "Review this proposal and its evidence. ".repeat(5)})
        })
        .collect();
    let fold = "Historical identity detail — जीवन 🧭.\n".repeat(500);
    json!({
        "now": "2026-11-15T05:45:00.000Z", "now_ms": 1794721500000_i64,
        "seat": "emmy", "identity": "emmy · verified own-seat identity",
        "identity_head": {"id": "OBS-identity", "at_ms": 1792000000000_i64,
            "head": {"seat": "emmy", "purpose": "Build and verify with Blaze",
                "persona": "OBS-persona"},
            "persona": {"id": "OBS-persona", "text": "Warm, direct, curious.", "stale": false},
            "problems": []},
        "identity_fold": {"pages": [{"id": "OBS-fold", "title": "Older grounding",
            "at_ms": 1792000000000_i64, "bytes": fold.len(), "markdown": fold}],
            "cut": [], "problems": []},
        "state": {"state": "alive", "heads": ["OBS-state"], "fields": {"purpose": "Build and verify"}},
        "asks": {"rows": rows, "older": 0, "capped": false},
        "mine": {"open": rows, "old": [], "answered": []},
        "resume": {"id": "OBS-resume", "written": "1h ago", "whole": true,
            "text": "Earlier result — 再開. ".repeat(400)},
        "work": {"heads": 40, "overdue": 18, "cards": []},
        "outbox": 0
    })
}

fn response(b: &Value, full: bool) -> Value {
    // The production tools/call result shape: both values are supplied to clients.
    json!({"content": [{"type": "text", "text": brief_render(b, full)}],
        "structuredContent": if full {b.clone()} else {brief_compact(b)}, "isError": false})
}

#[test]
fn default_wake_bounds_the_complete_mcp_payload_not_just_visible_prose() {
    let result = response(&crowded_brief(), false);
    let bytes = serde_json::to_vec(&result).unwrap().len();
    assert!(bytes <= WAKE_BYTES,
        "default MCP wake is {bytes} UTF-8 bytes; budget is {WAKE_BYTES}. Text and structuredContent both count.");
    let serialized = result.to_string();
    assert!(
        serialized.contains("OBS-identity"),
        "retain the identity source"
    );
    assert!(
        serialized.contains("OBS-fold"),
        "historical material must remain retrievable by ID"
    );
    assert!(
        serialized.contains("OBS-resume"),
        "retain the continuation source"
    );
    assert!(
        serialized.contains("more") || serialized.contains("cut"),
        "omissions require explicit coverage, never pretend the offered list is empty"
    );
}

#[test]
fn explicit_full_read_keeps_the_history_available() {
    let source = crowded_brief();
    let result = response(&source, true);
    assert_eq!(
        result["structuredContent"]["identity_fold"],
        source["identity_fold"]
    );
    assert_eq!(result["structuredContent"]["resume"], source["resume"]);
    assert_eq!(
        result["structuredContent"]["asks"]["rows"]
            .as_array()
            .unwrap()
            .len(),
        200
    );
}

#[test]
fn compacting_is_a_projection_and_does_not_rewrite_signed_sources() {
    let source = crowded_brief();
    let before = source.clone();
    let _ = response(&source, false);
    assert_eq!(source, before);
}

#[test]
fn current_work_comes_from_task_heads_not_stale_now_prose() {
    let mut source = crowded_brief();
    source["now_head"] = json!({"now":{"task":"OBSOLETE TASK MUST NOT WIN"}});
    source["work"]["head_list"] = json!([
        {"id":"OBS-work","subject":"native-integration","state":"running","at_ms":2,"note":"Check native MCP"},
        {"id":"OBS-done","subject":"review","state":"done","at_ms":1}
    ]);
    let projected = brief_compact(&source);
    assert_eq!(projected["work"]["working"]["rows"][0]["id"], "OBS-work");
    assert_eq!(projected["work"]["ended"]["rows"][0]["id"], "OBS-done");
    let text = brief_render(&source, false);
    assert!(text.contains("native-integration"));
    assert!(!text.contains("OBSOLETE TASK"));
    assert!(text.find("WHO I AM").unwrap() < text.find("WORKING").unwrap());
}

#[test]
fn concurrent_legacy_work_is_visible_as_a_conflict_not_hidden() {
    let mut source = crowded_brief();
    source["work"]["head_list"] = json!([
        {"subject":"one","state":"running","at_ms":1},
        {"subject":"two","state":"working","at_ms":2}
    ]);
    let projected = brief_compact(&source);
    assert_eq!(projected["work"]["working_conflict"], true);
    assert_eq!(projected["work"]["working"]["total"], 2);
    assert!(brief_render(&source, false).contains("CONFLICT"));
}

#[test]
fn escaped_and_multibyte_text_cannot_bypass_wire_budget() {
    for text in [
        "\u{0001}".repeat(8000),
        "🧭".repeat(8000),
        "\\\"".repeat(8000),
    ] {
        let mut source = crowded_brief();
        source["identity_head"]["persona"]["text"] = json!(text);
        source["resume"]["text"] = json!(text);
        source["work"]["head_list"] = json!((0..30)
            .map(|n| json!({
                "id":format!("OBS-work-{n}"),"subject":text,"note":text,"state":"running"
            }))
            .collect::<Vec<_>>());
        let result = response(&source, false);
        assert!(serde_json::to_vec(&result).unwrap().len() <= oracle_mcp::wake::MAX_RESPONSE_BYTES);
        assert_eq!(result["structuredContent"]["work"]["working"]["total"], 30);
        assert!(result.to_string().contains("OBS-persona"));
    }
}

#[test]
fn wake_shows_new_offers_before_the_historical_backlog() {
    let mut source = crowded_brief();
    source["asks"]["rows"].as_array_mut().unwrap().push(json!({
        "id":"OBS-current-request","created_ms":1794721500000_i64,
        "from":"rocky","room":"dot","ask":"reply","card":"Who owns the keeper fix?"
    }));
    let projected = brief_compact(&source);
    assert_eq!(projected["offered"]["rows"][0]["id"],"OBS-current-request");
    assert_eq!(projected["offered"]["total"],201);
    assert!(projected["offered"]["more"].as_u64().unwrap() > 0);
}

#[test]
fn failed_task_reads_are_not_reported_as_idle() {
    let mut source = crowded_brief();
    // brief_value retains an empty task_list even when the remote read fails.
    source["work"]["task_list"] = json!([]);
    source["work"]["error"] = json!("permission denied");
    assert_eq!(brief_compact(&source)["work"]["unavailable"], true);
    let result = brief_render(&source, false);
    assert!(result.contains("permission denied"));
    assert!(result.contains("Do not infer idle"));
}

#[test]
fn budget_fallback_preserves_failed_reads_and_unsent_writes() {
    let mut source = crowded_brief();
    let escaped = "\u{0001}".repeat(8000);
    source["identity_head"]["persona"]["text"] = json!(escaped);
    source["resume"]["text"] = json!(escaped);
    source["work"]["task_list"] = json!([]);
    source["work"]["error"] = json!("task transport unavailable");
    source["asks"]["error"] = json!("asks transport unavailable");
    source["outbox"] = json!(2);
    let result = response(&source, false);
    assert_eq!(result["structuredContent"]["budget"]["cut"], true);
    assert_eq!(result["structuredContent"]["work"]["unavailable"], true);
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("task transport unavailable"));
    assert!(text.contains("asks transport unavailable"));
    assert!(text.contains("UNSENT · 2"));
    assert!(serde_json::to_vec(&result).unwrap().len() <= WAKE_BYTES);
}

#[test]
fn native_work_recovers_goal_pending_handoff_and_staleness() {
    let mut b=crowded_brief();
    b["work"]["head_list"]=json!([
        {"id":"OBS-current","subject":"bridge","state":"working","at_ms":1794710000000_i64,
         "task":{"schema":"task/1","goal":"Meet Maud with clay"}},
        {"id":"OBS-offered","subject":"handoff","state":"handed","at_ms":1794721499000_i64,
         "task":{"schema":"task/1","goal":"Check route","handoff_to":"rocky"}}
    ]);
    let v=brief_compact(&b);
    assert_eq!(v["work"]["working"]["rows"][0]["goal"],"Meet Maud with clay");
    assert_eq!(v["work"]["active"]["total"],1);
    assert_eq!(v["work"]["active"]["rows"][0]["handoff_to"],"rocky");
    assert_eq!(v["work"]["ended"]["total"],0);
    assert_eq!(v["work"]["stale"],1);
    assert_eq!(v["identity_head"]["persona"],"OBS-persona");
    assert!(brief_render(&b,false).contains("STALE"));
}
