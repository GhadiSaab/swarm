mod accounts;
mod agent;
mod config;
mod daemon;
mod doctor;
mod ipc;
mod migrate;
mod mods;
mod paths;
use swarm_protocol as protocol;
mod remote;
mod share;
mod shim;
mod store;
mod tui;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use std::os::unix::process::CommandExt;

#[derive(Parser)]
#[command(
    name = "swarmy",
    version,
    about = "Run coding agents in parallel and see what teammates' agents are changing"
)]
struct Cli {
    /// Connect directly to a persistent `swarmy daemon` running on a remote SSH host (e.g. homelab-vpn)
    #[arg(long, global = true, value_name = "HOST")]
    remote: Option<String>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the TUI (default)
    Tui,
    /// Run the interactive setup wizard (pick default agent, handle, token mode, or join a shared room)
    Setup,
    /// Print a shell completion script (e.g. `swarmy completions zsh > ~/.zfunc/_swarmy`)
    Completions { shell: clap_complete::Shell },
    /// Print the man page (roff) to stdout (e.g. `swarmy man > ~/.local/share/man/man1/swarmy.1`)
    Man,
    /// Check installed agent CLIs (handshake), daemon build and environment
    Doctor {
        #[arg(long)]
        json: bool,
    },
    /// Run the daemon in the foreground
    Daemon,
    /// Talk to the daemon (auto-spawns it)
    Ctl {
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        cmd: CtlCmd,
    },
    /// Manage multiple isolated accounts per harness
    Account {
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        cmd: AccountCmd,
    },
    /// Manage remote SSH / cloud / homelab harnesses and remote Swarmy daemons
    Remote {
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        cmd: RemoteCmd,
    },
    /// Manage opt-in token-saver mods (default: Normal mode = all off)
    Mod {
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        cmd: ModCmd,
    },
    /// Share a project with teammates (E2EE room: Direct from this laptop or Always-on Relay)
    Share {
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        cmd: ShareCmd,
    },
    /// Join a teammate's shared project room from an invite link (`swarm://...#...`)
    Join {
        #[arg(long)]
        json: bool,
        /// Invite link (`swarm://<host>:<port>/r/<room_id>#<key>`)
        invite: String,
        /// Your display handle in the shared chat (default: $USER)
        #[arg(long)]
        handle: Option<String>,
        /// Optional local folder (default: current directory)
        #[arg(long)]
        folder: Option<std::path::PathBuf>,
        /// Optional existing project id or name to attach to
        #[arg(long)]
        project: Option<String>,
    },
    /// Run a tiny zero-knowledge E2EE relay server for always-on shared project rooms
    Relay {
        /// TCP listen address (default: 0.0.0.0:7433)
        #[arg(long, default_value = "0.0.0.0:7433")]
        listen: String,
    },
    /// Run a noisy command and print compacted, ANSI-stripped output (full raw log saved to /tmp)
    CompactRun {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        command: Vec<String>,
    },
    /// MCP shim for a project's coordinator (or a thread when `--thread` is set)
    McpShim {
        #[arg(long)]
        project: i64,
        /// thread internal id (when set, serves only peer thread tools)
        #[arg(long)]
        thread: Option<i64>,
        /// daemon socket (default: the one under $XDG_RUNTIME_DIR)
        #[arg(long)]
        socket: Option<std::path::PathBuf>,
    },
}

#[derive(Subcommand)]
enum CtlCmd {
    Status,
    /// Print the daemon's Unix socket path (used by `--remote` SSH tunneling)
    SocketPath,
    /// Stop the daemon and start a fresh one (threads that were working wait for you)
    DaemonRestart,
    Harnesses,
    /// List projects, most recently active first
    Projects,
    /// Delete a project from Swarmy (stops threads, removes worktrees & history; never touches your actual folder)
    Delete {
        project: String,
    },
    /// A project's threads (project id or name)
    Threads {
        project: String,
    },
    /// A project's chat, oldest first (project id or name)
    Messages {
        project: String,
    },
    /// Send a message to a project's coordinator, as if typed in the project chat
    Send {
        project: String,
        text: String,
    },
    /// Send a message to thread #<number> of a project, as if typed on its screen
    ThreadSend {
        project: String,
        number: i64,
        text: String,
        /// interrupt any active step and jump ahead of the queue to run immediately
        #[arg(long)]
        now: bool,
    },
    /// Thread #<number>'s own transcript, oldest first
    ThreadMessages {
        project: String,
        number: i64,
    },
    /// What happens to a project's thread changes when they are done:
    /// manual (Apply button), local-check (run --command, merge when it passes) or
    /// merge-request (push, open a PR/MR, merge when CI passes)
    Policy {
        project: String,
        policy: String,
        #[arg(long)]
        command: Option<String>,
    },
    /// Whether a project's threads ask before editing or running commands: auto | ask
    Permissions {
        project: String,
        policy: String,
    },
    /// Change a project's coordinator harness (and optional --model)
    Coordinator {
        project: String,
        harness: String,
        #[arg(long)]
        model: Option<String>,
    },
    /// Change a project's coordinator model (pass `default` to reset)
    Model {
        project: String,
        model: String,
    },
    /// Change a project's coordinator reasoning effort (`low|medium|high|xhigh|max|default`)
    Effort {
        project: String,
        effort: String,
    },
    /// Change thread #<number>'s model (pass `default` to reset)
    ThreadModel {
        project: String,
        number: i64,
        model: String,
    },
    /// Change thread #<number>'s reasoning effort (`low|medium|high|xhigh|max|default`)
    ThreadEffort {
        project: String,
        number: i64,
        effort: String,
    },
    /// Distill thread #<number>'s context into a crisp handoff summary and reset its session cleanly
    Handoff {
        project: String,
        number: i64,
    },
    /// Switch a project's lead mode: active (works in the repo, safe checks, small edits) | delegate | toggle
    LeadMode {
        project: String,
        mode: String,
    },
    /// Archive thread #<number> (stops it; hidden from sidebar and lead; messaging it brings it back)
    Archive {
        project: String,
        number: i64,
    },
    /// Bring archived thread #<number> back
    Unarchive {
        project: String,
        number: i64,
    },
    /// Archive every finished thread of a project (--stale: also errored/interrupted ones)
    ArchiveDone {
        project: String,
        #[arg(long)]
        stale: bool,
    },
    /// Delete thread #<number>: removes its worktree, branch, and transcript
    DeleteThread {
        project: String,
        number: i64,
        /// also discard changes that were never applied
        #[arg(long)]
        force: bool,
    },
    /// Stop thread #<number> (cancel its work, drop queued messages)
    Stop {
        project: String,
        number: i64,
    },
    /// Interrupt thread #<number>'s current turn without stopping the thread
    Interrupt {
        project: String,
        number: i64,
    },
    /// Interrupt the project lead's current turn
    InterruptLead {
        project: String,
    },
    /// Move thread #<number> to another harness and/or model in place (same branch, worktree, history)
    Switch {
        project: String,
        number: i64,
        #[arg(long)]
        harness: Option<String>,
        #[arg(long)]
        model: Option<String>,
    },
    /// What thread #<number> is doing right now (live output, current tool, idle time, retries)
    Inspect {
        project: String,
        number: i64,
    },
    /// The project's task board
    Tasks {
        project: String,
    },
    /// Add a task to the board
    TaskAdd {
        project: String,
        title: String,
        #[arg(long)]
        detail: Option<String>,
        /// task numbers it depends on, comma-separated (e.g. 1,2)
        #[arg(long, value_delimiter = ',')]
        deps: Vec<i64>,
        /// thread number to assign it to
        #[arg(long)]
        assign: Option<i64>,
    },
    /// Change a board task's status: pending | in_progress | blocked | done
    TaskSet {
        project: String,
        number: i64,
        status: String,
        #[arg(long)]
        note: Option<String>,
    },
    /// Remove a board task
    TaskRm {
        project: String,
        number: i64,
    },
    /// The team mailbox (direct messages and broadcasts)
    Mail {
        project: String,
    },
    /// Send a team message as the user: to = @name, #N, @lead, or @all
    MailSend {
        project: String,
        to: String,
        text: String,
    },
    /// Approve plan-mode thread #<number>'s plan
    Approve {
        project: String,
        number: i64,
    },
    /// Send thread #<number>'s plan back with feedback
    Revise {
        project: String,
        number: i64,
        feedback: String,
    },
    /// Turn plan mode on or off for thread #<number>: on | off
    PlanMode {
        project: String,
        number: i64,
        mode: String,
    },
    /// Push thread #<number>'s branch and open (or update) its pull request
    Pr {
        project: String,
        number: i64,
    },
    /// Remove thread #<number>'s worktree and branch once its PR is merged
    Cleanup {
        project: String,
        number: i64,
    },
    /// Continue thread #<number> after a daemon restart interrupted it
    Resume {
        project: String,
        number: i64,
    },
    /// Hand the project lead off to a fresh session (summary first)
    HandoffLead {
        project: String,
    },
    /// Disk used by a project's thread worktrees and shared caches
    Usage {
        project: String,
    },
    /// Inspect or clean up past thread worktrees (orphans, applied/merged, idle build artifacts, disk budget)
    Gc {
        /// Report what would be freed without deleting anything
        #[arg(long)]
        dry_run: bool,
        /// Also prune applied/merged worktrees (enabled by default in config)
        #[arg(long)]
        prune_applied: bool,
        /// Strip gitignored build artifacts (target/, output/, dl/, node_modules/, ...) from ALL idle Done git worktrees now (keeps source commits!)
        #[arg(long)]
        strip_artifacts: bool,
        /// Restrict cleanup to a single project (id or name)
        #[arg(long)]
        project: Option<String>,
    },
    /// Send one prompt to a harness (fresh temp dir, auto-approve) and stream the reply
    Chat {
        #[arg(long)]
        harness: String,
        text: String,
    },
}

