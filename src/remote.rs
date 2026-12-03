//! Remote / cloud / homelab harness support over SSH:
//! - Persistent SSH ControlMaster multiplexing (`$XDG_RUNTIME_DIR/swarm/ssh/`)
//! - Smart bidirectional workspace sync (`rsync --filter=:- .gitignore` with `tar` fallback)
//! - Clean non-login remote PATH wrapper (avoids MOTD banners corrupting NDJSON streams)
//! - Reverse Unix-socket MCP bridge (so remote threads & coordinators can call swarm tools)
//! - Remote `swarm daemon` SSH Unix-socket tunnel (`swarm --remote <host>`)
//! - Managed remote harness registry (`$XDG_DATA_HOME/swarm/remotes.toml`)
use crate::config::{Config, HarnessDef, Protocol, RemoteHarnessDef};
use crate::paths;
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// Standard PATH prepended on remote hosts in non-login `sh -c` calls (avoids MOTD noise
/// from login shells while still finding `~/.local/bin/claude`, `~/.cargo/bin/swarm`, etc.).
pub const REMOTE_PATH_EXPORT: &str =
    r#"export PATH="$HOME/.local/bin:$HOME/.cargo/bin:$HOME/.npm-global/bin:$HOME/.nix-profile/bin:/usr/local/bin:$PATH""#;

/// Directories always excluded from workspace sync to keep push/pull sub-second.
const SYNC_EXCLUDES: &[&str] = &[
    ".git",
    ".git/",
    "target/",
    "node_modules/",
    ".venv/",
    "__pycache__/",
    ".next/",
    ".nuxt/",
    ".swarm-manifest",
];

#[derive(Debug, Default, Serialize, Deserialize)]
struct RemotesFile {
    #[serde(default)]
    remotes: Vec<RemoteHarnessDef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RemoteStatus {
    Ready,
    Unreachable,
    MissingCli,
    Unknown,
}

impl RemoteStatus {
    pub fn label(&self) -> &'static str {
        match self {
            RemoteStatus::Ready => "Ready",
            RemoteStatus::Unreachable => "Unreachable",
            RemoteStatus::MissingCli => "CLI missing",
            RemoteStatus::Unknown => "Unchecked",
        }
    }
}

/// Summary of a remote harness returned over IPC and displayed in CLI / TUI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteInfo {
    pub id: String,
    pub name: String,
    pub host: String,
    pub command: Vec<String>,
    pub protocol: Protocol,
    pub color: String,
    #[serde(default)]
    pub remote_dir: Option<String>,
    #[serde(default)]
    pub remote_path: Option<String>,
    pub coordinator: bool,
    pub status: RemoteStatus,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub has_remote_swarm: bool,
    #[serde(default)]
    pub from_config: bool,
}

/// Result of probing an SSH host for a CLI binary and tooling.
#[derive(Debug, Clone)]
pub struct HostProbe {
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub cli_path: Option<String>,
    pub has_rsync: bool,
    pub has_python3: bool,
    pub has_swarm: bool,
    pub has_cargo: bool,
}

/// POSIX single-quote escaping (`'` -> `'\''`).
pub fn shell_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// Validate an SSH host string (rejects flag injection like `-oProxyCommand=...`).
pub fn validate_host(host: &str) -> Result<String> {
    let h = host.trim();
    if h.is_empty() {
        bail!("SSH host cannot be empty");
    }
    if h.starts_with('-') || h.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("invalid SSH host `{h}`");
    }
    Ok(h.to_string())
}

/// Deterministic short ControlMaster socket path (kept short to stay under Unix 108-byte `sun_path` limit).
pub fn control_socket(host: &str) -> PathBuf {
    let dir = paths::ssh_dir();
    let _ = std::fs::create_dir_all(&dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    // Simple deterministic FNV-1a hash keeps socket filenames compact & safe.
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in host.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    dir.join(format!("cm-{hash:012x}.sock"))
}

/// Reusable SSH flags for fast ControlMaster multiplexed connections.
/// Set `SWARM_SSH_BIN` in tests to substitute a fake SSH script.
pub fn ssh_bin() -> String {
    std::env::var("SWARM_SSH_BIN").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "ssh".into())
}

