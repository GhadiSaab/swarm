#!/usr/bin/env bash
# M12 scenario: Opt-in Token-Saver Mods (Normal default, global/project toggles, compact-run,
# TUI Mods modal) and lossless in-place Thread Handoff. Fake agents only (no tokens).
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

fake="$E2E_ROOT/tests/e2e/fake-acp-agent.py"
cfg="$XDG_CONFIG_HOME/swarm/config.toml"
flog="$E2E_TMP/fake.log"

wait_cmd() {
  local t="$1" i=0; shift
  while [ "$i" -lt $((t * 10)) ]; do eval "$*" >/dev/null 2>&1 && return 0; sleep 0.1; i=$((i + 1)); done
  echo "wait_cmd timed out: $*" >&2; return 1
}

work="$E2E_TMP/work"; mkdir -p "$work"
sed -i 's/^coordinator = "claude"/coordinator = "fake-coord"/' "$cfg"
cat >> "$cfg" <<CFG

[[harnesses]]
id = "fake-coord"
name = "Fake Coord"
command = ["$fake"]
color = "#888888"
coordinator = true
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-coord" }

[[harnesses]]
id = "fake-dev"
name = "Fake Dev"
command = ["$fake"]
color = "#aaaaaa"
env = { FAKE_MODE = "echo", FAKE_NAME = "fake-dev", FAKE_LOG = "$flog" }
CFG

# 1. Default is strictly Normal mode (all 5 mods present, 0 enabled)
m0="$(swarm mod list --json)" || fail "swarm mod list failed"
[ "$(echo "$m0" | jq '.mods | length')" = 5 ] || fail "expected 5 mods: $m0"
[ "$(echo "$m0" | jq '[.mods[] | select(.enabled)] | length')" = 0 ] || fail "expected Normal mode (0 enabled): $m0"

# 2. Global enable + disable + reset
swarm mod enable output-filter --json | jq -e '.mods[] | select(.id == "output-filter" and .enabled == true)' >/dev/null \
  || fail "enabling output-filter failed"
swarm mod disable output-filter --json | jq -e '.mods[] | select(.id == "output-filter" and .enabled == false)' >/dev/null \
  || fail "disabling output-filter failed"

# 3. Built-in `swarm compact-run` strips noisy passing lines, preserves errors & exit code, saves raw log
cr_out="$(swarm compact-run -- python3 -c '
import sys
for i in range(120):
    print(f"test suite::ok_{i} ... ok")
print("error[E0001]: real compiler failure")
sys.exit(7)
' 2>&1)"
cr_rc=$?
[ "$cr_rc" = 7 ] || fail "compact-run did not preserve exit code 7 (got $cr_rc)"
echo "$cr_out" | grep -q "error\[E0001\]: real compiler failure" || fail "compact-run dropped error line: $cr_out"
echo "$cr_out" | grep -q "full raw log" || fail "compact-run did not save raw log path: $cr_out"

# 4. Launch TUI, start a thread, test TUI Mods modal via Ctrl+K, and verify project override
tui_start 120 45 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"
type_text 'CALL start_thread {"title":"Heavy task","harness":"fake-dev","task":"do initial work"}'
press Enter
wait_for 'on Fake Dev' 15 || fail "thread card missing"
pid="$(ctl projects | jq -r '.projects[0].id')"
wait_cmd 20 '[ "$(ctl threads $pid | jq -r ".threads[0].status")" = done ]' || fail "thread did not finish"

# Open Ctrl+K -> Token-saver mode…
press C-k
wait_for 'Command Palette' 5 || fail "Ctrl+K palette did not open"
type_text 'Token-saver mode'
wait_for 'Token-saver mode.*Switch between Normal' 5 || fail "Token-saver mode missing from Ctrl+K palette"
press Enter
wait_for 'Mode  Normal' 5 || fail "Mods modal did not open in Normal mode"
wait_for 'Token Saver' 5 || fail "Token Saver bundle toggle missing"
wait_for 'Swarm Output Filter' 5 || fail "Output Filter mod missing in modal"
# Press 't' to switch to lean Token Saver (zero MCP overhead: rtk + output-filter)
press t
wait_for 'Mode  ★ Token Saver' 15 || fail "t did not activate lean Token Saver mode"
swarm mod list --project "$pid" --json | jq -e '.project_override == true and ([.mods[] | select(.enabled)] | length) == 2' >/dev/null \
  || fail "Lean Token Saver bundle did not enable exactly 2 mods (rtk + output-filter)"
# Press 'c' to upgrade to Token Saver + Code MCPs (all 5 enabled)
press c
wait_for 'Mode  ⚡ Token Saver' 15 || fail "c did not activate Token Saver + Code MCPs mode"
swarm mod list --project "$pid" --json | jq -e '.project_override == true and ([.mods[] | select(.enabled)] | length) == 5' >/dev/null \
  || fail "Token Saver + Code MCPs bundle did not enable all 5 mods"
# Press 'n' to switch cleanly back to Normal mode
press n
wait_for 'Mode  Normal' 5 || fail "n did not switch back to Normal mode"
press Escape
sleep 0.3

# 5. Thread Handoff: distills summary, clears acp_session_id, next message boots fresh seeded session
old_sid="$(python3 -c "import sqlite3; db=sqlite3.connect('$XDG_DATA_HOME/swarm/swarm.db'); print(db.execute('SELECT acp_session_id FROM threads WHERE project_id=$pid AND number=1').fetchone()[0])")"
[ -n "$old_sid" ] && [ "$old_sid" != "None" ] || fail "expected initial acp_session_id, got $old_sid"

swarm ctl handoff "$pid" 1 || fail "ctl handoff failed"
wait_cmd 20 'ctl thread-messages $pid 1 | jq -e ".messages | any(.body | contains(\"Handed off to a fresh session\"))"' \
  || fail "handoff completion note never appeared: $(ctl thread-messages $pid 1)"
wait_cmd 10 '[ "$(ctl threads $pid | jq -r ".threads[0].status")" = done ]' || fail "thread not Done after handoff"
cleared_sid="$(python3 -c "import sqlite3; db=sqlite3.connect('$XDG_DATA_HOME/swarm/swarm.db'); print(db.execute('SELECT acp_session_id FROM threads WHERE project_id=$pid AND number=1').fetchone()[0])")"
[ "$cleared_sid" = "None" ] || fail "handoff did not clear acp_session_id (got $cleared_sid)"

# Next turn boots a brand-new session seeded with the handoff summary (`fake-acp-agent` appends `[with history]` when seeded)
swarm ctl thread-send "$pid" 1 "continue cleanly" >/dev/null || fail "thread-send after handoff failed"
wait_cmd 20 'ctl thread-messages $pid 1 | jq -e ".messages | any(.role == \"thread\" and (.body | contains(\"continue cleanly [with history]\")))"' \
  || fail "fresh post-handoff session was not seeded with handoff summary: $(ctl thread-messages $pid 1)"

echo "PASS m12_mods_and_handoff"
