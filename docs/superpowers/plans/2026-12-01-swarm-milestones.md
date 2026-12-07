# swarm Implementation Plan (milestones)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build swarm, a Rust/Ratatui TUI + local daemon that gives every project a conversational coordinator which hands real work to threads running on the user's own agent harnesses (Claude Code, Codex, Copilot CLI, Antigravity, OpenCode) over ACP.

**Architecture:** One binary `swarm` with modes `tui` (default), `daemon`, `ctl`, `mcp-shim`. The daemon owns SQLite state, spawns ACP agents (coordinator + threads), exposes swarm's tools to the coordinator through an MCP stdio shim that proxies to the daemon socket, and streams events to the TUI over a Unix socket.

**Tech Stack:** Rust 1.96, tokio, ratatui 0.30 + crossterm (mouse on), `agent-client-protocol` 5.6.x, `rmcp` (MCP server in the shim), rusqlite (bundled), serde/serde_json, toml, clap, directories, git CLI, `gh`/`glab` CLIs.

**Spec:** `docs/superpowers/specs/2026-12-01-swarm-design.md` (read it first; the plan argues from it).

## Global Constraints

- Drive harnesses over ACP only; never call model APIs; never scrape terminal output (print-mode fallback adapter only if M0 says a harness has no working ACP).
- Local only: daemon on a Unix socket at `$XDG_RUNTIME_DIR/swarmy/swarm.sock`; no TCP listeners. Only network action swarm triggers: git push / `gh` / `glab` for the `merge-request` finish policy.
- State in `$XDG_DATA_HOME/swarmy/` (`swarm.db`, `projects/<project-id>/memory.md`, `worktrees/`); config in `$XDG_CONFIG_HOME/swarmy/config.toml`. No hard-coded user paths.
- Swarm stores no vendor credentials.
- Thread status is exactly one of: `Working…` · `Done` · `Waiting for your answer`.
- Coordinator: answers small things, never edits project files, every real task → `start_thread` or `message_thread`. When the user is away it summarizes and stops; never starts follow-up threads on its own.
- Editing threads work in their own git worktree on branch `swarm/<project-slug>/<thread-slug>`; non-git folders get a plain copy.
- Finish policies: `manual` (default), `merge-request` (CI-fix retries default 2), `local-check`.
- Permission policy per project: `auto` (default) or `ask`.
- UI copy and layout follow the approved mockups (spec "UI" section): plain words, ≤3 key hints per screen, full mouse support.
- **Testing rule (user):** every milestone is proven by end-to-end scenario scripts that use the product like a user (real TUI in tmux, real daemon, real harnesses). Unit tests are optional and never count as a milestone's proof. Use cheap models only (picked in M0): Copilot `mai-code-2-flash`, Claude Haiku, plus the smallest Codex and Antigravity models. Real-harness credentials come from the environment (`SWARM_E2E_ENV` points at an optional env file).

## Review Focus

1. **Harness not installed or not logged in** → the user sees "Codex isn't available: <reason>" on the thread card / coordinator dropdown, the daemon keeps running. Test: M3 Task 3.4 scenario `m3_missing_harness.sh`.
2. **Harness process crashes mid-turn** → thread shows `Waiting for your answer` with "Codex stopped unexpectedly", message history kept, sending a message restarts it. Test: M5 Task 5.2 `m5_crash.sh` (kill the agent pid).
3. **Small or resized terminal (80×24 and live resize)** → no panic, layout collapses the threads column under the chat. Test: M6 Task 6.2 `m6_resize.sh`.
4. **User sends to the coordinator while it is mid-turn, or forwards to a busy thread** → message shown as queued, delivered in order, nothing lost. Test: M3 Task 3.3 `m3_queue.sh`.
5. **Project folder that is not a git repo** → editing thread gets a plain copy, Apply copies changed files back. Test: M4 Task 4.1 `m4_nongit.sh`.

---

## File structure

