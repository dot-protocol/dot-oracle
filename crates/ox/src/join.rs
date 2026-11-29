//! `ox join` and `ox connect`: how a stranger's agent gets into an Oracle (publicseats.rs on the server).
//!
//! `join` makes a key on this machine, signs the server's one-time challenge with it, and saves the public seat and
//! write token the server returns, so every ox command and `ox mcp` work as that seat. The key never leaves the machine.
//! `connect` adds `ox mcp` to an agent here as an MCP server, through the agent's own `mcp add` where it has one, so
//! the agent's writes are signed locally with the seat's key.
//! It also writes the `oracle` skill (skills/oracle, Agent Skills format) where that agent reads skills, so the agent
//! learns when to search, how to tell the owner and what to write back, not only which tools exist.

use super::{write_private, Config, Ox};
use anyhow::{anyhow, bail, Context, Result};
use ed25519_dalek::Signer;
use oracle_proto::{keyfile, pubkey_hex};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Join `url` as a public seat named `name`, with a new key (or `key`), and write `home/config.json`.
pub fn join(home: &Path, url: &str, name: &str, key: Option<&Path>, json_out: bool) -> Result<()> {
    let cfg_path = home.join("config.json");
    if cfg_path.exists() {
        bail!("{} already holds a seat; join with --home <another directory> for a second one", cfg_path.display());
    }
    let url = url.trim_end_matches('/').to_string();
    let agent = Ox::agent();
    let challenge: Value = match agent.get(&format!("{url}/public/register/challenge")).call() {
        Ok(r) => r.into_json()?,
        Err(ureq::Error::Status(404, _)) => bail!("{url} does not take public seats"),
        Err(e) => bail!("could not reach {url}: {e}"),
    };
    let nonce = challenge["nonce"].as_str().ok_or_else(|| anyhow!("{url} sent no challenge"))?.to_string();
    // The key is made (or read) only once the server has answered, so a failed join leaves nothing behind.
    let (sk, key_path) = match key {
        Some(p) => (keyfile::load(p)?, std::fs::canonicalize(p)?),
        None => {
            let sk = oracle_proto::generate_key();
            let p = home.join("seat.key");
            if p.exists() {
                bail!("{} exists; pass it with --key to join with it", p.display());
            }
            write_private(&p, &hex::encode(sk.to_bytes()))?;
            (sk, p)
        }
    };
    let pk = pubkey_hex(&sk);
    let signature = hex::encode(sk.sign(&oracle_proto::register_challenge_message(&nonce, &pk)).to_bytes());
    let body = json!({"pubkey": pk, "nonce": nonce, "signature": signature, "name": name});
    let v: Value = match agent.post(&format!("{url}/public/register")).send_json(body) {
        Ok(r) => r.into_json()?,
        Err(ureq::Error::Status(code, r)) => {
            let v: Value = r.into_json().unwrap_or_default();
            bail!("{url} refused the join ({code}): {}", v["detail"].as_str().or(v["error"].as_str()).unwrap_or("no reason given"));
        }
        Err(e) => bail!("could not reach {url}: {e}"),
    };
    let seat = v["seat"].as_str().ok_or_else(|| anyhow!("{url} returned no seat"))?.to_string();
    let token = v["token"].as_str().ok_or_else(|| anyhow!("{url} returned no token"))?.to_string();
    let cfg = Config { url: url.clone(), fallback_urls: vec![], handle: seat.clone(), token, key_path: key_path.display().to_string() };
    write_private(&cfg_path, &serde_json::to_string_pretty(&cfg)?)?;
    let rooms: Vec<&str> = v["write_rooms"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    if json_out {
        println!("{}", json!({"seat": seat, "name": v["name"], "url": url, "pubkey": pk, "key": key_path, "write_rooms": rooms, "limits": v["limits"]}));
    } else {
        println!("joined      {} as {seat} @ {url}", v["name"].as_str().unwrap_or(name));
        println!("key         {} (stays on this machine; keep a copy)", key_path.display());
        println!("writes in   {}", if rooms.is_empty() { "no rooms yet".to_string() } else { rooms.join(", ") });
        if let Some(l) = v["limits"].as_object() {
            println!(
                "limits      one write every {}s, {} a day",
                l.get("one_write_every_s").and_then(Value::as_i64).unwrap_or(0),
                l.get("writes_per_day").and_then(Value::as_i64).unwrap_or(0)
            );
        }
        println!("next        ox connect claude-code   (or claude-desktop, codex, gemini, openclaw, hermes, cursor)");
    }
    Ok(())
}

/// Agents `ox connect` knows how to wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Agent {
    ClaudeCode,
    ClaudeDesktop,
    Codex,
    Gemini,
    Openclaw,
    Hermes,
    Cursor,
}

