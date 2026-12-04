# Contributing to swarm

Install the pinned Rust toolchain through rustup. For the Linux end-to-end checks, install
Git, tmux, jq, ripgrep, Python 3, and the standard GNU command-line tools.

Run `just check` before pushing. If you have no `just` installation, run `bash scripts/verify.sh`.
It checks formatting, Clippy, dependency boundaries, new suppressions, Rust tests, and three
fake-agent smoke scenarios against one built binary. It prints the artifact directory, which
holds the Clippy diagnostics, scenario output, captured terminal panes, and daemon logs.

## Behavior changes

Add or extend a scenario that fails before your change and passes afterward. A scenario starts
the real daemon with temporary XDG state and drives the real TUI in tmux. Use
`tests/e2e/fake-acp-agent.py` for ACP tests and the local native protocol fixtures in
`src/agent/codex.rs` and `src/agent/claude.rs` for transport tests.

Run `just check-all` for the whole fake-agent suite. To check a specific scenario, run
`E2E_FAKE_ONLY=1 bash tests/e2e/<scenario>.sh`. Live-provider scenarios such as
`m3_coordinators.sh` and `walkthrough.sh` use live accounts and run explicitly. Those
scenarios can source an env file specified by `SWARM_E2E_ENV`.

The pull request holdout job uses the base branch's fixtures and runs them against the
candidate binary. It covers Apply, preservation of a user's merge, permission refusals,
cleanup and workspace recreation, and idle behavior. To reproduce it locally, build first
and run `bash scripts/verify-holdouts.sh <base-commit>`.

## Review rules

Keep UI copy plain and commit messages descriptive. Avoid AI-attribution trailers. Use the
workspace service for Git and filesystem changes, protocol types and IPC for TUI requests,
and checked errors at persistence boundaries. The verification policy rejects new lint
suppressions, panic shortcuts, and dependency bypasses. Get maintainer review before
changing the baseline or verification policy. Baseline entries represent existing sites.

`m6_visual.sh` writes captures to the verification artifact directory when run by
`just check-all`. Use `scripts/demo-screens.sh` to regenerate the README screenshots
with tmux, jq, Python 3, and Chromium.

Repository maintainers should require the three Verify checks and Code Owner approval in the
default-branch ruleset to make the workflow and holdout policy merge requirements. The holdout
job records the tested base revision and the candidate binary’s SHA-256 digest.
