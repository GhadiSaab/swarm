#!/usr/bin/env bash
# M6 scenario: first run with empty XDG dirs. swarm writes a commented config.toml, and
# the setup wizard shows installed harnesses on the first launch. No tokens.
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

cfg="$XDG_CONFIG_HOME/swarmy/config.toml"
rm -f "$cfg"

# a PATH where only some harness commands exist: claude, codex, copilot
bin="$E2E_TMP/bin"; mkdir -p "$bin"
for c in claude codex copilot; do printf '#!/bin/sh\nexit 1\n' > "$bin/$c"; chmod +x "$bin/$c"; done
sysdirs="$(dirname "$(command -v tmux)"):$(dirname "$(command -v git)"):$(dirname "$(command -v sh)")"
export PATH="$bin:${E2E_BIN_DIR:-$E2E_ROOT/target/debug}:$sysdirs"

tui_start 120 36 "$E2E_TMP"
wait_for 'Welcome to swarmy' 15 || fail "setup wizard not shown on first run"
wait_for 'Detected 3 ready AI CLI' 5 || fail "setup did not identify the three available harnesses"
for harness in Claude Codex Copilot; do
  assert_screen "$harness.*Ready" || fail "setup did not show $harness as ready"
done
for harness in Antigravity OpenCode; do
  assert_screen "$harness.*Not installed" || fail "setup did not show $harness as missing"
done
press Escape
wait_for 's w a r m' 10 || fail "skipping setup did not open Home"

# 1. the config file was written, commented, and is valid
[ -f "$cfg" ] || fail "no config.toml written"
grep -q '^#' "$cfg" || fail "config.toml has no comments"
grep -q 'coordinator' "$cfg" || fail "config.toml lacks the coordinator setting"
ctl harnesses | jq -e '.harnesses | length >= 5' >/dev/null || fail "written config does not load"

# 2. After skipping setup, the next launch goes straight to Home.
press C-c
for _ in $(seq 50); do tmux has-session -t "$E2E_SESSION" 2>/dev/null || break; sleep 0.1; done
tui_start 120 36 "$E2E_TMP"
wait_for 's w a r m' 15 || fail "Home not shown on second run"
sleep 0.5
if screen | grep -q 'Welcome to swarmy'; then fail "setup wizard shown again"; fi
press C-c
echo "PASS m6_first_run"