```
Cargo.toml
src/main.rs                 clap: tui (default) | daemon | ctl <cmd> | mcp-shim --project <id>
src/config.rs               Config, HarnessDef, Defaults; load/merge with built-in defaults
src/paths.rs                XDG paths (socket, db, data dir, worktrees)
src/ipc.rs                  Request/Response/Event enums (serde, JSON lines), client helpers
src/store.rs                SQLite schema + Project/Thread/Message CRUD
src/acp/mod.rs              AgentHandle: spawn ACP agent, new/load session, prompt, cancel, events
src/daemon/mod.rs           accept loop, router, event fan-out to subscribers
src/daemon/projects.rs      create/list/open projects, naming, memory file
src/daemon/coordinator.rs   coordinator session lifecycle, system prompt, report delivery queue
src/daemon/threads.rs       thread lifecycle, status, message queue, crash handling
src/daemon/tools.rs         implementation of swarm tools (called via shim)
src/daemon/worktree.rs      worktree/copy creation, diff, apply
src/daemon/finish.rs        manual / local-check / merge-request policies
src/shim.rs                 rmcp stdio MCP server proxying tool calls to the daemon socket
src/tui/mod.rs              terminal setup, event loop, screen stack, mouse hit-testing
src/tui/theme.rs            constellation palette, harness colors, spinners
src/tui/home.rs             Home screen
src/tui/project.rs          Project screen (chat + thread cards)
src/tui/thread.rs           Thread screen
src/tui/widgets.rs          chat view (markdown-lite), prompt box, card, button
assets/config.default.toml  built-in harness registry + routing rules
tests/e2e/lib.sh            tmux driver + assertions
tests/e2e/config.test.toml  cheap-model config used by all scenarios
tests/e2e/mN_*.sh           scenario scripts
spikes/acp-probe/           M0 throwaway (separate crate, not shipped)
docs/spike-results.md       M0 findings
```

---

## Milestone 0 — Spike: can every harness be driven over ACP on the user's subscriptions?

### Task 0.1: ACP probe

**Files:** Create `spikes/acp-probe/` (own Cargo crate), `docs/spike-results.md`.

**Interfaces:** Produces `docs/spike-results.md` with, per harness: launch command, auth OK (y/n + how), `mcpServers` tool call OK, `loadSession` capability, cheapest working model id, notes. Later milestones read this file.

- [ ] **Step 1:** Install adapters: `npm i -g @zed-industries/claude-code-acp @zed-industries/codex-acp`. Record versions.
- [ ] **Step 2:** Write `acp-probe <harness>`: spawns the launch command (`claude-code-acp`, `codex-acp`, `copilot --acp`, `agy acp`, `opencode acp`), `initialize` (print `agentCapabilities`, incl. `loadSession`), `session/new` with cwd = a temp dir and `mcpServers = [stdio: acp-probe --mcp-nonce <N>]`, where `--mcp-nonce` serves one rmcp tool `swarm_ping() -> "<N>"`. Prompts: "Call the swarm_ping tool and reply with exactly its output." Auto-approves permission requests. Passes if the final agent text contains N.
- [ ] **Step 3:** Run for Claude with `ANTHROPIC_API_KEY` unset; confirm it uses the Max login (check adapter logs / no API key error). Pick Haiku.
- [ ] **Step 4:** Run for each other harness with its cheapest model (Copilot `mai-code-2-flash` with the token sourced; `codex` list models; `agy models`; opencode via its Copilot provider).
- [ ] **Step 5:** For harnesses advertising `loadSession`: create session, prompt "remember the word kiwi", kill the agent, respawn, `session/load`, prompt "what word?" → expect "kiwi".
- [ ] **Step 6:** Write `docs/spike-results.md` (table + decisions: default coordinator = Claude if step 3 passed, else Copilot; coordinator dropdown = harnesses passing step 2; resume strategy per harness). Commit `spike: ACP probe results`.
- [ ] **Step 7:** Report the table to the user before M1.

---

## Milestone 1 — Daemon, store, harness registry, one direct chat