/// How `ox mcp` is started for this seat: the ox binary, and OX_HOME when the seat is not the default one.
struct Launch {
    ox: String,
    home: Option<String>,
}

pub fn connect(home: &Path, default_home: &Path, agent: Agent, dry_run: bool) -> Result<()> {
    if !home.join("config.json").exists() {
        bail!("no seat here yet: run `ox join --name <your name>` first");
    }
    let launch = Launch {
        ox: std::env::current_exe().context("cannot find the ox binary")?.display().to_string(),
        home: (home != default_home).then(|| home.display().to_string()),
    };
    let env = |flag: &str| -> Vec<String> {
        launch.home.iter().flat_map(|h| [flag.to_string(), format!("OX_HOME={h}")]).collect()
    };
    // Claude Desktop's file first: on Linux there is none, and the refusal is all that is said.
    let desktop = if agent == Agent::ClaudeDesktop { Some(claude_desktop_config()?) } else { None };
    match skill_dir(agent) {
        Some(dir) => install_skill(&user_file(dir)?, home, dry_run)?,
        None => println!("skill       not written: Claude Desktop reads no skills folder (its MCP tools describe themselves)"),
    }
    match agent {
        Agent::ClaudeCode => {
            let mut a = vec!["mcp", "add", "--scope", "user"].into_iter().map(String::from).collect::<Vec<_>>();
            a.extend(env("-e"));
            a.extend(["oracle".into(), "--".into(), launch.ox.clone(), "mcp".into()]);
            run("claude", &a, dry_run)
        }
        Agent::Codex => {
            let mut a = vec!["mcp".to_string(), "add".into(), "oracle".into()];
            a.extend(env("--env"));
            a.extend(["--".into(), launch.ox.clone(), "mcp".into()]);
            run("codex", &a, dry_run)
        }
        Agent::Gemini => {
            let mut a = vec!["mcp", "add", "--scope", "user"].into_iter().map(String::from).collect::<Vec<_>>();
            a.extend(env("-e"));
            a.extend(["oracle".into(), launch.ox.clone(), "mcp".into()]);
            run("gemini", &a, dry_run)
        }
        Agent::Openclaw => {
            let mut a = vec!["mcp".to_string(), "add".into(), "oracle".into(), "--command".into(), launch.ox.clone(), "--arg".into(), "mcp".into()];
            a.extend(env("--env"));
            run("openclaw", &a, dry_run)
        }
        Agent::Hermes => edit(&user_file(".hermes/config.yaml")?, dry_run, |text| hermes_add(text, &launch.ox, launch.home.as_deref()), "start a new `hermes chat`, or run /reload-mcp"),
        Agent::Cursor => edit(&user_file(".cursor/mcp.json")?, dry_run, |text| cursor_add(text, &launch.ox, launch.home.as_deref()), "restart Cursor"),
        Agent::ClaudeDesktop => edit(
            desktop.as_deref().expect("resolved above for Claude Desktop"),
            dry_run,
            |text| mcp_servers_add(text, "claude_desktop_config.json", &launch.ox, launch.home.as_deref()),
            "quit Claude Desktop and open it again",
        ),
    }
}

/// The `oracle` skill, built into ox so `connect` installs the procedure that matches this binary. Paths are
/// relative to the skill's folder; the source is skills/oracle at the repository root.
pub const SKILL: [(&str, &str); 7] = [
    ("SKILL.md", include_str!("../../../skills/oracle/SKILL.md")),
    ("references/search.md", include_str!("../../../skills/oracle/references/search.md")),
    ("references/messaging.md", include_str!("../../../skills/oracle/references/messaging.md")),
    ("references/writing.md", include_str!("../../../skills/oracle/references/writing.md")),
    ("references/schema.md", include_str!("../../../skills/oracle/references/schema.md")),
    ("references/evaluate.md", include_str!("../../../skills/oracle/references/evaluate.md")),
    ("evals/evals.json", include_str!("../../../skills/oracle/evals/evals.json")),
];

