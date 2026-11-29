//! What a stranger sees of the `oracle` binary names no one of ours: every help page, the plan `oracle up` shows on a
//! fresh home, and the files a stranger or their agent reads first (README, AGENTS, CHANGELOG, the manuals, the skill). The same denylist as crates/ox/tests/public_words.rs.

use std::path::{Path, PathBuf};
use std::process::Command;

const DENY: &[&str] = &[
    "Blaze", "Pythia", "Emmy", "Ramanujan", "Rocky", "AXXIS", "Natural Selection", "Xirtam", "Noor", "Grok", "Hustler",
    "Astra", "events.sqlite",
];

fn word_at(text: &str, at: usize, len: usize) -> bool {
    let b = text.as_bytes();
    (at == 0 || !b[at - 1].is_ascii_alphanumeric()) && (at + len >= b.len() || !b[at + len].is_ascii_alphanumeric())
}

fn denied(text: &str) -> Vec<String> {
    let mut hits = vec![];
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        for w in DENY {
            let lw = w.to_ascii_lowercase();
            if lower.match_indices(&lw).any(|(i, _)| word_at(&lower, i, lw.len())) {
                hits.push(format!("{w}: {}", line.trim()));
            }
        }
        if line.match_indices("Round").any(|(i, _)| word_at(line, i, 5)) {
            hits.push(format!("Round: {}", line.trim()));
        }
    }
    hits
}

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("oracle-public-{tag}-{}-{}", std::process::id(), oracle_proto::random_hex(4)));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn run(home: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_oracle")).args(args).env("HOME", home).env_remove("ORACLE_HOME")
        .env_remove("OX_HOME").output().unwrap();
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

fn commands(help: &str) -> Vec<String> {
    help.lines()
        .skip_while(|l| !l.starts_with("Commands:"))
        .skip(1)
        .take_while(|l| !l.trim().is_empty())
        .filter_map(|l| l.strip_prefix("  ").and_then(|l| l.split_whitespace().next()).map(str::to_owned))
        .filter(|c| c != "help")
        .collect()
}

#[test]
fn the_denylist_can_fail() {
    assert_eq!(denied("Who may read (docs/ROOM-INDEX.md, Emmy's Q1)").len(), 1);
    assert!(denied("a signed round trip, the owner").is_empty());
}

#[test]
fn every_oracle_help_page_and_a_fresh_plan_name_no_one() {
    let home = scratch("help");
    let top = run(&home, &["--help"]);
    let mut hits = denied(&top).into_iter().map(|h| format!("oracle --help  {h}")).collect::<Vec<_>>();
    let verbs = commands(&top);
    assert!(verbs.len() > 10, "the help lists the verbs: {top}");
    for v in &verbs {
        let page = run(&home, &[v, "--help"]);
        hits.extend(denied(&page).into_iter().map(|h| format!("oracle {v} --help  {h}")));
        for sub in commands(&page) {
            let page = run(&home, &[v, &sub, "--help"]);
            hits.extend(denied(&page).into_iter().map(|h| format!("oracle {v} {sub} --help  {h}")));
        }
    }
    let node = home.join("node");
    let plan = run(&home, &["up", "--plan", "--home", node.to_str().unwrap(), "--owner", "stranger", "--agents", "none", "--no-service"]);
    assert!(plan.contains("stranger"), "the plan ran: {plan}");
    hits.extend(denied(&plan).into_iter().map(|h| format!("oracle up --plan  {h}")));
    hits.extend(denied(&run(&home, &["--version"])).into_iter().map(|h| format!("oracle --version  {h}")));
    std::fs::remove_dir_all(&home).ok();
    assert!(hits.is_empty(), "{} lines name our people or projects:\n{}", hits.len(), hits.join("\n"));
}

#[test]
fn the_release_notes_readme_and_the_files_ox_installs_name_no_one() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut hits = vec![];
    let mut files = vec!["CHANGELOG.md".to_string(), "README.md".into(), "AGENTS.md".into(), "docs/ox.md".into(), "docs/ox-workflow.md".into()];
    let skill = root.join("skills/oracle");
    let mut dirs = vec![skill.clone()];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() { dirs.push(p) } else { files.push(p.strip_prefix(&root).unwrap().display().to_string()) }
        }
    }
    for f in &files {
        let text = std::fs::read_to_string(root.join(f)).unwrap();
        hits.extend(denied(&text).into_iter().map(|h| format!("{f}  {h}")));
    }
    assert!(files.len() > 6, "{files:?}");
    assert!(hits.is_empty(), "{} lines name our people or projects:\n{}", hits.len(), hits.join("\n"));
}
