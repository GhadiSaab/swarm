//! Embeds a build id so the CLI/TUI can detect a stale daemon left over from an older build.
//! No `rerun-if-changed` lines: cargo reruns this whenever any package file changes, so every
//! rebuild gets a fresh id.
fn main() {
    let sha = std::process::Command::new("git")
        .args(["rev-parse", "--short=10", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "nogit".into());
    let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    println!("cargo:rustc-env=SWARMY_BUILD_ID={sha}.{ts}");
}
