#!/usr/bin/env bash
# M3 scenario: a thread on a harness that isn't installed shows a clear card instead of
# vanishing, and the daemon keeps running. Fake coordinator only (no tokens).
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

fake="$E2E_ROOT/tests/e2e/fake-acp-agent.py"
cfg="$XDG_CONFIG_HOME/swarmy/config.toml"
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
id = "ghost"
name = "Ghost"
command = ["does-not-exist-acp"]
color = "#999999"

[[harnesses]]
id = "ghostc"
name = "Ghost Coord"
command = ["does-not-exist-coord"]
color = "#999999"
coordinator = true
CFG

tui_start 120 40 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"

# "with ghost, say hi": the coordinator starts the thread on the missing harness
type_text 'with ghost, say hi ;; CALL start_thread {"title":"Say hi","harness":"ghost","task":"say hi"}'
press Enter
wait_for '← Projects' 10 || fail "project screen not opened"
pid="$(ctl projects | jq -r '.projects[0].id')"

# the card is there, waiting for the user, and says why in plain words
wait_for 'on Ghost' 10 || fail "no card for the missing harness"
wait_for '● Waiting for your answer' 10 || fail "card not 'Waiting for your answer'"
for _ in $(seq 50); do card_col | grep -q "on Ghost · Ghost isn't" && break; sleep 0.1; done
card_col | grep -q "on Ghost · Ghost isn't" || fail "card lacks the reason: $(card_col)"
assert_screen "Ghost isn't available: command not found" || fail "chat lacks the plain-words reason"
ctl threads "$pid" | jq -e '.threads[0] | .status == "needs_you" and (.error | test("command not found"))' >/dev/null \
  || fail "thread row wrong: $(ctl threads "$pid")"

# the coordinator was told too (its tool call did not fail silently)
ctl messages "$pid" | jq -r '.messages[].body' | grep -q 'start_thread -> ' || fail "coordinator got no tool result"

# opening the card shows the reason on the thread screen as well
press Down; press Enter
wait_for '◆ Say hi' 5 || fail "card did not open"
wait_for "Ghost isn't available: command not found" 5 || fail "thread screen lacks the reason"
assert_screen 'on Ghost ▾' || fail "thread header lacks the harness name"
press Escape

# the daemon is still fine
ctl status | jq -e '.running == true' >/dev/null || fail "daemon not answering"

# a missing coordinator harness: the dropdown says so, and a project using it says why
click_at() { local n line prefix; n="$(screen | grep -n -- "$1" | head -1 | cut -d: -f1)"; [ -n "$n" ] || return 1
  line="$(screen | sed -n "${n}p")"; prefix="${line%%"$1"*}"; click $(( ${#prefix} + 1 )) "$n"; }
click_at 'coordinator:' || fail "coordinator picker not clickable"
wait_for 'Ghost Coord' 5 || fail "dropdown lacks Ghost Coord"
screen | grep 'Ghost Coord' | grep -q 'not installed' || fail "dropdown does not say Ghost Coord is not installed"
press Escape
press Escape; wait_for 'your projects' 10 || fail "Esc did not go Home"
press C-c; sleep 0.5
sed -i 's/^coordinator = "fake-coord"/coordinator = "ghostc"/' "$cfg"
swarm ctl daemon-restart >/dev/null || fail "daemon-restart"
work2="$E2E_TMP/work2"; mkdir -p "$work2"
tui_start 120 40 "$work2"; wait_for 's w a r m' 15 || fail "Home not shown"
type_text 'hello'; press Enter
wait_for '← Projects' 10 || fail "project not opened"
wait_for "Ghost Coord isn't available: command not found \\(does-not-exist-coord\\)" 15 || fail "no plain reason for the missing coordinator"
screen | grep -q 'ran into a problem: spawning' && fail "raw spawn error shown"

press Escape; wait_for 'your projects' 10 || fail "Esc did not go Home"
echo "PASS m3_missing_harness"
