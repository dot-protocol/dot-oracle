//! Native task heads: one signed State history, shared validation at every door.
use serde_json::Value;

pub const SCHEMA: &str = "task/1";
pub const STATES: &[&str] = &["open", "working", "stuck", "done", "failed", "dropped", "handed"];
pub const MAX_ACTIVE: i64 = 5;
pub const STALE_MS: i64 = 30 * 60 * 1000;
pub fn native(v: &Value) -> bool { v["schema"] == SCHEMA }
pub fn active(state: &str) -> bool { matches!(state, "open" | "working" | "stuck" | "handed") }
pub fn ended(state: &str) -> bool { matches!(state, "done" | "failed" | "dropped") }
fn text<'a>(v: &'a Value, key: &str, max: usize) -> Result<&'a str, String> {
    v[key].as_str().filter(|s| !s.trim().is_empty() && s.len() <= max)
        .ok_or_else(|| format!("task {key} must be nonempty text, at most {max} bytes"))
}
fn list(v: &Value, key: &str) -> bool {
    v[key].as_array().is_some_and(|a| !a.is_empty() && a.len() <= 16 && a.iter().all(|s| s.as_str().is_some_and(|s| !s.trim().is_empty() && s.len() <= 600)))
}
pub fn validate(v: &Value, now: i64) -> Result<(), String> {
    if !native(v) { return Err("expected task/1".into()); }
    text(v,"subject",200)?; text(v,"owner",80)?; text(v,"goal",2000)?;
    let state = text(v,"state",20)?;
    if !STATES.contains(&state) { return Err("unknown native task state".into()); }
    if active(state) {
        let next = text(v,"next_touch",40)?;
        let ms = crate::parse_when(next).ok_or("task next_touch must be a date, date/time or unix ms")?;
        if state == "stuck" && (ms.saturating_add(86_400_000) < now || ms > now.saturating_add(3 * 86_400_000)) {
            return Err("stuck task needs a recheck within three days".into());
        }
    }
    if state == "done" && !list(v,"evidence") { return Err("done needs evidence references".into()); }
    if matches!(state,"failed"|"dropped"|"stuck") || v["reopen"] == true || v["handoff_response"] == "decline" { text(v,"reason",2000)?; }
    if state == "stuck" {
        if !list(v,"needs") { return Err("stuck needs a dependency or responsible seat".into()); }
        text(v,"check",2000)?;
    }
    if state == "handed" {
        let to = text(v,"handoff_to",80)?;
        if to == v["owner"].as_str().unwrap_or("") { return Err("handoff recipient must be another seat".into()); }
    } else if !v["handoff_to"].is_null() { return Err("handoff_to belongs only to a pending handed task".into()); }
    if !v["handoff_response"].is_null() && !v["handoff_response"].is_string() { return Err("handoff_response must be text".into()); }
    if !v["reopen"].is_null() && !v["reopen"].is_boolean() { return Err("reopen must be boolean".into()); }
    if let Some(response) = v["handoff_response"].as_str() {
        if !["accept","decline"].contains(&response) { return Err("handoff_response must be accept or decline".into()); }
    }
    Ok(())
}

/// The transaction checks the current record ID, room, active limits and recipient existence.
/// A handoff keeps its owner until the named recipient explicitly accepts.
pub fn transition(previous: Option<&Value>, next: &Value, actor: &str) -> Result<(), String> {
    let state = next["state"].as_str().unwrap_or("");
    let owner = next["owner"].as_str().unwrap_or("");
    let Some(old) = previous else {
        if owner != actor || !["open","working"].contains(&state) || !next["handoff_response"].is_null() {
            return Err("a task starts open or working, owned by its accepting author".into());
        }
        return Ok(());
    };
    let old_owner = old["owner"].as_str().unwrap_or("");
    let old_state = old["state"].as_str().unwrap_or("");
    if let Some(response) = next["handoff_response"].as_str() {
        if old_state != "handed" || old["handoff_to"] != actor { return Err("only the named recipient can answer this handoff".into()); }
        match response {
            "accept" if owner == actor && ["open","working"].contains(&state) => return Ok(()),
            "decline" if owner == old_owner && state == "open" => return Ok(()),
            _ => return Err("accept takes ownership; decline returns the task open to its existing owner".into()),
        }
    }
    if actor != old_owner || owner != old_owner { return Err("only the current owner can change this task; use an accepted handoff to transfer it".into()); }
    if !native(old) { return Ok(()); } // explicit, compare-and-swapped adoption of a legacy head
    if ended(old_state) {
        if state == old_state { return Ok(()); }
        if next["reopen"] != true || !["open","working"].contains(&state) { return Err("an ended task needs explicit reopen and a reason".into()); }
    }
    if old_state == "handed" && !["handed","open","working","dropped"].contains(&state) {
        return Err("cancel or resolve the pending handoff before ending this work".into());
    }
    Ok(())
}
