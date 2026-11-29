//! `oracle backup` and `oracle restore` (plan.oracle.everyone J13): a running Oracle copied whole and checked, and a copy
//! put back.
//!
//! A backup is SQLite's online backup of `oracle.db`: one consistent snapshot taken while the server keeps writing (a
//! plain copy of a live database can miss what still sits in its write-ahead log). The copy is checked with
//! `PRAGMA integrity_check` before it gets its name, and a receipt is written beside it. The meaning-search vectors
//! (`ORACLE_VEC_DB`, else `vectors.db` in the home) are copied the same way when present: they derive from the records,
//! but rebuilding them is hours of embedding. Keys are named, never copied: the owner key is the root of trust and is
//! kept offline, apart from the data, so a stolen backup is not the whole Oracle.
//!
//! A restore checks the backup before it touches anything, refuses a database a process still has open, refuses a home
//! whose owner key is not the backup's owner, and keeps what it replaces as `<name>.before-restore-<stamp>` (renamed,
//! never deleted). Plain Rust over the bundled SQLite, no `sqlite3` command: the same on macOS, Linux and Windows.

use anyhow::{anyhow, bail, Context, Result};
use oracle_proto::{keyfile, pubkey_hex};
use rusqlite::backup::{Backup, StepResult};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

const DB: &str = "oracle.db";

/// `20261108T101112Z`: sorts by time, and is a file name on every OS (Windows refuses a colon).
fn stamp(now_ms: i64) -> String {
    format!("{}Z", oracle_proto::iso_ms(now_ms)[..19].replace(['-', ':'], ""))
}

/// The vectors file this home uses: `ORACLE_VEC_DB` when set (the server reads the same variable), else `vectors.db`.
fn vectors_path(home: &Path) -> PathBuf {
    std::env::var_os("ORACLE_VEC_DB").filter(|p| !p.is_empty()).map(PathBuf::from).unwrap_or_else(|| home.join("vectors.db"))
}

/// `path` with `suffix` appended to its file name (`oracle.db` + `-wal` is `oracle.db-wal`).
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s: OsString = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// The backup's vectors file beside it: `oracle-<stamp>.db` has `oracle-<stamp>.vectors.db`.
fn vectors_beside(backup: &Path) -> PathBuf {
    backup.with_extension("vectors.db")
}

fn read_only(path: &Path) -> Result<Connection> {
    let c = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .with_context(|| format!("cannot open {}", path.display()))?;
    c.busy_timeout(Duration::from_secs(10))?;
    Ok(c)
}

/// What `PRAGMA integrity_check` (or `quick_check`) says first: `ok`, or the first problem it found.
fn check(c: &Connection, pragma: &str) -> Result<String> {
    Ok(c.query_row(&format!("PRAGMA {pragma}"), [], |r| r.get::<_, String>(0))?)
}