User-visible result: `swarm ctl chat --harness copilot "say ok"` streams a real answer through the background daemon; the daemon survives the command exiting.

### Task 1.1: Skeleton, config, paths, store, e2e harness

**Files:** Create `Cargo.toml`, `src/main.rs`, `src/config.rs`, `src/paths.rs`, `src/store.rs`, `assets/config.default.toml`, `tests/e2e/lib.sh`, `tests/e2e/config.test.toml`, `tests/e2e/m1_daemon.sh`.

**Interfaces (produces):**
- `HarnessDef { id: String, name: String, command: Vec<String>, model: Option<String>, color: String /* hex */ }`
- `Config { harnesses: Vec<HarnessDef>, routing_rules: String, defaults: Defaults }`, `Defaults { coordinator: String, finish_policy: FinishPolicy, permission_policy: PermissionPolicy, ci_fix_attempts: u32 /* 2 */ }`
- `enum FinishPolicy { Manual, MergeRequest, LocalCheck { command: String } }`, `enum PermissionPolicy { Auto, Ask }`
- `Config::load() -> anyhow::Result<Config>` (built-in defaults merged with user file)
- `paths::{socket(), db(), data_dir(), project_dir(id), worktrees_dir()}`
- `Store::open(path) -> Result<Store>`; tables `projects(id, name, folder, coordinator, finish_policy, permission_policy, created_at, last_active_at)`, `threads(id, project_id, title, harness, model, status, workdir, branch, acp_session_id, created_at, updated_at, error)`, `messages(id, project_id, thread_id NULL, role, body, created_at)`; `enum Role { User, Coordinator, Thread, System }`, `enum ThreadStatus { Working, Done, NeedsYou }`.
- `tests/e2e/lib.sh`: `e2e_setup` (temp `XDG_DATA_HOME/CONFIG_HOME/RUNTIME_DIR`, copies `config.test.toml`, sources copilot token), `tui_start <cols> <rows> [cwd]` (tmux session `swarm-e2e`), `type_text`, `press <key>`, `click <col> <row>` (sends SGR mouse `\e[<0;C;RM` + `\e[<0;C;Rm` with `send-keys -l`), `wait_for <regex> <timeout_s>` (polls `capture-pane -p`), `assert_screen <regex>`, `ctl <args…>` (runs `swarm ctl … --json`), `e2e_teardown` (kills tmux + daemon, prints last screen on failure).

- [ ] **Step 1:** Write `m1_daemon.sh`: `swarm daemon &` started by `swarm ctl status` auto-spawn; asserts `ctl status` prints `{"running":true}`; `ctl harnesses` lists 5 ids with `available` true/false and a reason for unavailable ones; killing the `ctl` client leaves the daemon pid alive.
- [ ] **Step 2:** Run → FAIL (no binary).
- [ ] **Step 3:** Implement the files above; `swarm ctl <cmd>` auto-spawns the daemon (detached, `setsid`) if the socket is missing; availability = command found on PATH (login checked lazily in Task 1.2).
- [ ] **Step 4:** Run → PASS. Commit `feat: daemon skeleton, config, store, e2e harness`.

### Task 1.2: ACP client + direct chat

**Files:** Create `src/acp/mod.rs`, `src/ipc.rs`, `src/daemon/mod.rs`; Test `tests/e2e/m1_chat.sh`.

**Interfaces (produces):**
- `AgentHandle::spawn(def: &HarnessDef, cwd: &Path, mcp: Vec<McpServerSpec>) -> Result<AgentHandle>`; `new_session() -> Result<SessionId>`; `load_session(id) -> Result<()>`; `prompt(text: String) -> Result<()>`; `cancel()`; `events() -> broadcast::Receiver<AgentEvent>`; `supports_load() -> bool`.
- `enum AgentEvent { Text(String), Thought(String), ToolCall { title: String, status: String }, FileEdit { path: PathBuf, added: u32, removed: u32 }, Permission { id: String, title: String }, TurnEnded { stop_reason: String }, Exited { error: Option<String> } }`
- `McpServerSpec { name: String, command: Vec<String>, env: Vec<(String,String)> }`
- IPC: newline-delimited JSON. `enum Request { Status, Harnesses, Chat { harness, text }, Subscribe { project: Option<i64> }, … }` (later tasks add variants), `enum Event { AgentText{..}, … }`.

