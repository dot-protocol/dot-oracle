//! The owner never types an answer (Blaze, 22 Nov 2026: "why can't it be options... where I can click"; Emmy's spec).
//! At the one write door a NEWLY written `ask:act` or `ask:decide` addressed to the active
//! owner offers 2 to 6 valid, distinct options, or (act only) carries `cargo.text_reason`: one non-blank sentence of at most
//! 240 characters saying why this one needs words. docs/BRIDGE-CONTRACT.md § Owner asks. Real signed writes on the real store,
//! plus the real HTTP door.

use ed25519_dalek::SigningKey;
use oracle_proto::{pubkey_hex, Envelope, KeyAction, KeyEvent, Kind};
use oracle_server::asks::{asks_for, StateFilter};
use oracle_server::http::{router, App};
use oracle_server::store::{Principal, Scope, Store};
use serde_json::{json, Value};

const NOW: i64 = 1_800_000_000_000;
const MIN: i64 = 60_000;

fn sk(n: u8) -> SigningKey {
    SigningKey::from_bytes(&[n; 32])
}
fn key_of(who: &str) -> u8 {
    match who {
        "blaze" => 1,
        "rocky" => 2,
        "dinesh" => 3,
        _ => 4,
    }
}
fn store() -> Store {
    let s = Store::memory().unwrap();
    s.init_owner("blaze", &pubkey_hex(&sk(1)), NOW - 100 * MIN).unwrap();
    for (h, k) in [("rocky", 2), ("dinesh", 3), ("emmy", 4)] {
        s.apply_key_event(&KeyEvent::sign(&sk(1), "blaze", KeyAction::Add, h, &pubkey_hex(&sk(k)), NOW - 100 * MIN), NOW - 100 * MIN).unwrap();
    }
    s
}
fn env(room: &str, who: &str, kind: Kind, text: &str, tags: &[&str], cargo: Option<Value>, mins: i64) -> Envelope {
    Envelope::sign(&sk(key_of(who)), room, who, kind, text, cargo.map(|c| c.to_string()), tags.iter().map(|t| t.to_string()).collect(), NOW + mins * MIN)
}
fn send(s: &Store, e: &Envelope, mins: i64) -> Result<String, String> {
    s.write(&Principal { handle: e.author.clone(), scope: Scope::Write }, e, NOW + mins * MIN).map(|r| r.id).map_err(|e| e.to_string())
}
fn say(s: &Store, who: &str, text: &str, tags: &[&str], cargo: Option<Value>, mins: i64) -> Result<String, String> {
    send(s, &env("core", who, Kind::Say, text, tags, cargo, mins), mins)
}
fn act(s: &Store, tags: &[&str], cargo: Option<Value>, mins: i64) -> Result<String, String> {
    let mut t = vec!["ask:act"];
    t.extend_from_slice(tags);
    say(s, "rocky", "Deploy the fix?", &t, cargo, mins)
}
fn opts(n: usize) -> Value {
    json!({"options": (1..=n).map(|i| format!("option {i}")).collect::<Vec<_>>()})
}
fn refused(r: Result<String, String>, what: &str) -> String {
    let e = r.expect_err(what);
    assert!(e.contains("options") || e.contains("text_reason"), "{what}: the refusal says the schema: {e}");
    e
}
fn recommendation() -> Value {
    json!({"option": 1, "why": "safest"})
}

#[test]
fn zero_one_or_two_options_on_an_owner_act() {
    let s = store();
    let e = refused(act(&s, &["to:blaze"], None, 1), "no cargo");
    assert!(e.contains("text_reason"), "the refusal names the text exception: {e}");
    refused(act(&s, &["to:blaze"], Some(json!({"options": []})), 2), "empty list");
    refused(act(&s, &["to:blaze"], Some(opts(1)), 3), "one option");
    refused(act(&s, &["to:blaze"], Some(opts(7)), 4), "seven options");
    act(&s, &["to:blaze"], Some(opts(2)), 5).unwrap();
    act(&s, &["to:blaze"], Some(opts(6)), 6).unwrap();
    // The global decide schema is not weakened: one option is still no decide, for anyone.
    let mut one = opts(1);
    one["recommendation"] = recommendation();
    assert!(say(&s, "rocky", "Pick?", &["ask:decide", "to:blaze"], Some(one.clone()), 7).is_err());
    assert!(say(&s, "rocky", "Pick?", &["ask:decide", "to:dinesh"], Some(one), 8).is_err());
    // An act with a non-list `options` is no list at all.
    refused(act(&s, &["to:blaze"], Some(json!({"options": "yes or no"})), 9), "options as a string");
    refused(act(&s, &["to:blaze"], Some(json!({"options": ["a", 2]})), 10), "a non-string label");
}

