#!/usr/bin/env bash
# M6 scenario: first run with empty XDG dirs. swarm writes a commented config.toml, and
# Home says once which harnesses it found and which are missing. No tokens.
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

cfg="$XDG_CONFIG_HOME/swarm/config.toml"
rm -f "$cfg"

# a PATH where only some harness commands exist: claude-code-acp, codex-acp, copilot
bin="$E2E_TMP/bin"; mkdir -p "$bin"
for c in claude-code-acp codex-acp copilot; do printf '#!/bin/sh\nexit 1\n' > "$bin/$c"; chmod +x "$bin/$c"; done
sysdirs="$(dirname "$(command -v tmux)"):$(dirname "$(command -v git)"):$(dirname "$(command -v sh)")"
export PATH="$E2E_ROOT/target/debug:$bin:$sysdirs"

tui_start 120 36 "$E2E_TMP"
wait_for 's w a r m' 15 || fail "Home not shown on first run"

# 1. the config file was written, commented, and is valid
[ -f "$cfg" ] || fail "no config.toml written"
grep -q '^#' "$cfg" || fail "config.toml has no comments"
grep -q 'coordinator' "$cfg" || fail "config.toml lacks the coordinator setting"
ctl harnesses | jq -e '.harnesses | length >= 5' >/dev/null || fail "written config does not load"

# 2. Home says what it found, once
wait_for 'Found: Claude, Codex, Copilot · Missing: Antigravity, OpenCode' 5 || fail "found/missing line: $(screen | grep -i found)"

# 3. the next launch is a normal Home
press C-c
for _ in $(seq 50); do tmux has-session -t "$E2E_SESSION" 2>/dev/null || break; sleep 0.1; done
tui_start 120 36 "$E2E_TMP"
wait_for 's w a r m' 15 || fail "Home not shown on second run"
sleep 0.5
assert_screen 'Found:' && fail "found/missing line shown again"
press C-c
echo "PASS m6_first_run"