- [ ] **Step 1:** Write `m1_chat.sh`: `ctl chat --harness copilot "Reply with exactly: pong"` prints streamed text containing `pong` within 60s; same for `claude` (Haiku); `ctl chat --harness nosuch x` exits non-zero with `unknown harness`.
- [ ] **Step 2:** Run → FAIL.
- [ ] **Step 3:** Implement. Permission requests auto-approved in `ctl chat`. Not-logged-in errors from the agent become `Exited { error }` with the agent's message.
- [ ] **Step 4:** Run → PASS. Commit `feat: ACP client and direct chat`.

---

## Milestone 2 — TUI: Home and projects with a coordinator chat

User-visible result: run `swarm` in a folder, type "What are you working on?" answer, Enter → project created and named by the coordinator, chat works, quit and reopen → history is there.

### Task 2.1: TUI shell, theme, Home screen

**Files:** Create `src/tui/{mod,theme,home,widgets}.rs`, `src/daemon/projects.rs`; Test `tests/e2e/m2_home.sh`.

**Interfaces (produces):** IPC `Request::{ListProjects, CreateProject { folder: PathBuf, first_message: String }}` → `Response::Project(ProjectSummary)`; `ProjectSummary { id, name, folder, working: u32, needs_you: u32, last_active_at }`. TUI `Screen` enum `{ Home, Project(i64), Thread(i64) }` with a stack; `Esc` pops.

- [ ] **Step 1:** Write `m2_home.sh` at 120×36: screen shows `s w a r m` and `What are you working on?`; `type_text "plan a birthday party"; press Enter` → screen shows `← Projects` and the project name (any non-empty, ≠ "untitled") within 60s; `press Escape` → Home lists the project with its folder; `click` on the project row opens it.
- [ ] **Step 2:** Run → FAIL.
- [ ] **Step 3:** Implement Home per mockup `constellation-v2.html` ①: centered starfield (static random stars seeded per terminal size, a few twinkling), gold wordmark, prompt box, project list with status words (`2 working`, `1 needs you`, `idle · 3d`), key hints `⏎ new / open · ↑↓ pick project · ? help`. Project naming: coordinator's first turn is asked to call `rename_project(name)` (tool added in M3; until then name = first 4 words of the message, slugified).
- [ ] **Step 4:** Run → PASS. Commit `feat: TUI home screen and project creation`.

### Task 2.2: Project screen with coordinator chat + persistence

**Files:** Create `src/tui/project.rs`, `src/daemon/coordinator.rs`; Test `tests/e2e/m2_project.sh`.

**Interfaces (produces):** IPC `Request::{OpenProject { id }, SendToCoordinator { project: i64, text: String }}`; `Event::{Message(MessageView), CoordinatorBusy(bool)}`; `MessageView { id, role: Role, thread_id: Option<i64>, body: String, created_at }`. `coordinator::system_prompt(project: &Project, cfg: &Config, threads: &[Thread]) -> String` containing the routing rules and the router rule text from the spec.

- [ ] **Step 1:** Write `m2_project.sh`: new project shows the empty-state copy from the spec ("Tell the coordinator what you want…"); sending "what is 2+2? answer in one word" shows a coordinator reply containing `four|4`; `swarm` quit with `q` from Home and restarted → open project → previous messages visible; coordinator dropdown in header lists only harnesses marked coordinator-capable in `spike-results.md`.
- [ ] **Step 2:** Run → FAIL.
- [ ] **Step 3:** Implement; coordinator session cwd = project folder; messages persisted in the store as they stream (final body saved at `TurnEnded`).
- [ ] **Step 4:** Run → PASS. Commit `feat: project screen with coordinator chat`.

---

