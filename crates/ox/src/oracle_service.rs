//! The `service` line of `ox doctor` (plan.oracle.everyone J15): when ox talks to an Oracle on this machine, which per-user
//! service runs it, whether it is running, and where its log is. The three `oracle up` registers: launchd
//! `dev.dotoracle.oracle` on macOS, systemd --user `oracle.service` on Linux, and the Task Scheduler task of the same name on
//! Windows; a v0.1.0 install's older name is found too until `oracle up` moves it. Read only: nothing here starts, stops or
//! changes a service.

use anyhow::{anyhow, Result};
use std::path::Path;
use std::process::{Command, Stdio};

/// The name `oracle up` gives the service on macOS (launchd label) and Windows (Task Scheduler task).
pub const LABEL: &str = "dev.dotoracle.oracle";
/// The name v0.1.0 gave it (oracle-server up.rs LEGACY_LABEL); `oracle up` replaces it on an upgrade.
pub const LEGACY_LABEL: &str = "world.axxis.oracle"; // public-names: allow (the v0.1.0 service name, still found by doctor)

/// Whether `base` is this machine: only then is a local service the one serving it.
pub fn is_local(base: &str) -> bool {
    let rest = base.split_once("://").map_or(base, |(_, r)| r);
    let host = rest.split('/').next().unwrap_or("");
    let host = if host.starts_with('[') { host.split(']').next().unwrap_or("").trim_start_matches('[') } else { host.split(':').next().unwrap_or("") };
    matches!(host, "127.0.0.1" | "localhost" | "::1") || host.starts_with("127.")
}

/// The text of a plist `<string>` that follows `<key>{key}</key>`.
pub fn plist_string(plist: &str, key: &str) -> Option<String> {
    let at = plist.find(&format!("<key>{key}</key>"))?;
    let rest = &plist[at..];
    let a = rest.find("<string>")? + "<string>".len();
    let b = a + rest[a..].find("</string>")?;
    Some(unescape(&rest[a..b]))
}

/// `state = running` in `launchctl print`.
pub fn launchctl_state(out: &str) -> Option<String> {
    out.lines().map(str::trim).find_map(|l| l.strip_prefix("state = ")).map(str::to_string)
}

/// The Status field of `schtasks /Query /TN <task> /FO CSV /NH`: `"\dev.dotoracle.oracle","N/A","Running"`.
pub fn schtasks_status(csv: &str) -> Option<String> {
    let line = csv.lines().find(|l| !l.trim().is_empty())?;
    let status = line.trim().rsplit("\",\"").next()?.trim_matches('"').trim();
    (!status.is_empty()).then(|| status.to_string())
}

/// The log a logon task's action appends to (`>> "<log>"`), from the task's XML.
pub fn task_log(xml: &str) -> Option<String> {
    let a = xml.find("&gt;&gt; &quot;").map(|i| i + "&gt;&gt; &quot;".len()).or_else(|| xml.find(">> \"").map(|i| i + 4))?;
    let rest = &xml[a..];
    let b = rest.find("&quot;").into_iter().chain(rest.find('"')).min()?;
    Some(unescape(&rest[..b]))
}

