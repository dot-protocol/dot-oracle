//! Native lifecycle is enforced by the store, including raw signed writes and races.
use ed25519_dalek::SigningKey;
use oracle_proto::{pubkey_hex, Envelope, KeyAction, KeyEvent, Kind};
use oracle_server::store::{Principal, Scope, Store};
use serde_json::{json, Value};
const NOW:i64=1_790_000_000_000;
fn key(n:u8)->SigningKey { SigningKey::from_bytes(&[n;32]) }
fn setup(p:&std::path::Path)->Store {
 let s=Store::open(p.join("oracle.db").to_str().unwrap()).unwrap();
 s.init_owner("blaze",&pubkey_hex(&key(1)),NOW-1000).unwrap();
 for (name,n) in [("emmy",2),("rocky",3)] { s.apply_key_event(&KeyEvent::sign(&key(1),"blaze",KeyAction::Add,name,&pubkey_hex(&key(n)),NOW-1000),NOW-1000).unwrap(); }
 s
}
fn cargo(subject:&str,state:&str)->Value {json!({"schema":"task/1","subject":subject,"owner":"emmy","state":state,"goal":"Build the shared bridge","next_touch":"2026-09-22"})}
fn write(s:&Store,who:&str,c:Value)->Result<String,String>{
 let n=match who {"emmy"=>2,"rocky"=>3,_=>1};
 let e=Envelope::sign(&key(n),"oracle",who,Kind::State,"bridge work",Some(c.to_string()),vec![],NOW);
 s.write(&Principal{handle:who.into(),scope:Scope::Write},&e,NOW).map(|r|r.id).map_err(|e|e.to_string())
}
#[test] fn native_task_cas_ownership_evidence_and_reopen(){
 let d=tempfile::tempdir().unwrap();let s=setup(d.path());let mut c=cargo("bridge","working");
 let a=write(&s,"emmy",c.clone()).unwrap();
 assert!(write(&s,"emmy",c.clone()).unwrap_err().contains("head changed"));
 c["head"]=json!(a);assert!(write(&s,"rocky",c.clone()).unwrap_err().contains("current owner"));
 let mut legacy=c.clone();legacy.as_object_mut().unwrap().remove("schema");legacy["state"]=json!("running");
 assert!(write(&s,"emmy",legacy).unwrap_err().contains("legacy"));
 c["state"]=json!("done");assert!(write(&s,"emmy",c.clone()).unwrap_err().contains("evidence"));
 c["evidence"]=json!(["test: bridge traversed"]);let b=write(&s,"emmy",c.clone()).unwrap();
 c["head"]=json!(b);c["state"]=json!("working");assert!(write(&s,"emmy",c.clone()).unwrap_err().contains("reopen"));
 c["reopen"]=json!(true);c["reason"]=json!("second crossing check");write(&s,"emmy",c).unwrap();
 drop(s);let s=Store::open(d.path().join("oracle.db").to_str().unwrap()).unwrap();assert_eq!(s.state_head("bridge").unwrap().state,"working");
}
#[test] fn native_handoff_requires_recipient_acceptance_and_capacity(){
 let d=tempfile::tempdir().unwrap();let s=setup(d.path());let mut c=cargo("bridge","open");let id=write(&s,"emmy",c.clone()).unwrap();
 c["head"]=json!(id);c["state"]=json!("handed");c["handoff_to"]=json!("rocky");let id=write(&s,"emmy",c.clone()).unwrap();
 assert_eq!(s.state_head("bridge").unwrap().owner,"emmy");
 c["head"]=json!(id);c["state"]=json!("working");c["handoff_to"]=Value::Null;c["handoff_response"]=json!("accept");c["owner"]=json!("rocky");
 assert!(write(&s,"blaze",c.clone()).unwrap_err().contains("named recipient"));
 let mut busy=cargo("rocky-busy","working");busy["owner"]=json!("rocky");write(&s,"rocky",busy).unwrap();
 assert!(write(&s,"rocky",c.clone()).unwrap_err().contains("already has a working"));
 c["state"]=json!("open");write(&s,"rocky",c).unwrap();assert_eq!(s.state_head("bridge").unwrap().owner,"rocky");
}
#[test] fn native_decline_stuck_limits_and_legacy_adoption(){
 let d=tempfile::tempdir().unwrap();let s=setup(d.path());
 let mut c=cargo("bridge","open");c.as_object_mut().unwrap().remove("schema");let id=write(&s,"emmy",c).unwrap();
 let mut c=cargo("bridge","stuck");c["head"]=json!(id);c["reason"]=json!("waiting for timber");c["needs"]=json!(["rocky"]);c["check"]=json!("check shared inventory");c["next_touch"]=json!(NOW.to_string());
 let id=write(&s,"emmy",c.clone()).unwrap();c["head"]=json!(id);c["state"]=json!("handed");c["handoff_to"]=json!("rocky");let id=write(&s,"emmy",c.clone()).unwrap();
 c["head"]=json!(id);c["handoff_to"]=Value::Null;c["handoff_response"]=json!("decline");c["state"]=json!("open");write(&s,"rocky",c).unwrap();
 assert_eq!(s.state_head("bridge").unwrap().owner,"emmy");
 for i in 0..4 {write(&s,"emmy",cargo(&format!("other-{i}"),"open")).unwrap();}
 assert!(write(&s,"emmy",cargo("sixth","open")).unwrap_err().contains("five active"));
}
#[test] fn native_two_connections_cannot_both_take_working(){
 let d=tempfile::tempdir().unwrap();let s=setup(d.path());drop(s);
 let barrier=std::sync::Arc::new(std::sync::Barrier::new(2));
 let jobs:Vec<_>=(0..2).map(|i|{let path=d.path().join("oracle.db");let b=barrier.clone();std::thread::spawn(move||{let s=Store::open(path.to_str().unwrap()).unwrap();b.wait();write(&s,"emmy",cargo(&format!("race-{i}"),"working"))})}).collect();
 let results:Vec<_>=jobs.into_iter().map(|j|j.join().unwrap()).collect();
 assert_eq!(results.iter().filter(|r|r.is_ok()).count(),1,"{results:?}");
 assert!(results.iter().any(|r|r.as_ref().err().is_some_and(|e|e.contains("already has a working"))));
}