## Milestone 3 — Coordinator routes work to threads

User-visible result: ask for two jobs → two thread cards appear on different harnesses, each reports back in the chat; open a thread, talk to it directly; follow-up about the same subject goes to the same thread.

### Task 3.1: MCP shim + tools + thread lifecycle

**Files:** Create `src/shim.rs`, `src/daemon/tools.rs`, `src/daemon/threads.rs`; Test `tests/e2e/m3_threads.sh`.

**Interfaces (produces):** tools exposed by `swarm mcp-shim --project <id>`: `start_thread(title: str, harness: str, task: str, model?: str) -> {thread_id}`, `message_thread(thread_id: int, text: str) -> {queued: bool}`, `list_threads() -> [{id,title,harness,status}]`, `read_thread(thread_id: int) -> {status, last_report}`, `stop_thread(thread_id: int)`, `update_memory(text: str)`, `rename_project(name: str)`, `mark_needs_you(thread_id: int, question: str)`. Shim connects to the daemon socket with `Request::Tool { project, name, args }`.
Thread report delivery: on a thread's `TurnEnded`, daemon stores the final text as `Role::Thread` message and queues a coordinator turn `"Thread #<id> \"<title>\" finished:\n<text>"`; queued deliveries are sent together when the coordinator's current turn ends.

- [ ] **Step 1:** Write `m3_threads.sh` (project in a temp git repo with a tiny README): send "Do two things: with copilot, count the words in README.md; with claude, suggest a better title for README.md." → two cards appear within 90s, labelled `on Copilot` and `on Claude`, each reaching `✔ Done`; chat contains two `finished` messages; `ctl threads <project>` shows both with harness ids `copilot`, `claude`. Then "what's the word count again?" → no new card appears (answered from thread report or forwarded); then "with copilot, also count the lines" → still exactly 2 cards (forwarded to the copilot thread). Finally "remember that this repo is a demo" → `projects/<id>/memory.md` contains `demo`.
- [ ] **Step 2:** Run → FAIL.
- [ ] **Step 3:** Implement. Explicit harness names in user text are passed as a hint line at the top of the coordinator turn (`[user named harness: copilot]`). Thread cwd = project folder for now (worktrees in M4).
- [ ] **Step 4:** Run → PASS. Commit `feat: coordinator tools and threads`.

### Task 3.2: Thread cards, thread screen, mouse

**Files:** Create `src/tui/thread.rs`; Modify `src/tui/project.rs`, `src/tui/widgets.rs`; Test `tests/e2e/m3_thread_screen.sh`.

**Interfaces (produces):** IPC `Request::{OpenThread { id }, SendToThread { thread: i64, text: String }}`; `Event::{ThreadStatus { id, status, error: Option<String> }, ThreadActivity { id, line: String }}`. Hit-test map `Vec<(Rect, Action)>` rebuilt every frame; `enum Action { OpenThread(i64), OpenProject(i64), Back, Button(ButtonId) }`.

- [ ] **Step 1:** Write `m3_thread_screen.sh`: `click` on the Copilot card → header shows `on Copilot`, the coordinator's task under `Coordinator asked`; typing "reply with exactly: inside" → reply contains `inside`; `click` on `← ` back button returns to project; `press Down; press Enter` opens the second card; result message's `Open thread` button opens that thread.
- [ ] **Step 2:** Run → FAIL.
- [ ] **Step 3:** Implement per mockup `project-thread-v3.html`: cards with title / status words / `on <Harness>`, `+ New thread` (opens a prompt that sends `start_thread` directly with the chosen harness), activity lines (`✎ path +a −r`, spinner `Running tests…`), mouse wheel scroll in chat.
- [ ] **Step 4:** Run → PASS. Commit `feat: thread cards and thread screen`.

### Task 3.3: Queuing

**Files:** Modify `src/daemon/coordinator.rs`, `src/daemon/threads.rs`; Test `tests/e2e/m3_queue.sh`.