pub fn ssh_base_args(host: &str) -> Vec<String> {
    if std::env::var_os("SWARM_SSH_BIN").is_some() {
        // Test stub SSH mode: keep args minimal and deterministic.
        return vec!["-T".into(), host.to_string()];
    }
    let ctrl = control_socket(host);
    vec![
        "-T".into(),
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "ControlMaster=auto".into(),
        "-o".into(),
        format!("ControlPath={}", ctrl.display()),
        "-o".into(),
        "ControlPersist=10m".into(),
        "-o".into(),
        "ServerAliveInterval=15".into(),
        "-o".into(),
        "ServerAliveCountMax=3".into(),
        "-o".into(),
        "ConnectTimeout=10".into(),
        host.to_string(),
    ]
}

/// Build an SSH `-e` command string for `rsync`.
fn rsync_ssh_cmd(host: &str) -> String {
    let bin = ssh_bin();
    if std::env::var_os("SWARM_SSH_BIN").is_some() {
        return shell_quote(&bin);
    }
    let ctrl = control_socket(host);
    format!(
        "{} -o BatchMode=yes -o ControlMaster=auto -o ControlPath={} -o ControlPersist=10m -o ServerAliveInterval=15 -o ConnectTimeout=10",
        shell_quote(&bin),
        shell_quote(&ctrl.to_string_lossy())
    )
}

