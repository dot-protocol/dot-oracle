//! `oracle backup` and `oracle restore` through the binary (plan.oracle.everyone J13): a backup taken while a writer holds the
//! database open restores into a home wiped down to its owner key, and recall finds what was written before the backup and
//! not what came after. The refusals change nothing: a database still open, a damaged backup, a home that already holds a
//! database without --replace, and a home whose owner key is another owner's.

use oracle_proto::{keyfile, Envelope, Kind};
use oracle_server::store::{Principal, Scope, Store};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn oracle(home: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_oracle"));
    c.arg("--home").arg(home).env_remove("ORACLE_HOME").env_remove("ORACLE_VEC_DB");
    c
}

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("oracle-backup-{tag}-{}-{}", std::process::id(), oracle_proto::random_hex(4)));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn run(c: &mut Command) -> (bool, String) {
    let Output { status, stdout, stderr } = c.output().unwrap();
    (status.success(), format!("{}{}", String::from_utf8_lossy(&stdout), String::from_utf8_lossy(&stderr)))
}

fn init(home: &Path) {
    let (ok, out) = run(oracle(home).args(["init", "--owner", "stranger"]));
    assert!(ok, "init: {out}");
}

fn db(home: &Path) -> String {
    home.join("oracle.db").display().to_string()
}

fn say(home: &Path, store: &Store, text: &str) -> String {
    let sk = keyfile::load(&home.join("keys").join("stranger.key")).unwrap();
    let at = oracle_server::http::now_ms();
    let env = Envelope::sign(&sk, "notes", "stranger", Kind::Say, text, None, vec![], at);
    store.write(&Principal { handle: "stranger".into(), scope: Scope::Write }, &env, at).unwrap().id
}

fn found(store: &Store, words: &str) -> usize {
    store.search(words, None, None, 10).unwrap().len()
}

/// The backup file `oracle backup` printed on its first line.
fn backup_file(out: &str) -> PathBuf {
    let line = out.lines().find(|l| l.starts_with("backup ")).unwrap_or_else(|| panic!("no backup line: {out}"));
    PathBuf::from(line.trim_start_matches("backup").trim_start().split("  ").next().unwrap())
}

fn backup(home: &Path, dir: &Path) -> PathBuf {
    let (ok, out) = run(oracle(home).arg("backup").arg(dir));
    assert!(ok, "backup: {out}");
    backup_file(&out)
}

fn sha(p: &Path) -> String {
    oracle_server::scoreboard::file_sha256(&p.display().to_string()).unwrap()
}