#[test]
fn blank_duplicate_and_too_long_labels() {
    let s = store();
    refused(act(&s, &["to:blaze"], Some(json!({"options": ["yes", ""]})), 1), "empty label");
    refused(act(&s, &["to:blaze"], Some(json!({"options": ["yes", "  \t "]})), 2), "whitespace label");
    refused(act(&s, &["to:blaze"], Some(json!({"options": ["Yes", " yes "]})), 3), "duplicate after trim and case");
    refused(act(&s, &["to:blaze"], Some(json!({"options": ["a", "x".repeat(81)]})), 4), "81 characters");
    act(&s, &["to:blaze"], Some(json!({"options": ["a", "x".repeat(80)]})), 5).unwrap();
    // Eighty characters counted as characters, not bytes.
    act(&s, &["to:blaze"], Some(json!({"options": ["a", "é".repeat(80)]})), 6).unwrap();
}

#[test]
fn the_text_exception_is_one_bounded_non_blank_reason() {
    let s = store();
    act(&s, &["to:blaze"], Some(json!({"text_reason": "He must give the new domain name, which no list can hold."})), 1).unwrap();
    act(&s, &["to:blaze"], Some(json!({"text_reason": "r".repeat(240)})), 2).unwrap();
    for (i, bad) in [json!(""), json!("   \n\t"), json!("r".repeat(241)), json!(7), json!(null), json!(["why"])].into_iter().enumerate() {
        refused(act(&s, &["to:blaze"], Some(json!({"text_reason": bad})), 10 + i as i64), "a bad reason");
    }
    // A reason beside one option is two answers to one question: refused. Beside two good options the options win.
    refused(act(&s, &["to:blaze"], Some(json!({"options": ["only"], "text_reason": "words please"})), 20), "one option and a reason");
    refused(act(&s, &["to:blaze"], Some(json!({"options": ["a", "a"], "text_reason": "words please"})), 21), "bad options and a reason");
    act(&s, &["to:blaze"], Some(json!({"options": ["a", "b"], "text_reason": "or tell me more"})), 22).unwrap();
    // A decide has no text mode: a reason does not make one option a decide.
    let c = json!({"options": ["only"], "text_reason": "words please", "recommendation": recommendation()});
    assert!(say(&s, "rocky", "Pick?", &["ask:decide", "to:blaze"], Some(c), 23).is_err());
    let c = json!({"text_reason": "words please"});
    assert!(say(&s, "rocky", "Pick?", &["ask:decide", "to:blaze"], Some(c), 24).is_err());
}