fn unescape(s: &str) -> String {
    s.replace("&quot;", "\"").replace("&apos;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

fn output(cmd: &str, args: &[&str]) -> Option<(bool, String)> {
    let o = Command::new(cmd).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    Some((o.status.success(), text(&o.stdout)))
}

/// schtasks writes UTF-16 to some consoles and the code page to others.
fn text(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes.len().is_multiple_of(2) && bytes.iter().skip(1).step_by(2).filter(|b| **b == 0).count() * 2 >= bytes.len() / 2 {
        let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        return String::from_utf16_lossy(&units).trim_start_matches('\u{feff}').to_string();
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// The doctor's line: None when ox talks to another machine or no per-user service is registered here (the server then
/// runs by hand or as a system service, which is not this check's to judge); Ok when it is registered and running; Err when
/// it is registered and not running.
pub fn status(base: &str, home: &Path) -> Option<Result<String>> {
    if !is_local(base) {
        return None;
    }
    if cfg!(target_os = "macos") {
        let (label, plist, body) = [LABEL, LEGACY_LABEL].into_iter().find_map(|l| {
            let p = home.join("Library/LaunchAgents").join(format!("{l}.plist"));
            std::fs::read_to_string(&p).ok().map(|b| (l, p, b))
        })?;
        let log = plist_string(&body, "StandardOutPath").unwrap_or_else(|| "not set in the plist".into());
        let uid = output("id", &["-u"]).map(|(_, o)| o.trim().to_string()).unwrap_or_default();
        let state = output("launchctl", &["print", &format!("gui/{uid}/{label}")]).and_then(|(ok, o)| if ok { launchctl_state(&o) } else { None });
        return Some(match state.as_deref() {
            Some("running") => Ok(format!("launchd {label}, running; log {log}")),
            Some(s) => Err(anyhow!("launchd {label} is {s}, not running; log {log}; start it: launchctl kickstart gui/{uid}/{label}")),
            None => Err(anyhow!("{} is there but launchd has not loaded it; load it: launchctl bootstrap gui/{uid} {}", plist.display(), plist.display())),
        });
    }
    if cfg!(target_os = "linux") {
        let unit = home.join(".config/systemd/user/oracle.service");
        if !unit.is_file() {
            return None;
        }
        // Empty when systemctl cannot reach this user's manager (no session bus, as over a bare ssh): unknown, not stopped.
        let ask = |verb: &str| output("systemctl", &["--user", verb, "oracle.service"]).map(|(_, o)| o.trim().to_string()).filter(|o| !o.is_empty());
        let (active, enabled) = (ask("is-active"), ask("is-enabled").unwrap_or_default());
        let user = std::env::var("USER").unwrap_or_default();
        let linger = output("loginctl", &["show-user", &user, "-p", "Linger", "--value"]).map(|(_, o)| o.trim() == "yes").unwrap_or(false);
        let starts = match (enabled.as_str(), linger) {
            ("enabled", true) => "starts at boot (linger on)",
            ("enabled", false) => "starts at your login, not at boot (loginctl enable-linger to change that)",
            ("", _) => "start at login unknown",
            _ => "does not start by itself (systemctl --user enable oracle.service)",
        };
        let log = "journalctl --user -u oracle.service";
        return Some(match active.as_deref() {
            Some("active") => Ok(format!("systemd --user oracle.service, active, {starts}; log: {log}")),
            None => Ok(format!("systemd --user oracle.service is registered; its state cannot be read here (no user session bus); log: {log}")),
            Some(a) => Err(anyhow!("systemd --user oracle.service is {a}, not running; {starts}; start it: systemctl --user start oracle.service; log: {log}")),
        });
    }
    if cfg!(windows) {
        let (label, csv) = [LABEL, LEGACY_LABEL].into_iter().find_map(|l| match output("schtasks", &["/Query", "/TN", l, "/FO", "CSV", "/NH"]) {
            Some((true, csv)) => Some((l, csv)),
            _ => None,
        })?;
        let state = schtasks_status(&csv).unwrap_or_else(|| "unknown".into());
        let log = output("schtasks", &["/Query", "/TN", label, "/XML"]).and_then(|(_, x)| task_log(&x)).unwrap_or_else(|| "not named in the task".into());
        return Some(if state.eq_ignore_ascii_case("running") {
            Ok(format!("logon task {label}, running; log {log}"))
        } else {
            Err(anyhow!("logon task {label} is {state}, not running; start it: schtasks /Run /TN {label}; log {log}"))
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_machine_is_local() {
        for local in ["http://127.0.0.1:8900", "http://localhost:8900/", "http://[::1]:8900", "127.0.0.1:8900", "http://127.0.1.1:9"] {
            assert!(is_local(local), "{local}");
        }
        for remote in ["https://oracle.example.com", "http://10.0.0.5:8900", "http://localhost.example.com"] {
            assert!(!is_local(remote), "{remote}");
        }
    }

    #[test]
    fn the_plist_names_its_log_and_launchctl_its_state() {
        let plist = "<dict>\n  <key>Label</key><string>dev.dotoracle.oracle</string>\n  <key>StandardOutPath</key><string>/Users/a b/.oracle-node/R&amp;D.log</string>\n</dict>";
        assert_eq!(plist_string(plist, "StandardOutPath").as_deref(), Some("/Users/a b/.oracle-node/R&D.log"));
        assert_eq!(plist_string(plist, "StandardErrorPath"), None);
        assert_eq!(launchctl_state("gui/501/dev.dotoracle.oracle = {\n\tactive count = 1\n\tstate = running\n").as_deref(), Some("running"));
        assert_eq!(launchctl_state("nothing"), None);
    }

    #[test]
    fn the_task_names_its_state_and_log() {
        assert_eq!(schtasks_status("\r\n\"\\dev.dotoracle.oracle\",\"N/A\",\"Running\"\r\n").as_deref(), Some("Running"));
        assert_eq!(schtasks_status("\"\\dev.dotoracle.oracle\",\"N/A\",\"Ready\"").as_deref(), Some("Ready"));
        let xml = r#"<Arguments>--headless cmd.exe /d /v:off /s /c &quot;&quot;C:\o\oracle.exe&quot; --home &quot;C:\h&quot; serve --bind &quot;127.0.0.1:8900&quot; &gt;&gt; &quot;C:\R&amp;D\serve.log&quot; 2&gt;&amp;1&quot;</Arguments>"#;
        assert_eq!(task_log(xml).as_deref(), Some(r"C:\R&D\serve.log"));
        assert_eq!(task_log(r#">> "C:\h\serve.log" 2>&1"#).as_deref(), Some(r"C:\h\serve.log"));
        assert_eq!(task_log("<Arguments>serve</Arguments>"), None);
    }

    #[test]
    fn utf16_console_output_reads_as_text() {
        let mut b = vec![0xFF, 0xFE];
        b.extend("\"x\",\"N/A\",\"Running\"".encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(schtasks_status(&text(&b)).as_deref(), Some("Running"));
    }
}