/// Run a short shell snippet on `host` with our clean `REMOTE_PATH_EXPORT` (no MOTD).
pub fn run_remote_sh(host: &str, script: &str) -> Result<String> {
    let host = validate_host(host)?;
    let full = format!("{REMOTE_PATH_EXPORT}; {script}");
    let mut cmd = Command::new(ssh_bin());
    cmd.args(ssh_base_args(&host)).arg(&full).stdin(Stdio::null());
    let out = cmd.output().with_context(|| format!("running ssh on {host}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        bail!("ssh {host}: {detail}");
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// Probe `host` over SSH: OS/arch, whether `cli_bin`, `rsync`, `python3`, `swarm`, `cargo` exist.
pub fn probe_host(host: &str, cli_bin: &str) -> Result<HostProbe> {
    let q_cli = shell_quote(cli_bin);
    let script = format!(
        "echo HOST=$(hostname); \
         echo OS=$(uname -s); \
         echo ARCH=$(uname -m); \
         echo CLI=$(command -v {q_cli} 2>/dev/null || true); \
         echo RSYNC=$(command -v rsync 2>/dev/null || true); \
         echo PYTHON3=$(command -v python3 2>/dev/null || true); \
         echo SWARM=$(command -v swarm 2>/dev/null || true); \
         echo CARGO=$(command -v cargo 2>/dev/null || true)"
    );
    let out = run_remote_sh(host, &script)?;
    let mut probe = HostProbe {
        hostname: String::new(),
        os: String::new(),
        arch: String::new(),
        cli_path: None,
        has_rsync: false,
        has_python3: false,
        has_swarm: false,
        has_cargo: false,
    };
    for line in out.lines() {
        if let Some((k, v)) = line.split_once('=') {
            let v = v.trim();
            match k {
                "HOST" => probe.hostname = v.to_string(),
                "OS" => probe.os = v.to_string(),
                "ARCH" => probe.arch = v.to_string(),
                "CLI" if !v.is_empty() => probe.cli_path = Some(v.to_string()),
                "RSYNC" => probe.has_rsync = !v.is_empty(),
                "PYTHON3" => probe.has_python3 = !v.is_empty(),
                "SWARM" => probe.has_swarm = !v.is_empty(),
                "CARGO" => probe.has_cargo = !v.is_empty(),
                _ => {}
            }
        }
    }
    Ok(probe)
}

/// Expand leading `~/` on a remote path into `$HOME/...` for remote shell scripts.
pub fn remote_shell_path(p: &str) -> String {
    if p == "~" {
        "\"$HOME\"".to_string()
    } else if let Some(rest) = p.strip_prefix("~/") {
        format!("\"$HOME\"/{}", shell_quote(rest))
    } else {
        shell_quote(p)
    }
}

/// Compute the remote workspace path for a thread (or fixed `remote_path` when configured).
pub fn thread_remote_dir(def: &HarnessDef, project_id: i64, thread_number: i64, title: &str) -> String {
    if let Some(fixed) = def.remote_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return fixed.to_string();
    }
    let root = def
        .remote_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("~/swarm-workspaces")
        .trim_end_matches('/');
    format!("{root}/{project_id}/{thread_number}-{}", crate::daemon::worktree::slug(title))
}

/// Compute the remote scratch dir for a remote coordinator.
pub fn coordinator_remote_dir(def: &HarnessDef, project_id: i64) -> String {
    if let Some(fixed) = def.remote_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return fixed.to_string();
    }
    let root = def
        .remote_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("~/swarm-workspaces")
        .trim_end_matches('/');
    format!("{root}/{project_id}/coordinator")
}

/// Push `local_dir` -> `host:remote_dir`, respecting `.gitignore` and excluding build artifacts.
/// Uses `rsync` when available locally & remotely, falling back to `tar | ssh tar`.
pub fn sync_to_remote(host: &str, local_dir: &Path, remote_dir: &str) -> Result<()> {
    let host = validate_host(host)?;
    let rpath = remote_shell_path(remote_dir);
    // Resolve absolute remote path and ensure directory exists.
    let abs_remote = run_remote_sh(&host, &format!("mkdir -p {rpath} && cd {rpath} && pwd"))?
        .lines()
        .last()
        .unwrap_or("")
        .trim()
        .to_string();
    if abs_remote.is_empty() {
        bail!("failed to prepare remote directory {remote_dir} on {host}");
    }
    let use_rsync = crate::daemon::which("rsync") && std::env::var_os("SWARM_SSH_BIN").is_none();
    if use_rsync {
        let mut cmd = Command::new("rsync");
        cmd.arg("-az")
            .arg("--delete")
            .arg("-e")
            .arg(rsync_ssh_cmd(&host));
        for ex in SYNC_EXCLUDES {
            cmd.arg("--exclude").arg(ex);
        }
        if local_dir.join(".gitignore").exists() {
            cmd.arg("--filter=:- .gitignore");
        }
        let src = format!("{}/", local_dir.display());
        let dst = format!("{host}:{abs_remote}/");
        cmd.arg(src).arg(dst).stdin(Stdio::null());
        if let Ok(out) = cmd.output() {
            if out.status.success() {
                return Ok(());
            }
            // Fall through to tar fallback if remote doesn't have rsync
            let err = String::from_utf8_lossy(&out.stderr);
            if !err.contains("rsync: command not found") && !err.contains("not found") {
                bail!("rsync push to {host}:{abs_remote} failed: {}", err.trim());
            }
        }
    }
    sync_to_remote_tar(&host, local_dir, &abs_remote)
}

fn sync_to_remote_tar(host: &str, local_dir: &Path, abs_remote: &str) -> Result<()> {
    let mut tar_cmd = Command::new("tar");
    tar_cmd.arg("-cf").arg("-").arg("-C").arg(local_dir);
    for ex in SYNC_EXCLUDES {
        tar_cmd.arg(format!("--exclude={}", ex.trim_end_matches('/')));
    }
    tar_cmd.arg(".").stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut tar_child = tar_cmd.spawn().context("spawning local tar")?;
    let tar_out = tar_child.stdout.take().ok_or_else(|| anyhow!("no tar stdout"))?;

    let unpack = format!("mkdir -p {} && tar -xf - -C {}", shell_quote(abs_remote), shell_quote(abs_remote));
    let mut ssh_cmd = Command::new(ssh_bin());
    ssh_cmd
        .args(ssh_base_args(host))
        .arg(&unpack)
        .stdin(Stdio::from(tar_out))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let ssh_out = ssh_cmd.output().context("running ssh tar unpack")?;
    let tar_res = tar_child.wait_with_output()?;
    if !tar_res.status.success() {
        bail!("local tar failed: {}", String::from_utf8_lossy(&tar_res.stderr).trim());
    }
    if !ssh_out.status.success() {
        bail!("remote tar unpack on {host} failed: {}", String::from_utf8_lossy(&ssh_out.stderr).trim());
    }
    Ok(())
}

/// Pull changed files from `host:remote_dir` -> `local_dir` (preserving local `.git` and manifest).
pub fn sync_from_remote(host: &str, remote_dir: &str, local_dir: &Path) -> Result<()> {
    let host = validate_host(host)?;
    let rpath = remote_shell_path(remote_dir);
    let abs_remote = run_remote_sh(&host, &format!("cd {rpath} && pwd"))?
        .lines()
        .last()
        .unwrap_or("")
        .trim()
        .to_string();
    if abs_remote.is_empty() {
        return Ok(());
    }
    let use_rsync = crate::daemon::which("rsync") && std::env::var_os("SWARM_SSH_BIN").is_none();
    if use_rsync {
        let mut cmd = Command::new("rsync");
        cmd.arg("-az")
            .arg("--delete")
            .arg("-e")
            .arg(rsync_ssh_cmd(&host));
        for ex in SYNC_EXCLUDES {
            cmd.arg("--exclude").arg(ex);
        }
        if local_dir.join(".gitignore").exists() {
            cmd.arg("--filter=:- .gitignore");
        }
        let src = format!("{host}:{abs_remote}/");
        let dst = format!("{}/", local_dir.display());
        cmd.arg(src).arg(dst).stdin(Stdio::null());
        if let Ok(out) = cmd.output() {
            if out.status.success() {
                return Ok(());
            }
            let err = String::from_utf8_lossy(&out.stderr);
            if !err.contains("rsync: command not found") && !err.contains("not found") {
                bail!("rsync pull from {host}:{abs_remote} failed: {}", err.trim());
            }
        }
    }
    sync_from_remote_tar(&host, &abs_remote, local_dir)
}

fn sync_from_remote_tar(host: &str, abs_remote: &str, local_dir: &Path) -> Result<()> {
    let excludes: String = SYNC_EXCLUDES
        .iter()
        .map(|e| format!("--exclude={}", shell_quote(e.trim_end_matches('/'))))
        .collect::<Vec<_>>()
        .join(" ");
    let pack = format!("tar -cf - -C {} {excludes} .", shell_quote(abs_remote));
    let mut ssh_child = Command::new(ssh_bin())
        .args(ssh_base_args(host))
        .arg(&pack)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawning ssh tar pack")?;
    let ssh_out = ssh_child.stdout.take().ok_or_else(|| anyhow!("no ssh stdout"))?;
    let tar_out = Command::new("tar")
        .arg("-xf")
        .arg("-")
        .arg("-C")
        .arg(local_dir)
        .stdin(Stdio::from(ssh_out))
        .output()
        .context("running local tar unpack")?;
    let ssh_res = ssh_child.wait_with_output()?;
    if !ssh_res.status.success() {
        bail!("remote tar pack on {host} failed: {}", String::from_utf8_lossy(&ssh_res.stderr).trim());
    }
    if !tar_out.status.success() {
        bail!("local tar unpack failed: {}", String::from_utf8_lossy(&tar_out.stderr).trim());
    }
    Ok(())
}

/// Self-contained Python 3 stdio MCP server bridging a remote agent's tool calls over a
/// reverse-forwarded Unix socket (`ssh -R`) straight back to the local `swarm` daemon.
pub const REMOTE_MCP_PY: &str = r#"import json, socket, sys
sock_path, proj = sys.argv[1], int(sys.argv[2])
tid = int(sys.argv[3]) if len(sys.argv) > 3 and sys.argv[3] else None
COORD_TOOLS = [
  ("start_thread","Start a new worker thread on an AI harness",{"type":"object","properties":{"title":{"type":"string"},"harness":{"type":"string"},"task":{"type":"string"},"model":{"type":"string"},"readonly":{"type":"boolean"}},"required":["title","harness","task"]}),
  ("message_thread","Send a follow-up message to an existing thread",{"type":"object","properties":{"thread_id":{"type":"integer"},"text":{"type":"string"}},"required":["thread_id","text"]}),
  ("list_threads","List all threads in this project (including teammates' read-only threads when shared)",{"type":"object","properties":{}}),
  ("read_thread","Read a thread's status, changed files, and last report (integer N or \"@owner#N\" for a teammate's read-only thread)",{"type":"object","properties":{"thread_id":{}},"required":["thread_id"]}),
  ("diff_thread","Inspect a thread's unified git diff and changed files",{"type":"object","properties":{"thread_id":{"type":"integer"}},"required":["thread_id"]}),
  ("stop_thread","Stop a running thread",{"type":"object","properties":{"thread_id":{"type":"integer"}},"required":["thread_id"]}),
  ("update_memory","Update project memory",{"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}),
  ("rename_project","Give this project a short human name",{"type":"object","properties":{"name":{"type":"string"}},"required":["name"]}),
  ("mark_needs_you","Flag that a thread needs a user decision",{"type":"object","properties":{"thread_id":{"type":"integer"},"question":{"type":"string"}},"required":["thread_id","question"]}),
]
PEER_TOOLS = [t for t in COORD_TOOLS if t[0] in ("list_threads","read_thread","message_thread")] + [
  ("ask_coordinator","Ask the coordinator for clarification or confirmation when genuinely blocked on an ambiguity or tradeoff, then end your turn and wait for the reply",{"type":"object","properties":{"question":{"type":"string"}},"required":["question"]}),
]
TOOLS = PEER_TOOLS if tid is not None else COORD_TOOLS
def call_daemon(name, args):
  req = {"cmd":"tool","project":proj,"name":name,"args":args or {}}
  if tid is not None: req["from_thread"] = tid
  s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
  s.connect(sock_path)
  s.sendall((json.dumps(req) + "\n").encode())
  buf = b""
  while not buf.endswith(b"\n"):
    c = s.recv(65536)
    if not c: break
    buf += c
  s.close()
  resp = json.loads(buf.decode())
  if "error" in resp: raise RuntimeError(resp["error"])
  return json.dumps(resp.get("tool_result", resp))
for line in sys.stdin:
  line = line.strip()
  if not line: continue
  msg = json.loads(line)
  mid, m = msg.get("id"), msg.get("method","")
  if mid is None: continue
  if m == "initialize":
    res = {"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"swarm","version":"0.1.0"}}
  elif m == "tools/list":
    res = {"tools":[{"name":n,"description":d,"inputSchema":sc} for n,d,sc in TOOLS]}
  elif m == "tools/call":
    p = msg.get("params") or {}
    try:
      txt = call_daemon(p.get("name",""), p.get("arguments") or {})
      res = {"content":[{"type":"text","text":txt}]}
    except Exception as e:
      res = {"content":[{"type":"text","text":str(e)}],"isError":True}
  else:
    res = {}
  sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":res}) + "\n")
  sys.stdout.flush()
"#;

/// Rewrite a local `swarm mcp-shim` spec into one executable on a remote host via a
/// reverse-forwarded Unix socket (`remote_sock`). Uses remote `swarm mcp-shim` if present,
/// or falls back automatically to `python3 -c REMOTE_MCP_PY` (zero remote swarm install needed!).
pub fn rewrite_mcp_for_remote(
    specs: &[crate::agent::McpServerSpec],
    remote_sock: &str,
) -> Vec<crate::agent::McpServerSpec> {
    specs
        .iter()
        .map(|s| {
            // Extract --project <p> and optional --thread <t> from local shim args.
            let mut project: Option<String> = None;
            let mut thread: Option<String> = None;
            let mut it = s.command.iter();
            while let Some(arg) = it.next() {
                if arg == "--project" {
                    project = it.next().cloned();
                } else if arg == "--thread" {
                    thread = it.next().cloned();
                }
            }
            if let Some(proj) = project {
                let mut sh_cmd = format!(
                    "{REMOTE_PATH_EXPORT}; \
                     if command -v swarm >/dev/null 2>&1; then \
                       exec swarm mcp-shim --project {} {} --socket {}; \
                     else \
                       exec python3 -u -c {} {} {} {}; \
                     fi",
                    shell_quote(&proj),
                    thread
                        .as_deref()
                        .map(|t| format!("--thread {}", shell_quote(t)))
                        .unwrap_or_default(),
                    shell_quote(remote_sock),
                    shell_quote(REMOTE_MCP_PY),
                    shell_quote(remote_sock),
                    shell_quote(&proj),
                    shell_quote(thread.as_deref().unwrap_or("")),
                );
                // Collapse any double spaces cleanly.
                sh_cmd = sh_cmd.replace("  ", " ");
                crate::agent::McpServerSpec {
                    name: s.name.clone(),
                    command: vec!["sh".into(), "-c".into(), sh_cmd],
                    env: vec![],
                }
            } else {
                s.clone()
            }
        })
        .collect()
}

/// Build a remote SSH `tokio::process::Command` that executes `program` + `args` inside `remote_cwd`
/// on `host`, with optional reverse Unix-socket forwarding (`-R remote_sock:local_sock`) for MCP.
pub fn build_remote_tokio_command(
    host: &str,
    remote_cwd: &str,
    program: &str,
    args: &[String],
    env_set: &BTreeMap<String, String>,
    env_remove: &[&str],
    reverse_mcp: Option<(&str, &Path)>,
) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(ssh_bin());
    let mut ssh_args = ssh_base_args(host);
    // Insert `-R remote_sock:local_sock` right before the final `host` argument.
    if let Some((rsock, lsock)) = reverse_mcp {
        if std::env::var_os("SWARM_SSH_BIN").is_none() {
            let host_arg = ssh_args.pop().unwrap_or_else(|| host.to_string());
            ssh_args.push("-o".into());
            ssh_args.push("StreamLocalBindUnlink=yes".into());
            ssh_args.push("-R".into());
            ssh_args.push(format!("{rsock}:{}", lsock.display()));
            ssh_args.push(host_arg);
        }
    }
    let mut parts: Vec<String> = vec![REMOTE_PATH_EXPORT.to_string()];
    let rdir = remote_shell_path(remote_cwd);
    parts.push(format!("mkdir -p {rdir} && cd {rdir}"));
    for k in env_remove {
        parts.push(format!("unset {}", shell_quote(k)));
    }
    for (k, v) in env_set {
        if k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !k.is_empty() {
            parts.push(format!("export {k}={}", shell_quote(v)));
        }
    }
    let mut exec_line = format!("exec {}", shell_quote(program));
    for a in args {
        exec_line.push(' ');
        exec_line.push_str(&shell_quote(a));
    }
    parts.push(exec_line);
    let script = parts.join("; ");
    cmd.args(&ssh_args).arg(script);
    cmd
}

/// Active SSH Unix-socket tunnel to a persistent `swarm daemon` running on a remote host
/// (`swarm --remote <host>`). Cleans up the local forwarded socket on drop.
pub struct RemoteDaemonTunnel {
    pub host: String,
    pub local_socket: PathBuf,
    child: Child,
}

impl RemoteDaemonTunnel {
    /// Ensure `swarm daemon` is running on `host`, discover its Unix socket path, and
    /// open a local forwarded Unix socket via `ssh -N -L`.
    pub fn connect(host: &str) -> Result<RemoteDaemonTunnel> {
        let host = validate_host(host)?;
        // 1. Verify remote `swarm` exists, start daemon if needed, and ask its socket path.
        let remote_sock = run_remote_sh(
            &host,
            "command -v swarm >/dev/null 2>&1 || { echo 'MISSING_SWARM' >&2; exit 42; }; \
             swarm ctl status >/dev/null 2>&1 || { nohup swarm daemon >/dev/null 2>&1 </dev/null & sleep 0.6; }; \
             swarm ctl socket-path",
        )
        .map_err(|e| {
            let s = format!("{e:#}");
            if s.contains("MISSING_SWARM") {
                anyhow!(
                    "`swarm` is not installed on {host}. Install it first with: swarm remote bootstrap {host}"
                )
            } else {
                e
            }
        })?;
        let remote_sock = remote_sock
            .lines()
            .last()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("could not determine remote swarm socket on {host}"))?
            .to_string();

        // 2. Bind a local Unix socket forwarded directly to `remote_sock`.
        let dir = paths::ssh_dir();
        std::fs::create_dir_all(&dir)?;
        let local_socket = dir.join(format!("daemon-{}-{}.sock", crate::accounts::slugify(&host), std::process::id()));
        let _ = std::fs::remove_file(&local_socket);

        let mut cmd = Command::new(ssh_bin());
        if std::env::var_os("SWARM_SSH_BIN").is_none() {
            let ctrl = control_socket(&host);
            cmd.args([
                "-N",
                "-T",
                "-o",
                "BatchMode=yes",
                "-o",
                "ExitOnForwardFailure=yes",
                "-o",
                "ControlMaster=auto",
                "-o",
                &format!("ControlPath={}", ctrl.display()),
                "-o",
                "ControlPersist=10m",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=3",
                "-L",
                &format!("{}:{remote_sock}", local_socket.display()),
                &host,
            ]);
        } else {
            cmd.args(["-N", "-L", &format!("{}:{remote_sock}", local_socket.display()), &host]);
        }
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        let mut child = cmd.spawn().with_context(|| format!("starting SSH tunnel to {host}"))?;

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if std::os::unix::net::UnixStream::connect(&local_socket).is_ok() {
                return Ok(RemoteDaemonTunnel { host, local_socket, child });
            }
            if let Ok(Some(status)) = child.try_wait() {
                let err = child
                    .stderr
                    .take()
                    .and_then(|mut s| {
                        let mut buf = String::new();
                        std::io::Read::read_to_string(&mut s, &mut buf).ok().map(|_| buf)
                    })
                    .unwrap_or_default();
                bail!("SSH tunnel to {host} exited ({status}): {}", err.trim());
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_file(&local_socket);
        bail!("timed out waiting for SSH daemon tunnel to {host}")
    }
}

impl Drop for RemoteDaemonTunnel {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.local_socket);
    }
}

/// Bootstrap `swarm` onto a remote host (syncs source and builds via remote `cargo install --path .`
/// if `cargo` is available on the remote host, then starts `swarm daemon`).
pub fn bootstrap_remote_daemon(host: &str, local_repo: Option<&Path>) -> Result<String> {
    let host = validate_host(host)?;
    let probe = probe_host(&host, "swarm")?;
    if probe.has_swarm {
        let sock = run_remote_sh(
            &host,
            "swarm ctl status >/dev/null 2>&1 || { nohup swarm daemon >/dev/null 2>&1 </dev/null & sleep 0.6; }; \
             swarm ctl status",
        )?;
        return Ok(format!(
            "swarm is already installed on {host} ({} {}): {}",
            probe.os,
            probe.arch,
            sock.trim()
        ));
    }
    if !probe.has_cargo {
        bail!(
            "`swarm` and `cargo` are not installed on {host} ({} {}). Install Rust (`rustup`) or copy a compatible `swarm` binary into ~/.local/bin/swarm on {host}.",
            probe.os,
            probe.arch
        );
    }
    let repo = local_repo
        .filter(|p| p.join("Cargo.toml").exists())
        .ok_or_else(|| anyhow!("run `swarm remote bootstrap {host}` from inside the swarm source directory to build remotely"))?;
    let remote_src = "~/.cache/swarm-src";
    sync_to_remote(&host, repo, remote_src)?;
    let build_out = run_remote_sh(
        &host,
        &format!(
            "cd {} && cargo install --path . --force && (swarm ctl status >/dev/null 2>&1 || (nohup swarm daemon >/dev/null 2>&1 </dev/null & sleep 0.6)) && swarm ctl status",
            remote_shell_path(remote_src)
        ),
    )?;
    Ok(format!(
        "Built and started swarm daemon on {host} ({} {}): {}",
        probe.os,
        probe.arch,
        build_out.lines().last().unwrap_or("running").trim()
    ))
}

// ---------------------------------------------------------------- managed remotes.toml

pub fn load_managed() -> Result<Vec<RemoteHarnessDef>> {
    load_managed_from(&paths::remotes_file())
}

pub fn load_managed_from(path: &Path) -> Result<Vec<RemoteHarnessDef>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let parsed: RemotesFile = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    Ok(parsed.remotes)
}