#[test]
fn the_owner_is_found_by_alias_direct_address_and_mention() {
    let s = store();
    // The owner's old label, posted in the alias table by the owner key (alias.rs).
    let table = oracle_server::alias::cargo(&[("blaze-old".to_string(), "blaze".to_string())].into_iter().collect());
    let a = Envelope::sign(&sk(1), oracle_server::alias::ROOM, "blaze", Kind::Say, &format!("{} blaze-old → blaze", oracle_server::alias::FACE), Some(table), vec!["schema:seat-alias/1".into(), "intent:decision".into()], NOW);
    send(&s, &a, 0).unwrap();
    for (i, (tags, text)) in [
        (vec!["to:blaze"], "Deploy?"),
        (vec!["to:@blaze"], "Deploy?"),
        (vec!["to:owner"], "Deploy?"),
        (vec!["to:@owner"], "Deploy?"),
        (vec!["to:dinesh,blaze"], "Deploy?"),
        (vec!["to:blaze-old"], "Deploy?"),
        (vec![], "@blaze deploy the fix?"),
        (vec![], "@owner deploy the fix?"),
        (vec![], "@blaze-old deploy the fix?"),
        (vec!["to:dinesh"], "@dinesh and @blaze, deploy the fix?"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut t = vec!["ask:act"];
        t.extend(tags.iter().copied());
        let e = say(&s, "rocky", text, &t, None, 1 + i as i64).expect_err(&format!("{tags:?} {text}"));
        assert!(e.contains("options") && e.contains("text_reason"), "{tags:?} {text}: {e}");
        let ok = say(&s, "rocky", text, &t, Some(opts(2)), 30 + i as i64);
        assert!(ok.is_ok(), "{tags:?} {text}: two options pass: {ok:?}");
    }
    // Not addressed to him: a mention inside code or a quote, and an email-like at.
    for text in ["run `ssh @blaze` then deploy", "he said \"@blaze\" is gone, deploy", "mail me@blaze.example then deploy"] {
        say(&s, "rocky", text, &["ask:act"], None, 61).unwrap_or_else(|e| panic!("{text}: {e}"));
    }
}

#[test]
fn asks_that_are_not_owner_asks_are_unaffected() {
    let s = store();
    act(&s, &["to:dinesh"], None, 1).unwrap();
    act(&s, &[], None, 2).unwrap();
    say(&s, "rocky", "@dinesh deploy?", &["ask:act"], None, 3).unwrap();
    for ask in ["ask:reply", "ask:read", "ask:none", "ask:review"] {
        let mut t = vec![ask, "to:blaze"];
        if ask == "ask:review" {
            t.push("ref:abc1234");
        }
        say(&s, "rocky", "Look at this.", &t, None, 4).unwrap_or_else(|e| panic!("{ask}: {e}"));
    }
    // Owner-addressed acts are the only thing the rule binds; a plain note to him stays a note.
    say(&s, "rocky", "@blaze the build is green.", &[], None, 5).unwrap();
}

#[test]
fn the_owner_s_own_messages_are_exempt() {
    let s = store();
    // Policy: the rule protects the owner from typing; what the owner writes is not an ask TO him.
    say(&s, "blaze", "Note to self: deploy.", &["ask:act", "to:blaze"], None, 1).unwrap();
    say(&s, "blaze", "@rocky deploy the fix", &["ask:act", "to:rocky"], None, 2).unwrap();
    say(&s, "blaze", "@blaze remember", &["ask:act"], None, 3).unwrap();
}

#[test]
fn an_annotation_cannot_turn_a_message_into_an_option_less_owner_ask() {
    let s = store();
    let note = |who: &str, id: &str, set: &[&str], mins: i64| {
        let mut t = vec![format!("annotates:{id}")];
        t.extend(set.iter().map(|x| x.to_string()));
        let t: Vec<&str> = t.iter().map(String::as_str).collect();
        send(&s, &env("core", who, Kind::Annotate, "reclassify", &t, None, mins), mins)
    };
    // A message to him with no ask, turned into an act or a decide.
    let plain = say(&s, "rocky", "@blaze the domain is ready", &[], None, 1).unwrap();
    refused(note("rocky", &plain, &["set:ask=act"], 2), "set:ask=act");
    refused(note("dinesh", &plain, &["set:ask=decide"], 3), "set:ask=decide");
    // An option-less act to someone else, re-addressed to him.
    let other = act(&s, &["to:dinesh"], None, 4).unwrap();
    refused(note("rocky", &other, &["set:to=blaze"], 5), "set:to=blaze");
    refused(note("rocky", &other, &["set:to=owner"], 6), "set:to=owner");
    // Both at once.
    let both = say(&s, "rocky", "ready?", &[], None, 7).unwrap();
    refused(note("rocky", &both, &["set:ask=act", "set:to=blaze"], 8), "both");
    // With options in the message's own cargo, the same annotations pass; so do unrelated ones.
    let with = say(&s, "rocky", "@blaze which colour?", &[], Some(opts(2)), 9).unwrap();
    note("rocky", &with, &["set:ask=act"], 10).unwrap();
    note("rocky", &plain, &["set:done=none"], 11).unwrap();
    let to_other = say(&s, "rocky", "@dinesh deploy?", &[], None, 12).unwrap();
    note("rocky", &to_other, &["set:ask=act"], 13).unwrap();
}

#[test]
fn a_retry_of_a_stored_write_keeps_its_receipt_and_a_stranger_is_not_given_it() {
    let s = store();
    // The receipt of a write made before the rule: stored as a plain act, retried with the same operation id.
    let old = env("core", "rocky", Kind::Say, "Deploy?", &["ask:act", "to:dinesh"], None, 1);
    let first = send(&s, &old, 1).unwrap();
    let mut retry = env("core", "rocky", Kind::Say, "Deploy?", &["ask:act", "to:blaze"], None, 2);
    retry.client_op = old.client_op.clone();
    let retry = retry.resign(&sk(2), NOW + 2 * MIN);
    let r = s.write(&Principal { handle: "rocky".into(), scope: Scope::Write }, &retry, NOW + 2 * MIN).unwrap();
    assert!(r.duplicate && r.id == first, "the original author and room get the original receipt");
    // A new write is bound.
    refused(act(&s, &["to:blaze"], None, 3), "a new write");
    // Another seat, or another room, with the same operation id gets no receipt and no bypass.
    let mut other_author = env("core", "dinesh", Kind::Say, "Deploy?", &["ask:act", "to:blaze"], None, 4);
    other_author.client_op = old.client_op.clone();
    let other_author = other_author.resign(&sk(3), NOW + 4 * MIN);
    let e = s.write(&Principal { handle: "dinesh".into(), scope: Scope::Write }, &other_author, NOW + 4 * MIN).unwrap_err().to_string();
    assert!(e.contains("options"), "no bypass for a changed principal: {e}");
    let mut other_room = env("elsewhere", "rocky", Kind::Say, "Deploy?", &["ask:act", "to:blaze"], None, 5);
    other_room.client_op = old.client_op.clone();
    let other_room = other_room.resign(&sk(2), NOW + 5 * MIN);
    let e = s.write(&Principal { handle: "rocky".into(), scope: Scope::Write }, &other_room, NOW + 5 * MIN).unwrap_err().to_string();
    assert!(e.contains("options"), "no bypass for a changed room: {e}");
    // The same valid write sent twice is one record.
    let good = env("core", "rocky", Kind::Say, "Deploy?", &["ask:act", "to:blaze"], Some(opts(2)), 6);
    let a = s.write(&Principal { handle: "rocky".into(), scope: Scope::Write }, &good, NOW + 6 * MIN).unwrap();
    let b = s.write(&Principal { handle: "rocky".into(), scope: Scope::Write }, &good, NOW + 6 * MIN).unwrap();
    assert!(!a.duplicate && b.duplicate && a.id == b.id);
}

#[test]
fn an_act_with_options_is_drawn_like_a_decide_and_a_text_act_says_why() {
    let s = store();
    let a = act(&s, &["to:blaze"], Some(json!({"options": ["Yes, ship", "Wait for CI"]})), 1).unwrap();
    let t = act(&s, &["to:blaze"], Some(json!({"text_reason": "Needs the new domain name."})), 2).unwrap();
    // A choice answers an act as it answers a decide.
    say(&s, "blaze", "Wait for CI", &[&format!("reply:{a}"), "choice:2"], None, 3).unwrap();
    let rows = asks_for(&s, "blaze", None, StateFilter::All, NOW + 4 * MIN).unwrap();
    let all: Vec<_> = rows.waiting_on_me.iter().chain(rows.done_today.iter()).chain(rows.acked.iter()).collect();
    let row = all.iter().find(|r| r.id == a).expect("the act is on his list");
    let d = row.decide.as_ref().expect("an act with options carries the decide view the Bridge draws as buttons");
    assert_eq!(d["options"], json!(["Yes, ship", "Wait for CI"]));
    assert_eq!(d["chosen"], "Wait for CI");
    assert_eq!(row.choice, Some(2));
    let row = all.iter().find(|r| r.id == t).expect("the text act is on his list");
    assert!(row.decide.is_none() && row.options.is_empty());
    assert_eq!(row.text_reason.as_deref(), Some("Needs the new domain name."));
    assert_eq!(row.ask, "act");
}

/// The same refusal through the real HTTP door (`POST /observations`, which `ox` and the MCP both call).
#[test]
fn raw_http_agrees_with_the_store() {
    let store = store();
    let tok = store.mint_token("rocky", Scope::Write, "rocky", 3).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let mut app = App::new(store);
    app.self_url = base.clone();
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(async move {
            let l = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(l, router(app)).await.unwrap();
        })
    });
    let now = oracle_server::http::now_ms();
    let post = |cargo: Option<Value>| {
        let e = Envelope::sign(&sk(2), "core", "rocky", Kind::Say, "Deploy?", cargo.map(|c| c.to_string()), vec!["ask:act".into(), "to:blaze".into()], now);
        match ureq::post(&format!("{base}/observations")).set("Authorization", &format!("Bearer {tok}")).send_json(serde_json::to_value(&e).unwrap()) {
            Ok(r) => (r.status(), r.into_string().unwrap_or_default()),
            Err(ureq::Error::Status(c, r)) => (c, r.into_string().unwrap_or_default()),
            Err(e) => panic!("{e}"),
        }
    };
    let (code, body) = post(None);
    assert_eq!(code, 422, "{body}");
    assert!(body.contains("text_reason") && body.contains("options"), "{body}");
    assert_eq!(post(Some(opts(1))).0, 422);
    assert_eq!(post(Some(opts(2))).0, 200);
    assert_eq!(post(Some(json!({"text_reason": "needs a name"}))).0, 200);
}

