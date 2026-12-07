//! `swarmy doctor`: check that each configured agent CLI is installed and actually answers its
//! protocol handshake, plus daemon/build and environment health. Read-only; changes nothing.

use crate::config::{Config, HarnessDef, Protocol};
use anyhow::Result;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    Ok,
    Warn,
    Fail,
}

struct Check {
    name: String,
    level: Level,
    detail: String,
}

fn check(name: impl Into<String>, level: Level, detail: impl Into<String>) -> Check {
    Check { name: name.into(), level, detail: detail.into() }
}

pub fn run(json_out: bool) -> Result<()> {
    let cfg = Config::load()?;
    let mut checks = vec![daemon_check()];
    for h in &cfg.harnesses {
        if h.base_harness.is_some() {
            continue; // account profiles share their base CLI
        }
        checks.push(harness_check(h));
    }
    for tool in ["git", "gh", "glab", "rg"] {
        checks.push(match which(tool) {
            Some(p) => check(tool, Level::Ok, p.display().to_string()),
            None if tool == "git" => check(tool, Level::Fail, "not on PATH: threads need git worktrees"),
            None => check(tool, Level::Warn, "not on PATH (optional)"),
        });
    }
    let log = crate::paths::log_file();
    if let Ok(m) = std::fs::metadata(&log) {
        let mb = m.len() / (1024 * 1024);
        let level = if mb >= 100 { Level::Warn } else { Level::Ok };
        checks.push(check("daemon log", level, format!("{} ({mb} MB)", log.display())));
    }

    let failed = checks.iter().any(|c| c.level == Level::Fail);
    if json_out {
        let v: Vec<Value> = checks
            .iter()
            .map(|c| {
                let level = match c.level {
                    Level::Ok => "ok",
                    Level::Warn => "warn",
                    Level::Fail => "fail",
                };
                json!({"check": c.name, "level": level, "detail": c.detail})
            })
            .collect();
        println!("{}", json!({"ok": !failed, "checks": v}));
    } else {
        for c in &checks {
            let mark = match c.level {
                Level::Ok => "✓",
                Level::Warn => "!",
                Level::Fail => "✗",
            };
            println!("{mark} {:<14} {}", c.name, c.detail);
        }
    }
    if failed {
        std::process::exit(1);
    }
    Ok(())
}

fn daemon_check() -> Check {
    if !crate::daemon_alive() {
        return check("daemon", Level::Ok, format!("not running (starts on demand) · this build {}", crate::BUILD_ID));
    }
    match crate::ipc::request_sync_with_timeout(&crate::ipc::Request::Status, Duration::from_secs(3)) {
        Ok(v) => {
            let build = v.get("build").and_then(|b| b.as_str()).unwrap_or("unknown (pre-handshake build)");
            if build == crate::BUILD_ID {
                check("daemon", Level::Ok, format!("running, build {build}"))
            } else {
                check(
                    "daemon",
                    Level::Warn,
                    format!(
                        "running an older/other build ({build}); this is {}. Run `swarmy ctl daemon-restart`.",
                        crate::BUILD_ID
                    ),
                )
            }
        }
        Err(e) => check("daemon", Level::Fail, format!("socket open but not answering: {e:#}")),
    }
}

fn harness_check(h: &HarnessDef) -> Check {
    let name = h.id.clone();
    if h.is_remote() {
        return check(name, Level::Ok, format!("remote on {} (not probed)", h.host.as_deref().unwrap_or("?")));
    }
    let Some((prog, base)) = h.command.split_first() else {
        return check(name, Level::Fail, "empty command");
    };
    let Some(path) = which(prog) else {
        return check(name, Level::Warn, format!("`{prog}` not installed"));
    };
    let version = run_capture(prog, &["--version"], &h.env, Duration::from_secs(10))
        .map(|s| s.lines().next().unwrap_or("").trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "version unknown".into());
    match h.effective_protocol() {
        Protocol::Acp => match acp_initialize(&path, base, &h.env) {
            Ok(()) => check(name, Level::Ok, format!("{version} · ACP handshake ok")),
            Err(e) => check(name, Level::Fail, format!("{version} · ACP handshake failed: {e}")),
        },
        _ => check(name, Level::Ok, format!("{version} · installed (native protocol, not probed)")),
    }
}

/// Send ACP `initialize` and wait for a JSON-RPC result line.
fn acp_initialize(
    prog: &std::path::Path,
    args: &[String],
    env: &std::collections::BTreeMap<String, String>,
) -> Result<(), String> {
    let mut child = Command::new(prog)
        .args(args)
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn: {e}"))?;
    let req =
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}});
    // keep stdin open until the reply: some agents (opencode) exit on EOF before answering
    let mut stdin = child.stdin.take();
    if let Some(w) = stdin.as_mut() {
        let _ = writeln!(w, "{req}");
    }
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        return Err("no stdout pipe".into());
    };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                if v.get("id") == Some(&json!(1)) {
                    let _ = tx.send(v);
                    return;
                }
            }
        }
    });
    let res = rx.recv_timeout(Duration::from_secs(20));
    drop(stdin);
    let _ = child.kill();
    let out = child.wait_with_output().ok();
    match res {
        Ok(v) if v.get("result").is_some() => Ok(()),
        Ok(v) => Err(v.get("error").map(|e| e.to_string()).unwrap_or_else(|| "no result".into())),
        Err(_) => {
            let tail = out
                .map(|o| String::from_utf8_lossy(&o.stderr).lines().take(3).collect::<Vec<_>>().join(" | "))
                .unwrap_or_default();
            Err(if tail.is_empty() { "no reply within 20s".into() } else { format!("no reply: {tail}") })
        }
    }
}

fn run_capture(
    prog: &str,
    args: &[&str],
    env: &std::collections::BTreeMap<String, String>,
    timeout: Duration,
) -> Option<String> {
    let mut child = Command::new(prog)
        .args(args)
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if child.try_wait().ok()?.is_some() {
            let o = child.wait_with_output().ok()?;
            let s = String::from_utf8_lossy(&o.stdout).into_owned();
            return Some(if s.trim().is_empty() { String::from_utf8_lossy(&o.stderr).into_owned() } else { s });
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn which(prog: &str) -> Option<std::path::PathBuf> {
    if prog.contains('/') {
        let p = std::path::PathBuf::from(prog);
        return p.is_file().then_some(p);
    }
    std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(prog)).find(|p| p.is_file())
}
