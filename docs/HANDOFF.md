# swarm — Engineering Handoff

This document captures what has been built, how the codebase is structured, key architectural rulings, testing conventions, known minor debt, and open product decisions so another engineer or AI coding harness can pick up cleanly.

---

## 1. Current Status

- **Codebase:** ~8,200 lines of Rust (edition 2021, stable toolchain).
- **Milestones complete:** M0 (ACP probe spike) through M6 (visual polish, resize, first-run, real-agent walkthrough), plus a full final review pass (3 critical + 4 important safety fixes) and a post-review worktree fix (`d69fa04`).
- **GitHub:** Published as a clean-history private repository (`https://github.com/GhadiSaab/swarm`) with README, screenshots (`docs/media/`), recorded walkthrough GIF, MIT license, and `CONTRIBUTING.md`.
- **Tests:** 18 automated E2E scenarios (`tests/e2e/m*.sh`, `tests/e2e/final_*.sh`) using a scripted fake ACP agent, plus real-agent tests (`m3_coordinators.sh`, `walkthrough.sh`, and the real part of `m3_threads.sh`) and Rust unit tests (`cargo test`).

---

## 2. Architecture Overview

```text
  TUI (ratatui) / `swarm ctl`
        │
        │  NDJSON over Unix socket ($XDG_RUNTIME_DIR/swarm/swarm.sock)
        ▼
  swarm daemon (single-instance via flock on swarm.lock, SQLite WAL at $XDG_DATA_HOME/swarm/swarm.db)
        ├── Coordinators (one long-lived AgentHandle per active project)
        │     ├── Runs in $XDG_DATA_HOME/swarm/projects/<id>/coordinator/ (never inside user's repo)
        │     ├── Permission policy: Permissions::Coordinator (read-only + swarm MCP tools only)
        │     └── Attached stdio MCP server: `swarm mcp-shim --project <id> --socket <sock>`
        │           └── Relays 8 swarm tools back to daemon via `Request::Tool`
        └── Threads (one AgentHandle + FIFO inbox per active thread)
              ├── Workdir kinds:
              │     • `git`    — git worktree on branch `swarm/<project>/<thread>`
              │     • `copy`   — plain copy (non-git folders or folders untracked by enclosing repo)
              │     • `direct` — user's project folder (only when `readonly = true`, with read-only mode + coordinator permission rules)
              └── Finish policies: `manual` (Apply button + conflict rebase), `local-check`, `merge-request` (gh/glab)
```

### Module Map (`src/`)

