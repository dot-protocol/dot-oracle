//! Bounded wake projection. It owns no state: every row comes from the native brief.
use serde_json::{json, Value};

pub const MAX_RESPONSE_BYTES: usize = 15 * 1024;

fn short(v: &Value, max: usize) -> String {
    let s = v.as_str().unwrap_or("");
    if s.len() <= max {
        return s.to_owned();
    }
    let mut end = max.saturating_sub(3).min(s.len());
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

fn rows(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or(&[])
}

fn task(h: &Value) -> Value {
    json!({"id":short(&h["id"],128), "subject":short(&h["subject"],160),
        "goal":short(&h["task"]["goal"],180), "handoff_to":h["task"]["handoff_to"], "at_ms":h["at_ms"], "native":h["task"]["schema"]=="task/1",
        "state":short(&h["state"],24), "room":short(&h["channel"],80),
        "note":short(&h["note"],180), "next":h["next_touch"].as_str().map(|_|short(&h["next_touch"],40))})
}

fn group(all: &[Value], states: &[&str], limit: usize) -> Value {
    let mut matching: Vec<&Value> = all
        .iter()
        .filter(|h| states.contains(&h["state"].as_str().unwrap_or("")))
        .collect();
    matching.sort_by_key(|h| std::cmp::Reverse(h["at_ms"].as_i64().unwrap_or(0)));
    json!({"rows":matching.iter().take(limit).map(|h|task(h)).collect::<Vec<_>>(),
        "total":matching.len(), "more":matching.len().saturating_sub(limit),
        "read":"oracle_task owner=<seat> (page with offset)"})
}

fn project(b: &Value, limit: usize) -> Value {
    let id = &b["identity_head"];
    let kernel = &id["persona"]["text"];
    let source_heads = b["work"]
        .get("task_list")
        .unwrap_or(&b["work"]["head_list"]);
    let heads = rows(source_heads);
    let ask_rows = rows(&b["asks"]["rows"]);
    let mut recent_asks: Vec<&Value> = ask_rows.iter().collect();
    recent_asks.sort_by_key(|h| std::cmp::Reverse(h["created_ms"].as_i64().unwrap_or(0)));
    let mut offered = Vec::new();
    for h in recent_asks.iter().take(limit) {
        offered.push(
            json!({"id":short(&h["id"],128), "room":short(&h["room"],80),
            "from":short(&h["from"],80), "ask":short(&h["ask"],24), "text":short(&h["card"],180),
            "gap":short(&h["gap"],120)}),
        );
    }
    let pages = rows(&b["identity_fold"]["pages"]);
    let mut problems: Vec<String> = rows(&id["problems"])
        .iter()
        .take(3)
        .map(|p| short(p, 180))
        .collect();
    if !id["persona"]["text"].is_string() {
        problems.push(
            "No verified persona text available; read identity before assuming a persona.".into(),
        );
    }
    let waiting: Vec<&Value> = ["open", "old"]
        .iter()
        .flat_map(|k| rows(&b["mine"][k]))
        .filter(|r| r["ask"] == "decide")
        .collect();
    let resume_text = short(&b["resume"]["text"], 1000);
    let now = b["now_ms"].as_i64().unwrap_or(0);
    let stale = heads.iter().filter(|h| h["task"]["schema"]=="task/1" && oracle_proto::task::active(h["state"].as_str().unwrap_or("")) && h["at_ms"].as_i64().is_some_and(|at| now.saturating_sub(at) > oracle_proto::task::STALE_MS)).count();
    let working = group(heads, &["working", "running"], limit.max(1));
    json!({"schema":"wake/1", "seat":short(&b["seat"],80), "now":short(&b["now"],40), "local":short(&b["local"],80),
        "identity":short(&b["identity"],240),
        "identity_head":{"id":short(&id["id"],128), "persona":short(&id["persona"]["id"],128),
            "kernel":short(kernel,1600), "cut":kernel.as_str().is_some_and(|s|s.len()>1600),
            "problems":problems, "more_problems":rows(&id["problems"]).len().saturating_sub(3),
            "stale":id["persona"]["stale"]==true, "read":"oracle_get <persona>; ox identity"},
        "work":{"stale":stale,"stale_meaning":"Active native tasks with no revision for 30 minutes; still active, never auto-completed.","working_conflict":working["total"].as_u64().unwrap_or(0)>1,
            "working":working,
            "active":group(heads,&["taken","open","stuck","blocked","handed"],limit),
            "ended":group(heads,&["done","failed","dropped"],limit.min(2)),
            "unclassified":heads.iter().filter(|h|!matches!(h["state"].as_str().unwrap_or(""),
                "working"|"running"|"taken"|"open"|"stuck"|"blocked"|"done"|"failed"|"dropped"|"handed")).count(),
            "overdue":b["work"]["overdue"].as_u64().unwrap_or(0),
            "unavailable":!source_heads.is_array() || b["work"]["error"].as_str().is_some_and(|e| !e.is_empty()),
            "error":short(&b["work"]["error"],240)},
        "offered":{"rows":offered, "total":ask_rows.len(), "more":ask_rows.len().saturating_sub(limit),
            "older":b["asks"]["older"].as_u64().unwrap_or(0), "capped":b["asks"]["capped"]==true,
            "error":short(&b["asks"]["error"],240), "read":"oracle_inbox; oracle_thread <id>",
            "meaning":"Messages and asks are offers, not accepted tasks."},
        "resume":{"id":short(&b["resume"]["id"],128), "text":resume_text,
            "whole":b["resume"]["whole"]==true && b["resume"]["text"].as_str().is_none_or(|s|s.len()<=1000),
            "read":"oracle_get <id>"},
        "history":{"identity_fold":{"ids":pages.iter().take(4).map(|p|short(&p["id"],128)).collect::<Vec<_>>(),
                "total":pages.len(),"more":pages.len().saturating_sub(4)},
            "canon":short(&b["canon"]["id"],128),
            "law":{"total":b["law"]["total"].as_u64(), "error":short(&b["law"]["error"],180), "read":"ox brief --full"},
            "read":"oracle_brief full=true; ox brief --full"},
        "decisions":{"total":waiting.len(),"more":waiting.len().saturating_sub(limit.min(2)),
            "rows":waiting.iter().take(limit.min(2)).map(|r|json!({"id":short(&r["id"],128),"text":short(&r["card"],180)})).collect::<Vec<_>>()},
        "cortex":{"approved_nodes":b["cortex"]["approved_nodes"].as_u64(), "pending_marks":b["cortex"]["pending_marks"].as_u64(),
            "error":short(&b["cortex"]["error"],180)},
        "outbox":b["outbox"].as_u64().unwrap_or(0),
        "protocol":"Read this after wake/compaction. Recover the working task and read cited sources before acting. Use the task states exposed by tools/list; record outcome with evidence. Legacy running/blocked are shown as working/stuck. Offers are not commitments; delivery is not acceptance. Persona grants no permissions.",
        "budget":{"max_response_bytes":MAX_RESPONSE_BYTES,"coverage":"Bounded projection; read full sources by ID. No signed records were rewritten."}})
}

/// Both the visible prose and structured payload count against the same limit.
pub fn compact(b: &Value) -> Value {
    for limit in [5, 3, 1, 0] {
        let v = project(b, limit);
        let result = json!({"content":[{"type":"text","text":render(&v)}],"structuredContent":v,"isError":false});
        if serde_json::to_vec(&result).expect("JSON value").len() <= MAX_RESPONSE_BYTES {
            return result["structuredContent"].clone();
        }
    }
    // All text fields are bounded even when source strings contain escaped control bytes.
    // Keep identity/source addresses; callers can read the authoritative records whole.
    let v = project(b, 0);
    let count_group = |key: &str| json!({"rows":[],"total":v["work"][key]["total"],"more":v["work"][key]["total"]});
    json!({"schema":"wake/1","seat":short(&v["seat"],80),"now":short(&v["now"],40),"local":"","identity":"",
        "identity_head":{"id":v["identity_head"]["id"],"persona":v["identity_head"]["persona"],
            "kernel":short(&v["identity_head"]["kernel"],240),"cut":true,"problems":["Response budget reached; read full identity and diagnostics."],"stale":v["identity_head"]["stale"]},
        "work":{"working":count_group("working"),"active":count_group("active"),"ended":count_group("ended"),
            "working_conflict":v["work"]["working_conflict"],"unavailable":v["work"]["unavailable"],"error":short(&v["work"]["error"],120), "overdue":v["work"]["overdue"]},
        "offered":{"rows":[],"total":v["offered"]["total"],"more":v["offered"]["total"],"older":v["offered"]["older"],"capped":true,"error":short(&v["offered"]["error"],120)},
        "decisions":{"rows":[],"total":v["decisions"]["total"],"more":v["decisions"]["total"]},
        "resume":{"id":v["resume"]["id"],"text":short(&v["resume"]["text"],160),"whole":false},
        "outbox":v["outbox"],"protocol":"Budget fallback. Read oracle_brief full=true or cited records before acting. Missing detail does not mean idle or resolved.",
        "budget":{"max_response_bytes":MAX_RESPONSE_BYTES,"cut":true,"read":"oracle_brief full=true"}})
}

pub fn render(v: &Value) -> String {
    let s = |p: &Value| p.as_str().unwrap_or("").to_owned();
    let mut out = format!(
        "ox brief · {} · now {} (Oracle clock){}\nIDENTITY   {} · {}\nWHO I AM · {} · {}\n{}\n",
        s(&v["seat"]),
        crate::short_at(&s(&v["now"])),
        if v["local"] != "" {
            format!(" · local {}", s(&v["local"]))
        } else {
            String::new()
        },
        s(&v["seat"]),
        s(&v["identity"]),
        s(&v["identity_head"]["id"]),
        s(&v["identity_head"]["persona"]),
        s(&v["identity_head"]["kernel"])
    );
    if v["identity_head"]["cut"] == true {
        out.push_str("Persona excerpt; read source for the complete text.\n");
    }
    if v["identity_head"]["stale"] == true || !rows(&v["identity_head"]["problems"]).is_empty() {
        out += &format!("Identity warning: {}\n", v["identity_head"]["problems"]);
    }
    for (key, title) in [
        ("working", "WORKING"),
        ("active", "ACTIVE"),
        ("ended", "ENDED"),
    ] {
        let g = &v["work"][key];
        out += &format!("{title} · {}\n", g["total"]);
        for h in rows(&g["rows"]) {
            out += &format!(
                "  {} [{}] {} · {} · next {}\n",
                s(&h["subject"]),
                s(&h["state"]),
                s(&h["note"]),
                s(&h["id"]),
                s(&h["next"])
            );
        }
        if g["more"].as_u64().unwrap_or(0) > 0 {
            out += &format!("  +{} more; oracle_task owner=<seat>\n", g["more"]);
        }
    }
    if v["work"]["stale"].as_u64().unwrap_or(0) > 0 {
        out += &format!("STALE · {} active native tasks untouched for 30 minutes; review, not done.\n", v["work"]["stale"]);
    }
    if v["work"]["working_conflict"] == true {
        out.push_str("CONFLICT: several tasks are marked working; reconcile before taking more.\n");
    }
    if v["work"]["unavailable"] == true {
        out.push_str(
            "Task details unavailable; read oracle_task. Do not infer idle from missing data.\n",
        );
    }
    if v["work"]["error"] != "" {
        out += &format!("Task read error: {}\n", s(&v["work"]["error"]));
    }
    if v["work"]["overdue"].as_u64().unwrap_or(0) > 0 {
        out += &format!("OVERDUE · {} tasks need review\n", v["work"]["overdue"]);
    }
    out += &format!(
        "OFFERED · {} (+{} older; {} more)\n",
        v["offered"]["total"], v["offered"]["older"], v["offered"]["more"]
    );
    for a in rows(&v["offered"]["rows"]) {
        out += &format!(
            "  {} · {} · {}\n",
            s(&a["id"]),
            s(&a["from"]),
            s(&a["text"])
        );
    }
    if v["offered"]["error"] != "" {
        out += &format!("Offer read error: {}\n", s(&v["offered"]["error"]));
    }
    if v["offered"]["capped"] == true {
        out.push_str("Offer scan capped: more may be missing; read oracle_inbox.\n");
    }
    if v["decisions"]["total"].as_u64().unwrap_or(0) > 0 {
        out += &format!("WAITING FOR DECISIONS · {}\n", v["decisions"]["total"]);
        for r in rows(&v["decisions"]["rows"]) {
            out += &format!("  {} · {}\n", s(&r["id"]), s(&r["text"]));
        }
    }
    for (title, err) in [
        ("LAW", &v["history"]["law"]["error"]),
        ("CORTEX", &v["cortex"]["error"]),
    ] {
        if err.as_str().is_some_and(|e| !e.is_empty()) {
            out += &format!("{title} read error: {}\n", s(err));
        }
    }
    out += &format!(
        "PROTOCOL\n{}\nRESUME · {}{}\n{}\n",
        s(&v["protocol"]),
        s(&v["resume"]["id"]),
        if v["resume"]["whole"] == true {
            ""
        } else {
            " · excerpt, read source"
        },
        s(&v["resume"]["text"])
    );
    out.push_str("Full history and omitted sources: oracle_brief full=true.\n");
    if v["outbox"].as_u64().unwrap_or(0) > 0 {
        out += &format!("UNSENT · {} queued writes; oracle_flush\n", v["outbox"]);
    }
    out
}
