//! Who may withdraw a record (crate::withdraw; member-mind's gap G3, Rocky's GO 8 Nov 2026): an `archives:` link counts
//! only from the record's author, the trust root or the owner named in the room's State. Real signed writes on the real
//! store, read back through the room read (standing), the room index (votes) and the live fold (`tagged_any_live`).
use ed25519_dalek::SigningKey;
use oracle_proto::{pubkey_hex, Envelope, KeyAction, KeyEvent, Kind};
use oracle_server::roomread::{self, PageQ};
use oracle_server::store::{Principal, Scope, Store};
use rusqlite::params;

const NOW: i64 = 1_800_000_000_000;

fn sk(n: u8) -> SigningKey {
    SigningKey::from_bytes(&[n; 32])
}
fn key_of(who: &str) -> u8 {
    match who {
        "blaze" => 1,
        "mind-m" => 2,
        "member-m" => 3,
        _ => 4,
    }
}
fn oracle() -> Store {
    let s = Store::memory().unwrap();
    s.init_owner("blaze", &pubkey_hex(&sk(1)), NOW - 1000)
        .unwrap();
    for (h, k) in [("mind-m", 2), ("member-m", 3), ("stranger", 4)] {
        s.apply_key_event(
            &KeyEvent::sign(
                &sk(1),
                "blaze",
                KeyAction::Add,
                h,
                &pubkey_hex(&sk(k)),
                NOW - 1000,
            ),
            NOW - 1000,
        )
        .unwrap();
    }
    s
}
#[allow(clippy::too_many_arguments)]
fn put(
    s: &Store,
    room: &str,
    who: &str,
    kind: Kind,
    text: &str,
    cargo: Option<String>,
    tags: &[String],
    at: i64,
) -> String {
    let env = Envelope::sign(
        &sk(key_of(who)),
        room,
        who,
        kind,
        text,
        cargo,
        tags.to_vec(),
        NOW + at,
    );
    s.write(
        &Principal {
            handle: who.into(),
            scope: Scope::Write,
        },
        &env,
        NOW + at,
    )
    .unwrap()
    .id
}
fn note(s: &Store, room: &str, who: &str, text: &str, at: i64) -> String {
    put(
        s,
        room,
        who,
        Kind::Memory,
        text,
        None,
        &["memory:preference".into()],
        at,
    )
}
fn archive(s: &Store, room: &str, who: &str, id: &str, at: i64) -> String {
    put(
        s,
        room,
        who,
        Kind::Say,
        "Archived: out of the view.",
        None,
        &[
            format!("archives:{id}"),
            format!("reply:{id}"),
            "intent:status".into(),
        ],
        at,
    )
}
fn standing(s: &Store, room: &str, id: &str) -> String {
    let page = roomread::messages(
        s,
        room,
        &PageQ {
            limit: Some(100),
            ..Default::default()
        },
    )
    .unwrap();
    let it = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == id)
        .unwrap_or_else(|| panic!("{id} not in {page}"));
    it["standing"]["class"].as_str().unwrap_or("").to_owned()
}
fn live(s: &Store) -> Vec<String> {
    s.tagged_any_live(&["memory:preference"])
        .unwrap()
        .into_iter()
        .map(|o| o.id)
        .collect()
}

#[test]
fn another_seats_archive_withdraws_nothing_the_author_and_the_trust_root_do() {
    let s = oracle();
    let a = note(&s, "memory", "mind-m", "M prefers plots in light mode", 1);
    let b = note(&s, "memory", "mind-m", "M reads papers on Sundays", 2);
    archive(&s, "memory", "stranger", &a, 3);
    assert_ne!(
        standing(&s, "memory", &a),
        "withdrawn",
        "a stranger's archive changes nothing"
    );
    assert!(live(&s).contains(&a), "and the note stays in the live fold");
    let own = archive(&s, "memory", "mind-m", &a, 4);
    assert_eq!(
        standing(&s, "memory", &a),
        "withdrawn",
        "its author withdraws it"
    );
    assert!(!live(&s).contains(&a));
    assert!(
        s.get(&a).is_ok() && s.get(&own).is_ok(),
        "the ledger keeps the note and the archive"
    );
    archive(&s, "memory", "blaze", &b, 5);
    assert_eq!(
        standing(&s, "memory", &b),
        "withdrawn",
        "the trust root withdraws anyone's"
    );
    assert_eq!(live(&s), Vec::<String>::new());
}

