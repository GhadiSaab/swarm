//! One-time move of the pre-0.2 `swarm` folders to `swarmy`.
//!
//! Each old folder is renamed and replaced by a symlink to the new one, so absolute paths
//! stored before the rename (thread workdirs, git worktree links, agent sessions keyed by cwd)
//! keep resolving. A legacy daemon is stopped first; with threads still working, nothing moves.

use crate::paths;
use anyhow::{bail, Context, Result};
use std::path::Path;
use std::time::{Duration, Instant};

pub fn run() -> Result<()> {
    if std::env::var_os("SWARM_SOCKET").is_some() {
        return Ok(()); // a remote daemon's client: nothing local to move
    }
    let pairs = [(paths::legacy_config_dir(), paths::config_dir()), (paths::legacy_data_dir(), paths::data_dir())];
    let pending: Vec<_> = pairs.iter().filter(|(old, new)| is_real_dir(old) && !new.exists()).collect();
    if pending.is_empty() {
        return Ok(());
    }
    stop_legacy_daemon()?;
    for (old, new) in pending {
        if let Some(parent) = new.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::rename(old, new).with_context(|| format!("moving {} to {}", old.display(), new.display()))?;
        std::os::unix::fs::symlink(new, old)
            .with_context(|| format!("linking {} -> {}", old.display(), new.display()))?;
        eprintln!("swarmy: moved {} to {} (old path kept as a link)", old.display(), new.display());
    }
    Ok(())
}

fn is_real_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).map(|m| m.is_dir()).unwrap_or(false)
}

fn legacy_alive() -> bool {
    std::os::unix::net::UnixStream::connect(paths::legacy_socket()).is_ok()
}

fn stop_legacy_daemon() -> Result<()> {
    if !legacy_alive() {
        return Ok(());
    }
    let working = rusqlite::Connection::open_with_flags(
        paths::legacy_data_dir().join("swarm.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .ok()
    .and_then(|c| c.query_row("SELECT count(*) FROM threads WHERE status = 'working'", [], |r| r.get::<_, i64>(0)).ok())
    .unwrap_or(0);
    if working > 0 {
        bail!(
            "swarmy 0.2 moves its data from ~/.local/share/swarm to ~/.local/share/swarmy, but the old daemon \
             still has {working} thread(s) working. Let them finish (or stop them with the old binary), then run \
             swarmy again."
        );
    }
    let pid = std::fs::read_to_string(paths::legacy_pid_file()).unwrap_or_default();
    let pid = pid.trim();
    if pid.parse::<u32>().is_err() {
        bail!("an old swarm daemon is running but has no pid file; stop it (`pkill -f 'swarm daemon'`) and retry");
    }
    let _ = std::process::Command::new("kill").args(["-TERM", pid]).status();
    let deadline = Instant::now() + Duration::from_secs(10);
    while legacy_alive() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    if legacy_alive() {
        bail!("the old swarm daemon (pid {pid}) did not stop within 10s; stop it and retry");
    }
    eprintln!("swarmy: stopped the old swarm daemon (pid {pid}) to move its data");
    Ok(())
}
