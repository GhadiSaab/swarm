# swarm — design

*Status: approved by user 2026-12-01 · 2026-12-01 · "swarm" is a working name*

## Intent

One terminal app that brings all of the user's AI subscriptions together
(Claude Max, ChatGPT/Codex, GitHub Copilot, Antigravity, OpenCode) and works
the way Claude's 2026 "Projects" do:

- you open (or start) a **project** and talk to its **coordinator**;
- the coordinator behaves like Claude Projects' coordinator: it chats and
  answers small questions itself, but **never does the real work**; every
  real task is either routed to a thread already working on that subject or
  becomes a new **thread**: background sessions that each run on a real agent harness
  (`claude`, `codex`, `copilot`, `agy`, `opencode`) on the user's own
  subscription;
- threads report back to the coordinator; you can open any thread and talk to
  that harness directly; everything persists and you continue later.

It drives the **harnesses**, never raw model APIs: subscriptions are only
usable through each vendor's own CLI, and the harness is the valuable part
(tools, edits, sandboxing).

Why: today each subscription lives in its own terminal with its own sessions.
The user wants one place where work is split across them automatically or on
request ("do this with Codex"), project by project, without the setup cost of
tools like Paperclip (no CEO, roles or company to define).

It should be good enough to publish: other people with other harnesses should
be able to install it and use it.

## Goals

1. **Zero-setup projects.** Home screen asks "What are you working on?";
   typing an answer and pressing Enter creates a project bound to the current
   folder and starts the coordinator. The coordinator names the project.
2. **Coordinator = conversational router**: answers small questions itself;
   every real task either goes to the existing thread on that subject or
   starts a new thread. The coordinator
   sees thread reports (not every step), relays them, keeps project memory.
3. **Routing**: explicit ("with codex", "on copilot") or automatic from a
   short, user-editable rule list.
4. **Threads keep running when the TUI is closed** (background service on
   this machine).
5. **Entry-level, mouse-friendly TUI** with a distinctive look (see UI).
6. **Any ACP agent works** by adding a few lines of config.

## Non-goals (for the proof of concept)

- Running anything off this machine (homelab, cloud, SSH). Local only
  (pushing branches / opening merge requests for the `merge-request` finish
  policy is the one exception).
- Calling model APIs directly / API-key providers.
- Multi-user, teams, sharing, sync between machines.
- Usage / quota meters per subscription (dropped from mockup A).
- Windows and macOS support (Linux first; nothing should preclude them).
- Opening a thread in the vendor's native CLI (`Ctrl+O` idea) — only if
  resuming the same session turns out to be trivial.

## Anti-goals (would make it a failure even if it works)

- A setup form before you can start working.
- A crowded screen that needs thinking to understand. Every element says
  what it is in plain words.
- Scraping CLI terminal output.
- Looking like a copy of Claude's UI.

## Constraints

- **Rust**, TUI with **Ratatui** (0.30) + crossterm. Rust 1.96 is installed.
- Harnesses spoken to over **ACP (Agent Client Protocol)** using the official
  `agent-client-protocol` crate (5.6.x). Verified on this PC:
  `copilot --acp`, `opencode acp`, `agy acp` exist natively; Claude Code and
  Codex via Zed's adapters `@zed-industries/claude-code-acp` (0.16.x) and
  `@zed-industries/codex-acp` (0.16.x).
- Each harness uses the user's existing CLI login; swarm stores no vendor
  credentials.
- Local only: the daemon listens on a Unix socket, no TCP except a
  loopback-only MCP endpoint if stdio is not workable.

## Approaches considered

| | Approach | Trade-off | Verdict |
|---|---|---|---|
| A | TUI front end for Paperclip | Reuses adapters/server, but ticket/heartbeat model, heavy setup per company, needs its server + DB | Rejected: setup cost is exactly what the user wants to avoid |
| **B** | **Own app: daemon + TUI, harnesses over ACP, coordinator tools over MCP** | More to build, but conversation-first, local, any ACP agent works with no code | **Chosen** |
| C | Fork OpenCode / extend agent-of-empires | Free TUI and sessions, but built around model providers or manually driven panes; we'd fight the design | Rejected |
| — | Drive CLIs in print mode (`claude -p`, `codex exec`…) | Works without ACP but every CLI has its own JSON and resume rules | Kept only as a fallback adapter for a harness without ACP |