#[test]
fn a_backup_taken_while_a_writer_is_open_restores_into_a_home_wiped_to_its_owner_key() {
    let root = scratch("drill");
    let (home, dir) = (root.join("home with space"), root.join("backups"));
    init(&home);
    let store = Store::open(&db(&home)).unwrap();
    say(&home, &store, "the lighthouse ledger before the backup");
    // The writer stays open across the backup, as a running server does.
    let (ok, out) = run(oracle(&home).arg("backup").arg(&dir));
    assert!(ok, "backup while a writer is open: {out}");
    let file = backup_file(&out);
    let receipt: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(file.with_extension("json")).unwrap()).unwrap();
    assert_eq!(receipt["database"]["result"], "ok", "{receipt}");
    assert!(receipt["database"]["records"].as_i64().unwrap() >= 1, "{receipt}");
    assert_eq!(receipt["database"]["sha256"], sha(&file), "the receipt names the file's own sha256");
    assert_eq!(receipt["owner_key"], Path::new("keys").join("stranger.key").display().to_string());
    assert!(receipt["not_copied"].as_array().unwrap().iter().any(|k| k == "keys/"), "keys are named, not copied: {receipt}");
    assert!(out.contains("vectors   none in this home"), "{out}");
    say(&home, &store, "the harbour log after the backup");
    drop(store);
    // Wipe the home down to its owner key.
    for e in std::fs::read_dir(&home).unwrap() {
        let p = e.unwrap().path();
        if p.file_name().unwrap() != "keys" {
            std::fs::remove_file(&p).unwrap();
        }
    }
    let (ok, out) = run(oracle(&home).arg("restore").arg(&file));
    assert!(ok, "restore: {out}");
    assert!(out.contains("matches the backup's owner stranger"), "{out}");
    let store = Store::open(&db(&home)).unwrap();
    assert_eq!(found(&store, "lighthouse ledger"), 1, "recall finds what was written before the backup");
    assert_eq!(found(&store, "harbour log"), 0, "and not what came after it");
    drop(store);
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn a_restore_is_refused_while_the_database_is_open_and_changes_nothing() {
    let root = scratch("open");
    let home = root.join("home");
    init(&home);
    let file = backup(&home, &root.join("backups"));
    let store = Store::open(&db(&home)).unwrap();
    say(&home, &store, "written while the server runs");
    let before = sha(&home.join("oracle.db"));
    let (ok, out) = run(oracle(&home).arg("restore").arg(&file).arg("--replace"));
    assert!(!ok && out.contains("still has") && out.contains("nothing was changed"), "{out}");
    let kept = std::fs::read_dir(&home).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().contains("before-restore")).count();
    assert_eq!(kept, 0, "nothing was moved aside");
    assert_eq!(found(&store, "server runs"), 1);
    drop(store);
    // The control: the same command once the writer has closed.
    let (ok, out) = run(oracle(&home).arg("restore").arg(&file).arg("--replace"));
    assert!(ok, "restore after the writer closed: {out}");
    assert_ne!(sha(&home.join("oracle.db")), before);
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn a_home_that_holds_a_database_needs_replace_and_keeps_the_old_one() {
    let root = scratch("replace");
    let home = root.join("home");
    init(&home);
    let file = backup(&home, &root.join("backups"));
    let store = Store::open(&db(&home)).unwrap();
    say(&home, &store, "the newer note");
    drop(store);
    let before = sha(&home.join("oracle.db"));
    let (ok, out) = run(oracle(&home).arg("restore").arg(&file));
    assert!(!ok && out.contains("--replace") && out.contains("nothing was changed"), "{out}");
    assert_eq!(sha(&home.join("oracle.db")), before, "refused, unchanged");
    let (ok, out) = run(oracle(&home).arg("restore").arg(&file).arg("--replace"));
    assert!(ok, "{out}");
    let kept: Vec<PathBuf> = std::fs::read_dir(&home).unwrap().map(|e| e.unwrap().path())
        .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("oracle.db.before-restore-")).collect();
    assert_eq!(kept.len(), 1, "{out}");
    assert_eq!(sha(&kept[0]), before, "the database it replaced is kept whole");
    let store = Store::open(&db(&home)).unwrap();
    assert_eq!(found(&store, "newer note"), 0);
    drop(store);
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn a_damaged_backup_is_refused_and_nothing_is_created() {
    let root = scratch("damaged");
    let home = root.join("home");
    init(&home);
    let file = backup(&home, &root.join("backups"));
    let mut bytes = std::fs::read(&file).unwrap();
    assert!(bytes.len() > 8192, "a backup of an initialised Oracle spans more than two pages");
    for b in &mut bytes[4096..8192] {
        *b = 0xA5;
    }
    std::fs::write(&file, bytes).unwrap();
    let fresh = root.join("fresh");
    let (ok, out) = run(oracle(&fresh).arg("restore").arg(&file));
    assert!(!ok && out.contains("nothing was changed"), "{out}");
    assert!(!fresh.exists(), "no home was created for a backup that failed its check");
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn another_owners_key_in_the_home_is_refused() {
    let root = scratch("key");
    let (a, b) = (root.join("a"), root.join("b"));
    init(&a);
    init(&b);
    let file = backup(&a, &root.join("backups"));
    let before = sha(&b.join("oracle.db"));
    let (ok, out) = run(oracle(&b).arg("restore").arg(&file).arg("--replace"));
    assert!(!ok && out.contains("is not the key of this backup's owner stranger"), "{out}");
    assert_eq!(sha(&b.join("oracle.db")), before);
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn a_backup_of_a_home_with_no_oracle_is_refused() {
    let root = scratch("none");
    let (ok, out) = run(oracle(&root.join("nothing")).arg("backup").arg(root.join("backups")));
    assert!(!ok && out.contains("no Oracle in"), "{out}");
    assert!(!root.join("backups").exists());
    std::fs::remove_dir_all(&root).ok();
}