#[derive(Subcommand)]
enum AccountCmd {
    /// List configured accounts and their auth/quota status
    List,
    /// Add an isolated account profile for a harness and sign in
    Add {
        /// Base harness id (e.g. codex, claude, copilot, agy, opencode)
        harness: String,
        /// Account label (e.g. work, perso)
        name: String,
        /// Explicit account id (default: <harness>-<name>)
        #[arg(long)]
        id: Option<String>,
        /// Hex accent color (e.g. #6fa8ff)
        #[arg(long)]
        color: Option<String>,
        /// Optional default model override
        #[arg(long)]
        model: Option<String>,
        /// Make this account the default when naming the base harness
        #[arg(long)]
        default: bool,
        /// Skip launching the interactive vendor login flow
        #[arg(long)]
        no_login: bool,
        /// Extra environment variable (`KEY=VAL`, repeatable)
        #[arg(long = "env", value_name = "KEY=VAL")]
        envs: Vec<String>,
    },
    /// Run the vendor CLI login flow inside an account's isolated home
    Login { id: String },
    /// Live-probe an account (opens a session and checks readiness)
    Probe { id: String },
    /// Set an account as the default for its base harness
    Default { id: String },
    /// Remove a managed account profile
    Remove {
        id: String,
        /// Also delete its isolated config/auth directory on disk
        #[arg(long)]
        purge: bool,
    },
}

#[derive(Subcommand)]
enum RemoteCmd {
    /// List configured remote harnesses
    List,
    /// Add a remote harness on an SSH server (e.g. `swarmy remote add homelab-vpn claude`)
    Add(Box<RemoteAddArgs>),
    /// Probe SSH reachability, remote CLI, and live agent session
    Probe { id: String },
    /// Remove a managed remote harness
    Remove { id: String },
    /// Build/install `swarmy` on a remote host and start its persistent `swarmy daemon`
    Bootstrap { host: String },
}

#[derive(clap::Args)]
struct RemoteAddArgs {
    /// SSH host alias or user@host (e.g. homelab-vpn)
    host: String,
    /// Base harness id or command on the remote host (e.g. claude, codex, copilot)
    harness: String,
    /// Explicit harness id (default: <host>-<harness>)
    #[arg(long)]
    id: Option<String>,
    /// Display name (default: "<Harness> · <host>")
    #[arg(long)]
    name: Option<String>,
    /// Transport protocol override: acp | codex | claude
    #[arg(long)]
    protocol: Option<String>,
    /// Explicit remote command override (space-separated)
    #[arg(long)]
    command: Option<String>,
    /// Remote directory root for synced thread workspaces (default: ~/swarm-workspaces)
    #[arg(long)]
    remote_dir: Option<String>,
    /// Fixed remote repo path when the project already lives on the server (skips sync)
    #[arg(long)]
    remote_path: Option<String>,
    /// Hex accent color (e.g. #6fa8ff)
    #[arg(long)]
    color: Option<String>,
    /// Optional default model override
    #[arg(long)]
    model: Option<String>,
    /// Disallow acting as a project coordinator
    #[arg(long)]
    no_coordinator: bool,
    /// Skip live SSH + CLI probe after adding
    #[arg(long)]
    no_probe: bool,
}

#[derive(Subcommand)]
enum ModCmd {
    /// Switch to Token Saver mode (default: lean rtk + output-filter with zero MCP overhead; pass --code-mcps for Serena/Context Mode/Context7)
    On {
        /// Optional project id or name (omit to update global default)
        #[arg(long)]
        project: Option<String>,
        /// Also attach heavy-codebase MCPs (serena, context-mode, context7)
        #[arg(long)]
        code_mcps: bool,
    },
    /// Switch back to Normal mode (all mods off)
    Off {
        /// Optional project id or name (omit to update global default)
        #[arg(long)]
        project: Option<String>,
    },
    /// List available token-saver mods and whether they are enabled / installed
    List {
        /// Optional project id or name to inspect per-project override
        #[arg(long)]
        project: Option<String>,
    },
    /// Enable one or more token-saver mods (e.g. `swarmy mod enable rtk serena`)
    Enable {
        /// Optional project id or name (omit to update global default)
        #[arg(long)]
        project: Option<String>,
        #[arg(required = true)]
        ids: Vec<String>,
    },
    /// Disable one or more token-saver mods
    Disable {
        /// Optional project id or name (omit to update global default)
        #[arg(long)]
        project: Option<String>,
        #[arg(required = true)]
        ids: Vec<String>,
    },
    /// Reset back to Normal mode (all mods off; or inherit global when --project is set)
    Reset {
        #[arg(long)]
        project: Option<String>,
    },
    /// Install a mod that requires a local binary (e.g. `swarmy mod install rtk`)
    Install { id: String },
}

