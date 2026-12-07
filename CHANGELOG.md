# Changelog

All notable user-facing changes. Format: [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## Versioning policy

Swarmy follows [Semantic Versioning](https://semver.org/). While the version is `0.x`:

- **Minor** (`0.2.0`): new features, or any breaking change to the CLI, config file
  (`config.toml`), daemon socket protocol, or database schema. Database migrations are
  automatic and back up the old file first (`swarm.db.v<N>.bak`).
- **Patch** (`0.1.1`): bug fixes and security fixes only.

A newer database is never opened by an older build. The CLI/TUI restarts a daemon from a
different build automatically when no threads are working.

Release steps: update this file, bump `version` in `Cargo.toml`, tag `vX.Y.Z`, push the tag.
The release workflow verifies, builds, attests and publishes.

## [Unreleased]

## [0.2.1] - 2026-12-07

### Fixed
- Release builds for macOS (the retired `macos-14` runner image broke the 0.2.0 build, so 0.2.0 was never published). Includes everything listed under 0.2.0.

## [0.2.0] - 2026-12-07

### Added
- Native OpenCode driver (stdio) and live sidebar activity; the Ctrl+G habitat was removed.
- `swarmy doctor`: checks each agent CLI (installed, version, live ACP handshake), daemon
  build, required tools and log size. `--json` for scripts.
- `swarmy completions <shell>` and `swarmy man`.
- The daemon reports its build; a stale daemon from an older build is restarted
  automatically when idle, otherwise a warning is shown (`SWARMY_KEEP_STALE_DAEMON=1` opts out).
- Release builds carry Sigstore build-provenance attestations; the installer verifies them
  when `gh` is available and points out leftover `swarm` binaries from before the rename.

### Changed
- Swarm drops flags it appends to an agent CLI when that CLI's `--help` no longer lists them,
  instead of failing to start the agent.
- `daemon.log` rotates at 10 MB (3 kept). Panics are logged with a backtrace.
- The database is backed up before schema migrations.

### Fixed
- Antigravity threads with an effort level died at startup (`agy acp` has no `--effort`).
  Effort now goes through ACP `thought_level`; `max` is no longer offered for agy.
- A panic while holding a lock no longer cascades through every later use of that lock.

### Security
- Read-only and lead policies no longer accept commands that write files or run programs:
  `git diff/log --output`, `git grep -O`, `--ext-diff`, `rg --pre`, `fd -x/--exec`,
  `tree -o`, `ag --pager`, `file -C`, `date -s`.
- The runtime directory is created `0700` and refused if owned by another user; the daemon
  socket is `0600`. Room keys are redacted from debug output.

## [0.1.0]

First public release: daemon + TUI, coordinators and threads across Claude, Codex, Copilot,
Antigravity and OpenCode, git-worktree isolation, finish policies, project sharing.