pub fn save_managed(remotes: &[RemoteHarnessDef]) -> Result<()> {
    save_managed_to(&paths::remotes_file(), remotes)
}

pub fn save_managed_to(path: &Path, remotes: &[RemoteHarnessDef]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let body = toml::to_string_pretty(&RemotesFile { remotes: remotes.to_vec() })?;
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, body).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

/// Build default remote harness id: `("homelab-vpn", "claude")` -> `"homelab-vpn-claude"`.
pub fn make_remote_id(host: &str, harness: &str) -> Result<String> {
    let h = crate::accounts::slugify(host);
    let a = crate::accounts::slugify(harness);
    if h.is_empty() || a.is_empty() {
        bail!("host and harness must contain letters or digits");
    }
    Ok(format!("{h}-{a}"))
}

/// Register a new managed remote harness profile in `remotes.toml`.
#[allow(clippy::too_many_arguments)]
pub fn add_remote(
    cfg: &Config,
    host: &str,
    harness_or_cmd: &str,
    explicit_id: Option<&str>,
    name: Option<&str>,
    protocol: Option<Protocol>,
    command: Option<Vec<String>>,
    remote_dir: Option<String>,
    remote_path: Option<String>,
    color: Option<String>,
    model: Option<String>,
    coordinator: Option<bool>,
) -> Result<RemoteHarnessDef> {
    let host = validate_host(host)?;
    let base = cfg.base_harness(harness_or_cmd);
    let id = match explicit_id {
        Some(raw) => {
            let s = crate::accounts::slugify(raw);
            if s.is_empty() {
                bail!("remote id `{raw}` must contain letters or digits");
            }
            s
        }
        None => make_remote_id(&host, harness_or_cmd)?,
    };
    if cfg.harness(&id).is_some() {
        bail!("a harness or remote with id `{id}` already exists");
    }
    let cmd = command
        .filter(|c| !c.is_empty())
        .or_else(|| base.map(|b| b.command.clone()))
        .unwrap_or_else(|| vec![harness_or_cmd.to_string()]);
    let proto = protocol.or_else(|| base.and_then(|b| b.protocol));
    let display = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let base_name = base.map(|b| b.name.as_str()).unwrap_or(harness_or_cmd);
            format!("{base_name} · {host}")
        });
    let col = color.unwrap_or_else(|| {
        base.map(|b| b.color.clone())
            .unwrap_or_else(|| crate::accounts::pick_color(cfg.remotes.len(), ""))
    });
    let def = RemoteHarnessDef {
        id,
        name: display,
        host,
        protocol: proto,
        command: cmd,
        remote_dir: remote_dir.filter(|s| !s.trim().is_empty()),
        remote_path: remote_path.filter(|s| !s.trim().is_empty()),
        model: model.filter(|s| !s.trim().is_empty()).or_else(|| base.and_then(|b| b.model.clone())),
        models: base.map(|b| b.models.clone()).unwrap_or_default(),
        color: col,
        coordinator: coordinator.unwrap_or_else(|| base.map(|b| b.coordinator).unwrap_or(true)),
        env: BTreeMap::new(),
    };
    let mut managed = load_managed()?;
    managed.push(def.clone());
    save_managed(&managed)?;
    Ok(def)
}

