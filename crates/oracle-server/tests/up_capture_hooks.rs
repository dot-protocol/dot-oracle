//! What `oracle up` actually writes into an agent's hook file, through the `oracle` binary itself.
//! Capture is off until asked (457f09f): without `--capture` the file holds the brief hook and no PreCompact or SessionEnd
//! hook; with `--capture` it holds both as well. A scratch HOME and PATH hold fake agents, so nothing real is touched.
//! Unix only on purpose: the fake agents are /bin/sh scripts and the file modes come from std::os::unix.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

fn script(path: &Path) {
    std::fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A scratch world with fake `claude`, `codex` and `ox` on PATH, a `.cursor` folder, and a seat file `--agents-only` needs.
/// Returns (guard, home): the guard owns the scratch folder and removes it when the test ends. The fakes exit 0 for everything, so `mcp get oracle` finds a server and only the hook steps remain.
fn world(tag: &str) -> (TempDir, PathBuf) {
    let guard = tempfile::Builder::new().prefix(&format!("oracle-uphooks-{tag}-")).tempdir().unwrap();
    let root = guard.path().to_path_buf();
    let (home, bin, oxh) = (root.join("home"), root.join("bin"), root.join("oxhome"));
    for d in [&home, &bin, &oxh, &home.join(".cursor")] {
        std::fs::create_dir_all(d).unwrap();
    }
    for b in ["claude", "codex", "ox"] {
        script(&bin.join(b));
    }
    std::fs::write(oxh.join("config.json"), "{}\n").unwrap();
    (guard, home)
}

fn up(root: &Path, home: &Path, capture: bool) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_oracle"));
    c.arg("--home").arg(root.join("oracle")).args(["up", "--agents-only", "--yes", "--agents", "claude-code,codex,cursor", "--ox-home"]).arg(root.join("oxhome"));
    if capture {
        c.arg("--capture");
    }
    c.env_remove("ORACLE_HOME").env_remove("OX_HOME").env("HOME", home).env("PATH", root.join("bin")).output().unwrap()
}

/// The hook names an agent's file holds, as they are written there.
fn hook_names(file: &Path) -> Vec<String> {
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap_or_else(|e| panic!("{} was not written: {e}", file.display()))).unwrap();
    let mut names: Vec<String> = v["hooks"].as_object().unwrap_or_else(|| panic!("{} has no hooks object: {v}", file.display())).keys().cloned().collect();
    names.sort();
    names
}

fn files(home: &Path) -> [(&'static str, PathBuf, [&'static str; 3]); 3] {
    [
        ("claude-code", home.join(".claude/settings.json"), ["SessionStart", "PreCompact", "SessionEnd"]),
        ("codex", home.join(".codex/hooks.json"), ["SessionStart", "PreCompact", "SessionEnd"]),
        ("cursor", home.join(".cursor/hooks.json"), ["sessionStart", "preCompact", "sessionEnd"]),
    ]
}

#[test]
fn without_capture_only_the_brief_hook_is_written() {
    let (guard, home) = world("off");
    let out = up(guard.path(), &home, false);
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    for (agent, file, [start, _, _]) in files(&home) {
        assert_eq!(hook_names(&file), [start], "{agent} without --capture must hold the brief hook alone; oracle said: {said}");
    }
    let claude = std::fs::read_to_string(home.join(".claude/settings.json")).unwrap();
    assert!(claude.contains(" brief") && !claude.contains("capture --hook"), "no capture command may be written: {claude}");
}

#[test]
fn with_capture_the_compact_and_end_hooks_are_written_too() {
    let (guard, home) = world("on");
    let out = up(guard.path(), &home, true);
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    for (agent, file, [start, compact, end]) in files(&home) {
        let mut want = vec![start.to_string(), compact.to_string(), end.to_string()];
        want.sort();
        assert_eq!(hook_names(&file), want, "{agent} with --capture must hold all three hooks; oracle said: {said}");
    }
    let claude = std::fs::read_to_string(home.join(".claude/settings.json")).unwrap();
    assert!(claude.contains("capture --hook claude-code"), "the capture command must be written: {claude}");
}
