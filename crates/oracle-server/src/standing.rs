//! The standing of a record: how far anyone has verified it, said on every row a room or a search returns.
//!
//! The owner, 28 Feb 2026 (Brain cases chat 169, marks 2423 and 2427): every answer colour-coded by how much is verified,
//! from our records, synthesis or hypothetical; "the only claims would be the ones which are verified, everything else
//! would be either brainstorming, speculation, or research". Said again on 18 Jun 2026 as provenance colouring
//! (OBS-matrix-20260618-039) and chosen on 7 Nov 2026 as the next lane (card, option 3:
//! "every record in a room shows its standing (verified, synthesis, guess)").
//!
//! The standing is computed from what the log already holds, never written by hand: approval in the cortex, an owner's
//! go on the message, a claim's status, supersession and withdrawal, the envelope's signature, the record's class and
//! intent. Six classes, judged in this order, the first that applies wins:
//!
//! | class        | when                                                                          |
//! |--------------|-------------------------------------------------------------------------------|
//! | `withdrawn`  | an `archives:` link points at it                                              |
//! | `superseded` | a `supersedes:` link points at it (the newest successor is named)             |
//! | `verified`   | an approved cortex observation; an owner's ✓ go on it; a claim confirmed      |
//! | `guess`      | a claim still open or refuted; an imported model reply; a proposal, idea or  |
//! |              | question; a record tagged research, hypothesis, draft or speculation          |
//! | `synthesis`  | a seat's page, head (State, NOW), digest or brief: made from other records    |
//! | `record`     | everything else: a signed statement nobody has verified yet                   |
//!
//! Every standing carries `why`, one plain line a reader can check (who approved, which successor, what status).
//! An unsigned import is a `record` whose why says so: the words are in the log, the author's key is not behind them.

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Standing {
    pub class: &'static str,
    pub why: String,
}

/// What a row knows about itself, gathered by the search and the room index before judging.
#[derive(Debug, Default, Clone)]
pub struct Facts<'a> {
    pub author: &'a str,
    /// `person` when the author holds an owner key, else `model` ([`crate::store::author_kind_on`]).
    pub author_kind: &'a str,
    pub signed: bool,
    /// The record's class as the search names it (`import`, `claim`, `page`, `head`, `node`, `synthetic`, `file`, ...)
    /// or as the room index does (`state`, `card`, `status`, `message`, `mark`, `annotation`).
    pub class: &'a str,
    pub kind: &'a str,
    pub tags: &'a [String],
    pub content: &'a str,
    /// `$.status` of the cargo, when the record is a claim.
    pub claim_status: Option<&'a str>,
    /// Approved by the owner in the cortex ([`crate::cortex::ConceptIndex::approved`]).
    pub approved: bool,
    /// The owner who marked ✓ go on it, if one did.
    pub owner_go: Option<&'a str>,
    pub superseded_by: Option<&'a str>,
    pub archived_by: Option<&'a str>,
}

pub const CLASSES: [&str; 6] = ["withdrawn", "superseded", "verified", "guess", "synthesis", "record"];

fn tag_value<'a>(tags: &'a [String], prefix: &str) -> Option<&'a str> {
    tags.iter().find_map(|t| t.strip_prefix(prefix))
}

fn has_tag(tags: &[String], name: &str) -> bool {
    tags.iter().any(|t| t == name)
}

/// The standing of one record from its facts. Pure: the same facts always give the same standing.
pub fn of(f: &Facts) -> Standing {
    if let Some(by) = f.archived_by {
        return Standing { class: "withdrawn", why: format!("withdrawn by {by}") };
    }
    if let Some(by) = f.superseded_by {
        return Standing { class: "superseded", why: format!("replaced by {by}") };
    }
    if f.approved {
        return Standing { class: "verified", why: "approved by the owner in the cortex".into() };
    }
    if let Some(owner) = f.owner_go {
        return Standing { class: "verified", why: format!("go by {owner}") };
    }
    let is_claim = f.class == "claim" || has_tag(f.tags, "claim:mint");
    if is_claim {
        let status = f.claim_status.unwrap_or("open");
        return match status {
            "confirmed" | "verified" | "proven" | "settled" => Standing { class: "verified", why: format!("a claim, {status}") },
            "refuted" | "falsified" | "withdrawn" => Standing { class: "guess", why: format!("a claim, {status}") },
            other => Standing { class: "guess", why: format!("a claim, {other}: not checked yet") },
        };
    }
    let intent = tag_value(f.tags, "intent:").unwrap_or("");
    let speaker = tag_value(f.tags, "speaker:").unwrap_or("");
    let model_import = f.class == "import" && (speaker == "assistant" || speaker == "claude" || f.content.contains("speaker:assistant"));
    if model_import {
        return Standing { class: "guess", why: "a model's reply, imported from a chat".into() };
    }
    if matches!(intent, "proposal" | "idea" | "question" | "hypothesis") {
        return Standing { class: "guess", why: format!("{intent}, not checked by anyone") };
    }
    if ["research", "hypothesis", "draft", "speculation", "brainstorm"].iter().any(|t| has_tag(f.tags, t)) {
        let t = ["research", "hypothesis", "draft", "speculation", "brainstorm"].into_iter().find(|t| has_tag(f.tags, t)).unwrap_or("research");
        return Standing { class: "guess", why: format!("tagged {t}: exploring, not verified") };
    }
    let synthesis = matches!(f.class, "page" | "head" | "state" | "synthetic") || matches!(f.kind, "state" | "page" | "digest" | "brief")
        || ["digest", "brief", "synthesis", "resume", "summary"].iter().any(|t| has_tag(f.tags, t));
    if synthesis {
        let what = match f.class {
            "page" => "a page",
            "head" | "state" => "a head",
            "synthetic" => "a generated row",
            _ => match f.kind { "digest" => "a digest", "brief" => "a brief", _ => "a synthesis" },
        };
        return Standing { class: "synthesis", why: format!("{what} by {}, made from other records", f.author) };
    }
    if !f.signed {
        return Standing { class: "record", why: format!("imported for {}, unsigned: no key behind it", f.author) };
    }
    let who = if f.author_kind == "person" { "a person" } else { "a seat" };
    Standing { class: "record", why: format!("signed by {} ({who}); not verified by anyone yet", f.author) }
}

