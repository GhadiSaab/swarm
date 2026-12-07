use std::path::PathBuf;

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn home() -> PathBuf {
    env_dir("HOME").unwrap_or_else(|| PathBuf::from("/"))
}

/// Folder name under the XDG dirs. Releases before 0.2 used [`LEGACY_NAME`].
pub const NAME: &str = "swarmy";
pub const LEGACY_NAME: &str = "swarm";

fn data_home() -> PathBuf {
    env_dir("XDG_DATA_HOME").unwrap_or_else(|| home().join(".local/share"))
}

fn config_home() -> PathBuf {
    env_dir("XDG_CONFIG_HOME").unwrap_or_else(|| home().join(".config"))
}

pub fn data_dir() -> PathBuf {
    data_home().join(NAME)
}

pub fn config_dir() -> PathBuf {
    config_home().join(NAME)
}

pub fn config_file() -> PathBuf {
    config_dir().join("config.toml")
}

pub fn legacy_data_dir() -> PathBuf {
    data_home().join(LEGACY_NAME)
}

pub fn legacy_config_dir() -> PathBuf {
    config_home().join(LEGACY_NAME)
}

/// The pre-0.2 daemon's socket and pid file.
pub fn legacy_socket() -> PathBuf {
    runtime_dir().with_file_name(LEGACY_NAME).join("swarm.sock")
}

pub fn legacy_pid_file() -> PathBuf {
    runtime_dir().with_file_name(LEGACY_NAME).join("swarm.pid")
}

pub fn runtime_dir() -> PathBuf {
    env_dir("XDG_RUNTIME_DIR")
        .unwrap_or_else(|| PathBuf::from(format!("/tmp/swarm-{}", unsafe { libc::getuid() })))
        .join(NAME)
}

pub fn socket() -> PathBuf {
    if let Some(p) = env_dir("SWARM_SOCKET") {
        return p;
    }
    runtime_dir().join("swarm.sock")
}

pub fn pid_file() -> PathBuf {
    runtime_dir().join("swarm.pid")
}

pub fn db() -> PathBuf {
    data_dir().join("swarm.db")
}

pub fn log_file() -> PathBuf {
    data_dir().join("daemon.log")
}

#[allow(dead_code)]
pub fn project_dir(id: &str) -> PathBuf {
    data_dir().join("projects").join(id)
}

pub fn worktrees_dir() -> PathBuf {
    data_dir().join("worktrees")
}

/// Runtime-managed accounts registry (`$XDG_DATA_HOME/swarmy/accounts.toml`).
pub fn accounts_file() -> PathBuf {
    data_dir().join("accounts.toml")
}

/// Runtime-managed token-saver mods registry (`$XDG_DATA_HOME/swarmy/mods.toml`).
pub fn mods_file() -> PathBuf {
    data_dir().join("mods.toml")
}

/// Root folder for isolated per-account vendor config/auth homes.
pub fn accounts_dir() -> PathBuf {
    data_dir().join("accounts")
}

/// Isolated config/auth home for one account id.
pub fn account_dir(id: &str) -> PathBuf {
    accounts_dir().join(id)
}

/// Runtime-managed remote harnesses registry (`$XDG_DATA_HOME/swarmy/remotes.toml`).
pub fn remotes_file() -> PathBuf {
    data_dir().join("remotes.toml")
}

/// Directory holding SSH ControlMaster sockets and remote daemon tunnel sockets.
pub fn ssh_dir() -> PathBuf {
    runtime_dir().join("ssh")
}