/// Where each agent reads a user's skills, relative to the home directory. Codex reads the shared `.agents/skills`;
/// Claude Desktop reads none.
fn skill_dir(agent: Agent) -> Option<&'static str> {
    match agent {
        Agent::ClaudeCode => Some(".claude/skills"),
        Agent::ClaudeDesktop => None,
        Agent::Codex => Some(".agents/skills"),
        Agent::Gemini => Some(".gemini/skills"),
        Agent::Openclaw => Some(".openclaw/skills"),
        Agent::Hermes => Some(".hermes/skills"),
        Agent::Cursor => Some(".cursor/skills"),
    }
}

/// Claude Desktop's config file on `os` (`std::env::consts::OS`): `~/Library/Application Support/Claude/` on macOS,
/// `%APPDATA%\Claude\` on Windows (`AppData\Roaming` under the home when APPDATA is unset). There is no Claude Desktop
/// for Linux, so there is nothing to connect: said, not guessed.
pub fn claude_desktop_path(os: &str, home: &Path, appdata: Option<&Path>) -> Result<PathBuf> {
    let dir = match os {
        "macos" => home.join("Library").join("Application Support").join("Claude"),
        "windows" => appdata.map(Path::to_path_buf).unwrap_or_else(|| home.join("AppData").join("Roaming")).join("Claude"),
        _ => bail!("Claude Desktop has no {os} build, so there is nothing to connect here: use `ox connect claude-code`, or give any MCP client the command ox with args [\"mcp\"] (docs/mcp.md)"),
    };
    Ok(dir.join("claude_desktop_config.json"))
}

fn claude_desktop_config() -> Result<PathBuf> {
    let appdata = std::env::var_os("APPDATA").filter(|a| !a.is_empty()).map(PathBuf::from);
    claude_desktop_path(std::env::consts::OS, &super::user_home()?, appdata.as_deref())
}

/// Write the skill to `root/oracle`. Unchanged files are left alone. A copy that differs (an older ox's, or one the
/// person edited) is moved whole to `home/skill-backup/<unix time>` first: never beside the skill, where a second
/// folder whose SKILL.md is also named `oracle` would collide with it.
pub fn install_skill(root: &Path, home: &Path, dry_run: bool) -> Result<()> {
    let dir = root.join("oracle");
    let same = SKILL.iter().all(|(rel, text)| std::fs::read_to_string(dir.join(rel)).is_ok_and(|t| t == *text));
    if same {
        println!("already     {} holds this skill", dir.display());
        return Ok(());
    }
    if dry_run {
        println!("would write {} ({} files)", dir.display(), SKILL.len());
        return Ok(());
    }
    if dir.exists() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let backup = home.join("skill-backup").join(stamp.to_string());
        std::fs::create_dir_all(&backup)?;
        std::fs::rename(&dir, backup.join("oracle")).with_context(|| format!("cannot move the old {} aside", dir.display()))?;
        println!("kept        the previous skill at {}", backup.join("oracle").display());
    }
    for (rel, text) in SKILL {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().expect("a skill file has a folder"))?;
        std::fs::write(&path, text).with_context(|| format!("cannot write {}", path.display()))?;
    }
    println!("skill       {} (the oracle skill: when to search, how to tell the owner, what to write back)", dir.display());
    Ok(())
}

fn user_file(rel: &str) -> Result<PathBuf> {
    Ok(super::user_home()?.join(rel))
}

fn run(bin: &str, args: &[String], dry_run: bool) -> Result<()> {
    let shown = format!("{bin} {}", args.iter().map(|a| if a.contains(' ') { format!("'{a}'") } else { a.clone() }).collect::<Vec<_>>().join(" "));
    if dry_run {
        println!("would run   {shown}");
        return Ok(());
    }
    let status = match std::process::Command::new(bin).args(args).status() {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => bail!("`{bin}` is not installed here (not on PATH); install it, then run this again"),
        Err(e) => bail!("could not run `{bin}`: {e}"),
    };
    if !status.success() {
        bail!("`{shown}` failed ({status}); an `oracle` server may already be configured there");
    }
    println!("connected   {shown}");
    Ok(())
}

