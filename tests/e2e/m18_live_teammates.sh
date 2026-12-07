#!/usr/bin/env bash
# End-to-end verification (zero tokens) of roadmap Phase 2:
#  1. Live inspection: `inspect_thread` / `ctl inspect` shows a running thread's latest output mid-turn.
#  2. Stall detection: a silent thread is flagged as possibly stalled (transcript, chat, inspect).
#  3. In-place harness switch: a running thread moves to another harness keeping its #number,
#     branch and worktree, and the new agent receives an automatic context handoff.
#  4. Interrupt (Ctrl+X / `ctl interrupt`) stops the current turn without destroying the thread.
#  5. Shift+Down / Shift+Up cycle between the lead and its active teammates.
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

fake="$E2E_ROOT/tests/e2e/fake-acp-agent.py"
cfg="$XDG_CONFIG_HOME/swarmy/config.toml"
alog="$E2E_TMP/alt.log"
alt_script="$E2E_TMP/alt_script.json"
lead_script="$E2E_TMP/lead_script.json"

wait_cmd() { # <timeout_s> <shell condition>
  local t="$1" i=0; shift
  while [ "$i" -lt $((t * 10)) ]; do eval "$*" >/dev/null 2>&1 && return 0; sleep 0.1; i=$((i + 1)); done
  echo "wait_cmd timed out: $*" >&2; return 1
}
status_of() { ctl threads "$pid" | jq -r ".threads[] | select(.number == $1) | .$2"; }
transcript() { swarm ctl thread-messages "$pid" "$1"; }

cat > "$lead_script" <<'JSON'
[
  {"when": "START_SLOW", "do": "CALL start_thread {\"title\":\"Slow job\",\"harness\":\"fake-dev\",\"task\":\"SAY step one done, now writing the parser\\nAPPEND parser.txt draft\\nSLEEP 60\\nSAY never reached\"}"}
]
JSON
cat > "$alt_script" <<'JSON'
[
  {"when": "taking over swarm thread", "do": "APPEND parser.txt finished-by-alt ;; SAY resumed on alt"},
  {"when": "QUIET_STEP", "do": "SAY going quiet ;; SLEEP 40 ;; SAY back"},
  {"when": "LONG_STEP", "do": "SAY long step started ;; SLEEP 60 ;; SAY long step done"}
]
JSON

sed -i 's/^coordinator = "claude"/coordinator = "fake-lead"/' "$cfg"
cat >> "$cfg" <<CFG

[[harnesses]]
id = "fake-lead"
name = "Fake Lead"
command = ["$fake"]
color = "#10a37f"
coordinator = true
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-lead", FAKE_SCRIPT = "$lead_script" }

[[harnesses]]
id = "fake-dev"
name = "Fake Dev"
command = ["$fake"]
color = "#aaaaaa"
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-dev" }

[[harnesses]]
id = "fake-alt"
name = "Fake Alt"
command = ["$fake"]
color = "#6fa8ff"
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-alt", FAKE_SCRIPT = "$alt_script", FAKE_LOG = "$alog" }
CFG

work="$E2E_TMP/repo"
mkdir -p "$work"
git -C "$work" init -q -b main
git -C "$work" config user.email t@example.com
git -C "$work" config user.name Tester
printf 'seed=1\n' > "$work/app.txt"
git -C "$work" add -A
git -C "$work" commit -qm init

# the daemon inherits a short stall threshold from this shell
export SWARM_STALL_SECS=3
swarm ctl status >/dev/null || fail "daemon did not start"

tui_start 120 40 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"
type_text "START_SLOW"
press Enter
wait_for '← Projects' 10 || fail "project not opened"
pid="$(ctl projects | jq -r '.projects[0].id')"

# ---- 1. live inspection mid-turn
wait_cmd 15 'swarm ctl inspect "$pid" 1 | jq -e ".running == true and (.latest_text // \"\" | contains(\"now writing the parser\"))"' \
  || fail "inspect did not show the running thread's latest output: $(swarm ctl inspect "$pid" 1)"
wt="$(status_of 1 workdir)"
branch="$(status_of 1 branch)"