Language: Rust over TypeScript (user's choice: single binary, Ratatui).

## Architecture

```
┌────────────┐  unix socket (JSON-RPC)  ┌──────────────────────────────┐
│ swarm (TUI)│ ◀──────────────────────▶ │ swarmd (daemon, tokio)        │
└────────────┘   events + commands      │  ├─ store (SQLite)            │
                                        │  ├─ project manager           │
                                        │  ├─ ACP client ── spawns ───▶ claude-code-acp / codex-acp /
                                        │  │                            copilot --acp / agy acp / opencode acp
                                        │  └─ MCP server "swarm" ◀── coordinator session's tool calls
                                        └──────────────────────────────┘
```

- **One binary**, two modes: `swarm` (TUI; starts the daemon if it isn't
  running) and `swarm daemon`. Daemon outlives the TUI. A `systemd --user`
  unit is offered but not required.
- **Store**: SQLite in `$XDG_DATA_HOME/swarmy/` — projects, threads,
  messages/transcripts, harness session ids. Project memory as a markdown
  file per project in the same data dir (not inside the user's repo).
- **Harness registry**: `$XDG_CONFIG_HOME/swarmy/config.toml`, ships with the
  five harnesses above. Each entry: display name, ACP launch command,
  optional default model, color. Adding an ACP agent = adding an entry.
- **Coordinator** = an ACP session on the default coordinator harness
  (Claude by default, changeable per project from the header dropdown). Its
  session gets swarm's MCP server (passed in ACP `session/new` `mcpServers`)
  with tools:
  - `start_thread(title, harness, model?, task)`
  - `list_threads()` / `read_thread(id)` (final report + short status)
  - `message_thread(id, text)` / `stop_thread(id)`
  - `update_memory(text)` (project memory file)
  Plus a system instruction: who it is, the routing rules, and its one job
  (user decision, "like Claude Projects for now"): it may answer small
  things itself (quick questions, estimates, status, clarifying what you
  want, asking a thread something via `message_thread` and relaying the
  answer), but **it never does the real work itself.** For every real task
  it either
  1. forwards it (`message_thread`) to the thread already working on that
     subject, or
  2. starts a new thread (`start_thread`) when the subject is new.
  It does not edit project files. Its ACP session runs with cwd set to the
  project folder for read access (to answer small questions), and its
  instructions forbid edits; where a harness supports a read-only/plan mode
  over ACP, the coordinator session uses it. It may still reply in one or
  two lines to say what it did ("sent to *Offline mode*", "started
  *Mobile sync bug* on Copilot"), relay thread reports, and answer status
  questions from `list_threads`/`read_thread` (that's not work).
- **Forwarding to a busy thread**: if the target thread is mid-turn, the
  message is queued and delivered when the turn ends; the chat shows it as
  "queued for *Offline mode*". A finished (Done) thread that receives a
  message starts a new turn in the same session and worktree.
- **Threads** = ACP sessions on the chosen harness, cwd = project folder.
  When a thread's turn ends, the daemon sends its final message to the
  coordinator as a new turn ("Thread X finished: …"); the coordinator
  posts the summary to the user. The user's direct messages in a thread go
  straight to that ACP session.
- **Routing rules**: a short plain-text list in config, injected into the
  coordinator prompt, e.g. "heavy coding → codex; cheap lookups/log reading
  → copilot (fusion); planning/writing → claude; docs/research → agy".
  Explicit mentions in the user's message always win.
- **Permissions**: threads run with the harness's own permission requests
  forwarded over ACP. Default policy per project: **auto-approve** (matches
  the user's allow-all Copilot setup); switchable to "ask me", in which case
  the request shows as "Waiting for your answer" on the thread card.
- **Each editing thread works in its own git worktree** (user decision),
  on a branch `swarm/<project>/<thread-slug>` created from the project
  folder's current HEAD. The project folder itself is never edited by a
  thread. Non-git folders: the thread gets a plain copy, applied back with a
  file-level diff. Read-only threads (research, questions) may skip the
  worktree.
- **When a thread finishes** (user decision: configurable per project,
  "finish policy"):
  - `manual` (default): the card and the result message show the diff and
    an **Apply** button that merges the branch into the project folder's
    current branch (conflicts → the thread is asked to rebase/resolve and the
    card says so).
  - `merge-request`: the daemon pushes the branch, opens a PR/MR with the
    host's own CLI (`gh` for GitHub, `glab` for GitLab), waits for CI, and
    **merges it itself when CI passes**. CI failure → the failing log goes
    back to the same thread to fix, up to N attempts (configurable, default
    2), then the card shows "Waiting for your answer".
  - `local-check`: runs a configured test command in the worktree and
    merges locally when it passes (for repos without a remote/CI).
  Pushing and opening MRs is the only network action swarm triggers itself;
  it uses the user's existing `git`/`gh`/`glab` auth.
- **Coordinator when you're away** (user decision): when a thread finishes
  with nobody watching, the coordinator reads the report, writes a summary
  into the chat, and stops. It never starts follow-up threads without the
  user. Reports arriving while the coordinator is mid-turn are queued and
  delivered together at the end of that turn.
- **Thread status** (only three, in words): Working… · Done · Waiting for
  your answer (pending permission request or the thread ended its turn with
  a question for the user, flagged by the coordinator via `read_thread`).
- **Restart / continue**: on daemon restart, sessions are restored with
  ACP `session/load` where the agent supports it; otherwise the transcript
  stays readable and sending a message starts a fresh session seeded with a
  summary of the old one.

## UI (approved mockups, "Constellation, entry-level")

Visual language: deep-navy background, star motif, gold accent for the
coordinator, one color per harness, rounded borders, braille spinners. Full
mouse support (click cards/buttons, scroll) and keyboard (↑↓ Enter Esc).

1. **Home**: centered starfield + "✧ s w a r m ✧", "What are you working
   on?" input; Enter creates a project in the current folder. Below: your
   projects as stars with status in words ("2 working", "1 needs you",
   "idle · 3d") and their folder. At most 3 key hints at the bottom.
2. **Project**: header with "← Projects", project name, "coordinator: claude ▾".
   - Empty state explains the model in four lines, reworded for the router
     role: "Tell the coordinator what you want. It hands every request to a
     thread: a new one, or the one already on that subject. Threads report
     back here; open any thread to talk to it directly." 
   - Busy: chat on the left; right column "THREADS" with cards (title,
     status in words, "on Codex"), plus "+ New thread". Thread results arrive
     in chat as a message with buttons ("Apply fix", "Open thread").
3. **Thread**: identical chat layout to the project, header says
   "◆ Offline mode · Working… · on Codex ▾", shows what the coordinator
   asked, then the harness's stream (messages, file edits with "view",
   tool activity). "← project" / Esc goes back.

No map/radar inside projects; the constellation lives on Home.

Reference mockups (HTML, throwaway):
`.superpowers/brainstorm/*/content/constellation-v2.html` (Home) and
`project-thread-v3.html` (Project, Thread).

## Must be verified first (spike, before the plan is fixed)

1. `claude-code-acp` runs on the Claude **Max login**, not an API key.
2. A coordinator ACP session can call swarm's MCP tools and start a Copilot
   thread whose result comes back.
3. Which of the five agents support `session/load` (affects "continue later").

If (1) fails, Claude can still be a thread via the print-mode fallback
adapter, and the default coordinator becomes Copilot (Fusion).

## Calls made during review (builder's call, not the user's)

- **Milestone 1 is the personal proof of concept** on this PC. The
  "publishable" goal shapes decisions (config-driven harnesses, single
  binary, no hard-coded paths) but packaging, docs, release CI and other OSes
  come after.
- **"Offline mode" in the mockups is just an example thread title**, not a
  feature.
- **Several projects per folder are allowed** (projects are topics, like
  Claude Projects). Enter on Home always creates a new project; existing ones
  are opened by clicking them in the list.
- **Coordinator capability check**: the spike tests `mcpServers` on all five
  agents. The coordinator dropdown only lists harnesses that passed; any
  harness can still be a thread.
- **Coordinator tools**: superseded by the user's "router only" decision
  (see Architecture).

## Left to the builder

Crate choices beyond Ratatui/ACP (tokio, rusqlite, an MCP server crate such
as `rmcp`), daemon IPC framing, markdown rendering in the TUI, exact colors,
animation timing, project-naming prompt, how a thread's diff is shown on
"view", test strategy.