/// The owner the database names: its newest unrevoked owner key (`oracle init` writes one; a rotation adds another).
fn owner_of(c: &Connection) -> Result<(String, String)> {
    c.query_row(
        "SELECT handle, pubkey FROM keys WHERE role = 'owner' AND revoked_ms IS NULL ORDER BY created_ms DESC LIMIT 1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .context("this database names no owner, so it is not an Oracle's database")
}

fn records(c: &Connection) -> Result<i64> {
    Ok(c.query_row("SELECT count(*) FROM observations", [], |r| r.get(0))?)
}

fn sha256(path: &Path) -> Result<String> {
    oracle_server::scoreboard::file_sha256(&path.display().to_string())
}

/// To disk before it is renamed into place. Opened for writing: Windows refuses to flush a read-only handle.
fn sync(path: &Path) -> Result<()> {
    std::fs::OpenOptions::new().write(true).open(path)?.sync_all().with_context(|| format!("cannot flush {}", path.display()))
}

fn private_file(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("cannot make {} private", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn private_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("cannot make {} private", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// A file written whole or not at all: to `<path>.partial`, flushed, then renamed.
fn write_whole(path: &Path, body: &str) -> Result<()> {
    let partial = with_suffix(path, ".partial");
    std::fs::write(&partial, body).with_context(|| format!("cannot write {}", partial.display()))?;
    private_file(&partial)?;
    sync(&partial)?;
    std::fs::rename(&partial, path).with_context(|| format!("cannot name {}", path.display()))
}

/// One consistent snapshot of `src` at `dst`, checked with `pragma`, plus what `facts` reads from the copy. Written as
/// `<dst>.partial` and renamed only once the check reads `ok`; a failed copy leaves nothing behind.
fn snapshot(src: &Path, dst: &Path, pragma: &str, facts: impl FnOnce(&Connection) -> Result<Value>) -> Result<Value> {
    if dst.exists() {
        bail!("{} already exists; nothing was overwritten", dst.display());
    }
    let partial = with_suffix(dst, ".partial");
    if partial.exists() {
        bail!("{} is left from a copy that did not finish: move it away and run again", partial.display());
    }
    let from = read_only(src)?;
    let copied = (|| -> Result<Value> {
        let mut to = Connection::open(&partial).with_context(|| format!("cannot create {}", partial.display()))?;
        // One step (-1 pages): the whole file under one read transaction, so a server writing meanwhile neither blocks the
        // copy nor restarts it, as a step-by-step backup restarts each time another connection writes.
        // (run_to_completion refuses -1, so the step is taken here; Busy or Locked is retried for a minute.)
        {
            let b = Backup::new(&from, &mut to)?;
            let deadline = std::time::Instant::now() + Duration::from_secs(60);
            loop {
                match b.step(-1)? {
                    StepResult::Done => break,
                    StepResult::More => {}
                    _ if std::time::Instant::now() > deadline => bail!("{} stayed locked for a minute; nothing was copied", src.display()),
                    _ => std::thread::sleep(Duration::from_millis(100)),
                }
            }
        }
        // One self-contained file: no write-ahead log beside the backup.
        to.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get::<_, String>(0))?;
        let got = check(&to, pragma)?;
        if got != "ok" {
            bail!("the copy of {} fails {pragma} ({got}): the database itself is damaged", src.display());
        }
        facts(&to)
    })();
    drop(from);
    let facts = match copied {
        Ok(v) => v,
        Err(e) => {
            // Only the partial this run created, never a backup or a record.
            std::fs::remove_file(&partial).ok();
            return Err(e.context(format!("nothing was written to {}", dst.display())));
        }
    };
    sync(&partial)?;
    std::fs::rename(&partial, dst).with_context(|| format!("cannot name {}", dst.display()))?;
    private_file(dst)?;
    let meta = std::fs::metadata(dst)?;
    let mut v = json!({ "file": dst.display().to_string(), "check": pragma, "result": "ok", "bytes": meta.len(), "sha256": sha256(dst)? });
    if let (Some(o), Value::Object(f)) = (v.as_object_mut(), facts) {
        o.extend(f);
    }
    Ok(v)
}

/// `oracle backup <dir>`.
pub fn backup(home: &Path, dir: &Path, now_ms: i64) -> Result<()> {
    let db = home.join(DB);
    if !db.exists() {
        bail!("no Oracle in {}: nothing to back up (--home or ORACLE_HOME names the home `oracle init` made)", home.display());
    }
    if !dir.exists() {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
        private_dir(dir)?;
    }
    let name = format!("oracle-{}", stamp(now_ms));
    let main_file = dir.join(format!("{name}.db"));
    let database = snapshot(&db, &main_file, "integrity_check", |c| {
        let (owner, pubkey) = owner_of(c)?;
        Ok(json!({ "records": records(c)?, "owner": owner, "owner_pubkey": pubkey }))
    })?;
    let owner = database["owner"].as_str().unwrap_or_default().to_string();
    let vsrc = vectors_path(home);
    let vectors = if vsrc.exists() {
        Some(snapshot(&vsrc, &vectors_beside(&main_file), "quick_check", |_| Ok(json!({})))?)
    } else {
        None
    };
    // Everything else in the home stays out and is named: keys above all, and any secret a hosted server keeps there.
    let vname = vsrc.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut not_copied: Vec<String> = std::fs::read_dir(home)?
        .filter_map(|e| e.ok())
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path().is_dir()))
        .filter(|(n, _)| !n.starts_with(DB) && (vname.is_empty() || !n.starts_with(&vname)) && !n.ends_with(".log"))
        .map(|(n, d)| if d { format!("{n}/") } else { n })
        .collect();
    not_copied.sort();
    let owner_key = Path::new("keys").join(format!("{owner}.key")).display().to_string();
    let restore = format!("oracle --home {} restore {}", home.display(), main_file.display());
    let receipt = json!({
        "schema": "oracle-backup/1",
        "at": oracle_proto::iso_ms(now_ms),
        "home": home.display().to_string(),
        "database": database,
        "vectors": vectors,
        "owner_key": owner_key,
        "not_copied": not_copied,
        "restore": restore,
    });
    let receipt_file = dir.join(format!("{name}.json"));
    write_whole(&receipt_file, &format!("{}\n", serde_json::to_string_pretty(&receipt)?))?;
    println!("backup    {}  integrity ok, {} records, {} bytes", main_file.display(), receipt["database"]["records"], receipt["database"]["bytes"]);
    match &receipt["vectors"] {
        Value::Null => println!("vectors   none in this home"),
        v => println!("vectors   {}  quick_check ok, {} bytes", v["file"].as_str().unwrap_or_default(), v["bytes"]),
    }
    println!("receipt   {}", receipt_file.display());
    println!("not in it {}", if not_copied.is_empty() { "nothing else is in the home".to_string() } else { not_copied.join(", ") });
    println!("owner key {owner_key} is the root of trust: keep a copy offline, apart from this backup");
    println!("restore   {restore}");
    Ok(())
}

/// Refuses a database some process still has open. In write-ahead-log mode SQLite keeps `-wal` and `-shm` beside the file
/// while any connection is open, and removes them when the last one closes: so open and close one here, and if they are
/// still there another process (the server) holds it. A database left by a crash is folded back by that same close.
fn ensure_closed(db: &Path) -> Result<()> {
    let sidecars = [with_suffix(db, "-wal"), with_suffix(db, "-shm")];
    if !db.exists() || !sidecars.iter().any(|p| p.exists()) {
        return Ok(());
    }
    drop(Connection::open(db).with_context(|| format!("cannot open {}", db.display()))?);
    if sidecars.iter().any(|p| p.exists()) {
        bail!("a process still has {} open (the server?): stop it, then restore; nothing was changed", db.display());
    }
    Ok(())
}

/// `oracle restore <backup.db>`.
pub fn restore(home: &Path, from: &Path, replace: bool, now_ms: i64) -> Result<()> {
    // 1. The backup itself, before anything here changes.
    if !from.is_file() {
        bail!("{} is not a file; nothing was changed", from.display());
    }
    let c = read_only(from)?;
    let got = check(&c, "integrity_check").with_context(|| format!("{} is damaged; nothing was changed", from.display()))?;
    if got != "ok" {
        bail!("{} fails its integrity check ({got}); nothing was changed", from.display());
    }
    let (owner, owner_pubkey) = owner_of(&c).with_context(|| format!("{}; nothing was changed", from.display()))?;
    let n = records(&c)?;
    drop(c);
    let vfrom = vectors_beside(from);
    let mut moves = vec![(from.to_path_buf(), home.join(DB))];
    if vfrom.is_file() {
        let v = read_only(&vfrom)?;
        let got = check(&v, "quick_check").with_context(|| format!("{} is damaged; nothing was changed", vfrom.display()))?;
        if got != "ok" {
            bail!("{} fails its check ({got}); nothing was changed", vfrom.display());
        }
        moves.push((vfrom, vectors_path(home)));
    }
    // 2. This home's owner key, if it has one, must be the backup's: otherwise the database could never be administered here.
    let key = home.join("keys").join(format!("{owner}.key"));
    let key_found = key.exists();
    if key_found {
        let sk = keyfile::load(&key).map_err(|e| anyhow!("{e}; nothing was changed"))?;
        if pubkey_hex(&sk) != owner_pubkey {
            bail!("{} is not the key of this backup's owner {owner}; nothing was changed", key.display());
        }
    }
    // 3. Nothing may hold what is replaced, and replacing a database is asked for by name.
    for (_, dst) in &moves {
        ensure_closed(dst)?;
        if dst.exists() && !replace {
            bail!("{} already holds a database: --replace keeps it as {} and puts the backup in its place; nothing was changed",
                dst.display(), with_suffix(dst, &format!(".before-restore-{}", stamp(now_ms))).display());
        }
    }
    if !home.exists() {
        std::fs::create_dir_all(home).with_context(|| format!("cannot create {}", home.display()))?;
        private_dir(home)?;
    }
    // 4. Copied beside, its bytes compared with the backup's, then swapped in; the file it replaces is renamed, never deleted.
    for (src, dst) in &moves {
        let partial = with_suffix(dst, ".restore-partial");
        if partial.exists() {
            bail!("{} is left from a restore that did not finish: move it away and run again", partial.display());
        }
        std::fs::copy(src, &partial).with_context(|| format!("cannot copy {} to {}", src.display(), partial.display()))?;
        sync(&partial)?;
        if sha256(&partial)? != sha256(src)? {
            std::fs::remove_file(&partial).ok();
            bail!("the copy of {} did not match it byte for byte; {} is unchanged", src.display(), dst.display());
        }
        private_file(&partial)?;
        if dst.exists() {
            let kept = with_suffix(dst, &format!(".before-restore-{}", stamp(now_ms)));
            std::fs::rename(dst, &kept).with_context(|| format!("cannot keep {} as {}", dst.display(), kept.display()))?;
            println!("kept      {}  (what was there before)", kept.display());
        }
        std::fs::rename(&partial, dst).with_context(|| format!("cannot put the backup at {}", dst.display()))?;
        println!("restored  {}  from {}", dst.display(), src.display());
    }
    println!("records   {n}");
    if key_found {
        println!("owner key {} matches the backup's owner {owner}", key.display());
    } else {
        println!("owner key MISSING: put {owner}'s key back at {} from where you keep it; the records read without it, but this Oracle cannot be administered", key.display());
    }
    println!("next      start the server again (oracle serve, or the service oracle up installed)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stamp_is_a_file_name_on_every_os_and_sorts_by_time() {
        assert_eq!(stamp(1_762_596_672_345), "20251108T101112Z");
        assert!(stamp(0) < stamp(1_000));
        assert!(!stamp(1_762_596_672_345).contains(':'));
    }

    #[test]
    fn the_vectors_of_a_backup_sit_beside_it() {
        assert_eq!(vectors_beside(Path::new("/b/oracle-20261108T101112Z.db")), Path::new("/b/oracle-20261108T101112Z.vectors.db"));
        assert_eq!(with_suffix(Path::new("/h/oracle.db"), "-wal"), Path::new("/h/oracle.db-wal"));
    }
}
