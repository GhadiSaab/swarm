//! Shared transport utilities used by ACP, Claude, and Codex drivers:
//! process spawning, NDJSON framing, stderr tailing, process-group teardown,
//! model resolution, and error classification.

use super::{AgentEvent, McpServerSpec};
use crate::config::HarnessDef;
use anyhow::Result;
use serde_json::Value;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
use tokio::process::{ChildStderr, ChildStdin};
use tokio::sync::{broadcast, watch};

pub(crate) type PermReply = Box<dyn FnOnce(bool) + Send>;

/// Maximum stderr lines kept in memory for diagnostics on agent exit/failure.
pub(crate) const STDERR_TAIL_LINES: usize = 40;

/// Spawn a lightweight reader task that drains `stderr` into a bounded ring buffer.
pub(crate) fn spawn_stderr_tailer(stderr: ChildStderr, tail: Arc<Mutex<VecDeque<String>>>, log_prefix: Option<String>) {
    tokio::spawn(async move {
        let mut lines = tokio::io::BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if let Some(prefix) = &log_prefix {
                if !line.trim().is_empty() {
                    eprintln!("{prefix}: {line}");
                }
            }
            let mut q = tail.lock().unwrap_or_else(|e| e.into_inner());
            if q.len() >= STDERR_TAIL_LINES {
                q.pop_front();
            }
            q.push_back(line);
        }
    });
}

/// Write a single JSON object followed by `\n` to a child process stdin and flush.
pub(crate) async fn write_ndjson(stdin: &Arc<tokio::sync::Mutex<ChildStdin>>, v: &Value) -> Result<()> {
    let mut s = serde_json::to_string(v)?;
    s.push('\n');
    let mut w = stdin.lock().await;
    w.write_all(s.as_bytes()).await?;
    w.flush().await?;
    Ok(())
}

/// Send SIGTERM to the child's process group, then SIGKILL after 2s if it hasn't exited.
pub(crate) fn drop_process_group(pid: i32, shutting_down: &AtomicBool, exited: &watch::Receiver<bool>) {
    if *exited.borrow() {
        return;
    }
    shutting_down.store(true, Ordering::Relaxed);
    unsafe { libc::killpg(pid, libc::SIGTERM) };
    let ex = exited.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(2));
        if !*ex.borrow() {
            unsafe { libc::killpg(pid, libc::SIGKILL) };
        }
    });
}

/// Emit `AgentEvent::Exited` once, mark shutting down, and send SIGTERM to the process group.
pub(crate) fn fatal_teardown(
    pid: i32,
    shutting_down: &AtomicBool,
    exit_emitted: &AtomicBool,
    events: &broadcast::Sender<AgentEvent>,
    e: anyhow::Error,
) -> anyhow::Error {
    let msg = format!("{e:#}");
    if !shutting_down.swap(true, Ordering::Relaxed) {
        if !exit_emitted.swap(true, Ordering::SeqCst) {
            let _ = events.send(AgentEvent::Exited { error: Some(msg.clone()) });
        }
        unsafe { libc::killpg(pid, libc::SIGTERM) };
    }
    anyhow::anyhow!(msg)
}

/// Compute elapsed time since `last_activity` (milliseconds since `started`).
#[inline]
pub(crate) fn idle_since(started: Instant, last_activity: &AtomicU64) -> Duration {
    let last = Duration::from_millis(last_activity.load(Ordering::Relaxed));
    started.elapsed().saturating_sub(last)
}

/// Record current elapsed milliseconds into `last_activity`.
#[inline]
pub(crate) fn touch_activity(started: Instant, last_activity: &AtomicU64) {
    last_activity.store(started.elapsed().as_millis() as u64, Ordering::Relaxed);
}

/// Resolve a requested model name against known model IDs:
/// 1. Exact match (case-sensitive, then case-insensitive)
/// 2. Unique sorted alphanumeric token match (e.g. `gemini-neon-4` -> `gemini-4-neon`)
pub fn resolve_model(requested: &str, available: &[String]) -> Option<String> {
    let q = requested.trim();
    if q.is_empty() || available.is_empty() {
        return None;
    }
    if let Some(m) = available.iter().find(|m| m.as_str() == q) {
        return Some(m.clone());
    }
    let ql = q.to_lowercase();
    if let Some(m) = available.iter().find(|m| m.to_lowercase() == ql) {
        return Some(m.clone());
    }
    let tokens = |s: &str| {
        let mut t: Vec<String> =
            s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect();
        t.sort();
        t
    };
    let qt = tokens(q);
    if qt.is_empty() {
        return None;
    }
    let mut matches = available.iter().filter(|m| tokens(m) == qt);
    let first = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(first.clone())
}

