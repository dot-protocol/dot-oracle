//! What an operator sets for one Oracle, read from its home: `<home>/site.json` (schema `oracle-site/1`, docs/running.md
//! "Site settings"). Everything here is empty on a fresh home; nothing in the code names an operator's own seats or rooms.
//!
//! - `thread_roots`: whose messages start a thread when a digest names no roots (else the registry's one owner).
//! - `observer_seats`: the seats whose model annotations may say whom a message is for (`set:to=`).
//! - `machine_seats`: seats whose State writes are readings of a machine, live without the `live-state` tag.
//! - `queue_room`: the room whose newest `queue/1` record is the owner's queue on the world page.
//! - `scoreboard_probe`: the fixed text whose query vector pins the scoreboard's embedder.
//!
//! The store that opens a home reads its file (`Store::open`); a file that does not parse, names an unknown field or
//! another schema stops the open, so a typo is never silently a default. The lists the fold and the write path read are
//! process-wide (they were constants before), set by the last store opened with a site file; the thread roots are the
//! opening store's own.
use serde::Deserialize;
use std::path::Path;
use std::sync::{Arc, RwLock};

pub const FILE: &str = "site.json";
pub const SCHEMA: &str = "oracle-site/1";
/// The probe a home that sets none uses.
pub const DEFAULT_PROBE: &str = "oracle scoreboard probe: what did the owner decide about the bridge";

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Site {
    #[serde(default)]
    pub schema: Option<String>,
    #[serde(default)]
    pub thread_roots: Vec<String>,
    #[serde(default)]
    pub observer_seats: Vec<String>,
    #[serde(default)]
    pub machine_seats: Vec<String>,
    #[serde(default)]
    pub queue_room: Option<String>,
    #[serde(default)]
    pub scoreboard_probe: Option<String>,
}

static CURRENT: RwLock<Option<Arc<Site>>> = RwLock::new(None);

/// The site settings in force in this process (empty until a store opens a home with a site file, or `set` is called).
pub fn current() -> Arc<Site> {
    CURRENT.read().ok().and_then(|g| g.clone()).unwrap_or_default()
}

/// Puts `site` in force for this process.
pub fn set(site: Site) {
    if let Ok(mut g) = CURRENT.write() {
        *g = Some(Arc::new(site));
    }
}

/// `<dir>/site.json`, or None when there is no such file. An unreadable or malformed file is an error naming it.
pub fn load(dir: &Path) -> Result<Option<Site>, String> {
    let path = dir.join(FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let site: Site = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    if site.schema.as_deref().is_some_and(|s| s != SCHEMA) {
        return Err(format!("{}: schema must be {SCHEMA}", path.display()));
    }
    let bad = |v: &[String]| v.iter().any(|h| h.trim().is_empty() || h.contains(','));
    if bad(&site.thread_roots) || bad(&site.observer_seats) || bad(&site.machine_seats) {
        return Err(format!("{}: a handle is empty or holds a comma", path.display()));
    }
    Ok(Some(site))
}

pub fn is_observer(handle: &str) -> bool {
    current().observer_seats.iter().any(|s| s == handle)
}

pub fn is_machine(handle: &str) -> bool {
    current().machine_seats.iter().any(|s| s == handle)
}

/// Whose messages start a thread when a caller names none: the store's site `thread_roots`, else the registry's one
/// active owner. An Oracle with neither is an error, never an empty list (an empty digest would read as a quiet room).
pub fn default_thread_roots(s: &crate::store::Store) -> anyhow::Result<Vec<String>> {
    let site = s.site();
    if !site.thread_roots.is_empty() {
        return Ok(site.thread_roots.clone());
    }
    match s.owner_handle()? {
        Some(owner) => Ok(vec![owner]),
        None => anyhow::bail!("no roots given, none set in {FILE}, and the registry names no single active owner"),
    }
}