/// The owner who marked ✓ go on the message at `seq`, from the room index's `mark` table: a go by a seat is not a
/// verification, only a person holding an owner key verifies.
pub fn owner_go(c: &rusqlite::Connection, seq: i64) -> rusqlite::Result<Option<String>> {
    let mut st = c.prepare_cached("SELECT seat FROM mark WHERE msg_seq=?1 AND react='go'")?;
    let seats: Vec<String> = st.query_map([seq], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(seats.into_iter().find(|s| crate::store::author_kind_on(c, s) == "person"))
}

/// `$.status` of a claim's cargo at `seq`, when the record is a claim.
pub fn claim_status(c: &rusqlite::Connection, seq: i64) -> rusqlite::Result<Option<String>> {
    c.query_row(
        "SELECT CASE WHEN json_valid(cargo) THEN json_extract(cargo,'$.status') END FROM observations WHERE seq=?1",
        [seq],
        |r| r.get::<_, Option<String>>(0),
    )
    .or_else(|e| if e == rusqlite::Error::QueryReturnedNoRows { Ok(None) } else { Err(e) })
}

/// The record's class from what a listed row carries (the same rules as [`crate::store::class_of`], for rows that are not
/// a whole `Observation`): `import`, `claim`, `head`, `page`, else `message`.
pub fn class_from(kind: &str, tags: &[String], content: &str, cargo: Option<&str>) -> &'static str {
    if kind == "state" {
        return "head";
    }
    let schema = cargo.and_then(|c| serde_json::from_str::<serde_json::Value>(c).ok()).and_then(|v| v["schema"].as_str().map(str::to_owned)).unwrap_or_default();
    if schema.starts_with("page") {
        return "page";
    }
    if schema.starts_with("claim") || tags.iter().any(|t| t == "claim" || t.starts_with("claim:")) {
        return "claim";
    }
    if content.trim_start().starts_with("[CLAUDE-EXPORT") || tags.iter().any(|t| t == "import" || t.starts_with("import:")) {
        return "import";
    }
    "message"
}

/// The newest record whose tag `<link>:<id>` points at `id` (a `supersedes:` link), if any.
fn linked_by(c: &rusqlite::Connection, link: &str, id: &str) -> rusqlite::Result<Option<String>> {
    c.query_row(
        "SELECT o.id FROM tags t JOIN observations o ON o.seq=t.obs_seq WHERE t.name=?1 ORDER BY o.seq DESC LIMIT 1",
        [format!("{link}:{id}")],
        |r| r.get::<_, String>(0),
    )
    .map(Some)
    .or_else(|e| if e == rusqlite::Error::QueryReturnedNoRows { Ok(None) } else { Err(e) })
}