#[derive(Subcommand)]
enum ShareCmd {
    /// Start sharing a project (uses `[share]` in config.toml by default, or Direct from this laptop)
    Start {
        /// Project id or name
        project: String,
        /// Force Direct hosting from this laptop (overrides `[share].relay` in config.toml)
        #[arg(long)]
        direct: bool,
        /// Always-on relay address (`host:port`) — overrides `[share].relay`
        #[arg(long)]
        relay: Option<String>,
        /// Optional advertise host:port override for Direct mode
        #[arg(long)]
        host: Option<String>,
        /// Your display handle in the shared chat (default: `[share].handle` or `$USER`)
        #[arg(long)]
        handle: Option<String>,
        /// Also stream live tool-call/file-edit lines (off by default; secret-redacted)
        #[arg(long)]
        activity: bool,
    },
    /// Show live sharing status, invite link, and connected teammates
    Status { project: String },
    /// Toggle live tool-activity streaming (`on` | `off`)
    Activity { project: String, state: String },
    /// Rotate the 256-bit room key (immediately disconnects teammates & invalidates old invites)
    Revoke { project: String },
    /// Stop sharing (or leave a joined shared project)
    Stop { project: String },
}

fn main() {
    let cli = Cli::parse();
    let _tunnel = match cli.remote.as_deref() {
        Some(host) => match remote::RemoteDaemonTunnel::connect(host) {
            Ok(t) => {
                // Route all IPC calls in this process through the SSH-forwarded Unix socket.
                unsafe {
                    std::env::set_var("SWARM_SOCKET", &t.local_socket);
                    std::env::set_var("SWARM_REMOTE_HOST", &t.host);
                }
                Some(t)
            }
            Err(e) => {
                eprintln!("swarmy: {e:#}");
                std::process::exit(1);
            }
        },
        None => None,
    };
    let cmd = cli.cmd.unwrap_or(Cmd::Tui);
    if !matches!(
        cmd,
        Cmd::McpShim { .. } | Cmd::CompactRun { .. } | Cmd::Relay { .. } | Cmd::Completions { .. } | Cmd::Man
    ) {
        if let Err(e) = migrate::run() {
            eprintln!("swarmy: {e:#}");
            std::process::exit(1);
        }
    }
    let res = match cmd {
        Cmd::Tui => tui::run(false),
        Cmd::Setup => tui::run(true),
        Cmd::Doctor { json } => doctor::run(json),
        Cmd::Completions { shell } => {
            use clap::CommandFactory;
            let mut buf = Vec::new();
            clap_complete::generate(shell, &mut Cli::command(), "swarmy", &mut buf);
            write_stdout(&buf)
        }
        Cmd::Man => {
            use clap::CommandFactory;
            let mut buf = Vec::new();
            clap_mangen::Man::new(Cli::command())
                .render(&mut buf)
                .map_err(anyhow::Error::from)
                .and_then(|_| write_stdout(&buf))
        }
        Cmd::McpShim { project, thread, socket } => shim::run(project, thread, socket),
        Cmd::Daemon => daemon::run(),
        Cmd::Ctl { json, cmd } => run_ctl(json, cmd),
        Cmd::Account { json, cmd } => run_account(json, cmd),
        Cmd::Remote { json, cmd } => run_remote(json, cmd),
        Cmd::Mod { json, cmd } => run_mod(json, cmd),
        Cmd::Share { json, cmd } => run_share(json, cmd),
        Cmd::Join { json, invite, handle, folder, project } => run_join(json, invite, handle, folder, project),
        Cmd::Relay { listen } => share::run_relay(&listen),
        Cmd::CompactRun { command } => match mods::compact_run(&command) {
            Ok(code) => std::process::exit(code),
            Err(e) => Err(e),
        },
    };
    if let Err(e) = res {
        eprintln!("swarmy: {e:#}");
        std::process::exit(1);
    }
}

/// Rotate `log` → `log.1` → … → `log.<keep>` once it reaches `max` bytes (best effort).
fn rotate_log(log: &std::path::Path, max: u64, keep: u32) {
    if std::fs::metadata(log).map(|m| m.len() < max).unwrap_or(true) {
        return;
    }
    let numbered = |n: u32| std::path::PathBuf::from(format!("{}.{n}", log.display()));
    let _ = std::fs::remove_file(numbered(keep));
    for n in (1..keep).rev() {
        let _ = std::fs::rename(numbered(n), numbered(n + 1));
    }
    let _ = std::fs::rename(log, numbered(1));
}

/// Write to stdout, treating a closed pipe (`| head`) as success.
fn write_stdout(bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    match std::io::stdout().write_all(bytes) {
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        r => Ok(r?),
    }
}

pub(crate) fn daemon_alive() -> bool {
    std::os::unix::net::UnixStream::connect(paths::socket()).is_ok()
}

fn spawn_daemon() -> Result<()> {
    std::fs::create_dir_all(paths::data_dir())?;
    rotate_log(&paths::log_file(), 10 * 1024 * 1024, 3);
    let log = std::fs::OpenOptions::new().create(true).append(true).open(paths::log_file())?;
    let mut c = std::process::Command::new(std::env::current_exe()?);
    c.arg("daemon").stdin(std::process::Stdio::null()).stdout(log.try_clone()?).stderr(log);
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    c.spawn().context("spawning daemon")?;
    Ok(())
}

/// Version + git sha + build time of this binary; the daemon reports its own in `Status`.
pub(crate) const BUILD_ID: &str = concat!(env!("CARGO_PKG_VERSION"), "+", env!("SWARMY_BUILD_ID"));

/// Set when a stale daemon is left running (threads were busy); the TUI shows it on Home.
pub(crate) static STALE_DAEMON_NOTICE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// `Some((daemon_build, working_threads))` when the running daemon is from a different build.
fn stale_daemon() -> Option<(String, i64)> {
    let v = ipc::request_sync_with_timeout(&ipc::Request::Status, std::time::Duration::from_secs(3)).ok()?;
    let build = v.get("build").and_then(|b| b.as_str()).unwrap_or("unknown (pre-handshake build)");
    if build == BUILD_ID {
        return None;
    }
    // pre-handshake daemons don't report this: read it from the database (read-only)
    let working = v.get("working_threads").and_then(|w| w.as_i64()).or_else(working_threads_in_db).unwrap_or(-1);
    Some((build.to_string(), working))
}

