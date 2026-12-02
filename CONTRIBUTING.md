# Contributing to swarm

Thanks for helping. swarm is young, so small, focused changes are the easiest to
land.

## Getting set up

```sh
git clone https://github.com/GhadiSaab/swarm && cd swarm
cargo build
bash tests/e2e/m1_daemon.sh      # tmux, jq and python3 are needed for the scenarios
```

## How changes are tested

Every user-visible behavior has an end-to-end scenario in `tests/e2e/`. A scenario
starts the real daemon with throwaway XDG folders, drives the real TUI in tmux and
checks what is on screen and in `swarm ctl`. Most use `tests/e2e/fake-acp-agent.py`,
a scripted ACP agent, so they cost nothing to run.

When you change behavior:

1. Add or extend a scenario so that it fails without your change.
2. Make it pass.
3. Run the scenarios near your change (and ideally all of `tests/e2e/m*.sh`).

Unit tests are welcome for small pure functions, but a scenario is what shows a
feature works.

Scenarios that talk to real agents (`m3_coordinators.sh`, `walkthrough.sh`, the
real part of `m3_threads.sh`) read credentials from the environment; point
`SWARM_E2E_ENV` at an env file if you keep them in one.

## Style

- `cargo fmt` and `cargo clippy` before you push.
- UI copy is plain words, at most three key hints per screen, and everything you can
  click works with the mouse.
- Commit messages are plain and descriptive (`feat: …`, `fix: …`), with no
  AI-attribution trailers.

## Screenshots

`scripts/demo-screens.sh` renders the README screenshots from a scripted session
(no accounts needed; needs tmux and chromium).