/// Lines added / removed between two texts after trimming the common prefix and suffix.
pub(crate) fn line_delta(old: &str, new: &str) -> (u32, u32) {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let pre = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suf = a[pre..].iter().rev().zip(b[pre..].iter().rev()).take_while(|(x, y)| x == y).count();
    ((b.len() - pre - suf) as u32, (a.len() - pre - suf) as u32)
}

/// Unmistakable auth failure phrases matched on whole words.
pub(crate) fn is_auth_text(t: &str) -> bool {
    const PHRASES: &[&str] = &[
        "authentication required",
        "auth required",
        "not authenticated",
        "unauthenticated",
        "unauthorized",
        "not logged in",
        "please log in",
        "please login",
        "invalid api key",
        "invalid credentials",
        "missing credentials",
    ];
    let words: Vec<String> =
        t.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect();
    let norm = format!(" {} ", words.join(" "));
    PHRASES.iter().any(|p| norm.contains(&format!(" {p} ")))
}

/// True when an agent error looks like a transient connection/network/server drop or
/// unexpected process exit that is safe to auto-reconnect and retry (never auth, quota,
/// invalid model, or user-cancelled errors).
pub(crate) fn is_transient_disconnect(err: &str) -> bool {
    if is_auth_text(err) || crate::accounts::is_quota_error(err) {
        return false;
    }
    let low = err.to_lowercase();
    const NON_RETRYABLE: &[&str] = &[
        "not offered",
        "unknown harness",
        "unknown coordinator",
        "not installed",
        "isn't installed",
        "cancelled by user",
        "canceled by user",
        "permission denied",
        "invalid model",
        "model not found",
    ];
    if NON_RETRYABLE.iter().any(|p| low.contains(p)) {
        return false;
    }
    const TRANSIENT: &[&str] = &[
        "stopped unexpectedly",
        "agent exited",
        "no activity from",
        "connection reset",
        "connection closed",
        "connection refused",
        "broken pipe",
        "unexpected eof",
        "stream closed",
        "transport closed",
        "channel closed",
        "econnreset",
        "etimedout",
        "enotfound",
        "eai_again",
        "epipe",
        "socket hang up",
        "network error",
        "dns",
        "server error",
        "internal server error",
        "bad gateway",
        "service unavailable",
        "gateway timeout",
        " 502",
        " 503",
        " 504",
        "overloaded",
        "response was interrupted",
        "timed out",
    ];
    TRANSIENT.iter().any(|p| low.contains(p))
}

pub(crate) async fn wait_exit(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|v| *v).await;
}

pub(crate) fn tail_suffix(s: &str) -> String {
    let s = s.trim();
    if s.is_empty() {
        String::new()
    } else {
        format!(": {s}")
    }
}

static REMOTE_MCP_SEQ: AtomicU64 = AtomicU64::new(1);

/// If `def` targets a remote SSH host and `mcp` is non-empty, allocate a remote socket path
/// for reverse forwarding (`ssh -R`) and rewrite the MCP server commands to run remotely.
pub(crate) fn prepare_mcp(def: &HarnessDef, mcp: Vec<McpServerSpec>) -> (Vec<McpServerSpec>, Option<String>) {
    if def.is_remote() && !mcp.is_empty() {
        let seq = REMOTE_MCP_SEQ.fetch_add(1, Ordering::Relaxed);
        let rsock = format!("/tmp/swarm-mcp-{}-{seq}.sock", std::process::id());
        let rewritten = crate::remote::rewrite_mcp_for_remote(&mcp, &rsock);
        (rewritten, Some(rsock))
    } else {
        (mcp, None)
    }
}

