mod accounts;
mod agent;
mod config;
mod daemon;
mod ipc;
mod paths;
mod shim;
mod store;
mod tui;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use std::os::unix::process::CommandExt;

#[derive(Parser)]
#[command(name = "swarm", about = "Coordinator + threads on agent harnesses")]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the TUI (default)
    Tui,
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
    /// Stop the daemon and start a fresh one (threads that were working wait for you)
    DaemonRestart,
    Harnesses,
    /// List projects, most recently active first
    Projects,
    /// A project's threads (project id or name)
    Threads { project: String },
    /// A project's chat, oldest first (project id or name)
    Messages { project: String },
    /// Send a message to a project's coordinator, as if typed in the project chat
    Send { project: String, text: String },
    /// Send a message to thread #<number> of a project, as if typed on its screen
    ThreadSend { project: String, number: i64, text: String },
    /// Thread #<number>'s own transcript, oldest first
    ThreadMessages { project: String, number: i64 },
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
    Permissions { project: String, policy: String },
    /// Change a project's coordinator harness (and optional --model)
    Coordinator {
        project: String,
        harness: String,
        #[arg(long)]
        model: Option<String>,
    },
    /// Change a project's coordinator model (pass `default` to reset)
    Model { project: String, model: String },
    /// Change thread #<number>'s model (pass `default` to reset)
    ThreadModel { project: String, number: i64, model: String },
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

fn main() {
    let cli = Cli::parse();
    let res = match cli.cmd.unwrap_or(Cmd::Tui) {
        Cmd::Tui => tui::run(),
        Cmd::McpShim { project, thread, socket } => shim::run(project, thread, socket),
        Cmd::Daemon => daemon::run(),
        Cmd::Ctl { json, cmd } => run_ctl(json, cmd),
        Cmd::Account { json, cmd } => run_account(json, cmd),
    };
    if let Err(e) = res {
        eprintln!("swarm: {e:#}");
        std::process::exit(1);
    }
}

pub(crate) fn daemon_alive() -> bool {
    std::os::unix::net::UnixStream::connect(paths::socket()).is_ok()
}

fn spawn_daemon() -> Result<()> {
    std::fs::create_dir_all(paths::data_dir())?;
    let log = std::fs::OpenOptions::new().create(true).append(true).open(paths::log_file())?;
    let mut c = std::process::Command::new(std::env::current_exe()?);
    c.arg("daemon")
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    c.spawn().context("spawning daemon")?;
    Ok(())
}

pub(crate) fn ensure_daemon() -> Result<()> {
    if daemon_alive() {
        return Ok(());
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
    if matches!(cmd, CtlCmd::DaemonRestart) {
        stop_daemon()?;
        ensure_daemon()?;
        println!("{}", if json { r#"{"running":true}"# } else { "swarm daemon: restarted" });
        return Ok(());
    }
    ensure_daemon()?;
    let req = match cmd {
        CtlCmd::Status => ipc::Request::Status,
        CtlCmd::DaemonRestart => unreachable!("handled above"),
        CtlCmd::Harnesses => ipc::Request::Harnesses,
        CtlCmd::Projects => ipc::Request::ListProjects,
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
        CtlCmd::ThreadModel { project, number, model } => {
            let model = (!model.eq_ignore_ascii_case("default") && !model.trim().is_empty()).then_some(model);
            ipc::Request::SetThreadModel { thread: thread_id(project_id(&project)?, number)?, model }
        }
        CtlCmd::Send { project, text } => ipc::Request::SendToCoordinator { project: project_id(&project)?, text },
        CtlCmd::ThreadSend { project, number, text } => {
            ipc::Request::SendToThread { thread: thread_id(project_id(&project)?, number)?, text }
        }
        CtlCmd::ThreadMessages { project, number } => {
            let ipc::Response::ThreadView(v) = typed(ipc::request_sync(&ipc::Request::OpenThread {
                id: thread_id(project_id(&project)?, number)?,
            })?)?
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
        return Ok(());
    }
    match req {
        ipc::Request::Status => println!("swarm daemon: running"),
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
                    println!("{:<28} {:>3} working {:>3} needs you  {}", p.name, p.working, p.needs_you, p.folder.display());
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
        ipc::Request::SendToCoordinator { .. }
        | ipc::Request::SendToThread { .. }
        | ipc::Request::SetFinishPolicy { .. }
        | ipc::Request::SetPermissionPolicy { .. }
        | ipc::Request::SetCoordinator { .. }
        | ipc::Request::SetCoordinatorModel { .. }
        | ipc::Request::SetThreadModel { .. } => {
            typed(resp)?;
            println!("sent");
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
    list.iter()
        .find(|t| t.number == number)
        .map(|t| t.id)
        .ok_or_else(|| anyhow::anyhow!("no thread #{number} in this project"))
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
    println!(
        "{:<18} {:<20} {:<12} {}{}{}",
        a.id,
        a.name,
        a.status.label(),
        a.home.display(),
        def,
        det
    );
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
                println!("No accounts configured yet. Add one with: swarm account add <harness> <name>");
            } else {
                for a in &list {
                    print_account(a);
                }
            }
        }
        AccountCmd::Add { harness, name, id, color, model, default, no_login, envs } => {
            let env = parse_env_pairs(&envs)?;
            let ipc::Response::Account(mut info) = ipc::call(&ipc::Request::AddAccount {
                harness,
                label: name,
                id,
                color,
                model,
                default,
                env,
            })?
            else {
                bail!("unexpected reply from the daemon");
            };
            if !no_login {
                let cfg = config::Config::load()?;
                if let (Some(base), Some(acct)) = (
                    cfg.base_harness(&info.harness),
                    cfg.accounts.iter().find(|a| a.id == info.id),
                ) {
                    if !json {
                        println!(
                            "Signing in to {} (isolated home: {})…",
                            info.name,
                            info.home.display()
                        );
                    }
                    accounts::run_interactive_login(base, acct)?;
                    let _ = ipc::call(&ipc::Request::ReloadAccounts);
                    if let Ok(ipc::Response::Account(probed)) = ipc::call(&ipc::Request::ProbeAccount { id: info.id.clone() }) {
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
            let acct = cfg
                .accounts
                .iter()
                .find(|a| a.id == id)
                .ok_or_else(|| anyhow::anyhow!("no account `{id}`"))?;
            let base = cfg
                .base_harness(&acct.harness)
                .ok_or_else(|| anyhow::anyhow!("unknown base harness `{}`", acct.harness))?;
            if !json {
                println!(
                    "Signing in to {} (isolated home: {})…",
                    acct.name,
                    paths::account_dir(&acct.id).display()
                );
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
            let ipc::Response::Account(info) = ipc::call(&ipc::Request::SetDefaultAccount { id, toggle: false })? else {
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
