# Swarmy user guide

[Install and quick start](../README.md)

## Lead modes and permissions

Use `Shift+Tab` on a project to switch between **Active Lead** and **Delegate**.
An eligible Active Lead can run checks and make small edits in the project
checkout. Delegate mode plans and hands work off to threads. Remote leads and
harnesses that can edit without asking always use Delegate mode.

Editing threads use separate Git worktrees. Worker permissions and the finish
policy are separate settings. Choose **Ask** to review worker permission
requests. With the default **Manual** finish policy, use **Apply** to bring a
finished thread's changes into your checkout.

Use `Ctrl+T` for the shared task board and team mailbox. Use `Shift+Tab` on a
thread to enter Plan mode, then `/approve` when you are ready for it to edit.

## Project Sharing (E2EE)

Collaborate on the same repository in real time **without sharing subscriptions or syncing raw git trees**:

- Each teammate runs their own Swarmy daemon, coordinator, agents, and worktrees. Incoming teammate messages appear with `@handle` badges and leave your coordinator idle.
- **Read-only teammate threads & conflict radar:** Teammates' threads appear under `TEAMMATES (READ-ONLY)` (`@alex#1`) with live status, branch, touched files, and reports. Your coordinator and worker threads see `@alex#1` via `list_threads` / `read_thread` to avoid duplicating work, and local thread cards flag overlapping edits (`⚠ overlaps @alex#1: src/auth.rs`). All mutating tools hard-reject peer thread refs at the daemon layer.
- **Team chat without waking AI:** Prefix any message with `/say ...` to talk directly to teammates in the project chat.
- **Secret redaction + ChaCha20-Poly1305 E2EE:** API keys (`sk-*`, `ghp_*`, `AKIA*`, `Bearer …`, `*_SECRET=*`) and local filesystem paths are scrubbed when they match the redaction patterns, before encryption. Live tool-activity streaming is opt-in (off by default).
- **Two network modes (unified protocol):**
  - **Direct from this laptop** — zero VPS; embeds a room hub inside your daemon for Tailscale / WireGuard / LAN.
  - **Always-on Zero-Knowledge Relay** — run `swarmy relay --listen 0.0.0.0:7433` on any VPS or homelab (auto-detects both raw TCP and `wss://` WebSocket behind Cloudflare Tunnel, Caddy, or Nginx; never sees plaintext or room keys).

```sh
# Share a project (uses [share] in config.toml by default, or Direct laptop mode)
swarmy share start my-app
swarmy share start my-app --direct                     # one-off Direct laptop room
swarmy share start my-app --relay wss://swarm.example.com

# Teammate joins on their own clone (or via TUI: Ctrl+K → Join shared project…)
swarmy join "swarm+wss://swarm.example.com/r/...#..." --handle alex

# Manage sharing
swarmy share status my-app
swarmy share activity my-app on|off
swarmy share revoke my-app                             # rotates 256-bit key immediately
swarmy share stop my-app
```

---

## Token Saver Mode & Context Handoff

Keep token usage lean without bloating agent prompts:

- **Normal mode (default):** Pure native harnesses with zero modifications.
- **Token Saver mode (`Ctrl+K → Switch to Token Saver mode` or `swarmy mod on`):** Lean zero-MCP bundle (`rtk` + `output-filter` + PATH shim) that compacts noisy test, build, git, and render logs while preserving every error line and saving raw logs to `/tmp`.
- **Token Saver + Code MCPs (`swarmy mod on --code-mcps`):** Optional second tier adding Serena LSP, Context Mode, and Context7 for large codebases.
- **Context Handoff (`Ctrl+K → Handoff to fresh session` or `swarmy ctl handoff`):** Distills a long thread into a crisp handoff summary and resets its session cleanly.

---

## Multi-Account Profiles & Remote SSH Harnesses

**Multiple accounts per provider** (isolated vendor homes + automatic quota fallback):
```sh
swarmy account add codex work --default
swarmy account add codex perso
swarmy account list
```

**Remote SSH harnesses & remote daemons** (run heavy work on a homelab or cloud box):
```sh
swarmy remote add homelab-vpn claude
swarmy remote probe homelab-vpn-claude
swarmy --remote homelab-vpn            # attach local TUI to a persistent remote daemon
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
swarmy ctl gc --dry-run --strip-artifacts   # preview savings (keeps source commits intact)
swarmy ctl gc --strip-artifacts             # strip idle build caches & prune orphans
```

---

## Configuration

`~/.config/swarmy/config.toml` (everything is optional; defaults work out of the box):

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
swarmy                                          Launch TUI (opens Setup wizard on first run)
swarmy setup                                     Run the interactive setup wizard anytime
swarmy --remote <ssh-host>                       Attach local TUI to a remote Swarmy daemon

swarmy ctl status | harnesses | projects         Inspect daemon & projects
swarmy ctl delete <project>                      Delete a project from Swarmy (keeps folder)
swarmy ctl send <project> "<message>"            Send a message (or "/say …") to project chat
swarmy ctl threads <project>                     List project threads
swarmy ctl thread-send <project> <n> "<msg>"     Message or steer thread #n directly
swarmy ctl policy <project> <policy> [--command] Set finish policy (manual | local-check | merge-request)
swarmy ctl permissions <project> auto|ask        Set worker thread permission policy
swarmy ctl handoff <project> <n>                 Distill & reset a bloated thread session
swarmy ctl gc [--dry-run] [--strip-artifacts]    Reclaim worktree disk space
swarmy ctl daemon-restart                        Restart the background daemon cleanly

swarmy share start|status|activity|revoke|stop   Manage E2EE project sharing
swarmy join <invite-link> [--handle <name>]      Join a teammate's shared project
swarmy relay [--listen 0.0.0.0:7433]             Run a zero-knowledge TCP + WebSocket relay

swarmy mod on|off|list|enable|disable            Manage Token Saver mode
swarmy account list|add|login|probe|default|rm   Manage isolated multi-account profiles
swarmy remote list|add|probe|remove|bootstrap    Manage remote SSH harnesses
```
