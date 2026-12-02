#!/usr/bin/env bash
# M5 scenario: a thread's agent process dies mid-turn → the card says so in plain words
# and waits; the user's next message starts it again. Fake agents only (no tokens).
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

fake="$E2E_ROOT/tests/e2e/fake-acp-agent.py"
cfg="$XDG_CONFIG_HOME/swarm/config.toml"
wait_cmd() { # <timeout_s> <shell condition>
  local t="$1" i=0; shift
  while [ "$i" -lt $((t * 10)) ]; do eval "$*" >/dev/null 2>&1 && return 0; sleep 0.1; i=$((i + 1)); done
  echo "wait_cmd timed out: $*" >&2; return 1
}
card_col() { screen | cut -c80-; }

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
id = "fake-copilot"
name = "Copilot"
command = ["$fake"]
color = "#aaaaaa"
env = { FAKE_MODE = "echo", FAKE_NAME = "fake-copilot", FAKE_DELAY = "8" }
CFG

tui_start 120 40 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"
type_text 'CALL start_thread {"title":"Long job","harness":"fake-copilot","task":"do the long job","readonly":true}'
press Enter
wait_for 'on Copilot' 10 || fail "thread card missing"
pid="$(ctl projects | jq -r '.projects[0].id')"

# 1. kill the agent process mid-turn
wait_cmd 10 '[ "$(ctl threads $pid | jq -r ".threads[0].agent_pid // empty")" != "" ]' || fail "no agent pid: $(ctl threads $pid)"
apid="$(ctl threads "$pid" | jq -r '.threads[0].agent_pid')"
sleep 1; kill -9 "$apid" || fail "could not kill $apid"

# 2. the card waits for the user and says what happened
wait_cmd 15 '[ "$(ctl threads $pid | jq -r ".threads[0].status")" = needs_you ]' || fail "not waiting: $(ctl threads $pid)"
wait_cmd 5 'card_col | grep -q "Waiting for your answer"' || fail "card not waiting: $(card_col)"
wait_cmd 5 'card_col | grep -q "Copilot stopped"' || fail "card lacks the reason: $(card_col)"
ctl threads "$pid" | jq -e '.threads[0].error | test("Copilot stopped unexpectedly")' >/dev/null || fail "error text: $(ctl threads $pid)"
ctl status | jq -e '.running == true' >/dev/null || fail "daemon died with the agent"

# 3. a message starts it again, and it answers
press Down; press Enter
wait_for '◆ Long job' 5 || fail "thread did not open"
wait_for 'Copilot stopped unexpectedly' 5 || fail "thread screen lacks the reason"
type_text 'are you back?'; press Enter
wait_for 'fake-copilot heard: are you back\?' 30 || fail "restarted thread did not answer"
wait_cmd 10 '[ "$(ctl threads $pid | jq -r ".threads[0].status")" = done ]' || fail "not Done after restart"
[ "$(ctl threads "$pid" | jq -r '.threads[0].agent_pid')" != "$apid" ] || fail "same pid after restart"

press Escape; press Escape; wait_for 'your projects' 10 || fail "Esc did not go Home"
echo "PASS m5_crash"
