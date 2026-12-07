# Swarm Roadmap: Agent Teams Experience & Real-World Fixes

> **Goal:** Make Swarm feel as fluid and capable as **Claude Code Agent Teams**—while keeping Swarm's core advantages: multi-provider (Claude, Codex, Copilot, Antigravity, homelab SSH), multi-project, and real-time E2EE multi-person collaboration.
>
> This document describes **what to build and the user experience we want** (not low-level implementation details), grouped into four phases.

---

## Phase 1 — Active Lead / Delegate Mode & High-Impact Friction Fixes

### 1. Active Lead vs. Delegate Mode (`Shift+Tab`)
- **Problem:** Forcing the coordinator to always be read-only in a scratch folder causes constant false-positive permission blocks on routine checks and git/GitHub actions (e.g. checking GitHub issues, pushing a thread's branch, or opening a PR) and adds friction for quick tasks.
- **Idea:** Give the coordinator two modes you can toggle live with `Shift+Tab` (just like Claude Code Agent Teams):
  - **Active Lead (default):** Runs in the project repo; can read files, run repo/CLI actions (`git`, `gh`, opening PRs, running tests), and make small direct edits when no active teammate owns those files, while delegating parallel/heavy work to teammates.
  - **Delegate Mode:** Locks the Lead strictly to orchestration and planning so it never touches code directly and delegates all implementation to isolated teammates.

### 2. Stop False `"Operation cancelled by user"` Aborts
- **Problem:** When a permission check blocks a command (especially on Copilot or read-only research threads—for example, trying to push a branch or open a PR), the entire turn aborts with `"Operation cancelled by user"` even though the user never cancelled anything.
- **Idea:** Blocked actions should fail gracefully with a clear refusal reason so the agent can adapt and continue its turn—never silently abort as a fake user cancellation. Routine inspection chains (like checking git status, directory listings, and GitHub issues) should work smoothly without tripping false blocks.

### 3. Lightweight Delegation Briefs (Pointers over Payloads)
- **Problem:** Today the coordinator deep-reads dozens of files before spawning a thread and writes a massive 6,000–7,000+ character technical spec—burning huge coordinator tokens, polluting the coordinator's long-lived context, and paying a double-reading tax because the worker still reads the same files itself.
- **Idea:** Follow progressive disclosure ("pointers over payloads") when the Lead delegates to teammates:
  - Send a tight, focused brief: **objective + starting file/issue pointers + non-obvious user constraints + definition of done**, letting the teammate do the deep reading in its own disposable context window.
  - Only include a richer upfront interface contract when splitting one coupled feature across multiple parallel teammates so their pieces fit together without colliding.

### 4. Safe `/` Commands on the Home Screen
- **Problem:** Typing `/exit` (or an unrecognized `/command`) on the Home prompt accidentally creates a brand-new project named `"exit"` in the current folder.
- **Idea:** Support `/exit` and `/quit` cleanly on Home, and never treat an unrecognized `/...` command as a new project prompt—show a clear hint or command list instead.

### 5. Real Thread Cleanup (Archive / Delete)
- **Problem:** Asking to remove stale or dead threads only stops them—they stay in the sidebar forever as clutter.
- **Idea:** Support archiving or deleting finished/dead threads, available both directly in the TUI (quick keybind) and to the Lead when the user asks to clean up stale threads.

---

## Phase 2 — Live Teammate Observability & In-Place Switching

### 6. Live Teammate Inspection & Error Visibility
- **Problem:** The Lead is blind to what a running teammate is doing right now—it can't tell if a teammate is stuck retrying transient API errors or what direction it chose without waiting for the entire turn to end.
- **Idea:**
  - Let the Lead peek at a running teammate's recent live output, tool failures, retry loops, and idle duration mid-turn.
  - Surface transient retries and stalled-agent states clearly in the UI and in the Lead's view of a thread so it can diagnose problems accurately.

### 7. In-Place Model & Harness Switching
- **Problem:** When a teammate stalls or hits provider issues and the user wants to switch it to another model or harness (e.g. switching from one Copilot model to a faster one), Swarm can't swap it in place—forcing a brand-new thread and manually copying files from the old worktree.
- **Idea:** Allow switching a teammate's model or harness **in place**, preserving the same branch, worktree, and history, with an automatic context handoff so it continues seamlessly where the previous model left off.

### 8. Fluid In-Process Agent Switching & Controls
- **Problem:** Navigating between the Lead and multiple running teammates should feel effortless and immediate.
- **Idea:** Match the ergonomic Agent Teams controls:
  - Cycle directly between the Lead and active teammates (`Shift+Down` / `Shift+Up`).
  - Press `Esc` to cleanly interrupt a teammate's current turn without destroying the teammate.
  - Press `x` to cleanly shut down/stop a selected teammate.

---

## Phase 3 — Core Agent Teams Primitives

### 9. Shared Project Task Board (`Ctrl+T`)
- **Problem:** Teammates only work on one-off prompts handed down by the Lead and sit idle once finished until manually prompted again.
- **Idea:** Add a shared per-project Task Board toggled with `Ctrl+T`:
  - Tasks have clear states (`pending`, `in progress`, `blocked`, `done`) and optional dependencies between tasks.
  - The Lead can create, organize, and assign tasks.
  - Teammates can see the board and automatically claim the next unblocked task when they finish their current one, without double-claiming.

### 10. Teammate Plan-Approval Gate
- **Problem:** For risky or complex changes, letting a teammate immediately edit code and burn tokens can waste effort if the approach is wrong.
- **Idea:** Allow spawning a teammate (or toggling one with `Shift+Tab`) in **Plan Mode**:
  - The teammate researches read-only and produces a concrete plan.
  - It pauses for approval from the Lead (or the user)—who can either approve it to proceed into implementation or send feedback for revisions.

### 11. Named Team Mailbox & Broadcast
- **Problem:** Inter-agent coordination is tied to numeric thread IDs and single-target messages.
- **Idea:** Give teammates clear roles/names (`@lead`, `@researcher`, `@backend`, etc.) with a visible inbox/mailbox for direct peer-to-peer messages and team-wide broadcasts, while keeping messages transparent in the UI.

---

## Phase 4 — Workspaces, PR-First Flow, Cost Guardrails & E2EE Polish

### 12. Eliminate Worktree Disk Bloat & Large Non-Git Folder Crashes
- **Problem:** Duplicating build caches (`target/`, `output/`, `dl/`, `node_modules/`) across worktrees eats gigabytes of disk silently, and large non-git folders (like video/media projects) fail to start threads because Swarm tries to deep-copy gigabytes of files.
- **Idea:**
  - Share/symlink heavy build and media directories across worktrees instead of duplicating them.
  - Support a zero-copy mode for large non-git projects (especially read/research tasks) instead of failing on copy size limits.
  - Show worktree disk usage in the TUI with an easy one-action cleanup.

### 13. PR-First Finish Flow Alongside `Apply`
- **Problem:** In real workflows, teams often ship teammate work via Pull Requests rather than merging directly into the local working tree via `Apply`.
- **Idea:** Make **"Push & Open/Update PR"** and **"Clean up worktree after merge"** first-class finish actions right alongside `Apply`.

### 14. Reliable Token/Cost Telemetry & Runaway Guardrails
- **Problem:** Token and cache reporting is inconsistent across providers (some report zero cached tokens or zero cost), and high-reasoning threads can burn millions of tokens unnoticed.
- **Idea:**
  - Report accurate token usage, prompt-cache hits, and estimated cost consistently across every harness.
  - Add configurable per-thread token warnings or auto-pause guardrails before a runaway thread burns through a huge budget.
  - Give the Lead a clean way to hand off / reset its own context when a long project session gets heavy, and keep thread finish reports concise by default (with full details fetched on demand).

### 15. E2EE Multi-Person Sharing Resilience
- **Problem:** Rejoining a shared room can leave duplicate teammate thread entries, missed messages aren't caught up after laptop sleep/reconnect, and Conflict Radar alerts on overlapping files without letting teammates inspect each other's diff.
- **Idea:**
  - Keep a stable teammate identity across reconnects so peer threads update cleanly without duplicates.
  - Catch up missed team chat and thread updates automatically when a teammate reconnects after being offline.
  - Let teammates inspect read-only diffs of overlapping peer threads when Conflict Radar fires.

### 16. Smooth Daemon Restart Recovery & Consistent Streaming Formatting
- **Problem:** Restarting the daemon leaves previously working threads halted until manually nudged, and streaming text around tool calls occasionally glues sentences together without spacing on some providers.
- **Idea:**
  - Offer clean automatic or one-click resume for threads interrupted by a daemon restart.
  - Ensure consistent paragraph spacing around tool calls across all harnesses.

### 17. Deep Audit of Coordinator Token Management
- **Problem:** While thread token budgets, handoffs, and report clipping exist, coordinator-side token consumption has not been deeply audited yet (system prompt size, batched thread report payloads, MCP tool result sizes like `diff_thread` / `read_thread`, prompt caching hit rate, and when the coordinator should auto-compact or hand off).
- **Idea:**
  - Measure real token breakdown per coordinator turn across Claude, Codex, and Copilot (static system prompt + MCP schema overhead vs conversation history vs thread reports vs tool outputs).
  - Verify prompt-cache stability on the coordinator (avoid mutating early prompt prefixes between turns so cached input tokens stay high).
  - Add clear visibility into coordinator context pressure + smart automatic/suggested handoff thresholds and budget caps for the coordinator itself.