/// Build the `tokio::process::Command` for either a local harness or a remote SSH harness.
pub(crate) fn build_spawn_command(
    def: &HarnessDef,
    cwd: &Path,
    prog: &str,
    args: &[String],
    extra_env: &std::collections::BTreeMap<String, String>,
    remove_env: &[&str],
    remote_mcp_sock: Option<&str>,
) -> tokio::process::Command {
    let mut env = def.env.clone();
    for (k, v) in extra_env {
        env.insert(k.clone(), v.clone());
    }
    let mut cmd = if let Some(host) = def.host.as_deref().map(str::trim).filter(|h| !h.is_empty()) {
        let local_sock = crate::paths::socket();
        let rev = remote_mcp_sock.map(|rs| (rs, local_sock.as_path()));
        crate::remote::build_remote_tokio_command(host, &cwd.to_string_lossy(), prog, args, &env, remove_env, rev)
    } else {
        let mut c = if cfg!(target_os = "linux") && env.get("SWARM_RTK_CAPTURE_PID").is_some_and(|v| v == "self") {
            // Keep the harness PID across exec so shims can recognize its stdout capture pipes.
            let mut c = tokio::process::Command::new("/bin/sh");
            c.args(["-c", "export SWARM_RTK_CAPTURE_PID=$$; exec \"$@\"", "swarm-rtk", prog]);
            c
        } else {
            tokio::process::Command::new(prog)
        };
        c.args(args).current_dir(cwd);
        for k in remove_env {
            c.env_remove(k);
        }
        c.envs(&env);
        c
    };
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Protocol;

    #[test]
    fn auth_text_whole_words() {
        assert!(is_auth_text("Authentication required: run `x login` first"));
        assert!(is_auth_text("You are not logged in."));
        assert!(is_auth_text("401 Unauthorized"));
        assert!(!is_auth_text("Internal error: unknown author field"));
        assert!(!is_auth_text("could not read src/auth/login.ts"));
        assert!(!is_auth_text("credentials.json not found"));
    }

    #[test]
    fn resolve_model_exact_case_and_transposed_tokens() {
        let avail = vec!["gemini-4-neon".to_string(), "gemini-4-hydrogen".to_string(), "claude-opus-5-5".to_string()];
        assert_eq!(resolve_model("gemini-4-neon", &avail).as_deref(), Some("gemini-4-neon"));
        assert_eq!(resolve_model("GEMINI-4-NEON", &avail).as_deref(), Some("gemini-4-neon"));
        assert_eq!(resolve_model("gemini-neon-4", &avail).as_deref(), Some("gemini-4-neon"));
        assert_eq!(resolve_model("claude-5-5-opus", &avail).as_deref(), Some("claude-opus-5-5"));
        assert_eq!(resolve_model("unknown-model", &avail), None);
        let amb = vec!["foo-1-2".to_string(), "foo-2-1".to_string()];
        assert_eq!(resolve_model("1-foo-2", &amb), None);
    }

    #[test]
    fn delta() {
        assert_eq!(line_delta("", "a\nb\n"), (2, 0));
        assert_eq!(line_delta("a\nb\nc", "a\nx\nc"), (1, 1));
        assert_eq!(line_delta("a\nb", "a\nb"), (0, 0));
    }

    #[test]
    fn protocol_fallback_for_acp_overrides() {
        let mut h = HarnessDef {
            id: "codex".into(),
            name: "Codex".into(),
            protocol: Some(Protocol::Codex),
            command: vec!["codex".into(), "app-server".into()],
            model: None,
            effort: None,
            models: vec![],
            color: "#000000".into(),
            coordinator: true,
            env: Default::default(),
            base_harness: None,
            host: None,
            remote_dir: None,
            remote_path: None,
            gated_writes: None,
        };
        assert_eq!(h.effective_protocol(), Protocol::Codex);
        h.command = vec!["codex-acp".into()];
        assert_eq!(h.effective_protocol(), Protocol::Acp);
        h.protocol = Some(Protocol::Claude);
        h.command = vec!["claude-code-acp".into()];
        assert_eq!(h.effective_protocol(), Protocol::Acp);
    }

    #[test]
    fn transient_disconnect_classification() {
        assert!(is_transient_disconnect("Copilot stopped unexpectedly: connection reset by peer"));
        assert!(is_transient_disconnect("no activity from codex for 300s, turn ended"));
        assert!(is_transient_disconnect("HTTP 503 Service Unavailable"));
        assert!(is_transient_disconnect("DNS lookup failed: ENOTFOUND"));
        assert!(!is_transient_disconnect("authentication required: please login"));
        assert!(!is_transient_disconnect("You have hit your usage limit (429)"));
        assert!(!is_transient_disconnect("model `foo` not offered by claude"));
    }
}