- [ ] **Step 1:** Write `m3_queue.sh`: start a thread with a slow task ("with copilot, list every file in this repo with its line count"), immediately send two coordinator messages and one direct thread message → chat shows `queued for "<title>"` for the forwarded one; all three get answered, in send order; no message missing from `ctl messages <project>`.
- [ ] **Step 2–4:** FAIL → implement FIFO queues per session (coordinator + each thread) → PASS. Commit `feat: message queuing`.

### Task 3.4: Unavailable harnesses

**Files:** Modify `src/daemon/threads.rs`, `src/tui/project.rs`; Test `tests/e2e/m3_missing_harness.sh`.

- [ ] **Step 1:** Write `m3_missing_harness.sh`: config adds harness `ghost` with command `does-not-exist-acp`; "with ghost, say hi" → card shows `Waiting for your answer` and `Ghost isn't available: command not found`; daemon still answers `ctl status`.
- [ ] **Step 2–4:** FAIL → implement (spawn errors → `NeedsYou` + `error`) → PASS. Commit `feat: clear errors for unavailable harnesses`.

---

## Milestone 4 — Worktrees and finish policies

User-visible result: editing threads never touch the project folder until applied; Apply, local-check and merge-request flows work.

### Task 4.1: Worktrees, diff view, manual Apply

**Files:** Create `src/daemon/worktree.rs`; Modify `src/daemon/threads.rs`, `src/tui/thread.rs`, `src/tui/project.rs`; Tests `tests/e2e/m4_apply.sh`, `tests/e2e/m4_nongit.sh`.

**Interfaces (produces):** `worktree::prepare(project: &Project, thread: &Thread) -> Result<Workdir>` (`Workdir { path, branch: Option<String>, kind: Git|Copy }`), `worktree::diff(&Workdir) -> Result<Vec<FileDiff>>`, `worktree::apply(&Workdir, project_folder) -> Result<ApplyOutcome>` (`Applied | Conflict(Vec<PathBuf>)`). IPC `Request::ApplyThread { id }`.

- [ ] **Step 1:** `m4_apply.sh`: temp git repo; "with copilot, add a line 'hello' at the end of README.md" → project folder README unchanged while thread works; branch `swarm/<slug>/<thread-slug>` exists; result message shows `Apply`; `click` Apply → README in project folder ends with `hello`, card says `Applied`. Conflict case: edit README in the project folder before Apply → card says the thread is resolving, then Apply succeeds.
- [ ] **Step 2:** `m4_nongit.sh`: same in a non-git temp folder → plain copy under `worktrees/`, Apply copies the file back.
- [ ] **Step 3–5:** FAIL → implement (read-only threads skip the worktree when the coordinator passes `readonly: true` in `start_thread`; add that optional arg) → PASS. Commit `feat: per-thread worktrees and manual apply`.

### Task 4.2: local-check and merge-request policies

**Files:** Create `src/daemon/finish.rs`; Test `tests/e2e/m4_local_check.sh`, `tests/e2e/m4_merge_request.sh`.

**Interfaces (produces):** `finish::run(policy: &FinishPolicy, thread: &Thread, wd: &Workdir) -> Result<FinishOutcome>`; `FinishOutcome { Merged { url: Option<String> }, Failed { log: String }, NeedsYou(String) }`. CI failure log is sent to the same thread with "CI failed, fix it:\n<log tail 200 lines>"; after `ci_fix_attempts` failures → `NeedsYou`.

- [ ] **Step 1:** `m4_local_check.sh`: project policy `local-check` with command `test -f DONE`; "with copilot, create an empty file DONE" → merged automatically, card `Merged`; with command `false` → after 2 fix attempts card says `Waiting for your answer`.
- [ ] **Step 2:** **Stop and ask the user** which remote to use for `m4_merge_request.sh` (a throwaway private GitHub repo via `gh`, or a project on their GitLab via `glab`) and get approval to create it. Then write the scenario: policy `merge-request` → PR/MR opened, CI (a trivial workflow) passes, merged, card shows the URL.
- [ ] **Step 3–4:** FAIL → implement → PASS. Commit `feat: local-check and merge-request finish policies`.