# ---- 2. stall detection (SWARM_STALL_SECS=3, checked every 20 s)
wait_cmd 40 'transcript 1 | grep -q "may be stalled"' || fail "no stall warning: $(transcript 1)"
ctl messages "$pid" | grep -q 'has been silent' || fail "chat lacks the stall note"
swarm ctl inspect "$pid" 1 | jq -e '.stalled == true' >/dev/null || fail "inspect does not report the stall"

# ---- 3. in-place switch of the running thread to another harness
swarm ctl switch "$pid" 1 --harness fake-alt >/dev/null || fail "switch failed"
wait_cmd 20 'transcript 1 | grep -q "resumed on alt"' || fail "the new harness did not continue: $(transcript 1)"
wait_cmd 10 '[ "$(status_of 1 status)" = done ]' || fail "switched thread did not finish: $(ctl threads "$pid")"
[ "$(status_of 1 harness)" = fake-alt ] || fail "thread harness not updated"
[ "$(status_of 1 workdir)" = "$wt" ] || fail "switch changed the worktree"
[ "$(status_of 1 branch)" = "$branch" ] || fail "switch changed the branch"
[ "$(ctl threads "$pid" | jq '.threads | length')" = 1 ] || fail "switch created a new thread"
grep -q 'taking over swarm thread #1' "$alog" || fail "no handoff prompt reached the new agent"
grep -q 'now writing the parser' "$alog" || fail "handoff lacks the earlier transcript"
grep -q "cwd=$wt" "$alog" || fail "new agent did not run in the same worktree: $(grep cwd= "$alog")"
printf 'draft\nfinished-by-alt\n' | cmp -s - "$wt/parser.txt" || fail "work did not continue in place: $(cat "$wt/parser.txt")"
transcript 1 | grep -q 'switched in place from Fake Dev' || fail "transcript lacks the switch note"

# ---- 4. interrupt without destroying the thread
swarm ctl thread-send "$pid" 1 "LONG_STEP" >/dev/null
wait_cmd 10 'transcript 1 | grep -q "long step started"' || fail "long step did not start"
swarm ctl interrupt "$pid" 1 >/dev/null || fail "interrupt failed"
wait_cmd 10 '[ "$(status_of 1 status)" = needs_you ]' || fail "interrupt did not end the turn: $(ctl threads "$pid")"
status_of 1 error | grep -q 'Interrupted' || fail "interrupted thread lacks its note"
transcript 1 | grep -q 'long step done' && fail "the interrupted turn kept running"
[ "$(status_of 1 workdir)" = "$wt" ] || fail "interrupt removed the worktree"
grep -q 'cancelled during SLEEP' "$alog" || fail "the agent never saw the cancel"

# ---- 5. Shift+Down / Shift+Up cycle lead ⇄ active teammates
swarm ctl thread-send "$pid" 1 "QUIET_STEP" >/dev/null
wait_cmd 10 '[ "$(status_of 1 status)" = working ]' || fail "thread did not resume"
# The CLI reads the daemon directly. Wait for the project pane to receive the
# thread update before sending a shortcut that uses the TUI's active-thread list.
wait_for 'Working…' 10 || fail "project pane did not show the resumed thread"
wait_cmd 10 'transcript 1 | grep -q "going quiet"' || fail "quiet step did not start"
press S-Down
wait_for 'Ctrl\+X interrupt' 5 || fail "Shift+Down did not open the running teammate"
assert_screen 'Slow job' || fail "Shift+Down opened the wrong teammate"
screen | grep -q 'THREADS' && fail "still on the project screen after Shift+Down"
press S-Down
wait_for 'THREADS' 5 || fail "Shift+Down from the last teammate did not wrap back to the lead"
press S-Up
wait_for 'Ctrl\+X interrupt' 5 || fail "Shift+Up did not open the teammate"
press C-x
wait_cmd 10 '[ "$(status_of 1 status)" = needs_you ]' || fail "Ctrl+X on a working thread did not interrupt it"
press Escape
wait_for 'THREADS' 5 || fail "second Esc did not go back to the project"
echo "PASS m18_live_teammates"
