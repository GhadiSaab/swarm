<div align="center">

# ✧ s w a r m ✧

**One terminal. Every AI coding agent you already pay for.<br>A coordinator that hands out the work.**

swarm is a terminal app where each project gets a **coordinator** you talk to.
It answers the small things itself and hands every real task to a **thread**:
a real agent harness (Claude Code, Codex, Copilot CLI, Antigravity, OpenCode)
running on *your own* subscription, in its own copy of the project.

[![License: MIT](https://img.shields.io/badge/license-MIT-ffc66b)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-stable-7aa8ff)](https://www.rust-lang.org)
[![ACP](https://img.shields.io/badge/speaks-Agent%20Client%20Protocol-6bffb0)](https://agentclientprotocol.com)
![Status](https://img.shields.io/badge/status-early%20preview-ff6b9d)

<img src="docs/media/project.png" alt="A swarm project: the coordinator's chat on the left, thread cards on the right" width="900">

</div>

---

## Why swarm?

You probably have more than one AI subscription. Each lives in its own terminal,
with its own sessions, and you are the one copying context between them.

swarm puts them behind one conversation:

- **Start a project by typing what you want.** No setup, no roles, no config forms.
- **The coordinator splits the work.** "Two jobs" becomes two threads, each on the
  agent that suits it, or on the one you name ("do this with Codex").
- **Threads keep working when you close the terminal.** Come back to a summary.
- **Nothing lands in your folder until you say so.** Every editing thread works in
  its own git worktree; you click **Apply**, or let a check or CI merge it for you.

It drives the agents' own CLIs over the
[Agent Client Protocol](https://agentclientprotocol.com), so it uses the
subscriptions and logins you already have, and any new ACP agent works with five
lines of config.

## A tour

<table>
<tr>
<td width="50%"><img src="docs/media/home.png" alt="Home"></td>
<td width="50%"><img src="docs/media/thread.png" alt="A thread"></td>
</tr>
<tr>
<td><b>Home.</b> “What are you working on?” Type, press Enter, and you are in a new
project. Each project is a star that lights up when something is going on.</td>
<td><b>A thread.</b> Click any card to talk to that agent directly: what the
coordinator asked, what it is doing, the files it touched.</td>
</tr>
</table>

**In the project** (top), the chat is on the left and the threads on the right.
Every card says what it is in plain words: *Working…*, *Done*, *Waiting for your
answer*. Results arrive in the chat with an **Apply** button.

### See a real session

<img src="docs/media/walkthrough.gif" alt="A recorded session" width="820">

A real run on cheap models: Claude Haiku coordinates, Copilot and Codex do the
work. Two jobs, steering one thread directly, Apply, closing swarm while a third
job runs, and coming back to its summary.

## How it works

```mermaid
flowchart LR
    you([You]) -- talk --> tui[swarm TUI]
    tui <-- Unix socket --> d[swarm daemon]
    d -- ACP --> coord[Coordinator<br/>e.g. Claude Code]
    coord -- "MCP tools<br/>start_thread, message_thread, …" --> d
    d -- ACP --> t1[Thread: Codex]
    d -- ACP --> t2[Thread: Copilot]
    d -- ACP --> t3[Thread: Antigravity]
    t1 & t2 & t3 -- work in --> wt[(their own<br/>git worktrees)]
    wt -- "Apply / check / CI" --> repo[(your project)]
```

- **The daemon** keeps projects, threads and chats in SQLite and stays up when you
  close the TUI.
- **The coordinator** is a normal agent session that gets a handful of swarm tools
  (start a thread, message one, read its report, keep project memory). It runs in a
  scratch folder of its own and only reads your project.
- **Threads** are full agent sessions in their own worktree on a
  `swarm/<project>/<thread>` branch. Their reports go back to the coordinator, which
  tells you what happened.

## Quick start

**1. Install swarm** (Linux; needs a recent stable Rust and `git`):

```sh
cargo install --git https://github.com/GhadiSaab/swarm
```

**2. Make sure at least one supported agent CLI is installed.** Use the ones you already have:

| Agent | What swarm runs | Protocol |
|---|---|---|
| Claude Code | `claude` (native `stream-json`) | built in (no adapter needed) |
| Codex | `codex app-server` (native JSON-RPC) | built in (no adapter needed) |
| GitHub Copilot CLI | `copilot --acp` | built-in ACP |
| Antigravity | `agy acp` | built-in ACP |
| OpenCode | `opencode acp` | built-in ACP |

Log in to each one the way you normally do; swarm never sees your credentials. Any other ACP agent also works with five lines of config (and setting `command = ["claude-code-acp"]` or `["codex-acp"]` automatically falls back to ACP if preferred).

**3. Run it inside a project folder:**

```sh
cd ~/code/my-app
swarm
```

The first run writes `~/.config/swarm/config.toml` (every setting commented out)
and tells you which agents it found.

## Talking to it

```text
› Ship the pricing page: build it, fix the webhook bug, and update the docs.
```

- **Pick the agent** by naming it: *“with codex, …”*. Otherwise the coordinator
  follows your routing rules (heavy coding → Codex, cheap lookups → Copilot, …).
- **Follow up** in the project chat; the coordinator sends it to the thread already
  on that subject.
- **Steer a thread** by opening its card and typing there.
- **Mouse everywhere**: cards, buttons, the coordinator menu, scrolling.

## When a thread is done

Each project has a *finish policy*:

| Policy | What happens |
|---|---|
| `manual` (default) | The result shows an **Apply** button. Conflicts? The thread rebases itself, then it applies. |
| `local-check` | swarm runs your check (`cargo test`, `npm test`, …) in the thread's worktree and merges when it passes. Failures go back to the thread to fix (twice, then it asks you). |
| `merge-request` | swarm pushes the branch, opens a PR (`gh`) or MR (`glab`), waits for CI, merges, and updates your folder. CI failures go back to the thread. |

```sh
swarm ctl policy "Pricing page launch" local-check --command "cargo test"
swarm ctl permissions "Pricing page launch" ask    # threads ask before acting
```

## What swarm promises

- Your project folder is **never edited by a thread**: editing threads get a worktree
  (or a plain copy outside git), read-only threads get the agent's read-only mode.
- **Apply never overwrites your work**: unsaved edits to the same files, or a merge
  or rebase of yours in progress, stop it with a plain explanation.
- The coordinator **can't change files**: it runs in its own folder, and swarm
  rejects any edit or command it asks permission for.
- **Local only**: a Unix socket, no network listeners. swarm stores no credentials.
  The only network action it starts itself is pushing a branch for `merge-request`.
- **Your commits look like yours**: no AI attribution in commits or PR descriptions.

## Configuration

```toml
# ~/.config/swarm/config.toml
routing_rules = "heavy coding → codex; cheap lookups → copilot; planning and writing → claude"

[defaults]
coordinator = "claude"
finish_policy = "manual"     # or "merge-request", or { kind = "local-check", command = "cargo test" }
permission_policy = "auto"   # or "ask"

# any ACP agent:
[[harnesses]]
id = "my-agent"
name = "My Agent"
command = ["my-agent", "acp"]
model = "small-and-fast"
color = "#c792ea"
coordinator = true
```

## The `ctl` command

Everything the TUI does is also scriptable:

```text
swarm ctl status | harnesses | projects
swarm ctl send <project> "<message>"           swarm ctl messages <project>
swarm ctl threads <project>                    swarm ctl thread-send <project> <n> "<message>"
swarm ctl policy <project> <policy> [--command]
swarm ctl permissions <project> auto|ask
swarm ctl daemon-restart
```

Add `--json` for machine output.

## How it's tested

swarm is tested the way people use it. Each feature has an end-to-end scenario in
[`tests/e2e`](tests/e2e) that starts the real daemon, drives the real TUI in tmux
(typing, clicking with SGR mouse events, reading the screen) and checks the result.
A scripted fake ACP agent makes almost all of them free to run:

```sh
bash tests/e2e/m3_thread_screen.sh      # one scenario
for t in tests/e2e/m*.sh tests/e2e/final_*.sh; do bash "$t" || break; done
```

`tests/e2e/walkthrough.sh` runs the whole story on real agents with cheap models.

## Roadmap

- Several accounts per agent (two Codex accounts, side by side, with fallback when
  one hits its limit)
- A settings screen for policies and routing rules
- macOS and Windows
- Deleting and archiving threads; cleaning up applied worktrees

## Contributing

Issues and pull requests are welcome; see [CONTRIBUTING.md](CONTRIBUTING.md).
The design lives in [`docs/superpowers/specs`](docs/superpowers/specs) and the
build plan in [`docs/superpowers/plans`](docs/superpowers/plans).

## License

[MIT](LICENSE)