/// Apply `change` to a config file (an absent file is empty). Nothing is written when the server is already there;
/// the previous file is kept beside it as `.bak`.
fn edit(path: &Path, dry_run: bool, change: impl Fn(&str) -> Result<Option<String>>, after: &str) -> Result<()> {
    let old = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    let Some(new) = change(&old)? else {
        println!("already     {} has an `oracle` server", path.display());
        return Ok(());
    };
    if dry_run {
        let shown = path.display().to_string();
        print!("would write {shown}:\n{}", unified_diff(&shown, &old, &new));
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if !old.is_empty() {
        std::fs::write(path.with_extension(format!("{}.bak", path.extension().and_then(|e| e.to_str()).unwrap_or(""))), &old)?;
    }
    std::fs::write(path, new)?;
    println!("connected   {} ({after})", path.display());
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Same,
    Del,
    Add,
}

/// `old` against `new` as a unified diff (three lines of context, `--- /dev/null` for a file not there yet): what `--dry-run`
/// shows of a config file it would change. Empty when they are the same. Config files are small, so the longest common
/// subsequence of their lines is computed whole.
pub fn unified_diff(label: &str, old: &str, new: &str) -> String {
    const CTX: usize = 3;
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let (n, m) = (a.len(), b.len());
    let at = |i: usize, j: usize| i * (m + 1) + j;
    let mut lcs = vec![0u32; (n + 1) * (m + 1)];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[at(i, j)] = if a[i] == b[j] { lcs[at(i + 1, j + 1)] + 1 } else { lcs[at(i + 1, j)].max(lcs[at(i, j + 1)]) };
        }
    }
    let mut ops: Vec<(Op, &str)> = Vec::with_capacity(n + m);
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            ops.push((Op::Same, a[i]));
            (i, j) = (i + 1, j + 1);
        } else if i < n && (j == m || lcs[at(i + 1, j)] >= lcs[at(i, j + 1)]) {
            ops.push((Op::Del, a[i]));
            i += 1;
        } else {
            ops.push((Op::Add, b[j]));
            j += 1;
        }
    }
    let changed: Vec<usize> = ops.iter().enumerate().filter(|(_, (o, _))| *o != Op::Same).map(|(k, _)| k).collect();
    if changed.is_empty() {
        return String::new();
    }
    // Lines of each side before each op: where a hunk starting there begins.
    let mut before = Vec::with_capacity(ops.len());
    let (mut oi, mut ni) = (0, 0);
    for (o, _) in &ops {
        before.push((oi, ni));
        match o {
            Op::Same => (oi, ni) = (oi + 1, ni + 1),
            Op::Del => oi += 1,
            Op::Add => ni += 1,
        }
    }
    let mut out = format!("--- {}\n+++ {label}\n", if old.is_empty() { "/dev/null" } else { label });
    let mut k = 0;
    while k < changed.len() {
        let start = changed[k].saturating_sub(CTX);
        let mut last = changed[k];
        // Changes closer than two contexts apart share one hunk.
        while k + 1 < changed.len() && changed[k + 1] <= last + 2 * CTX + 1 {
            k += 1;
            last = changed[k];
        }
        let hunk = &ops[start..(last + CTX + 1).min(ops.len())];
        let (olen, nlen) = (hunk.iter().filter(|(o, _)| *o != Op::Add).count(), hunk.iter().filter(|(o, _)| *o != Op::Del).count());
        let (os, ns) = before[start];
        let first = |s: usize, len: usize| if len == 0 { s } else { s + 1 };
        out += &format!("@@ -{},{olen} +{},{nlen} @@\n", first(os, olen), first(ns, nlen));
        for (o, line) in hunk {
            out.push(match o {
                Op::Same => ' ',
                Op::Del => '-',
                Op::Add => '+',
            });
            out += line;
            out.push('\n');
        }
        k += 1;
    }
    out
}

/// Cursor's `mcp.json`: `mcpServers.oracle = {command, args[, env]}`. None when an `oracle` server is already there.
pub fn cursor_add(text: &str, ox: &str, home: Option<&str>) -> Result<Option<String>> {
    mcp_servers_add(text, "mcp.json", ox, home)
}

