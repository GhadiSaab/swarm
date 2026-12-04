# Swarm

## Verification

- Run `just check` for fast iteration.
- Run `just check-all` before finishing.

## Architecture and boundaries

- `crates/swarm-protocol/` owns shared DTOs, typed MCP arguments, and tool caller roles. Keep it independent of the daemon, store, and TUI.
- `src/daemon/` owns orchestration and state changes. Route workspace mutations through `src/daemon/worktree.rs` and `src/daemon/threads/workspace.rs`. Apply and cleanup require a validated writable workspace.
- `src/store.rs` owns SQLite and migrations. Use typed Store methods for persistence, including updates that change several workspace fields together.
- `src/tui/` renders protocol data and sends commands through `src/ipc.rs`. Keep daemon and store access behind IPC.

## Verification safeguards

- Never edit `scripts/policy-baseline.json`, `tests/e2e/holdouts.txt` or its fixtures, `justfile`, or `.github/CODEOWNERS` to bypass a failure. Fix the underlying issue and report any failure that remains.

## Completion

- **Commands run** — list the exact verification commands you ran.
- **Results** — give the outcome of each command, including any failures or checks you could not run.
