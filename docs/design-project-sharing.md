# RFC: Multi-Builder Project Sharing (Deferred — Open Questions & Design)

**Status:** Draft / Discovery (intentionally deferred until Remote Harnesses land and the security/collaboration questions below are decided).

## 1. Goal

Allow the owner of a `swarm` project to share that project with another human builder so both people can:
- Read the shared project chat, thread list, and thread transcripts in real time.
- Talk to the same project coordinator (and/or steer threads) from their own terminal (`swarm` TUI).
- Collaborate without stepping on each other's local files, credentials, or approvals.

---

## 2. Hard Questions to Answer Before Implementation

### A. Identity & Authentication
1. **How are builders identified and authenticated?**
   - Option 1: Tailscale identity (`WhoIs` over Tailscale IP / `tsnet`) — zero accounts/passwords, leverages existing VPN trust, ideal for homelab & small teams.
   - Option 2: SSH tunnel (`ssh -L` forwarding the daemon socket) — relies on SSH keys, zero new network listener on the daemon.
   - Option 3: mTLS / signed invite tokens over a relay or direct WireGuard/Tailscale socket.
2. **Attribution in chat & git:**
   - Every user message needs an explicit `author` (`ghadi`, `alex`) stored in SQLite (`messages.author`) and rendered in chat (`Ghadi`, `Alex`) AND passed to the coordinator (`[Ghadi says]: ...`) so the coordinator knows who asked for what.
   - Should commits created by threads carry the initiating builder's `git` author or the project owner's?

### B. Authorization & Permission Boundaries (Critical Safety!)
3. **Who owns execution & credentials?**
   - When Builder B asks the coordinator to start a thread on Owner A's machine, it spends **Owner A's AI subscription tokens** and executes **on Owner A's machine/homelab**.
   - Should guests have configurable roles?
     - `viewer` (read-only: watch chat, threads, diffs)
     - `collaborator` (can chat with coordinator & start read-only or sandboxed threads; **cannot** click `Apply` into Owner A's working tree or approve `Ask` permissions for shell commands)
     - `co-owner` (full control, including `Apply` and permission approvals)
4. **Permission prompts (`Ask` policy):**
   - If a thread triggers a shell/edit approval prompt, who can click **Allow**? Only the host machine owner, or any `co-owner`? What happens if two people click concurrently (first-write-wins + clear audit message `"Ghadi allowed: ..."` )?
5. **Preventing host escape:**
   - A shared project must be strictly scoped to a single `project_id` on the IPC layer (`Subscribe { project }`, `SendToCoordinator`, `OpenThread`, etc.) — a guest token/session must NEVER be able to call `ListProjects`, `OpenProject(other_id)`, `ListAccounts`, or `AddAccount` on the host daemon!

### C. Workspace & File Sync Model
6. **Where does the canonical git repository live?**
   - **Model 1 — Host-owned repo (simplest, safest first step):** Code & worktrees live on the host (e.g., `homelab-vpn` or Owner A's machine). Threads push branches (`swarm/<project>/<thread>`) to a shared git remote (GitHub/GitLab/Gitea) or create PRs; Builder B pulls branches locally when they want to inspect/edit in their own editor.
   - **Model 2 — Peer-synced worktrees:** Bidirectional sync between Owner A's and Builder B's local folders (much higher conflict risk if both edit dirty files simultaneously).
   - **Recommendation:** Start with **Model 1** (host-owned repo + git branches / PRs + inline diff viewer in TUI) so a guest can never corrupt the owner's uncommitted local edits.

### D. Coordinator Concurrency & Turn Ordering
7. **Two builders messaging the coordinator at once:**
   - The daemon already serializes coordinator turns via a FIFO queue (`Slot::turn`), which prevents races.
   - When Builder B sends a message while Builder A's turn is running, both TUIs should immediately see Builder B's queued message with author attribution and a live presence indicator (`2 viewing · Ghadi, Alex`).
   - **Away-mode rule:** `st.watchers` already counts connected `Subscribe` streams; a project is "watched" if *any* authorized builder is connected (or specifically if the owner is connected for auto-actions).

### E. Transport & Hosting Topology
8. **Where does the shared daemon run?**
   - **Option A — Homelab/cloud hub daemon:** A `swarm daemon` runs on `homelab-vpn` (always-on!); both builders connect their local TUI to it (`swarm --remote homelab-vpn` or per-project remote daemon bookmark). Works even when Owner A closes their laptop!
   - **Option B — Peer-to-peer share from laptop:** Owner A runs `swarm share <project>`, exposing a project-scoped tunnel/endpoint while their laptop is awake.
   - **Note:** Building **Remote Harnesses** first (and optionally Remote Daemon connectivity next) naturally lays the exact SSH/Tailscale transport foundation needed for Option A!

### F. Billing, Quotas & Audit Trail
9. **Audit log:** Record who triggered every `start_thread`, `apply`, `answer_permission`, and `set_coordinator` action (`actor` column on `messages` / audit table).
10. **Token/rate-limit fairness:** Optionally let a guest bring their own account profile (running on their own remote harness!) vs. using the host's accounts.

---

## 3. Recommended Sequence

1. **Now:** Build **Remote / Cloud / Homelab Harnesses** (`host = "homelab-vpn"`), verified end-to-end against `homelab-vpn`.
2. **Next (prerequisite for sharing):** Add an **Inline Diff Viewer** (so remote collaborators can review changes without needing local filesystem access) and **Project-Scoped Auth/Roles** on the IPC protocol.
3. **Then:** Revisit this RFC together, lock down answers to A–F, and build **Multi-Builder Project Sharing**.