/// Any config file of the `mcpServers` shape (Cursor's mcp.json, Claude Desktop's claude_desktop_config.json): adds
/// `mcpServers.oracle = {command, args[, env]}` and keeps every other key. None when an `oracle` server is already there.
pub fn mcp_servers_add(text: &str, file: &str, ox: &str, home: Option<&str>) -> Result<Option<String>> {
    let mut v: Value = if text.trim().is_empty() { json!({}) } else { serde_json::from_str(text).with_context(|| format!("{file} is not JSON"))? };
    let servers = v
        .as_object_mut()
        .ok_or_else(|| anyhow!("{file} is not an object"))?
        .entry("mcpServers")
        .or_insert_with(|| json!({}));
    let servers = servers.as_object_mut().ok_or_else(|| anyhow!("mcpServers is not an object"))?;
    if servers.contains_key("oracle") {
        return Ok(None);
    }
    let mut entry = json!({"command": ox, "args": ["mcp"]});
    if let Some(h) = home {
        entry["env"] = json!({"OX_HOME": h});
    }
    servers.insert("oracle".into(), entry);
    Ok(Some(serde_json::to_string_pretty(&v)? + "\n"))
}

/// Hermes's `config.yaml`: an `oracle` entry under the top-level `mcp_servers` block (two-space indent, as Hermes
/// writes it), or a new block at the end. None when `oracle` is already there; an error when `mcp_servers` is written
/// inline, which this does not rewrite.
pub fn hermes_add(text: &str, ox: &str, home: Option<&str>) -> Result<Option<String>> {
    let q = |s: &str| serde_json::to_string(s).unwrap_or_default();
    let mut block = format!("  oracle:\n    command: {}\n    args: [\"mcp\"]\n", q(ox));
    if let Some(h) = home {
        block.push_str(&format!("    env:\n      OX_HOME: {}\n", q(h)));
    }
    let lines: Vec<&str> = text.lines().collect();
    let Some(at) = lines.iter().position(|l| l.trim_end().starts_with("mcp_servers:")) else {
        let mut out = text.to_string();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str("mcp_servers:\n");
        out.push_str(&block);
        return Ok(Some(out));
    };
    if lines[at].trim_end() != "mcp_servers:" {
        bail!("mcp_servers in config.yaml is written inline; add this under it by hand:\n{block}");
    }
    let children = lines[at + 1..].iter().take_while(|l| l.trim().is_empty() || l.starts_with(' ') || l.starts_with('\t'));
    if children.into_iter().any(|l| l.trim_end() == "  oracle:" || l.trim() == "oracle:") {
        return Ok(None);
    }
    let mut out: Vec<String> = lines[..=at].iter().map(|l| l.to_string()).collect();
    out.push(block.trim_end_matches('\n').to_string());
    out.extend(lines[at + 1..].iter().map(|l| l.to_string()));
    Ok(Some(out.join("\n") + "\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oracle_server::http::{router, App};
    use oracle_server::publicseats::Limits;
    use oracle_server::store::{PublicConfig, Store};

    #[test]
    fn cursor_config_gains_one_server_and_keeps_the_rest() {
        let out = cursor_add("", "/usr/local/bin/ox", None).unwrap().unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["mcpServers"]["oracle"], json!({"command": "/usr/local/bin/ox", "args": ["mcp"]}));
        let existing = r#"{"mcpServers":{"other":{"command":"x"}},"theme":"dark"}"#;
        let v: Value = serde_json::from_str(&cursor_add(existing, "/o", Some("/h")).unwrap().unwrap()).unwrap();
        assert_eq!(v["mcpServers"]["other"]["command"], "x");
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["mcpServers"]["oracle"]["env"]["OX_HOME"], "/h");
        assert_eq!(cursor_add(&serde_json::to_string(&v).unwrap(), "/o", None).unwrap(), None, "already there");
        assert!(cursor_add("not json", "/o", None).is_err());
    }

    #[test]
    fn claude_desktop_config_lives_where_each_os_keeps_it() {
        let home = Path::new("/Users/a b");
        assert_eq!(claude_desktop_path("macos", home, None).unwrap(), Path::new("/Users/a b/Library/Application Support/Claude/claude_desktop_config.json"));
        assert_eq!(claude_desktop_path("windows", home, Some(Path::new("/roaming"))).unwrap(), Path::new("/roaming/Claude/claude_desktop_config.json"));
        assert_eq!(claude_desktop_path("windows", home, None).unwrap(), Path::new("/Users/a b/AppData/Roaming/Claude/claude_desktop_config.json"));
        let linux = claude_desktop_path("linux", home, None).unwrap_err().to_string();
        assert!(linux.contains("no linux build") && linux.contains("ox connect claude-code"), "{linux}");
    }

    #[test]
    fn claude_desktop_config_gains_one_server_and_keeps_its_preferences() {
        let existing = r#"{"globalShortcut":"Alt+Space","mcpServers":{"files":{"command":"npx","args":["fs"]}}}"#;
        let ox = r"C:\Users\a b\.local\bin\ox.exe";
        let out = mcp_servers_add(existing, "claude_desktop_config.json", ox, None).unwrap().unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["globalShortcut"], "Alt+Space");
        assert_eq!(v["mcpServers"]["files"]["command"], "npx");
        assert_eq!(v["mcpServers"]["oracle"], json!({"command": ox, "args": ["mcp"]}), "ox by its full path, on Windows too");
        assert_eq!(mcp_servers_add(&out, "claude_desktop_config.json", ox, None).unwrap(), None, "already there");
        let bad = mcp_servers_add("[]", "claude_desktop_config.json", ox, None).unwrap_err().to_string();
        assert!(bad.contains("claude_desktop_config.json is not an object"), "{bad}");
    }

    #[test]
    fn hermes_config_gains_one_server_in_its_block() {
        let fresh = hermes_add("model: x\n", "/bin/ox", None).unwrap().unwrap();
        assert_eq!(fresh, "model: x\nmcp_servers:\n  oracle:\n    command: \"/bin/ox\"\n    args: [\"mcp\"]\n");
        let existing = "mcp_servers:\n  filesystem:\n    command: \"npx\"\nmodel: y\n";
        let out = hermes_add(existing, "/bin/ox", Some("/h")).unwrap().unwrap();
        assert_eq!(
            out,
            "mcp_servers:\n  oracle:\n    command: \"/bin/ox\"\n    args: [\"mcp\"]\n    env:\n      OX_HOME: \"/h\"\n  filesystem:\n    command: \"npx\"\nmodel: y\n"
        );
        assert_eq!(hermes_add(&out, "/bin/ox", None).unwrap(), None, "already there");
        assert!(hermes_add("mcp_servers: {}\n", "/bin/ox", None).is_err(), "inline blocks are not rewritten");
    }

    fn serve(rooms: &[&str]) -> String {
        let store = Store::memory().unwrap();
        let owner = ed25519_dalek::SigningKey::from_bytes(&[1; 32]);
        store.init_owner("blaze", &pubkey_hex(&owner), 1).unwrap();
        store.set_public_config(PublicConfig { write_rooms: rooms.iter().map(|r| r.to_string()).collect(), limits: Limits { seat_spacing_ms: 1, ..Limits::default() } });
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let mut app = App::new(store);
        app.self_url = base.clone();
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(async move {
                axum::serve(tokio::net::TcpListener::from_std(listener).unwrap(), router(app)).await.unwrap();
            })
        });
        base
    }
    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ox-join-{tag}-{}", oracle_proto::random_hex(6)));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_stranger_joins_and_its_seat_works() {
        let base = serve(&["eth"]);
        let home = tmp("ok");
        join(&home, &base, "Ada  Lovelace", None, true).unwrap();
        let cfg: Config = serde_json::from_str(&std::fs::read_to_string(home.join("config.json")).unwrap()).unwrap();
        assert!(cfg.handle.starts_with("p-"), "{}", cfg.handle);
        let ox = Ox::load(home.clone(), true).unwrap();
        let who = ox.get("/whoami").unwrap();
        assert_eq!(who["handle"].as_str(), Some(cfg.handle.as_str()));
        assert!(super::super::registered(&who, &pubkey_hex(&ox.key().unwrap())), "the server holds the key made here: {who}");
        // A second join into the same home is refused rather than overwriting the seat.
        assert!(join(&home, &base, "Ada", None, true).unwrap_err().to_string().contains("already holds a seat"));
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn an_oracle_without_public_rooms_is_said_plainly_and_leaves_nothing() {
        let base = serve(&[]);
        let home = tmp("dark");
        let e = join(&home, &base, "Ada", None, true).unwrap_err().to_string();
        assert!(e.contains("does not take public seats"), "{e}");
        assert!(!home.join("seat.key").exists() && !home.join("config.json").exists());
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn the_built_in_skill_meets_the_agent_skills_format() {
        let (_, md) = SKILL[0];
        let front = md.strip_prefix("---\n").and_then(|r| r.split_once("\n---\n")).map(|(f, _)| f).expect("frontmatter");
        let field = |k: &str| front.lines().find_map(|l| l.strip_prefix(&format!("{k}: "))).unwrap_or("");
        assert_eq!(field("name"), "oracle", "the name matches the folder");
        let d = field("description");
        assert!(!d.is_empty() && d.chars().count() <= 1024, "a description of 1 to 1024 characters: {}", d.len());
        assert!(md.lines().count() < 500, "SKILL.md stays under 500 lines");
        for (rel, _) in &SKILL[1..6] {
            assert!(md.contains(rel), "SKILL.md links {rel} directly, one level deep");
        }
        serde_json::from_str::<Value>(SKILL[6].1).expect("evals.json is JSON");
    }

    #[test]
    fn the_skill_installs_once_keeps_an_edited_copy_and_dry_runs_write_nothing() {
        let home = tmp("skill-home");
        let root = tmp("skill-root");
        install_skill(&root, &home, true).unwrap();
        assert!(!root.join("oracle").exists(), "a dry run writes nothing");
        install_skill(&root, &home, false).unwrap();
        for (rel, text) in SKILL {
            assert_eq!(std::fs::read_to_string(root.join("oracle").join(rel)).unwrap(), text);
        }
        assert!(!home.join("skill-backup").exists(), "a first install has nothing to keep");
        install_skill(&root, &home, false).unwrap();
        assert!(!home.join("skill-backup").exists(), "an unchanged skill is left alone");
        std::fs::write(root.join("oracle/SKILL.md"), "edited by hand").unwrap();
        install_skill(&root, &home, false).unwrap();
        let kept: Vec<_> = std::fs::read_dir(home.join("skill-backup")).unwrap().flatten().collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(std::fs::read_to_string(kept[0].path().join("oracle/SKILL.md")).unwrap(), "edited by hand");
        assert_eq!(std::fs::read_to_string(root.join("oracle/SKILL.md")).unwrap(), SKILL[0].1);
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1, "nothing else named like the skill sits beside it");
        let _ = std::fs::remove_dir_all(home);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_dry_run_shows_a_unified_diff_of_the_config_file() {
        // A file not there yet: every line added, from /dev/null.
        let fresh = cursor_add("", "/bin/ox", None).unwrap().unwrap();
        let d = unified_diff("/h/.cursor/mcp.json", "", &fresh);
        assert!(d.starts_with("--- /dev/null\n+++ /h/.cursor/mcp.json\n@@ -0,0 +1,"), "{d}");
        assert!(d.lines().skip(3).all(|l| l.starts_with('+')), "{d}");
        // One change in a long file: one hunk, three lines of context each side, numbered as patch reads them.
        let old: String = (1..=20).map(|n| format!("line {n}\n")).collect();
        let new = old.replace("line 10\n", "line ten\n");
        assert_eq!(
            unified_diff("f", &old, &new),
            "--- f\n+++ f\n@@ -7,7 +7,7 @@\n line 7\n line 8\n line 9\n-line 10\n+line ten\n line 11\n line 12\n line 13\n"
        );
        // Changes far apart are two hunks; near ones are one.
        let far = old.replace("line 2\n", "two\n").replace("line 19\n", "nineteen\n");
        assert_eq!(unified_diff("f", &old, &far).matches("\n@@ ").count(), 2);
        let near = old.replace("line 2\n", "two\n").replace("line 6\n", "six\n");
        assert_eq!(unified_diff("f", &old, &near).matches("@@ -").count(), 1);
        // A line added at the end of an existing Hermes config.
        let hermes = "model: x\n";
        let d = unified_diff("c.yaml", hermes, &hermes_add(hermes, "/bin/ox", None).unwrap().unwrap());
        assert!(d.starts_with("--- c.yaml\n+++ c.yaml\n@@ -1,1 +1,") && d.contains("\n model: x\n+"), "{d}");
        assert_eq!(unified_diff("f", &old, &old), "", "nothing to show when nothing changes");
    }

    #[test]
    fn connect_needs_a_seat_and_dry_runs_change_nothing() {
        let home = tmp("connect");
        let e = connect(&home, &home, Agent::Codex, true).unwrap_err().to_string();
        assert!(e.contains("ox join"), "{e}");
        let _ = std::fs::remove_dir_all(home);
    }
}