/// Adds `standing` to every item of a listing (`/search?channel=`, the MCP's read tools): each item needs `seq`, `id`,
/// `author`, `envelope`, `kind`, `tags` and `content`; `cargo` when it has one. A missing room index means no marks, not an error.
pub fn annotate(c: &rusqlite::Connection, approved: Option<&crate::cortex::ConceptIndex>, items: &mut [serde_json::Value]) -> rusqlite::Result<()> {
    let authority = crate::withdraw::Authority::new(c)?;
    for it in items.iter_mut() {
        let Some(seq) = it["seq"].as_i64() else { continue };
        let id = it["id"].as_str().unwrap_or("").to_owned();
        let author = it["author"].as_str().unwrap_or("").to_owned();
        let kind = it["kind"].as_str().unwrap_or("").to_owned();
        let content = it["content"].as_str().unwrap_or("").to_owned();
        let cargo = it["cargo"].as_str().map(str::to_owned);
        let tags: Vec<String> = it["tags"].as_array().map(|a| a.iter().filter_map(serde_json::Value::as_str).map(str::to_owned).collect()).unwrap_or_default();
        let class = class_from(&kind, &tags, &content, cargo.as_deref());
        let superseded_by = linked_by(c, "supersedes", &id)?;
        // Withdrawn only by its author, the trust root or the room's owner (crate::withdraw); anyone else's archive changes nothing.
        let archived_by = authority.archived_by(&id)?;
        let owner_go = owner_go(c, seq).unwrap_or(None);
        let claim_status = if class == "claim" { claim_status(c, seq).unwrap_or(None) } else { None };
        let st = of(&Facts {
            author: &author, author_kind: crate::store::author_kind_on(c, &author), signed: it["envelope"].as_i64() == Some(2), class, kind: &kind,
            tags: &tags, content: &content, claim_status: claim_status.as_deref(), approved: approved.is_some_and(|a| a.approved.contains(&id)),
            owner_go: owner_go.as_deref(), superseded_by: superseded_by.as_deref(), archived_by: archived_by.as_deref(),
        });
        it["standing"] = serde_json::to_value(st).unwrap_or(serde_json::Value::Null);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn order_of_judgement() {
        let t = tags(&["claim:mint"]);
        let f = Facts { author: "rocky", author_kind: "model", signed: true, class: "claim", kind: "say", tags: &t, content: "", claim_status: Some("open"), approved: true, owner_go: Some("blaze"), superseded_by: Some("OBS-2"), archived_by: Some("OBS-3") };
        assert_eq!(of(&f).class, "withdrawn");
        let f = Facts { archived_by: None, ..f };
        assert_eq!(of(&f).class, "superseded");
        let f = Facts { superseded_by: None, ..f };
        assert_eq!(of(&Facts { ..f.clone() }), Standing { class: "verified", why: "approved by the owner in the cortex".into() });
        let f = Facts { approved: false, ..f };
        assert_eq!(of(&f).why, "go by blaze");
        let f = Facts { owner_go: None, ..f };
        assert_eq!(of(&f), Standing { class: "guess", why: "a claim, open: not checked yet".into() });
        let f = Facts { claim_status: Some("confirmed"), ..f };
        assert_eq!(of(&f).class, "verified");
    }

    #[test]
    fn imports_proposals_and_research_are_guesses() {
        let t = tags(&["speaker:assistant"]);
        let f = Facts { author: "unknown", author_kind: "model", signed: false, class: "import", kind: "say", tags: &t, content: "[CLAUDE-EXPORT ...", ..Default::default() };
        assert_eq!(of(&f), Standing { class: "guess", why: "a model's reply, imported from a chat".into() });
        let t = tags(&["intent:proposal"]);
        let f = Facts { author: "emmy", author_kind: "model", signed: true, class: "message", kind: "say", tags: &t, ..Default::default() };
        assert_eq!(of(&f).why, "proposal, not checked by anyone");
        let t = tags(&["research"]);
        let f = Facts { tags: &t, ..f };
        assert_eq!(of(&f).class, "guess");
    }

    #[test]
    fn pages_and_heads_are_syntheses_and_the_rest_is_record() {
        let t = tags(&[]);
        let f = Facts { author: "rocky", author_kind: "model", signed: true, class: "page", kind: "say", tags: &t, ..Default::default() };
        assert_eq!(of(&f), Standing { class: "synthesis", why: "a page by rocky, made from other records".into() });
        let f = Facts { class: "state", kind: "state", ..f };
        assert_eq!(of(&f).class, "synthesis");
        let f = Facts { class: "message", kind: "say", ..f };
        assert_eq!(of(&f), Standing { class: "record", why: "signed by rocky (a seat); not verified by anyone yet".into() });
        let f = Facts { author: "blaze", author_kind: "person", ..f };
        assert_eq!(of(&f).why, "signed by blaze (a person); not verified by anyone yet");
        let f = Facts { signed: false, class: "import", tags: &t, ..f };
        assert_eq!(of(&f), Standing { class: "record", why: "imported for blaze, unsigned: no key behind it".into() });
    }

    #[test]
    fn class_from_a_listed_row() {
        let t = tags(&[]);
        assert_eq!(class_from("state", &t, "", None), "head");
        assert_eq!(class_from("say", &t, "", Some("{\"schema\":\"page/1\"}")), "page");
        assert_eq!(class_from("say", &tags(&["claim:mint"]), "", None), "claim");
        assert_eq!(class_from("say", &t, "[CLAUDE-EXPORT · blaze]", None), "import");
        assert_eq!(class_from("say", &t, "hello", None), "message");
    }

    #[test]
    fn every_class_is_named() {
        for c in CLASSES {
            assert!(!c.is_empty());
        }
    }
}
