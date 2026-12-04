<div align="center">

# ✧ s w a r m ✧

**One terminal. Every AI coding agent you already pay for.<br>A tech-lead coordinator, parallel worktree threads, and E2EE multiplayer.**

swarm is a fast Rust terminal app and persistent background daemon where each project gets a **coordinator** you talk to.
It answers small questions and investigates code itself, delegates real work to parallel **threads** running on *your own* AI subscriptions (Claude Code, Codex, Copilot CLI, Antigravity, OpenCode, or any ACP agent), reviews their diffs, and lets teammates collaborate live without ever sharing API keys or subscriptions.

[![License: MIT](https://img.shields.io/badge/license-MIT-e5c07b)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-stable-6fa8ff)](https://www.rust-lang.org)
[![ACP + Native RPC](https://img.shields.io/badge/protocols-Native%20RPC%20%2B%20ACP-6bd19c)](https://agentclientprotocol.com)
[![E2EE Sharing](https://img.shields.io/badge/sharing-ChaCha20--Poly1305%20E2EE-f0718a)](#project-sharing-e2ee)

<img src="docs/media/project.png" alt="A swarm project: the coordinator's chat on the left, thread cards on the right" width="900">

</div>

---

## Why swarm?

You probably pay for more than one AI subscription — Claude for architecture and writing, Codex for heavy coding, Copilot for fast lookups, Antigravity for research. Normally each lives in its own terminal, with its own session, and *you* are the router copying context between them.

swarm puts all of them behind one calm workspace:

- **Active tech-lead coordinator.** Investigates your codebase read-only, writes grounded specs for worker threads, answers thread check-ins (`ask_coordinator`), and inspects real diffs (`diff_thread`) before signing off.
- **Parallel isolated threads.** "Build X, fix Y, audit Z" becomes three threads running simultaneously on the best harness for each job — or whichever one you name (`"with codex, …"`).
- **Persistent background daemon.** Close the terminal anytime; threads keep running and report back when you return.
- **Safe landing, zero clutter.** Every editing thread works in its own git worktree (or smart hybrid copy for large non-git folders). Click **Apply**, or automate landing via local checks or PR/CI merge. Applied worktrees auto-prune and recreate lazily if you follow up later.
- **E2EE project sharing (zero subscription sharing).** Share a project with teammates over Direct laptop hosting (Tailscale/LAN) or a zero-knowledge `wss://` relay. Teammates see your running threads read-only, run their own harnesses locally, and get a live file-conflict radar so nobody edits the same files blindly.
- **Multi-account & remote SSH harnesses.** Run multiple isolated accounts per provider with automatic quota fallback, or offload threads to your homelab/cloud server over SSH.
- **Opt-in Token Saver mode.** Lean zero-MCP output filtering (`rtk` + `output-filter`) cuts noisy build/test output by 70–90% with live per-thread token/cost tracking and one-click session handoff.

---

## A tour

<table>
<tr>
<td width="50%"><img src="docs/media/home.png" alt="Home"></td>
<td width="50%"><img src="docs/media/thread.png" alt="A thread"></td>
</tr>
<tr>
<td><b>Home.</b> "What are you working on?" Pick your lead coordinator and model right from the prompt, or jump back into any project star that lights up with live activity.</td>
<td><b>A thread.</b> Click any card to inspect live tool activity, steer the agent mid-turn, review touched files, switch models, or trigger a clean context handoff.</td>
</tr>
</table>

**First-run Setup Wizard (`swarm setup`).** Brand-new installs open a 3-step guided setup over the starfield: auto-detects installed AI CLIs with install hints, sets your default coordinator, `@handle`, Token Saver mode, and permissions — or lets you paste a friend's invite link to jump straight into a shared room.

**Crafted TUI controls:**
- **`Ctrl+K`** — Spotlight command palette (jump to projects/threads, switch coordinator/model, share/join, Token Saver, accounts, remotes, worktree GC, setup wizard).
- **`Ctrl+B`** — Toggle the right thread sidebar (`Active` / `Done` tabs + `TEAMMATES (READ-ONLY)`).
- **Drag-to-copy & `Ctrl+Y`** — Click-and-drag directly in any pane (strips TUI gutters/borders and unwraps soft-wrapped prose automatically), or press `Ctrl+Y` to copy the last reply.
- **`@thread` mentions & mid-turn steering** — Mention threads in chat, or message a running Codex/Claude thread directly to steer it mid-turn.

**Agent-teams controls:**
- **`Shift+Tab`** (project) — Active Lead ⇄ Delegate mode. Active Lead works in the repo: reads, runs safe checks (git, gh, builds, tests) and makes small edits to files no thread owns. Delegate only plans and delegates. Agents that may edit without asking always delegate.
- **`Shift+↓` / `Shift+↑`** — cycle between the lead and its active teammates. **`Esc`** on a working thread interrupts its turn; **`x` `x`** stops it; **`Delete`** on a card archives it.
- **`Ctrl+T`** — the shared task board (tasks, states, dependencies; teammates claim ready tasks automatically) and the team mailbox (`@name` messages, `@all` broadcasts).
- **Plan mode** — `start_thread(plan=true)` or `Shift+Tab` on a thread: it researches read-only and proposes a plan; `/approve` (or the lead's `approve_plan`) lets it edit.
- **Finish** — `Apply`, `Push & PR`, and `Clean up after merge`; `/handoff` resets a heavy thread or lead; `[budget]` warns or pauses runaway threads; interrupted threads resume after a daemon restart.

### See a real session

<img src="docs/media/walkthrough.gif" alt="A recorded session" width="820">

---

## Architecture

```mermaid
flowchart LR
    you([You]) -- talk / Ctrl+K --> tui[swarm TUI]
    tui <-- Unix socket / SSH tunnel --> d[swarm daemon + SQLite]
    d -- Native RPC / ACP --> coord[Coordinator<br/>read-only tech lead]
    coord -- "MCP tools<br/>start_thread, diff_thread, …" --> d
    d -- Native RPC / ACP --> t1[Thread: Codex]
    d -- ACP --> t2[Thread: Copilot]
    d -- SSH --> t3[Remote Thread: Homelab]
    t1 & t2 & t3 -- isolated --> wt[(git worktrees /<br/>hybrid copies)]
    wt -- "Apply / check / PR" --> repo[(your project)]
    d <-- "ChaCha20-Poly1305 E2EE<br/>Direct TCP or wss:// Relay" --> peer([Teammate's<br/>swarm daemon])
```

- **Native drivers & ACP:** Claude Code (`claude` native `stream-json`) and Codex (`codex app-server` native JSON-RPC) run directly with full mid-turn steering and token tracking; Copilot, Antigravity, OpenCode, and custom agents speak the [Agent Client Protocol](https://agentclientprotocol.com).
- **Strict isolation:** The coordinator runs in a scratch directory and cannot edit project files. Editing threads run in isolated `swarm/<project>/<thread>` worktrees; read-only research threads run in enforced read-only mode.

---

## Quick start

**1. Install swarm** *(Linux; requires stable Rust and `git`)*:

```sh
cargo install --git https://github.com/GhadiSaab/swarm
```

**2. Have at least one supported agent CLI installed and logged in:**

| Agent | What swarm runs | Transport |
|---|---|---|
| **Claude Code** | `claude` | Native `stream-json` (built in) |
| **Codex** | `codex app-server` | Native JSON-RPC (built in) |
| **GitHub Copilot CLI** | `copilot --acp` | Built-in ACP (live model discovery) |
| **Antigravity** | `agy acp` | Built-in ACP |
| **OpenCode** | `opencode acp` | Built-in ACP (worker threads) |

Log in to each CLI the way you normally do — swarm never touches or proxies your credentials. Any other ACP agent also works with five lines in `config.toml`.

**3. Launch swarm in your project folder:**

```sh
cd ~/code/my-app
swarm
```

On first launch, the **Setup Wizard** detects your installed CLIs, lets you pick your default lead coordinator, `@handle`, and Token Saver preference, or paste a friend's invite link. Re-run it anytime with `swarm setup` or `Ctrl+K → Run setup wizard…`.

---

## Project Sharing (E2EE)

Collaborate on the same repository in real time **without sharing subscriptions or syncing raw git trees**:

- **Zero subscription leakage:** Each teammate runs their own local `swarm` daemon, coordinator, harnesses, and worktrees. Incoming teammate messages appear with `@handle` badges and **never** wake your coordinator.
- **Read-only teammate threads & conflict radar:** Teammates' threads appear under `TEAMMATES (READ-ONLY)` (`@alex#1`) with live status, branch, touched files, and reports. Your coordinator and worker threads see `@alex#1` via `list_threads` / `read_thread` to avoid duplicating work, and local thread cards flag overlapping edits (`⚠ overlaps @alex#1: src/auth.rs`). All mutating tools hard-reject peer thread refs at the daemon layer.
- **Team chat without waking AI:** Prefix any message with `/say ...` to talk directly to teammates in the project chat.
- **Secret redaction + ChaCha20-Poly1305 E2EE:** API keys (`sk-*`, `ghp_*`, `AKIA*`, `Bearer …`, `*_SECRET=*`) and local filesystem paths are automatically scrubbed *before* encryption. Live tool-activity streaming is opt-in (off by default).
- **Two network modes (unified protocol):**
  - **Direct from this laptop** — zero VPS; embeds a room hub inside your daemon for Tailscale / WireGuard / LAN.
  - **Always-on Zero-Knowledge Relay** — run `swarm relay --listen 0.0.0.0:7433` on any VPS or homelab (auto-detects both raw TCP and `wss://` WebSocket behind Cloudflare Tunnel, Caddy, or Nginx; never sees plaintext or room keys).

```sh
# Share a project (uses [share] in config.toml by default, or Direct laptop mode)
swarm share start my-app
swarm share start my-app --direct                     # one-off Direct laptop room
swarm share start my-app --relay wss://swarm.example.com

# Teammate joins on their own clone (or via TUI: Ctrl+K → Join shared project…)
swarm join "swarm+wss://swarm.example.com/r/...#..." --handle alex

# Manage sharing
swarm share status my-app
swarm share activity my-app on|off
swarm share revoke my-app                             # rotates 256-bit key immediately
swarm share stop my-app
```

---

## Token Saver Mode & Context Handoff

Keep token usage lean without bloating agent prompts:

- **Normal mode (default):** Pure native harnesses with zero modifications.
- **Token Saver mode (`Ctrl+K → Switch to Token Saver mode` or `swarm mod on`):** Lean zero-MCP bundle (`rtk` + `output-filter` + PATH shim) that compacts noisy test, build, git, and render logs by 70–90% while preserving every error line and saving raw logs to `/tmp`.
- **Token Saver + Code MCPs (`swarm mod on --code-mcps`):** Optional second tier adding Serena LSP, Context Mode, and Context7 for large codebases.
- **Context Handoff (`Ctrl+K → Handoff to fresh session` or `swarm ctl handoff`):** Distills a long thread into a crisp handoff summary and resets its session cleanly.

---

## Multi-Account Profiles & Remote SSH Harnesses

**Multiple accounts per provider** (isolated vendor homes + automatic quota fallback):
```sh
swarm account add codex work --default
swarm account add codex perso
swarm account list
```

**Remote SSH harnesses & remote daemons** (run heavy work on a homelab or cloud box):
```sh
swarm remote add homelab-vpn claude
swarm remote probe homelab-vpn-claude
swarm --remote homelab-vpn            # attach local TUI to a persistent remote daemon
```

---

## Landing Work & Disk Hygiene

Each project has a configurable *finish policy*:

| Policy | What happens when a thread finishes |
|---|---|
| `manual` *(default)* | Shows an **Apply** button. Conflicts? The thread rebases itself, then applies cleanly. |
| `local-check` | Runs your check (`cargo test`, `npm test`, …) in the thread's worktree and merges on pass; auto-returns failures to fix. |
| `merge-request` | Pushes the branch, opens a PR (`gh`) or MR (`glab`), waits for CI, merges, and updates your folder. |

Applied worktrees are pruned automatically (`prune_after_apply = true`) while keeping transcripts in SQLite — messaging a pruned thread lazily recreates its worktree. Reclaim disk anytime with:

```sh
swarm ctl gc --dry-run --strip-artifacts   # preview savings (keeps source commits intact)
swarm ctl gc --strip-artifacts             # strip idle build caches & prune orphans
```

---

## Configuration

`~/.config/swarm/config.toml` (everything is optional; defaults work out of the box):

```toml
routing_rules = "heavy coding → codex; cheap lookups → copilot; planning and writing → claude; docs and research → agy"

[defaults]
coordinator = "claude"
finish_policy = "manual"        # manual | merge-request | { kind = "local-check", command = "cargo test" }
permission_policy = "auto"      # auto | ask
max_auto_hops = 3               # bounded autonomous coordinator follow-ups per user request

[share]
mode = "relay"                  # direct (default) | relay
relay = "wss://swarm.example.com"
handle = "ghadi"
share_activity = false          # true to also stream live tool-call lines

[worktrees]
prune_after_apply = true
strip_artifacts_after_hours = 6
max_worktrees_gb = 8
max_copy_mb = 500

# Add any custom ACP agent in five lines:
[[harnesses]]
id = "my-agent"
name = "My Agent"
command = ["my-agent", "acp"]
model = "fast"
color = "#c792ea"
coordinator = true
```

---

## CLI Reference

Everything the TUI does is scriptable (add `--json` for machine output):

```text
swarm                                           Launch TUI (opens Setup wizard on first run)
swarm setup                                     Run the interactive setup wizard anytime
swarm --remote <ssh-host>                       Attach local TUI to a remote swarm daemon

swarm ctl status | harnesses | projects         Inspect daemon & projects
swarm ctl delete <project>                      Delete a project from swarm (keeps folder)
swarm ctl send <project> "<message>"            Send a message (or "/say …") to project chat
swarm ctl threads <project>                     List project threads
swarm ctl thread-send <project> <n> "<msg>"     Message or steer thread #n directly
swarm ctl policy <project> <policy> [--command] Set finish policy (manual | local-check | merge-request)
swarm ctl permissions <project> auto|ask        Set worker thread permission policy
swarm ctl handoff <project> <n>                 Distill & reset a bloated thread session
swarm ctl gc [--dry-run] [--strip-artifacts]    Reclaim worktree disk space
swarm ctl daemon-restart                        Restart the background daemon cleanly

swarm share start|status|activity|revoke|stop   Manage E2EE project sharing
swarm join <invite-link> [--handle <name>]      Join a teammate's shared project
swarm relay [--listen 0.0.0.0:7433]             Run a zero-knowledge TCP + WebSocket relay

swarm mod on|off|list|enable|disable            Manage Token Saver mode
swarm account list|add|login|probe|default|rm   Manage isolated multi-account profiles
swarm remote list|add|probe|remove|bootstrap    Manage remote SSH harnesses
```

---

## What swarm promises

- **Your project folder is never blindly edited:** Editing threads work in isolated worktrees (or smart hybrid copies outside git); the coordinator runs read-only in its own scratch directory.
- **Apply never overwrites your work:** Conflicting uncommitted edits or an in-progress merge/rebase stop Apply with a clear message.
- **Zero credential custody:** swarm never stores vendor tokens, never proxies subscriptions, and scrubs secrets before anything leaves your machine in shared rooms.
- **Your commits look like yours:** No AI attribution in commits or PR descriptions.

---

## Testing

Unit tests plus real tmux-driven end-to-end scenarios in [`tests/e2e`](tests/e2e) (using a scripted fake ACP agent so the entire suite runs with zero tokens):

```sh
cargo test
for t in tests/e2e/m*.sh tests/e2e/final_*.sh; do bash "$t" || break; done
```

---

## Contributing & License

Issues and pull requests are welcome — see [CONTRIBUTING.md](CONTRIBUTING.md).
Design docs live in [`docs/`](docs). Licensed under [MIT](LICENSE).