fn working_threads_in_db() -> Option<i64> {
    let conn = rusqlite::Connection::open_with_flags(paths::db(), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    conn.query_row("SELECT count(*) FROM threads WHERE status = 'working'", [], |r| r.get(0)).ok()
}

pub(crate) fn ensure_daemon() -> Result<()> {
    let remote = std::env::var_os("SWARM_SOCKET").is_some();
    if daemon_alive() {
        if remote || std::env::var_os("SWARMY_KEEP_STALE_DAEMON").is_some() {
            return Ok(());
        }
        let Some((build, working)) = stale_daemon() else { return Ok(()) };
        if working != 0 {
            let busy = if working < 0 { "an unknown number of".to_string() } else { working.to_string() };
            let msg = format!(
                "The running daemon is from another build ({build}; this is {BUILD_ID}). Not restarting it while \
                 {busy} thread(s) are working. Run `swarmy ctl daemon-restart` when they finish."
            );
            eprintln!("swarmy: {msg}");
            let _ = STALE_DAEMON_NOTICE.set(msg);
            return Ok(());
        }
        eprintln!("swarmy: restarting daemon from another build ({build}) as {BUILD_ID}");
        stop_daemon()?;
        // the old daemon may predate the pid file; wait for its socket to go away
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while daemon_alive() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        if daemon_alive() {
            bail!(
                "a daemon from another build ({build}) is still running and did not stop; stop it manually \
                 (`pkill -f 'swarm.* daemon'`) or set SWARMY_KEEP_STALE_DAEMON=1"
            );
        }
    }
    if remote {
        bail!("cannot reach remote Swarmy daemon socket at {}", paths::socket().display());
    }
    spawn_daemon()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if daemon_alive() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    bail!("daemon did not come up within 5s (see {})", paths::log_file().display())
}

fn run_ctl(json: bool, cmd: CtlCmd) -> Result<()> {
    if matches!(cmd, CtlCmd::SocketPath) {
        let p = paths::socket();
        println!("{}", if json { serde_json::json!({"socket": p}).to_string() } else { p.display().to_string() });
        return Ok(());
    }
    if matches!(cmd, CtlCmd::DaemonRestart) {
        stop_daemon()?;
        ensure_daemon()?;
        println!("{}", if json { r#"{"running":true}"# } else { "swarmy daemon: restarted" });
        return Ok(());
    }
    ensure_daemon()?;
    if matches!(cmd, CtlCmd::Status) {
        // stable output for scripts; build details live in `swarmy doctor`
        let v = ipc::request_sync(&ipc::Request::Status)?;
        let running = v.get("running").and_then(|r| r.as_bool()).unwrap_or(false);
        println!(
            "{}",
            if json {
                serde_json::json!({ "running": running }).to_string()
            } else {
                "swarmy daemon: running".to_string()
            }
        );
        return Ok(());
    }
    let req = match cmd {
        CtlCmd::Status => unreachable!("handled above"),
        CtlCmd::SocketPath | CtlCmd::DaemonRestart => unreachable!("handled above"),
        CtlCmd::Harnesses => ipc::Request::Harnesses,
        CtlCmd::Projects => ipc::Request::ListProjects,
        CtlCmd::Delete { project } => ipc::Request::DeleteProject { id: project_id(&project)? },
        CtlCmd::Chat { harness, text } => return run_chat(json, harness, text),
        CtlCmd::Threads { project } => ipc::Request::ListThreads { project: project_id(&project)? },
        CtlCmd::Messages { project } => ipc::Request::Messages { project: project_id(&project)? },
        CtlCmd::Policy { project, policy, command } => {
            let policy = match (policy.as_str(), command) {
                ("manual", None) => crate::config::FinishPolicy::Manual,
                ("merge-request", None) => crate::config::FinishPolicy::MergeRequest,
                ("local-check", Some(command)) => crate::config::FinishPolicy::LocalCheck { command },
                ("local-check", None) => bail!("local-check needs --command"),
                (p, Some(_)) if p != "local-check" => bail!("--command only goes with local-check"),
                (p, _) => bail!("unknown policy {p}: manual, local-check or merge-request"),
            };
            ipc::Request::SetFinishPolicy { project: project_id(&project)?, policy }
        }
        CtlCmd::Permissions { project, policy } => {
            let policy = match policy.as_str() {
                "auto" => crate::config::PermissionPolicy::Auto,
                "ask" => crate::config::PermissionPolicy::Ask,
                p => bail!("unknown permission policy {p}: auto or ask"),
            };
            ipc::Request::SetPermissionPolicy { project: project_id(&project)?, policy }
        }
        CtlCmd::Coordinator { project, harness, model } => {
            let model = model.filter(|m| !m.eq_ignore_ascii_case("default") && !m.trim().is_empty());
            ipc::Request::SetCoordinator { project: project_id(&project)?, harness, model }
        }
        CtlCmd::Model { project, model } => {
            let model = (!model.eq_ignore_ascii_case("default") && !model.trim().is_empty()).then_some(model);
            ipc::Request::SetCoordinatorModel { project: project_id(&project)?, model }
        }
        CtlCmd::Effort { project, effort } => {
            let effort = (!effort.eq_ignore_ascii_case("default") && !effort.trim().is_empty()).then_some(effort);
            ipc::Request::SetCoordinatorEffort { project: project_id(&project)?, effort }
        }
        CtlCmd::ThreadModel { project, number, model } => {
            let model = (!model.eq_ignore_ascii_case("default") && !model.trim().is_empty()).then_some(model);
            ipc::Request::SetThreadModel { thread: thread_id(project_id(&project)?, number)?, model }
        }
        CtlCmd::ThreadEffort { project, number, effort } => {
            let effort = (!effort.eq_ignore_ascii_case("default") && !effort.trim().is_empty()).then_some(effort);
            ipc::Request::SetThreadEffort { thread: thread_id(project_id(&project)?, number)?, effort }
        }
        CtlCmd::Handoff { project, number } => {
            ipc::Request::HandoffThread { thread: thread_id(project_id(&project)?, number)? }
        }
        CtlCmd::LeadMode { project, mode } => {
            let mode = match mode.as_str() {
                "toggle" => None,
                m => Some(
                    crate::config::LeadMode::parse(m)
                        .ok_or_else(|| anyhow::anyhow!("unknown lead mode {m}: active, delegate or toggle"))?,
                ),
            };
            ipc::Request::SetLeadMode { project: project_id(&project)?, mode }
        }
        CtlCmd::Archive { project, number } => {
            ipc::Request::ArchiveThread { id: thread_id(project_id(&project)?, number)? }
        }
        CtlCmd::Unarchive { project, number } => {
            ipc::Request::UnarchiveThread { id: thread_id(project_id(&project)?, number)? }
        }
        CtlCmd::ArchiveDone { project, stale } => {
            ipc::Request::ArchiveFinished { project: project_id(&project)?, include_stale: stale }
        }
        CtlCmd::DeleteThread { project, number, force } => {
            ipc::Request::DeleteThread { id: thread_id(project_id(&project)?, number)?, force }
        }
        CtlCmd::Stop { project, number } => ipc::Request::StopThread { id: thread_id(project_id(&project)?, number)? },
        CtlCmd::Interrupt { project, number } => {
            ipc::Request::InterruptThread { id: thread_id(project_id(&project)?, number)? }
        }
        CtlCmd::InterruptLead { project } => ipc::Request::InterruptLead { project: project_id(&project)? },
        CtlCmd::Switch { project, number, harness, model } => {
            if harness.is_none() && model.is_none() {
                bail!("give --harness and/or --model");
            }
            ipc::Request::SwitchThread { thread: thread_id(project_id(&project)?, number)?, harness, model }
        }
        CtlCmd::Inspect { project, number } => {
            ipc::Request::InspectThread { thread: thread_id(project_id(&project)?, number)? }
        }
        CtlCmd::Tasks { project } => ipc::Request::ListTasks { project: project_id(&project)? },
        CtlCmd::TaskAdd { project, title, detail, deps, assign } => {
            let pid = project_id(&project)?;
            let assignee = match assign {
                Some(n) => Some(thread_id(pid, n)?),
                None => None,
            };
            ipc::Request::AddTask { project: pid, title, detail, depends_on: deps, assignee }
        }
        CtlCmd::TaskSet { project, number, status, note } => {
            let status = crate::protocol::TaskStatus::parse(&status)
                .ok_or_else(|| anyhow::anyhow!("unknown status {status}: pending, in_progress, blocked, done"))?;
            ipc::Request::UpdateTask {
                project: project_id(&project)?,
                number,
                patch: crate::protocol::TaskPatch { status: Some(status), note, ..Default::default() },
            }
        }
        CtlCmd::TaskRm { project, number } => ipc::Request::DeleteTask { project: project_id(&project)?, number },
        CtlCmd::Mail { project } => ipc::Request::ListMail { project: project_id(&project)? },
        CtlCmd::MailSend { project, to, text } => ipc::Request::SendMail { project: project_id(&project)?, to, text },
        CtlCmd::Approve { project, number } => {
            ipc::Request::ApprovePlan { thread: thread_id(project_id(&project)?, number)? }
        }
        CtlCmd::Revise { project, number, feedback } => {
            ipc::Request::RevisePlan { thread: thread_id(project_id(&project)?, number)?, feedback }
        }
        CtlCmd::Pr { project, number } => ipc::Request::OpenPr { id: thread_id(project_id(&project)?, number)? },
        CtlCmd::Cleanup { project, number } => {
            ipc::Request::CleanupMerged { id: thread_id(project_id(&project)?, number)? }
        }
        CtlCmd::Resume { project, number } => {
            ipc::Request::ResumeThread { id: thread_id(project_id(&project)?, number)? }
        }
        CtlCmd::HandoffLead { project } => ipc::Request::HandoffLead { project: project_id(&project)? },
        CtlCmd::Usage { project } => ipc::Request::DiskUsage { project: project_id(&project)? },
        CtlCmd::PlanMode { project, number, mode } => {
            let on = match mode.as_str() {
                "on" => Some(true),
                "off" => Some(false),
                "toggle" => None,
                m => bail!("unknown plan mode {m}: on, off or toggle"),
            };
            ipc::Request::SetThreadPlanMode { thread: thread_id(project_id(&project)?, number)?, on }
        }
        CtlCmd::Gc { dry_run, prune_applied, strip_artifacts, project } => {
            let pid = match project {
                Some(p) => Some(project_id(&p)?),
                None => None,
            };
            ipc::Request::WorktreeGc { dry_run, prune_applied, strip_artifacts, project: pid }
        }
        CtlCmd::Send { project, text } => ipc::Request::SendToCoordinator { project: project_id(&project)?, text },
        CtlCmd::ThreadSend { project, number, text, now } => {
            ipc::Request::SendToThread { thread: thread_id(project_id(&project)?, number)?, text, now }
        }
        CtlCmd::ThreadMessages { project, number } => {
            let ipc::Response::ThreadView(v) =
                typed(ipc::request_sync(&ipc::Request::OpenThread { id: thread_id(project_id(&project)?, number)? })?)?
            else {
                bail!("unexpected reply from the daemon");
            };
            if json {
                println!("{}", serde_json::json!({ "messages": v.messages }));
            } else {
                for m in v.messages {
                    println!("[{}] {}", m.role.as_str(), m.body);
                }
            }
            return Ok(());
        }
    };
    let resp = ipc::request_sync(&req)?;
    if json {
        println!("{resp}");
        if let Some(error) = resp.get("error") {
            anyhow::bail!("{}", error.as_str().unwrap_or("daemon request failed"));
        }
        return Ok(());
    }
    match req {
        ipc::Request::Status => println!("swarmy daemon: running"),
        ipc::Request::Harnesses => {
            for h in resp["harnesses"].as_array().into_iter().flatten() {
                let id = h["id"].as_str().unwrap_or("?");
                if h["available"].as_bool() == Some(true) {
                    println!("{id:<10} available");
                } else {
                    println!("{id:<10} unavailable ({})", h["reason"].as_str().unwrap_or("unknown"));
                }
            }
        }
        ipc::Request::ListProjects => {
            if let Some(e) = resp.get("error") {
                bail!("{}", e.as_str().unwrap_or("error"));
            }
            if let ipc::Response::Projects(list) = serde_json::from_value(resp)? {
                for p in list {
                    println!(
                        "{:<28} {:>3} working {:>3} needs you  {}",
                        p.name,
                        p.working,
                        p.needs_you,
                        p.folder.display()
                    );
                }
            }
        }
        ipc::Request::ListThreads { .. } => {
            if let ipc::Response::Threads(list) = typed(resp)? {
                for t in list {
                    let model = t.model.map(|m| format!(" ({m})")).unwrap_or_default();
                    println!("#{:<4} {:<10} {:<10} {}{model}", t.number, t.status.as_str(), t.harness, t.title);
                }
            }
        }
        ipc::Request::Messages { project } => {
            if let ipc::Response::Messages(list) = typed(resp)? {
                // users see per-project thread numbers, never internal ids
                let numbers: std::collections::HashMap<i64, i64> =
                    match ipc::call(&ipc::Request::ListThreads { project })? {
                        ipc::Response::Threads(ts) => ts.into_iter().map(|t| (t.id, t.number)).collect(),
                        _ => Default::default(),
                    };
                for m in list {
                    let thread = m
                        .thread_id
                        .map(|t| numbers.get(&t).map_or_else(|| " #?".to_string(), |n| format!(" #{n}")))
                        .unwrap_or_default();
                    println!("[{}{thread}] {}", m.role.as_str(), m.body);
                }
            }
        }
        ipc::Request::HandoffThread { .. }
        | ipc::Request::DeleteProject { .. }
        | ipc::Request::SetLeadMode { .. }
        | ipc::Request::ArchiveThread { .. }
        | ipc::Request::ArchiveFinished { .. }
        | ipc::Request::DeleteThread { .. }
        | ipc::Request::SwitchThread { .. }
        | ipc::Request::ApprovePlan { .. }
        | ipc::Request::RevisePlan { .. }
        | ipc::Request::SetThreadPlanMode { .. }
        | ipc::Request::OpenPr { .. }
        | ipc::Request::CleanupMerged { .. }
        | ipc::Request::ResumeThread { .. }
        | ipc::Request::HandoffLead { .. } => {
            if let ipc::Response::Note(msg) = typed(resp)? {
                println!("{msg}");
            }
        }
        ipc::Request::WorktreeGc { .. } => {
            if let ipc::Response::GcReport(r) = typed(resp)? {
                let fmt = protocol::format_bytes;
                let verb = if r.dry_run { "Would free" } else { "Freed" };
                println!(
                    "{verb} {} ({} → {}; orphans: {}, applied: {}, artifacts stripped: {}, empty done: {})",
                    fmt(r.freed_bytes),
                    fmt(r.total_before_bytes),
                    fmt(r.total_after_bytes),
                    r.removed_orphans,
                    r.pruned_applied,
                    r.stripped_artifacts,
                    r.pruned_empty_done,
                );
                for a in &r.actions {
                    println!("  • {a}");
                }
                if r.kept_unapplied > 0 {
                    println!(
                        "Kept {} unapplied thread worktree(s) ({}) so Apply stays available.",
                        r.kept_unapplied,
                        fmt(r.kept_unapplied_bytes),
                    );
                }
            }
        }
        ipc::Request::SendToCoordinator { .. }
        | ipc::Request::SendToThread { .. }
        | ipc::Request::SetFinishPolicy { .. }
        | ipc::Request::SetPermissionPolicy { .. }
        | ipc::Request::SetCoordinator { .. }
        | ipc::Request::SetCoordinatorModel { .. }
        | ipc::Request::SetCoordinatorEffort { .. }
        | ipc::Request::SetThreadModel { .. }
        | ipc::Request::SetThreadEffort { .. } => {
            typed(resp)?;
            println!("sent");
        }
        ipc::Request::ListTasks { .. } => {
            if let ipc::Response::Tasks(list) = typed(resp)? {
                for t in list {
                    let who = t.assignee_label.map(|a| format!(" → {a}")).unwrap_or_default();
                    let wait = if t.waiting_on.is_empty() {
                        String::new()
                    } else {
                        format!(" (waits for {})", crate::protocol::fmt_nums(&t.waiting_on))
                    };
                    println!("T{:<3} {:<12} {}{who}{wait}", t.number, t.status.label(), t.title);
                }
            }
        }
        ipc::Request::AddTask { .. } | ipc::Request::UpdateTask { .. } => {
            if let ipc::Response::Task(t) = typed(resp)? {
                println!("T{} {} — {}", t.number, t.status.label(), t.title);
            }
        }
        ipc::Request::ListMail { .. } => {
            if let ipc::Response::Mail(list) = typed(resp)? {
                for m in list {
                    println!("{} → {}: {}", m.from_label, m.to_label, m.body);
                }
            }
        }
        ipc::Request::DiskUsage { .. } => {
            if let ipc::Response::DiskUsage { bytes, worktrees } = typed(resp)? {
                println!("{} in {worktrees} worktree(s)", protocol::format_bytes(bytes));
            }
        }
        ipc::Request::DeleteTask { .. } | ipc::Request::SendMail { .. } => {
            typed(resp)?;
            println!("ok");
        }
        ipc::Request::InspectThread { .. } => {
            if let ipc::Response::ToolResult(v) = typed(resp)? {
                println!("{}", serde_json::to_string_pretty(&v)?);
            }
        }
        ipc::Request::UnarchiveThread { .. }
        | ipc::Request::StopThread { .. }
        | ipc::Request::InterruptThread { .. }
        | ipc::Request::InterruptLead { .. } => {
            typed(resp)?;
            println!("ok");
        }
        _ => unreachable!(),
    }
    Ok(())
}

/// SIGTERM the running daemon and wait (up to 10 s) until it is gone.
fn stop_daemon() -> Result<()> {
    let Ok(pid) = std::fs::read_to_string(paths::pid_file()) else { return Ok(()) };
    let Ok(pid) = pid.trim().parse::<i32>() else { return Ok(()) };
    if unsafe { libc::kill(pid, libc::SIGTERM) } != 0 {
        return Ok(()); // not running
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if unsafe { libc::kill(pid, 0) } != 0 {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    bail!("the daemon (pid {pid}) did not stop within 10s")
}

/// The internal id of a project's thread #<number>.
fn thread_id(project: i64, number: i64) -> Result<i64> {
    let ipc::Response::Threads(list) = ipc::call(&ipc::Request::ListThreads { project })? else {
        bail!("unexpected reply from the daemon");
    };
    if let Some(t) = list.iter().find(|t| t.number == number) {
        return Ok(t.id);
    }
    // archived threads are hidden from the list but still addressable
    if let ipc::Response::Threads(archived) = ipc::call(&ipc::Request::ListArchivedThreads { project })? {
        if let Some(t) = archived.iter().find(|t| t.number == number) {
            return Ok(t.id);
        }
    }
    Err(anyhow::anyhow!("no thread #{number} in this project"))
}

fn typed(resp: serde_json::Value) -> Result<ipc::Response> {
    if let Some(e) = resp.get("error") {
        bail!("{}", e.as_str().unwrap_or("error"));
    }
    Ok(serde_json::from_value(resp)?)
}

/// A project id, or a project name (exact, then case-insensitive).
fn project_id(arg: &str) -> Result<i64> {
    if let Ok(id) = arg.parse() {
        return Ok(id);
    }
    let ipc::Response::Projects(list) = ipc::call(&ipc::Request::ListProjects)? else {
        bail!("unexpected reply from the daemon");
    };
    list.iter()
        .find(|p| p.name == arg)
        .or_else(|| list.iter().find(|p| p.name.eq_ignore_ascii_case(arg)))
        .map(|p| p.id)
        .ok_or_else(|| anyhow::anyhow!("no project named {arg}"))
}

/// Stream a chat: agent text to stdout as it arrives; exit non-zero on any error.
fn run_chat(json: bool, harness: String, text: String) -> Result<()> {
    use std::io::Write;
    let mut failure: Option<String> = None;
    let mut ended_with_newline = true;
    let mut out = std::io::stdout();
    ipc::request_stream(&ipc::Request::Chat { harness, text }, |line| {
        if json {
            writeln!(out, "{line}")?;
        }
        if let Some(e) = line.get("error").filter(|_| line.get("event").is_none()) {
            failure = Some(e.as_str().unwrap_or("error").to_string());
            return Ok(false);
        }
        let ev: ipc::Event = serde_json::from_value(line)?;
        match &ev {
            ipc::Event::AgentText { text } if !json => {
                write!(out, "{text}")?;
                out.flush()?;
                ended_with_newline = text.ends_with('\n');
            }
            ipc::Event::Error { message } => failure = Some(message.clone()),
            ipc::Event::Exited { error: Some(e) } => failure = Some(e.clone()),
            ipc::Event::Exited { error: None } if failure.is_none() => {
                failure = Some("agent exited before the turn ended".into())
            }
            _ => {}
        }
        Ok(!ev.is_terminal())
    })?;
    if !json && !ended_with_newline {
        writeln!(out)?;
    }
    match failure {
        Some(e) => bail!("{e}"),
        None => Ok(()),
    }
}

fn parse_env_pairs(pairs: &[String]) -> Result<std::collections::BTreeMap<String, String>> {
    let mut map = std::collections::BTreeMap::new();
    for raw in pairs {
        let Some((k, v)) = raw.split_once('=') else {
            bail!("invalid --env `{raw}`: expected KEY=VAL");
        };
        let k = k.trim();
        if k.is_empty() {
            bail!("invalid --env `{raw}`: empty key");
        }
        map.insert(k.to_string(), v.to_string());
    }
    Ok(map)
}

fn print_account(a: &accounts::AccountInfo) {
    let def = if a.default { " [default]" } else { "" };
    let det = a.detail.as_deref().map(|d| format!(" · {d}")).unwrap_or_default();
    println!("{:<18} {:<20} {:<12} {}{}{}", a.id, a.name, a.status.label(), a.home.display(), def, det);
}

fn run_account(json: bool, cmd: AccountCmd) -> Result<()> {
    ensure_daemon()?;
    match cmd {
        AccountCmd::List => {
            let ipc::Response::Accounts(list) = ipc::call(&ipc::Request::ListAccounts)? else {
                bail!("unexpected reply from the daemon");
            };
            if json {
                println!("{}", serde_json::json!({ "accounts": list }));
            } else if list.is_empty() {
                println!("No accounts configured yet. Add one with: swarmy account add <harness> <name>");
            } else {
                for a in &list {
                    print_account(a);
                }
            }
        }
        AccountCmd::Add { harness, name, id, color, model, default, no_login, envs } => {
            let env = parse_env_pairs(&envs)?;
            let ipc::Response::Account(mut info) =
                ipc::call(&ipc::Request::AddAccount { harness, label: name, id, color, model, default, env })?
            else {
                bail!("unexpected reply from the daemon");
            };
            if !no_login {
                let cfg = config::Config::load()?;
                if let (Some(base), Some(acct)) =
                    (cfg.base_harness(&info.harness), cfg.accounts.iter().find(|a| a.id == info.id))
                {
                    if !json {
                        println!("Signing in to {} (isolated home: {})…", info.name, info.home.display());
                    }
                    accounts::run_interactive_login(base, acct)?;
                    let _ = ipc::call(&ipc::Request::ReloadAccounts);
                    if let Ok(ipc::Response::Account(probed)) =
                        ipc::call(&ipc::Request::ProbeAccount { id: info.id.clone() })
                    {
                        info = probed;
                    }
                }
            }
            if json {
                println!("{}", serde_json::to_string(&info)?);
            } else {
                print_account(&info);
            }
        }
        AccountCmd::Login { id } => {
            let cfg = config::Config::load()?;
            let acct = cfg.accounts.iter().find(|a| a.id == id).ok_or_else(|| anyhow::anyhow!("no account `{id}`"))?;
            let base = cfg
                .base_harness(&acct.harness)
                .ok_or_else(|| anyhow::anyhow!("unknown base harness `{}`", acct.harness))?;
            if !json {
                println!("Signing in to {} (isolated home: {})…", acct.name, paths::account_dir(&acct.id).display());
            }
            accounts::run_interactive_login(base, acct)?;
            let _ = ipc::call(&ipc::Request::ReloadAccounts);
            let ipc::Response::Account(info) = ipc::call(&ipc::Request::ProbeAccount { id })? else {
                bail!("unexpected reply from the daemon");
            };
            if json {
                println!("{}", serde_json::to_string(&info)?);
            } else {
                print_account(&info);
            }
        }
        AccountCmd::Probe { id } => {
            let ipc::Response::Account(info) = ipc::call(&ipc::Request::ProbeAccount { id })? else {
                bail!("unexpected reply from the daemon");
            };
            if json {
                println!("{}", serde_json::to_string(&info)?);
            } else {
                print_account(&info);
            }
        }
        AccountCmd::Default { id } => {
            let ipc::Response::Account(info) = ipc::call(&ipc::Request::SetDefaultAccount { id, toggle: false })?
            else {
                bail!("unexpected reply from the daemon");
            };
            if json {
                println!("{}", serde_json::to_string(&info)?);
            } else {
                print_account(&info);
            }
        }
        AccountCmd::Remove { id, purge } => {
            ipc::call(&ipc::Request::RemoveAccount { id: id.clone(), purge })?;
            if json {
                println!("{}", serde_json::json!({ "removed": id, "purge": purge }));
            } else {
                println!("Removed account {id}.");
            }
        }
    }
    Ok(())
}

fn print_remote(r: &remote::RemoteInfo) {
    let mode = match &r.remote_path {
        Some(p) => format!("remote:{p}"),
        None => format!("sync:{}", r.remote_dir.as_deref().unwrap_or("~/swarm-workspaces")),
    };
    let det = r.detail.as_deref().map(|d| format!(" · {d}")).unwrap_or_default();
    println!("{:<22} {:<16} {:<12} {}{}", r.id, r.host, r.status.label(), mode, det);
}

fn run_remote(json: bool, cmd: RemoteCmd) -> Result<()> {
    if let RemoteCmd::Bootstrap { host } = cmd {
        let cwd = std::env::current_dir().ok();
        let msg = remote::bootstrap_remote_daemon(&host, cwd.as_deref())?;
        if json {
            println!("{}", serde_json::json!({ "host": host, "message": msg }));
        } else {
            println!("{msg}");
        }
        return Ok(());
    }
    ensure_daemon()?;
    match cmd {
        RemoteCmd::Bootstrap { .. } => unreachable!("handled above"),
        RemoteCmd::List => {
            let ipc::Response::Remotes(list) = ipc::call(&ipc::Request::ListRemotes)? else {
                bail!("unexpected reply from the daemon");
            };
            if json {
                println!("{}", serde_json::json!({ "remotes": list }));
            } else if list.is_empty() {
                println!("No remote harnesses configured yet. Add one with: swarmy remote add <host> <harness>");
            } else {
                for r in &list {
                    print_remote(r);
                }
            }
        }
        RemoteCmd::Add(args) => {
            let RemoteAddArgs {
                host,
                harness,
                id,
                name,
                protocol,
                command,
                remote_dir,
                remote_path,
                color,
                model,
                no_coordinator,
                no_probe,
            } = *args;
            let protocol = match protocol.as_deref() {
                Some("acp") => Some(config::Protocol::Acp),
                Some("codex") => Some(config::Protocol::Codex),
                Some("claude") => Some(config::Protocol::Claude),
                Some("opencode") => Some(config::Protocol::OpenCode),
                Some(other) => bail!("unknown protocol `{other}`: acp, codex, claude, or opencode"),
                None => None,
            };
            let command = command.map(|c| c.split_whitespace().map(str::to_string).collect());
            let ipc::Response::Remote(mut info) = ipc::call(&ipc::Request::AddRemote {
                host,
                harness,
                id,
                name,
                protocol,
                command,
                remote_dir,
                remote_path,
                color,
                model,
                coordinator: if no_coordinator { Some(false) } else { None },
            })?
            else {
                bail!("unexpected reply from the daemon");
            };
            if !no_probe {
                if let Ok(ipc::Response::Remote(probed)) = ipc::call(&ipc::Request::ProbeRemote { id: info.id.clone() })
                {
                    info = probed;
                }
            }
            if json {
                println!("{}", serde_json::to_string(&info)?);
            } else {
                print_remote(&info);
            }
        }
        RemoteCmd::Probe { id } => {
            let ipc::Response::Remote(info) = ipc::call(&ipc::Request::ProbeRemote { id })? else {
                bail!("unexpected reply from the daemon");
            };
            if json {
                println!("{}", serde_json::to_string(&info)?);
            } else {
                print_remote(&info);
            }
        }
        RemoteCmd::Remove { id } => {
            ipc::call(&ipc::Request::RemoveRemote { id: id.clone() })?;
            if json {
                println!("{}", serde_json::json!({ "removed": id }));
            } else {
                println!("Removed remote harness {id}.");
            }
        }
    }
    Ok(())
}

fn print_mods(st: &ipc::ModsState, project: Option<&str>) {
    let active_n = st.mods.iter().filter(|m| m.enabled).count();
    let scope = match (project, st.project_override) {
        (Some(p), true) => format!("project {p} (override)"),
        (Some(p), false) => format!("project {p} (inheriting global)"),
        (None, _) => "global".to_string(),
    };
    let mode = if active_n == 0 {
        "Normal mode (no mods active)".to_string()
    } else {
        format!("{active_n} mod{} active", if active_n == 1 { "" } else { "s" })
    };
    println!("Token-saver mods [{scope}] — {mode}");
    for m in &st.mods {
        let mark = if m.enabled { "✓" } else { " " };
        let avail = match &m.status {
            mods::ModStatus::Ready { via } => format!("ready ({via})"),
            mods::ModStatus::Missing { .. } => "missing".to_string(),
        };
        println!("  [{mark}] {:<14} {:<18} {:<16} {}", m.id, m.savings, avail, m.summary);
        if let mods::ModStatus::Missing { hint } = &m.status {
            println!("      install: {hint}");
        }
    }
}

fn run_mod(json: bool, cmd: ModCmd) -> Result<()> {
    ensure_daemon()?;
    match cmd {
        ModCmd::On { project, code_mcps } => {
            let pid = project.as_deref().map(project_id).transpose()?;
            let ipc::Response::Mods(st) = ipc::call_with_timeout(
                &ipc::Request::EnableTokenSaver { project: pid, include_code_mcps: code_mcps },
                std::time::Duration::from_secs(300),
            )?
            else {
                bail!("unexpected reply from the daemon");
            };
            if json {
                println!("{}", serde_json::to_string(&st)?);
            } else {
                print_mods(&st, project.as_deref());
            }
        }
        ModCmd::Off { project } => {
            let pid = project.as_deref().map(project_id).transpose()?;
            let ipc::Response::Mods(st) = ipc::call(&ipc::Request::SetMods { project: pid, mods: Some(Vec::new()) })?
            else {
                bail!("unexpected reply from the daemon");
            };
            if json {
                println!("{}", serde_json::to_string(&st)?);
            } else {
                print_mods(&st, project.as_deref());
            }
        }
        ModCmd::List { project } => {
            let pid = project.as_deref().map(project_id).transpose()?;
            let ipc::Response::Mods(st) = ipc::call(&ipc::Request::ListMods { project: pid })? else {
                bail!("unexpected reply from the daemon");
            };
            if json {
                println!("{}", serde_json::to_string(&st)?);
            } else {
                print_mods(&st, project.as_deref());
            }
        }
        ModCmd::Enable { project, ids } => {
            let pid = project.as_deref().map(project_id).transpose()?;
            let to_add = mods::parse_ids(&ids)?;
            let ipc::Response::Mods(cur) = ipc::call(&ipc::Request::ListMods { project: pid })? else {
                bail!("unexpected reply from the daemon");
            };
            let mut next: Vec<String> = cur.mods.iter().filter(|m| m.enabled).map(|m| m.id.clone()).collect();
            for m in to_add {
                let s = m.as_str().to_string();
                if !next.contains(&s) {
                    next.push(s);
                }
            }
            let ipc::Response::Mods(st) = ipc::call(&ipc::Request::SetMods { project: pid, mods: Some(next) })? else {
                bail!("unexpected reply from the daemon");
            };
            if json {
                println!("{}", serde_json::to_string(&st)?);
            } else {
                print_mods(&st, project.as_deref());
            }
        }
        ModCmd::Disable { project, ids } => {
            let pid = project.as_deref().map(project_id).transpose()?;
            let to_rm = mods::parse_ids(&ids)?;
            let ipc::Response::Mods(cur) = ipc::call(&ipc::Request::ListMods { project: pid })? else {
                bail!("unexpected reply from the daemon");
            };
            let next: Vec<String> = cur
                .mods
                .iter()
                .filter(|m| m.enabled && !to_rm.iter().any(|r| r.as_str() == m.id))
                .map(|m| m.id.clone())
                .collect();
            let ipc::Response::Mods(st) = ipc::call(&ipc::Request::SetMods { project: pid, mods: Some(next) })? else {
                bail!("unexpected reply from the daemon");
            };
            if json {
                println!("{}", serde_json::to_string(&st)?);
            } else {
                print_mods(&st, project.as_deref());
            }
        }
        ModCmd::Reset { project } => {
            let pid = project.as_deref().map(project_id).transpose()?;
            let mods_arg = if pid.is_some() { None } else { Some(Vec::new()) };
            let ipc::Response::Mods(st) = ipc::call(&ipc::Request::SetMods { project: pid, mods: mods_arg })? else {
                bail!("unexpected reply from the daemon");
            };
            if json {
                println!("{}", serde_json::to_string(&st)?);
            } else {
                print_mods(&st, project.as_deref());
            }
        }
        ModCmd::Install { id } => {
            let ipc::Response::Note(msg) =
                ipc::call_with_timeout(&ipc::Request::InstallMod { id }, std::time::Duration::from_secs(300))?
            else {
                bail!("unexpected reply from the daemon");
            };
            if json {
                println!("{}", serde_json::json!({ "installed": msg }));
            } else {
                println!("{msg}");
            }
        }
    }
    Ok(())
}

fn print_share_status(s: &share::ShareStatus) {
    if !s.active {
        println!("Not shared.");
        return;
    }
    let conn = if s.connected { "connected" } else { "connecting…" };
    let mode_lbl = match s.mode.as_str() {
        "direct" => "Direct (this laptop)",
        "relay" => "Always-on Relay",
        "joined" => "Joined teammate room",
        other => other,
    };
    println!("Mode:       {mode_lbl} ({conn})");
    println!("Handle:     @{}", s.handle);
    println!(
        "Visibility: {}",
        if s.share_activity {
            "Status, changed files, reports + live tool activity"
        } else {
            "Status, changed files & reports (secret-redacted)"
        }
    );
    println!("Invite:     {}", s.invite_link);
    if let Some(w) = &s.git_warning {
        println!("Warning:    {w}");
    }
    if let Some(e) = &s.last_error {
        println!("Last error: {e}");
    }
    let online: Vec<String> = s
        .peers
        .iter()
        .filter(|p| p.online)
        .map(|p| {
            let role = if p.is_self && p.is_host {
                " (you, host)"
            } else if p.is_self {
                " (you)"
            } else if p.is_host {
                " (host)"
            } else {
                ""
            };
            let git = match (&p.branch, &p.head_sha) {
                (Some(b), Some(h)) => format!(" · {b}@{h}"),
                _ => String::new(),
            };
            format!("@{}{role}{git}", p.handle)
        })
        .collect();
    if !online.is_empty() {
        println!("Online ({}): {}", online.len(), online.join(", "));
    }
}

fn run_share(json: bool, cmd: ShareCmd) -> Result<()> {
    ensure_daemon()?;
    let req = match cmd {
        ShareCmd::Start { project, direct, relay, host, handle, activity } => {
            let pid = project_id(&project)?;
            let (mode, endpoint) = if let Some(r) = relay {
                ("relay".to_string(), Some(r))
            } else if direct || host.is_some() {
                ("direct".to_string(), host)
            } else {
                (String::new(), None)
            };
            ipc::Request::ShareProject { project: pid, mode, endpoint, handle, share_activity: activity }
        }
        ShareCmd::Status { project } => ipc::Request::ShareStatus { project: project_id(&project)? },
        ShareCmd::Activity { project, state } => {
            let on = match state.trim().to_lowercase().as_str() {
                "on" | "true" | "1" => true,
                "off" | "false" | "0" => false,
                other => bail!("expected `on` or `off`, got `{other}`"),
            };
            ipc::Request::ShareSetActivity { project: project_id(&project)?, share_activity: on }
        }
        ShareCmd::Revoke { project } => ipc::Request::ShareRevoke { project: project_id(&project)? },
        ShareCmd::Stop { project } => ipc::Request::ShareStop { project: project_id(&project)? },
    };
    let ipc::Response::Share(s) = ipc::call(&req)? else {
        bail!("unexpected reply from the daemon");
    };
    if json {
        println!("{}", serde_json::to_string(&s)?);
    } else {
        print_share_status(&s);
    }
    Ok(())
}

fn run_join(
    json: bool,
    invite: String,
    handle: Option<String>,
    folder: Option<std::path::PathBuf>,
    project: Option<String>,
) -> Result<()> {
    ensure_daemon()?;
    let folder = match folder {
        Some(f) => f,
        None => std::env::current_dir().context("reading current directory")?,
    };
    let pid = project.as_deref().map(project_id).transpose()?;
    let ipc::Response::Joined { project_id, status } =
        ipc::call(&ipc::Request::JoinProject { folder, invite, handle, project: pid })?
    else {
        bail!("unexpected reply from the daemon");
    };
    if json {
        println!("{}", serde_json::json!({ "project_id": project_id, "status": status }));
    } else {
        println!("Joined shared project (local project id: {project_id}).");
        print_share_status(&status);
    }
    Ok(())
}

#[cfg(test)]
mod rotate_tests {
    #[test]
    fn rotates_and_keeps_n() {
        let d = std::env::temp_dir().join(format!("swarmy-rot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let log = d.join("daemon.log");
        for i in 0..5 {
            std::fs::write(&log, format!("gen{i}-0123456789")).unwrap();
            super::rotate_log(&log, 10, 3);
        }
        assert!(!log.exists());
        assert_eq!(std::fs::read_to_string(d.join("daemon.log.1")).unwrap(), "gen4-0123456789");
        assert_eq!(std::fs::read_to_string(d.join("daemon.log.3")).unwrap(), "gen2-0123456789");
        assert!(!d.join("daemon.log.4").exists());
        std::fs::write(&log, "small").unwrap();
        super::rotate_log(&log, 10, 3);
        assert!(log.exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