---

## Milestone 5 — Runs while you're away, resume, permissions

### Task 5.1: Away mode and resume

**Files:** Modify `src/daemon/{coordinator,threads,mod}.rs`; Test `tests/e2e/m5_away.sh`.

- [ ] **Step 1:** `m5_away.sh`: start a thread, quit the TUI immediately; wait for `ctl threads` to show Done; relaunch `swarm` → Home shows the project star lit with status; chat has the thread's report and exactly one coordinator summary; `ctl threads` count unchanged (no follow-up thread). Then `swarm ctl daemon-restart`; open the thread and send "what did you just do?" → coherent answer (session/load where supported per spike results, else seeded summary — the chat shows `continued in a new session` in that case).
- [ ] **Step 2–4:** FAIL → implement (coordinator instructions: when a report arrives with no attached TUI, summarize only; daemon tracks attached TUIs via `Subscribe`) → PASS. Commit `feat: away mode and resume`.

### Task 5.2: Crashes and the "ask" permission policy

**Files:** Modify `src/daemon/threads.rs`, `src/tui/{project,thread}.rs`; Test `tests/e2e/m5_crash.sh`, `tests/e2e/m5_ask.sh`.

- [ ] **Step 1:** `m5_crash.sh`: kill the thread's agent pid (from `ctl threads --json`) mid-turn → card `Waiting for your answer` + `Copilot stopped unexpectedly`; sending a message restarts it and it answers.
- [ ] **Step 2:** `m5_ask.sh`: project policy `ask`; "with copilot, create file X" → card `Waiting for your answer` and the thread screen shows the permission with `Allow` / `Deny` buttons; `click` Allow → file appears in the worktree.
- [ ] **Step 3–5:** FAIL → implement → PASS. Commit `feat: crash recovery and ask permission policy`.

---

## Milestone 6 — Polish and first-run

### Task 6.1: Look and feel

**Files:** Modify `src/tui/{theme,home,project,thread,widgets}.rs`; Test `tests/e2e/m6_visual.sh`.

- [ ] **Step 1:** `m6_visual.sh` captures screens with colors (`capture-pane -e`) for Home, empty project, busy project, thread, and saves them under `tests/e2e/snapshots/`; asserts each shows ≤3 key hints and the exact copy from the spec; then render the snapshots to PNG (e.g. `aha` → html → headless Chromium screenshot) and **show them to the user** for sign-off against the mockups.
- [ ] **Step 2–3:** Implement: braille spinners, pulsing `needs you`, per-harness colors from config, rounded borders, markdown-lite (bold, code, bullets, code blocks) in chat, twinkling stars throttled to ≤10 fps. → PASS. Commit `feat: visual polish`.

### Task 6.2: Robustness and first run

**Files:** Modify `src/tui/mod.rs`, `src/config.rs`; Test `tests/e2e/m6_resize.sh`, `tests/e2e/m6_first_run.sh`.

- [ ] **Step 1:** `m6_resize.sh`: start at 80×24, resize to 200×60 and back with `tmux resize-window` while a thread streams → no panic (pane alive), threads column moves under chat below 100 cols.
- [ ] **Step 2:** `m6_first_run.sh`: empty XDG dirs → `swarm` writes a commented `config.toml`, Home shows which harnesses were found ("Found: Claude, Codex, Copilot · Missing: OpenCode") once, then normal Home.
- [ ] **Step 3–4:** FAIL → implement → PASS. Commit `feat: resize handling and first run`.

### Task 6.3: Full user walkthrough

- [ ] **Step 1:** Write `tests/e2e/walkthrough.sh` chaining a realistic session: new project in a scratch git repo → two jobs on two harnesses → open a thread and steer it → Apply → quit while a third runs → come back → summary present. Run it; all assertions pass.
- [ ] **Step 2:** Record a short asciinema/GIF of the walkthrough for the user. Commit `test: full walkthrough`.