pub fn remove_remote(id: &str) -> Result<()> {
    let mut managed = load_managed()?;
    let before = managed.len();
    managed.retain(|r| r.id != id);
    if managed.len() == before {
        bail!("no managed remote harness `{id}` (remotes defined in config.toml must be edited there)");
    }
    save_managed(&managed)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quoting_and_paths() {
        assert_eq!(shell_quote("hello"), "'hello'");
        assert_eq!(shell_quote("it's ok"), "'it'\\''s ok'");
        assert_eq!(remote_shell_path("~/swarm-workspaces/1"), "\"$HOME\"/'swarm-workspaces/1'");
        assert_eq!(remote_shell_path("/srv/app"), "'/srv/app'");
    }

    #[test]
    fn validates_hosts_against_flag_injection() {
        assert!(validate_host("homelab-vpn").is_ok());
        assert!(validate_host("ghadi@100.102.99.13").is_ok());
        assert!(validate_host("-oProxyCommand=evil").is_err());
        assert!(validate_host("host with spaces").is_err());
        assert!(validate_host("").is_err());
    }

    #[test]
    fn rewrites_local_mcp_shim_for_remote() {
        let local = vec![crate::agent::McpServerSpec {
            name: "swarm".into(),
            command: vec![
                "/home/ghadi/.cargo/bin/swarm".into(),
                "mcp-shim".into(),
                "--project".into(),
                "7".into(),
                "--thread".into(),
                "3".into(),
                "--socket".into(),
                "/run/user/1000/swarm/swarm.sock".into(),
            ],
            env: vec![],
        }];
        let out = rewrite_mcp_for_remote(&local, "/tmp/swarm-mcp-1.sock");
        assert_eq!(out[0].command[0], "sh");
        assert!(out[0].command[2].contains("--project '7'"));
        assert!(out[0].command[2].contains("--thread '3'"));
        assert!(out[0].command[2].contains("/tmp/swarm-mcp-1.sock"));
        assert!(out[0].command[2].contains("python3 -u -c"));
    }
}
