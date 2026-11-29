#![cfg(unix)]
//! What a stranger sees names no one of ours: every `ox` help page, the MCP tool list, the embedded manuals and the
//! brief and inbox of a fresh home. The owner here is `stranger` and the seat `agent`, as `oracle up` makes them; any
//! name below is an operator's own person, seat or project that leaked into a public string.

use ed25519_dalek::SigningKey;
use oracle_proto::{keyfile, pubkey_hex, KeyAction, KeyEvent};
use oracle_server::store::{Scope, Store};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Matched case-insensitively as whole words, except `Round`, which is matched as written (a "round trip" is fine).
const DENY: &[&str] = &[
    "Blaze", "Pythia", "Emmy", "Ramanujan", "Rocky", "AXXIS", "Natural Selection", "Xirtam", "Noor", "Grok", "Hustler",
    "Astra", "events.sqlite",
];

fn word_at(text: &str, at: usize, len: usize) -> bool {
    let b = text.as_bytes();
    let before = at == 0 || !b[at - 1].is_ascii_alphanumeric();
    let after = at + len >= b.len() || !b[at + len].is_ascii_alphanumeric();
    before && after
}

/// Each denied word found in `text`, with the line it is on.
pub fn denied(text: &str) -> Vec<String> {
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
    let d = std::env::temp_dir().join(format!("ox-public-{tag}-{}-{}", std::process::id(), oracle_proto::random_hex(4)));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// ox with nothing of the caller's environment that could point it at a real Oracle.
fn ox(home: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_ox"));
    c.env("HOME", home).env_remove("OX_HOME").env_remove("ORACLE_URL").env_remove("ORACLE_TOKEN").env_remove("ORACLE_HOME");
    c
}

fn run(home: &Path, args: &[&str]) -> String {
    let out = ox(home).args(args).output().unwrap();
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

/// The subcommand names under "Commands:" in a clap help page, `help` left out.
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
fn the_denylist_catches_what_it_should_and_nothing_else() {
    // The negative control: the test can fail.
    assert_eq!(denied("Tell the owner: the one way to write to Blaze").len(), 1);
    assert_eq!(denied("Files (Round 68: everything)").len(), 1);
    assert_eq!(denied("rocky's boot reads ox state rocky").len(), 1);
    assert!(denied("a signed round trip; blazer; Roundup; the owner").is_empty());
}

#[test]
fn every_ox_help_page_names_no_one() {
    let home = scratch("help");
    let top = run(&home, &["--help"]);
    let mut hits = denied(&top).into_iter().map(|h| format!("ox --help  {h}")).collect::<Vec<_>>();
    let verbs = commands(&top);
    assert!(verbs.len() > 20, "the help lists the verbs: {top}");
    for v in &verbs {
        let page = run(&home, &[v, "--help"]);
        hits.extend(denied(&page).into_iter().map(|h| format!("ox {v} --help  {h}")));
        for sub in commands(&page) {
            let page = run(&home, &[v, &sub, "--help"]);
            hits.extend(denied(&page).into_iter().map(|h| format!("ox {v} {sub} --help  {h}")));
        }
    }
    for topic in [&["manual"][..], &["manual", "workflow"][..], &["--version"][..]] {
        hits.extend(denied(&run(&home, topic)).into_iter().map(|h| format!("ox {}  {h}", topic.join(" "))));
    }
    std::fs::remove_dir_all(&home).ok();
    assert!(hits.is_empty(), "{} lines name our people or projects:\n{}", hits.len(), hits.join("\n"));
}

#[test]
fn the_mcp_tool_list_names_no_one() {
    let mut hits = vec![];
    for legacy in [false, true] {
        let tools = oracle_mcp::tools(legacy);
        hits.extend(denied(&serde_json::to_string_pretty(&tools).unwrap()));
    }
    assert!(hits.is_empty(), "{} lines of the MCP tool list name our people or projects:\n{}", hits.len(), hits.join("\n"));
}

fn sk(n: u8) -> SigningKey {
    SigningKey::from_bytes(&[n; 32])
}

#[test]
fn a_fresh_home_brief_and_inbox_name_no_one_and_name_its_own_owner() {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    let store = Store::memory().unwrap();
    store.init_owner("stranger", &pubkey_hex(&sk(1)), now).unwrap();
    store.apply_key_event(&KeyEvent::sign(&sk(1), "stranger", KeyAction::Add, "agent", &pubkey_hex(&sk(2)), now), now).unwrap();
    let token = store.mint_token("agent", Scope::Write, "test", now).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(async move {
            let l = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(l, oracle_server::http::router(oracle_server::http::App::new(store))).await.unwrap();
        });
    });
    let root = scratch("brief");
    let seat = root.join(".oracle");
    std::fs::create_dir_all(&seat).unwrap();
    keyfile::create(&seat.join("identity"), &sk(2)).unwrap();
    let cfg = json!({"url": url, "handle": "agent", "token": token, "key_path": seat.join("identity").display().to_string()});
    std::fs::write(seat.join("config.json"), cfg.to_string()).unwrap();
    let home = seat.to_str().unwrap();
    let mut hits = vec![];
    let mut full = String::new();
    for args in [&["brief"][..], &["brief", "--full"], &["inbox"], &["inbox", "--mine"], &["asks"], &["doctor"]] {
        let a: Vec<&str> = ["--home", home].iter().chain(args).copied().collect();
        let out = run(&root, &a);
        if args == ["brief", "--full"] {
            full = out.clone();
        }
        hits.extend(denied(&out).into_iter().map(|h| format!("ox {}  {h}", args.join(" "))));
    }
    std::fs::remove_dir_all(&root).ok();
    assert!(full.contains("ox brief"), "the full brief ran: {full}");
    assert!(hits.is_empty(), "{} lines of a fresh home's output name our people or projects:\n{}", hits.len(), hits.join("\n"));
    // The owner a brief speaks of is this home's own, read from its registry.
    assert!(full.contains("@stranger"), "the full brief names this home's owner: {full}");
}
