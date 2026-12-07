# Swarmy

**One terminal for all your coding agents.**

Run **Claude Code**, **Codex**, **GitHub Copilot CLI**, **OpenCode**, **Antigravity**, and other ACP agents in parallel inside one native Rust TUI. A tech-lead coordinator delegates tasks into isolated Git worktrees, streams live diffs and progress, and lets you share live agent visibility with teammates over E2EE — using the agent subscriptions you already pay for.

<p align="center">
  <img src="docs/media/walkthrough.gif" alt="Swarmy terminal walkthrough: tech-lead coordinator delegating parallel worktree threads" width="860">
</p>

## Why Swarmy?

- **Bring your existing CLIs** — Mix Claude Code, Codex, Copilot, and ACP agents in the same repo with zero extra API billing or wrapper lock-in.
- **Isolated Git worktrees by default** — Every editing thread works in its own worktree and branch. Review diffs before clicking **Apply**, or ship directly via `open_pr` (including rebasing and `--force-with-lease` updating existing GitHub PRs and GitLab MRs).
- **Real-time control** — Steer running turns mid-flight, press **`Ctrl+S`** (or `Ctrl+Enter`) inside a thread to interrupt the current step and jump ahead of the queue, or press **`Shift+↑/↓`** to cycle between the lead and active teammates.
- **Persistent background daemon** — Close your terminal and come back later; your threads keep running in the background.
- **E2EE teammate visibility** — Share a project room with teammates to see what their agents are editing and catch overlapping file changes before merge conflicts happen.

<p align="center">
  <img src="docs/media/project.png" alt="Swarmy project view with the lead conversation and parallel task cards" width="860">
</p>

## Install

Requires **Git** and at least one signed-in agent CLI (Claude Code, Codex, or GitHub Copilot CLI can serve as the project lead; Antigravity, OpenCode, and other ACP agents work as threads).

### Quick install (Linux & macOS)

```sh
curl -fsSL https://raw.githubusercontent.com/GhadiSaab/swarm/main/install.sh | sh
```

The installer detects your OS/CPU, verifies `SHA256SUMS` from [GitHub Releases](https://github.com/GhadiSaab/swarm/releases/latest), and installs `swarmy` into `~/.local/bin` (override with `SWARMY_INSTALL_DIR`).

### Arch Linux

Download the `x86_64` `.pkg.tar.zst` archive from [GitHub Releases](https://github.com/GhadiSaab/swarm/releases/latest) and install with Pacman:

```sh
sudo pacman -U ./swarmy-*-1-x86_64.pkg.tar.zst
swarmy --version
```

<details>
<summary>Manual archive download or build from source</summary>

Prebuilt archives on [GitHub Releases](https://github.com/GhadiSaab/swarm/releases/latest):

| Platform | `uname -m` | Archive |
| --- | --- | --- |
| Linux (static musl) | `x86_64` | `swarmy-v…-linux-x86_64.tar.gz` |
| Linux (static musl) | `aarch64` | `swarmy-v…-linux-aarch64.tar.gz` |
| Linux (static musl) | `armv7l` | `swarmy-v…-linux-armv7.tar.gz` |
| macOS | `arm64` | `swarmy-v…-macos-arm64.tar.gz` |
| macOS | `x86_64` | `swarmy-v…-macos-x86_64.tar.gz` |

Build from source with Rust:

```sh
cargo install --locked --git https://github.com/GhadiSaab/swarm --bin swarmy
```

</details>

## Quick Start

1. Open any Git repository in your terminal and run `swarmy`. The first-run wizard detects your installed agent CLIs and lets you pick a lead and permission mode.
2. Describe a multi-part task at the Home prompt, e.g.:
   > *"Start one thread with Claude to add argument parser tests and another with Codex to fix the CLI help text. Keep their changes separate."*
3. Watch threads run in parallel, inspect diffs, steer or preempt with **`Ctrl+S`**, then click **Apply** or **PR** when ready.

### Essential Shortcuts

| Shortcut | Action |
| --- | --- |
| `Ctrl+K` | Command palette (jump between projects, threads, models, mods, sharing) |
| `Ctrl+T` | Shared project task board & team mailbox |
| `Ctrl+S` / `Ctrl+Enter` | Inside a thread: send now (interrupt active step & skip queue) |
| `Shift+Tab` | Toggle Active Lead / Delegate mode (or Plan mode inside a thread) |
| `Shift+↑` / `Shift+↓` | Cycle between the lead and active teammate threads |
| `Esc` | Interrupt a running turn (press again to go back) |

## Invite a Teammate (E2EE)

Open the same repository on both machines, press **`Ctrl+K` → Share project**, and send the invite link (`swarm://…#…` or `swarm+wss://…#…`). Each developer runs their own local, signed-in agents; shared thread summaries and file-overlap warnings are end-to-end encrypted (`ChaCha20-Poly1305`).

See the [relay instructions](docs/user-guide.md#project-sharing-e2ee) for sharing across different networks.

## Documentation & Community

- [User Guide](docs/user-guide.md) — permissions, Token Saver mode, multi-account failover, SSH remotes, and `swarmy ctl` CLI reference.
- [Contributing](CONTRIBUTING.md) — bug reports, architecture overview, and how to run the test suite.
- [MIT License](LICENSE).