#[test]
fn the_owner_named_in_the_rooms_state_withdraws_in_that_room_only() {
    let s = oracle();
    let state = serde_json::json!({"schema": "room-context/1", "channel": "mind-m", "parents": [], "fields": {"purpose": "M's mind", "owner": "member-m"}});
    put(
        &s,
        "mind-m",
        "blaze",
        Kind::Say,
        "State",
        Some(state.to_string()),
        &["room-context:v1".into()],
        0,
    );
    let in_mind = note(&s, "mind-m", "mind-m", "M wants the short version first", 1);
    let elsewhere = note(
        &s,
        "memory",
        "mind-m",
        "M wants the short version first, said in #memory",
        2,
    );
    archive(&s, "mind-m", "member-m", &in_mind, 3);
    archive(&s, "memory", "member-m", &elsewhere, 4);
    assert_eq!(
        standing(&s, "mind-m", &in_mind),
        "withdrawn",
        "the member owns their mind room"
    );
    assert_ne!(
        standing(&s, "memory", &elsewhere),
        "withdrawn",
        "and nothing outside it"
    );
    assert_eq!(live(&s), vec![elsewhere]);
}

#[test]
fn a_vote_is_withdrawn_by_its_voter_not_by_another_seat() {
    let s = oracle();
    let ask = put(
        &s,
        "core",
        "blaze",
        Kind::Say,
        "keep B?",
        None,
        &["item:R2=requirement".into()],
        0,
    );
    let vote = put(
        &s,
        "core",
        "member-m",
        Kind::Say,
        "yes to B",
        None,
        &[format!("re:{ask}"), "vote:R2=yes".into()],
        1,
    );
    let votes = |s: &Store| -> i64 {
        s.with_conn(|c| {
            Ok(c.query_row(
                "SELECT count(*) FROM vote v JOIN observations o ON o.seq=v.msg_seq WHERE o.id=?1",
                params![ask],
                |r| r.get(0),
            )
            .unwrap())
        })
        .unwrap()
    };
    assert_eq!(votes(&s), 1);
    archive(&s, "core", "stranger", &vote, 2);
    assert_eq!(votes(&s), 1, "another seat cannot take a vote back");
    archive(&s, "core", "member-m", &vote, 3);
    assert_eq!(votes(&s), 0, "its voter can");
}

/// Gap G1: a note its author withdrew leaves recall, the tagged listing a brief reads and the world's decisions; asked for
/// the archived, it comes back saying it is withdrawn, and `get` always reads it. A stranger's archive hides nothing.
#[test]
fn a_withdrawn_note_leaves_recall_the_listing_and_the_world_but_not_the_ledger() {
    use oracle_server::projection::View;
    use oracle_server::store::Ranker;
    let s = oracle();
    let gone = put(
        &s,
        "memory",
        "mind-m",
        Kind::Memory,
        "decided: the lantern plots stay in light mode",
        None,
        &["memory:decision".into()],
        1,
    );
    let kept = put(
        &s,
        "memory",
        "mind-m",
        Kind::Memory,
        "decided: the lantern tables stay sorted by date",
        None,
        &["memory:decision".into()],
        2,
    );
    archive(&s, "memory", "stranger", &kept, 3);
    let recall = |all: bool| -> Vec<(String, String)> {
        let (hits, _) = s
            .search_in("lantern decided", None, None, 10, None, Ranker::Rrf, all)
            .unwrap();
        hits.into_iter()
            .map(|h| {
                (
                    h.obs.id,
                    h.standing.map(|st| st.class.to_owned()).unwrap_or_default(),
                )
            })
            .collect()
    };
    let listing = |state: Option<&str>| -> Vec<String> {
        let (rows, _, _) = oracle_server::http::recent_rows(
            &s,
            Some("memory"),
            50,
            None,
            Some("memory:decision"),
            None,
            &View::parse(state, None),
            NOW + 10,
        )
        .unwrap();
        rows.iter()
            .map(|r| r["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let decisions = || -> Vec<String> {
        let w = oracle_server::world::compose(&s, NOW + 10).unwrap();
        w["decisions"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["id"].as_str().unwrap().to_owned())
            .collect()
    };
    // Control: before its author withdraws it, every door shows it.
    assert!(recall(false).iter().any(|(id, _)| id == &gone));
    assert!(listing(None).contains(&gone) && decisions().contains(&gone));

    archive(&s, "memory", "mind-m", &gone, 4);
    let ids: Vec<String> = recall(false).into_iter().map(|(id, _)| id).collect();
    assert!(!ids.contains(&gone), "recall leaves it out: {ids:?}");
    assert!(
        ids.contains(&kept),
        "a stranger's archive hides nothing: {ids:?}"
    );
    assert!(
        recall(true).contains(&(gone.clone(), "withdrawn".into())),
        "asked for the archived, it says it is withdrawn"
    );
    assert!(
        !listing(None).contains(&gone) && listing(None).contains(&kept),
        "the tagged listing a brief reads leaves it out"
    );
    assert!(
        listing(Some("archived")).contains(&gone),
        "state=archived lists it"
    );
    assert_eq!(decisions(), vec![kept.clone()], "and the world's decisions");
    assert!(s.get(&gone).is_ok(), "the ledger keeps it");
}
