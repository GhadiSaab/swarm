#!/usr/bin/env bash
# M5 scenario: threads keep running with the TUI closed; the coordinator only summarizes
# while the user is away; Home shows what came in; after a daemon restart the thread
# continues (new session seeded with its history when the old one can't be resumed) and
# an open TUI picks the daemon back up. Fake agents only (no tokens).
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

fake="$E2E_ROOT/tests/e2e/fake-acp-agent.py"
cfg="$XDG_CONFIG_HOME/swarmy/config.toml"
flog="$E2E_TMP/coord.log"
wait_cmd() { # <timeout_s> <shell condition>
  local t="$1" i=0; shift
  while [ "$i" -lt $((t * 10)) ]; do eval "$*" >/dev/null 2>&1 && return 0; sleep 0.1; i=$((i + 1)); done
  echo "wait_cmd timed out: $*" >&2; return 1
}
msgs() { ctl messages "$pid" | jq -r '.messages[] | "\(.role)|\(.body)"'; }
quit_tui() { press C-c; for _ in $(seq 50); do tmux has-session -t "$E2E_SESSION" 2>/dev/null || return 0; sleep 0.1; done; return 1; }

work="$E2E_TMP/work"; mkdir -p "$work"
sed -i 's/^coordinator = "claude"/coordinator = "fake-coord"/' "$cfg"
cat >> "$cfg" <<CFG

[[harnesses]]
id = "fake-coord"
name = "Fake Coord"
command = ["$fake"]
color = "#888888"
coordinator = true
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-coord", FAKE_LOG = "$flog" }

[[harnesses]]
id = "fake-slow"
name = "Fake Slow"
command = ["$fake"]
color = "#aaaaaa"
env = { FAKE_MODE = "echo", FAKE_NAME = "fake-slow", FAKE_DELAY = "4" }
CFG

tui_start 120 40 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"

# 1. start a slow thread, then close the TUI right away
type_text 'CALL rename_project {"name":"Away demo"} ;; CALL start_thread {"title":"Slow report","harness":"fake-slow","task":"count the files"}'
press Enter
wait_for 'on Fake Slow' 10 || fail "thread card missing"
pid="$(ctl projects | jq -r '.projects[0].id')"
quit_tui || fail "TUI did not quit"

# 2. it finishes while nobody watches; the coordinator summarizes once, starts nothing
wait_cmd 30 '[ "$(ctl threads $pid | jq -r ".threads[0].status")" = done ]' || fail "thread did not finish while away"
wait_cmd 20 'msgs | grep -q "^thread|"' || fail "no report stored"
wait_cmd 20 '[ "$(msgs | grep -c "^coordinator|")" = 2 ]' || fail "expected 1 reply + 1 summary, got: $(msgs | grep '^coordinator|')"
grep -q 'the user is away' "$flog" || fail "the coordinator was not told the user is away"
sleep 2
[ "$(ctl threads "$pid" | jq '.threads | length')" = 1 ] || fail "a follow-up thread was started while away"

# 3. back: Home shows what came in
tui_start 120 40 "$work"
wait_for 's w a r m' 15 || fail "Home not shown on return"
wait_for 'Away demo +1 new result' 5 || fail "Home does not show the new result: $(screen | grep -i 'away demo')"
press Down; press Enter
wait_for 'Slow report' 10 || fail "project did not open"
assert_screen '✔ Thread "Slow report" finished' || fail "report not in the chat"
press Escape
wait_for 'your projects' 5 || fail "not back Home"
wait_cmd 5 '! screen | grep "Away demo" | grep -q "new result"' || fail "'new result' still shown after opening the project"

# 4. daemon restart while the TUI is open on the project: the TUI reconnects and reloads
press Down; press Enter
wait_for '← Projects' 10 || fail "project not reopened"
swarm ctl daemon-restart >/dev/null || fail "ctl daemon-restart"
ctl status | jq -e '.running == true' >/dev/null || fail "daemon not back"
type_text 'SAY back online'; press Enter
wait_for 'back online' 15 || fail "the TUI did not reconnect to the restarted daemon"
wait_cmd 10 '! screen | grep -q "coordinator is working"' || fail "busy spinner stuck after restart"

# 5. the thread continues after the restart: new session seeded with its history
press Down; press Enter
wait_for '◆ Slow report' 10 || fail "thread did not open"
type_text 'what did you just do?'; press Enter
wait_for 'continued in a new session' 15 || fail "no note that the session is new"
wait_for 'fake-slow heard: what did you just do\? \[with history\]' 20 || fail "the new session lacks the thread's history"

press Escape; press Escape; wait_for 'your projects' 10 || fail "Esc did not go Home"
echo "PASS m5_away"