#[test]
fn emmy_say_annotation_must_not_bypass_owner_options() {
 let s=store();
 let id=say(&s,"rocky","Ready.",&[],None,1).unwrap();
 let result=say(&s,"rocky","Reclassify",&[&format!("annotates:{id}"),"set:ask=act","set:to=blaze"],None,2);
 assert!(result.is_err(),"Say annotation bypassed owner options: {result:?}");
}
#[test]
fn emmy_sequential_annotations_must_validate_effective_state() {
 let s=store();
 let id=say(&s,"rocky","Ready.",&[],None,1).unwrap();
 let tag=format!("annotates:{id}");
 let a=env("core","rocky",Kind::Annotate,"Classify",&[&tag,"set:ask=act"],None,2);
 send(&s,&a,2).unwrap();
 let b=env("core","rocky",Kind::Annotate,"Address",&[&tag,"set:to=blaze"],None,3);
 let result=send(&s,&b,3);
 if result.is_ok() {
   let rows=asks_for(&s,"blaze",None,StateFilter::All,NOW+4*MIN).unwrap();
   let row=rows.waiting_on_me.iter().find(|r|r.id==id).expect("effective optionless ask reaches owner inbox");
   assert_eq!(row.ask,"act"); assert!(row.options.is_empty());
 }
 assert!(result.is_err(),"Sequential annotations bypassed owner options: {result:?}");
}
#[test]
fn emmy_valid_act_options_with_numbered_prose_must_pass() {
 let s=store();
 let result=say(&s,"rocky","Choose: 1. Ship 2. Wait. I recommend 1.",&["ask:act","to:blaze"],Some(opts(2)),1);
 assert!(result.is_ok(),"Valid act options refused: {result:?}");
}
#[test]
fn emmy_multi_act_preserves_picks() {
 // Emmy's finding 4 allowed either answer; Rocky chose: tick boxes are a decide's alone, so a multi act is refused at the
 // door and no accepted act can lose its picks. A tick-box decide still keeps them.
 let s=store();
 let e=act(&s,&["to:blaze"],Some(json!({"options":["A","B"],"multi":true})),1).unwrap_err();
 assert!(e.to_string().contains("tick boxes"),"{e}");
}
#[test]
fn emmy_decide_tag_cannot_skip_annotation_guard() {
 let s=store();
 let id=say(&s,"rocky","Ready.",&[],None,1).unwrap();
 let result=say(&s,"rocky","Reclassify",&[&format!("annotates:{id}"),"set:ask=act","set:to=blaze","ask:decide"],Some(json!({"options":["A","B"],"recommendation":{"option":1,"why":"safest"}})),2);
 assert!(result.is_err(),"decide tag bypassed annotation validation: {result:?}");
}
#[test]
fn emmy_every_annotation_target_is_checked() {
 let s=store();
 let good=say(&s,"rocky","Ready.",&[],Some(opts(2)),1).unwrap();
 let bad=say(&s,"rocky","Ready.",&[],None,2).unwrap();
 let result=say(&s,"rocky","Reclassify",&[&format!("annotates:{good}"),&format!("annotates:{bad}"),"set:ask=act","set:to=blaze"],None,3);
 assert!(result.is_err(),"second annotation target bypassed validation: {result:?}");
}
#[test]
fn emmy_multi_act_to_nonowner_is_also_refused() {
 let s=store();
 let result=act(&s,&["to:dinesh"],Some(json!({"options":["A","B"],"multi":true})),1);
 assert!(result.is_err(),"non-owner multi act still accepted: {result:?}");
}
#[test]
fn rocky_an_address_buried_under_five_hundred_annotations_still_counts() {
 // Emmy's review of dd831ad: by_tag clamps to 500, so "every stored annotation" was the newest 500. The fold reads them all.
 let s=store();
 let id=say(&s,"rocky","Ready.",&[],None,1).unwrap();
 let tag=format!("annotates:{id}");
 send(&s,&env("core","rocky",Kind::Annotate,"Address",&[&tag,"set:to=blaze"],None,2),2).unwrap();
 for i in 0..501 {
   let e=env("core","rocky",Kind::Annotate,&format!("note {i}"),&[&tag,&format!("set:note={i}")],None,3);
   send(&s,&e,3).unwrap();
 }
 let result=send(&s,&env("core","rocky",Kind::Annotate,"Make it an act",&[&tag,"set:ask=act"],None,4),4);
 assert!(result.is_err(),"an address older than the newest 500 annotations was not folded: {result:?}");
}
#[test]
fn emmy_nonowner_multi_act_cannot_be_created_by_annotation() {
 let s=store();
 let id=say(&s,"rocky","Ready.",&["to:dinesh"],Some(json!({"options":["A","B"],"multi":true})),1).unwrap();
 let e=env("core","rocky",Kind::Annotate,"Classify",&[&format!("annotates:{id}"),"set:ask=act"],None,2);
 let result=send(&s,&e,2);
 assert!(result.is_err(),"annotation created unsupported non-owner multi act: {result:?}");
}
#[test]
fn rocky_a_say_that_annotates_cannot_make_a_multi_act_either() {
 // Emmy's review of 890313c: cover both forms. A Say carrying annotates: + set:ask=act is projected like an Annotate.
 let s=store();
 let id=say(&s,"rocky","Ready.",&["to:dinesh"],Some(json!({"options":["A","B"],"multi":true})),1).unwrap();
 let result=say(&s,"rocky","Classify",&[&format!("annotates:{id}"),"set:ask=act"],None,2);
 assert!(result.is_err(),"a Say annotation created an unsupported multi act: {result:?}");
 assert!(result.unwrap_err().contains("tick boxes"));
}
#[test]
fn rocky_a_multi_decide_can_still_be_annotated() {
 // The refusal is for acts only: a tick-box decide stays a decide, and a done/stale note on it is fine.
 let s=store();
 let id=say(&s,"rocky","Pick any",&["ask:decide","to:dinesh"],Some(json!({"options":["A","B"],"multi":true,"recommendation":{"options":[1],"why":"safest"}})),1).unwrap();
 let result=send(&s,&env("core","rocky",Kind::Annotate,"Settled",&[&format!("annotates:{id}"),"set:done=settled"],None,2),2);
 assert!(result.is_ok(),"{result:?}");
}
