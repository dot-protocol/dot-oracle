//! Who may withdraw or replace a record (editable memory, plan.oracle.public-oracle; a seat's GO, 8 Nov 2026).
//!
//! A record is never deleted: it is withdrawn by a later record tagged `archives:<id>`, or replaced by one tagged
//! `supersedes:<id>`. Until 8 Nov such a link counted whoever wrote it, so any seat could hide or replace anyone's note
//! (member-mind's gap G3). A link now counts only when its author may act on the record:
//!
//! - the record's own author (or a seat the owner's alias table names as the same one, [`crate::alias::same`]);
//! - the trust root: a seat that holds or has held an owner key (a past owner's archive stays the owner's);
//! - the owner named in the record's room's State (`owner` in the single head of its `room-context/1`).
//!
//! Anyone else's link stays in the ledger and changes nothing. Thread verdicts in [`crate::projection`] (closing or
//! archiving a thread from a room view) are not judged here: seats archive each other's threads, decided 8 Nov.
use rusqlite::{params, Connection, OptionalExtension};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

/// The two links that take a record out of the live view.
pub const ARCHIVES: &str = "archives";
pub const SUPERSEDES: &str = "supersedes";

/// One connection's answer to "may this seat withdraw or replace that record", with what it read kept for the call.
pub struct Authority<'c> {
    c: &'c Connection,
    aliases: crate::alias::Aliases,
    roots: HashSet<String>,
    room_owner: RefCell<HashMap<String, Option<String>>>,
}

/// A link that counts: the record that made it, its seq and when it was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub id: String,
    pub seq: i64,
    pub created_ms: i64,
}