#[test] fn native_retry_returns_same_receipt_without_reapplying_and_bad_fields_do_not_mutate(){
 let d=tempfile::tempdir().unwrap();let s=setup(d.path());let c=cargo("bridge","working");
 let e=Envelope::sign(&key(2),"oracle","emmy",Kind::State,"bridge work",Some(c.to_string()),vec![],NOW);
 let who=Principal{handle:"emmy".into(),scope:Scope::Write};let a=s.write(&who,&e,NOW).unwrap();
 assert_eq!(s.write(&who,&e,NOW).unwrap().id,a.id);
 let mut c=c;c["head"]=json!(a.id);c["handoff_response"]=json!(true);assert!(write(&s,"emmy",c.clone()).is_err());
 c["handoff_response"]=Value::Null;c["state"]=json!("failed");assert!(write(&s,"emmy",c.clone()).is_err());
 c["reason"]=json!("route impossible");let id=write(&s,"emmy",c).unwrap();assert_eq!(s.state_head("bridge").unwrap().observation.id,id);
}

#[test] fn native_invalid_recheck_and_nonexistent_handoff_do_not_change_the_head(){
 let d=tempfile::tempdir().unwrap();let s=setup(d.path());let mut c=cargo("bridge","open");let id=write(&s,"emmy",c.clone()).unwrap();c["head"]=json!(id);
 c["state"]=json!("stuck");c["reason"]=json!("missing supplies");c["check"]=json!("inventory");c["needs"]=json!(["rocky"]);c["next_touch"]=json!(i64::MAX.to_string());
 assert!(write(&s,"emmy",c.clone()).unwrap_err().contains("three days"));
 c["state"]=json!("handed");c["handoff_to"]=json!("absent-seat");assert!(write(&s,"emmy",c.clone()).unwrap_err().contains("no active seat"));
 assert_eq!(s.state_head("bridge").unwrap().observation.id,id);
}