| File | LOC | Responsibility |
|---|---:|---|
| `src/main.rs` | 339 | CLI entrypoint (`swarm`, `swarm daemon`, `swarm ctl ...`, `swarm mcp-shim`), daemon auto-spawn & restart. |
| `src/paths.rs` | 48 | XDG paths (`config_file`, `data_dir`, `runtime_dir`, `socket`, `pid_file`, `db`, `log_file`, `worktrees_dir`). |
| `src/config.rs` | 173 | TOML config loader with deep-merge over `assets/config.default.toml` (`harnesses` merged by `id`), first-run commented starter writer. |
| `src/store.rs` | 388 | SQLite WAL store, schema v6 migrations (`projects`, `threads`, `messages` with `scope = 'chat' \| 'thread'`). |
| `src/ipc.rs` | 278 | NDJSON Unix-socket protocol (`Request`, `Response`, `Event`), sync and streaming client helpers. |
| `src/shim.rs` | 153 | `swarm mcp-shim`: `rmcp` stdio MCP server exposing the 8 coordinator tools (`start_thread`, `message_thread`, `list_threads`, `read_thread`, `stop_thread`, `update_memory`, `rename_project`, `mark_needs_you`). |
| `src/agent/` | ~1,900 | Multi-protocol agent transport (`mod.rs` facade + `acp.rs`, native `codex.rs` for `codex app-server`, native `claude.rs` for `claude` `stream-json`). Live model discovery, structured permission enforcement (`Allow`, `Deny`, `Coordinator`, `Ask`), idle timeout, session open/resume/cancel, process-group shutdown. |
| `src/daemon/mod.rs` | 416 | Single-instance `flock` daemon loop, Unix socket server, event broadcast bus, watcher tracking (away mode), idle agent reaper (15 min). |
| `src/daemon/projects.rs` | 165 | Project CRUD, provisional slug naming, finish/permission policy updates, unread result counter (`seen_message_id`). |
| `src/daemon/coordinator.rs` | 743 | Coordinator prompt construction, project memory (`memory.md`), FIFO turn queue, report batching, streaming reply persistence (150 ms flush), away-mode prompt instructions. |
| `src/daemon/threads.rs` | 948 | Thread lifecycle, per-project thread numbering (`#1`, `#2`, …), FIFO inbox, streaming transcript segments, permission waiting/answering, Apply / auto-finish orchestration, crash recovery (`mark_interrupted`). |
| `src/daemon/tools.rs` | 108 | Dispatcher for the 8 coordinator MCP tools (`Request::Tool`). |
| `src/daemon/worktree.rs` | 444 | `git` worktree / `copy` / `direct` workspace setup, diff computation, safe Apply (refuses home/data-dir recursion, skips `.git` on copies, refuses dirty conflicting user files or in-progress merges). |
| `src/daemon/finish.rs` | 163 | `local-check` command runner and `merge-request` (`gh`/`glab`) flow with up to `ci_fix_attempts` (default 2) automated fix rounds. |
| `src/tui/` | 2,840 | `ratatui` TUI: `mod.rs` (app loop, IPC client, reconnect), `home.rs` (constellation home screen), `project.rs` (chat + thread cards + coordinator dropdown + narrow chip row), `thread.rs` (thread transcript + steering + permission buttons + Apply), `widgets.rs` (markdown-lite, scroll, mouse hitboxes), `theme.rs`. |

---

## 3. Key Architectural & Safety Rulings

These decisions were verified with tests and should not be regressed:

1. **Coordinator isolation:** Coordinators run in `$XDG_DATA_HOME/swarm/projects/<id>/coordinator/` and read the user's repo by absolute path. Do *not* rely solely on ACP read-only mode for coordinators — Codex's read-only mode cancels MCP tool calls.
2. **Strict coordinator permissions:** `coordinator_allows()` in `src/acp/mod.rs` permits read/search/think/fetch and exact MCP-qualified swarm tool names (`mcp__swarm__*`, `mcp_swarm_*`, `swarm-*`, `swarm_*`, `Run mcp_swarm_*`). Edits, deletes, moves, and arbitrary shell commands are always rejected.
3. **OpenCode coordinator flag:** `opencode` defaults to `coordinator = false` because it reaches MCP tools via a code-execution tool (`execute`), which coordinator permissions must deny.
4. **Never overwrite user work:** Apply checks for in-progress git merges/rebases (never aborts the user's own merge) and refuses to overwrite conflicting unsaved edits in the project folder. Folders untracked by an enclosing git repo get a plain copy rather than a worktree. Home/parent directories containing `data_dir` are refused.
5. **No AI attribution:** Thread preambles, commits, and PR bodies must never include `Co-authored-by` trailers or AI tool mentions.
6. **Turn idle timeout:** Idle timeout (`300s` default) pauses while a permission request is awaiting the user *or* while a tool call (e.g., long build/test) is open.
7. **Per-harness ACP quirks (currently in `src/acp/mod.rs`):**
   - **Claude (`claude-code-acp`):** Unsets `ANTHROPIC_API_KEY` (use subscription login), resolves real `CLAUDE_CODE_EXECUTABLE` symlink, sets model via `session/set_model` with `<cwd>/.claude/settings.json` fallback only inside swarm's data dir.
   - **Codex (`codex-acp`):** Model set via launch args `-c model="<m>"`.
   - **Copilot (`copilot --acp`):** Model set via launch arg `--model <m>`.
   - **Antigravity (`agy acp`) & OpenCode (`opencode acp`):** Model set via `session/set_config_option` (`configId: "model"`).

---

## 4. Development & Testing Workflow

### Build & Run
```sh
cargo build
cargo test
cargo install --path .        # installs `swarm` to ~/.cargo/bin
```

### E2E Test Suite
All E2E tests isolate state in temporary XDG directories and drive the real daemon + TUI in `tmux`:

```sh
# Full free fake-agent suite (18 scenarios):
for t in tests/e2e/m*.sh tests/e2e/final_*.sh; do bash "$t" || break; done

# Real-agent tests (uses live accounts/tokens; pass env file via SWARM_E2E_ENV if needed):
bash tests/e2e/m3_coordinators.sh
bash tests/e2e/walkthrough.sh
```

### Conventions
- Add or extend an E2E scenario in `tests/e2e/` that fails before your fix and passes after.
- Run `cargo fmt` and `cargo clippy` before committing.
- Commit messages: plain `feat: ...`, `fix: ...`, `docs: ...` — no AI attribution trailers.
- UI copy: plain human words, max 3 key hints per screen, mouse support for all clickable controls.
- Regenerate README screenshots with `scripts/demo-screens.sh`.

---

## 5. Open Decisions & Next Steps

### Product Decisions & Known UX Gaps
1. **Project naming:** "swarm" collides with Docker Swarm / OpenAI Swarm; easy to rename while private.
2. **In-app model switching & Home coordinator picker:** *Implemented* (`m7_home_picker_models.sh`): Home top-right coordinator + model pickers (`Tab` or click), Project header model picker (config + live-discovered + inline custom model), `+ New thread` model selector, Thread header model picker (`on <Harness> ▾`), and `swarm ctl coordinator|model|thread-model`.
3. **Direct thread steering visibility:** When the user messages a thread directly on the thread screen, the coordinator isn't informed, so later summaries can describe the user's own follow-up as "beyond what you asked". Fix idea: attach a one-line `"the user told thread #N: ..."` note when delivering the next report.
4. **Live merge-request verification:** `merge-request` has only been tested against a local bare remote + `tests/e2e/stub-gh` (`glab` path is untested live). Needs a throwaway GitHub/GitLab repo.
5. **GPG-signed commits:** Users with `commit.gpgsign = true` may hit pinentry prompts when the daemon runs `git commit`/`git merge` during Apply.
6. **Harness transport evolution (ACP vs. Native Bidirectional JSON/RPC):** *Implemented* (`src/agent/`): `codex` defaults to native `codex app-server --listen stdio://` (`protocol = "codex"`) and `claude` defaults to native `claude` `stream-json` (`protocol = "claude"`), with zero Node.js/npm adapters required and automatic ACP fallback if a user config overrides `command` to `*-acp`. `copilot`, `agy`, `opencode`, and any custom harness stay on first-party ACP (`protocol = "acp"`). See [`docs/analysis-native-rpc-vs-acp.md`](analysis-native-rpc-vs-acp.md) and [`docs/spike-results-native.md`](spike-results-native.md).

### Known Minor Tech Debt (from milestone & final reviews)
- `git status --porcelain` without `-z`/`-uall` (filename quoting edge cases) and copy-manifest uses `DefaultHasher` (not guaranteed stable across Rust versions).
- Blocking `git`/copy operations run on tokio runtime threads in some paths instead of `spawn_blocking`.
- `gh pr checks --watch` has no upper timeout.
- Coordinator prompt lists all configured harnesses rather than marking which ones are currently installed.
- `ctl` exits 0 on some daemon `{"error": ...}` responses; `ensure_daemon` polls the full 5s even if daemon exits early.
- Fix-attempt counter (`ci_fix_attempts`) is in-memory and resets on daemon restart.
- No thread delete/archive or worktree cleanup command yet.
- No TUI settings screen yet (policies changed via `swarm ctl`).

---

## 6. Reference Docs
- Design spec: [`docs/superpowers/specs/2026-12-01-swarm-design.md`](superpowers/specs/2026-12-01-swarm-design.md)
- Milestone plan: [`docs/superpowers/plans/2026-12-01-swarm-milestones.md`](superpowers/plans/2026-12-01-swarm-milestones.md)
- ACP spike results: [`docs/spike-results.md`](spike-results.md)
- Full milestone & review ledger (local, gitignored): `.superpowers/sdd/2026-12-01-swarm-milestones/progress.md`