impl<'c> Authority<'c> {
    pub fn new(c: &'c Connection) -> rusqlite::Result<Self> {
        // A store without the room index or the keys table (a fresh in-memory one) has no aliases and no trust root.
        let aliases = crate::roomindex::aliases(c).unwrap_or_default();
        let roots = c
            .prepare_cached("SELECT DISTINCT handle FROM keys WHERE role='owner'")
            .and_then(|mut st| {
                st.query_map([], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<HashSet<_>>>()
            })
            .unwrap_or_default();
        Ok(Authority {
            c,
            aliases,
            roots,
            room_owner: RefCell::new(HashMap::new()),
        })
    }

    /// The owner named in `room`'s State, when it has one head that names one.
    pub fn room_owner(&self, room: &str) -> Option<String> {
        if let Some(o) = self.room_owner.borrow().get(room) {
            return o.clone();
        }
        let owner = crate::store::room_revisions(self.c, room, None)
            .ok()
            .and_then(|rv| {
                let heads = rv.heads();
                let [head] = heads.as_slice() else {
                    return None;
                };
                rv.revisions.iter().find(|r| &r.id == head)?.fields["owner"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            });
        self.room_owner
            .borrow_mut()
            .insert(room.to_owned(), owner.clone());
        owner
    }

    /// May `actor` withdraw or replace a record `author` wrote in `room`?
    pub fn may(&self, actor: &str, author: &str, room: &str) -> bool {
        crate::alias::same(&self.aliases, actor, author)
            || self
                .roots
                .iter()
                .any(|r| crate::alias::same(&self.aliases, actor, r))
            || self
                .room_owner(room)
                .is_some_and(|o| crate::alias::same(&self.aliases, actor, &o))
    }

    /// The newest record whose `<link>:<id>` tag points at `id` and whose author may act on it; `as_of` (unix ms) leaves out
    /// links written after it. None when the record does not exist or nobody with the right made the link.
    pub fn linked_by(
        &self,
        link: &str,
        id: &str,
        as_of: Option<i64>,
    ) -> rusqlite::Result<Option<Link>> {
        let Some((author, room)) = self
            .c
            .prepare_cached("SELECT author, channel FROM observations WHERE id=?1")?
            .query_row([id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .optional()?
        else {
            return Ok(None);
        };
        self.link_on(link, id, &author, &room, as_of)
    }

    /// [`Authority::linked_by`] for a record whose author and room the caller already holds.
    pub fn link_on(
        &self,
        link: &str,
        id: &str,
        author: &str,
        room: &str,
        as_of: Option<i64>,
    ) -> rusqlite::Result<Option<Link>> {
        let mut st = self.c.prepare_cached(
            "SELECT o.id, o.seq, o.created_ms, o.author FROM tags t JOIN observations o ON o.seq=t.obs_seq \
             WHERE t.name=?1 AND (?2 IS NULL OR o.created_ms <= ?2) ORDER BY o.seq DESC",
        )?;
        let rows = st.query_map(params![format!("{link}:{id}"), as_of], |r| {
            Ok((
                Link {
                    id: r.get(0)?,
                    seq: r.get(1)?,
                    created_ms: r.get(2)?,
                },
                r.get::<_, String>(3)?,
            ))
        })?;
        for row in rows {
            let (l, actor) = row?;
            if self.may(&actor, author, room) {
                return Ok(Some(l));
            }
        }
        Ok(None)
    }

    /// Who withdrew `id`, if someone with the right did.
    pub fn archived_by(&self, id: &str) -> rusqlite::Result<Option<String>> {
        Ok(self.linked_by(ARCHIVES, id, None)?.map(|l| l.id))
    }
}

/// The ids among `rows` that someone with the right withdrew: what a listing leaves out unless it was asked for the
/// withdrawn too (member-mind's gap G1: a forgotten note was still recalled and briefed).
pub fn withdrawn_among(
    s: &crate::store::Store,
    rows: &[crate::store::Observation],
) -> crate::store::Result<HashSet<String>> {
    if rows.is_empty() {
        return Ok(HashSet::new());
    }
    s.with_conn(|c| {
        let a = Authority::new(c)?;
        let mut out = HashSet::new();
        for o in rows {
            if a.link_on(ARCHIVES, &o.id, &o.author, &o.channel, None)?
                .is_some()
            {
                out.insert(o.id.clone());
            }
        }
        Ok(out)
    })
}

/// `rows` without the withdrawn ones, in their order.
pub fn live(
    s: &crate::store::Store,
    rows: Vec<crate::store::Observation>,
) -> crate::store::Result<Vec<crate::store::Observation>> {
    let gone = withdrawn_among(s, &rows)?;
    Ok(rows.into_iter().filter(|o| !gone.contains(&o.id)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE observations (seq INTEGER PRIMARY KEY, id TEXT, channel TEXT, author TEXT, created_ms INTEGER);
             CREATE TABLE tags (obs_seq INTEGER, name TEXT);
             CREATE TABLE keys (handle TEXT, pubkey TEXT, role TEXT, created_ms INTEGER, revoked_ms INTEGER);
             INSERT INTO keys VALUES ('blaze','k0','owner',0,5), ('blaze','k1','owner',6,NULL), ('rocky','k2','agent',0,NULL);",
        )
        .unwrap();
        c
    }
    fn put(c: &Connection, seq: i64, id: &str, author: &str, tags: &[&str]) {
        c.execute(
            "INSERT INTO observations VALUES (?1,?2,'memory',?3,?1)",
            params![seq, id, author],
        )
        .unwrap();
        for t in tags {
            c.execute("INSERT INTO tags VALUES (?1,?2)", params![seq, t])
                .unwrap();
        }
    }

    #[test]
    fn only_the_author_or_the_trust_root_withdraws_a_record() {
        let c = db();
        put(&c, 1, "OBS-a", "mind-m", &[]);
        put(&c, 2, "OBS-b", "stranger", &["archives:OBS-a"]);
        let a = Authority::new(&c).unwrap();
        assert_eq!(
            a.archived_by("OBS-a").unwrap(),
            None,
            "another seat's archive changes nothing"
        );
        put(&c, 3, "OBS-c", "mind-m", &["archives:OBS-a"]);
        assert_eq!(
            a.archived_by("OBS-a").unwrap().as_deref(),
            Some("OBS-c"),
            "the author withdraws its own note"
        );
        put(&c, 4, "OBS-d", "rocky", &["supersedes:OBS-a"]);
        assert_eq!(
            a.linked_by(SUPERSEDES, "OBS-a", None).unwrap(),
            None,
            "nor may another seat replace it"
        );
        put(&c, 5, "OBS-e", "blaze", &["supersedes:OBS-a"]);
        assert_eq!(
            a.linked_by(SUPERSEDES, "OBS-a", None)
                .unwrap()
                .map(|l| l.id)
                .as_deref(),
            Some("OBS-e"),
            "the trust root may"
        );
        assert_eq!(
            a.linked_by(SUPERSEDES, "OBS-a", Some(4)).unwrap(),
            None,
            "as of before it, nobody had"
        );
        assert_eq!(a.archived_by("OBS-nowhere").unwrap(), None);
    }
}
