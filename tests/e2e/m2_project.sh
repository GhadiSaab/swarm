#!/usr/bin/env bash
# M2 scenario: project screen, chat with the coordinator, persistence.
# Part A uses fake ACP coordinators (no tokens). Part B sends ONE tiny prompt to the real
# claude coordinator (haiku, from config.test.toml). E2E_FAKE_ONLY=1 skips part B.
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

work="$E2E_TMP/work"; mkdir -p "$work"
fake="$E2E_ROOT/tests/e2e/fake-acp-agent.py"
flog="$E2E_TMP/fake.log"
cfg="$XDG_CONFIG_HOME/swarm/config.toml"

row_of() { screen | grep -nF -- "$1" | head -1 | cut -d: -f1; }
col_of() {
  local line; line="$(screen | grep -F -- "$1" | head -1)"
  local prefix="${line%%"$1"*}"; echo $(( ${#prefix} + 1 ))
}
click_on() { local r c; r="$(row_of "$1")"; c="$(col_of "$1")"; [ -n "$r" ] || return 1; click "$c" "$r"; }
db() { python3 -c 'import sqlite3,sys; c=sqlite3.connect(sys.argv[1]); r=c.execute(sys.argv[2]).fetchall(); c.commit(); print("\n".join("|".join(map(str,x)) for x in r))' "$XDG_DATA_HOME/swarm/swarm.db" "$1"; }
wait_db() { # <sql> <regex> <timeout_s>
  local i=0
  while [ "$i" -lt $(($3 * 10)) ]; do db "$1" | grep -Eq -- "$2" && return 0; sleep 0.1; i=$((i + 1)); done
  echo "wait_db timed out: $1 !~ /$2/ (got: $(db "$1"))" >&2; return 1
}
quit_tui() {
  press q
  for _ in $(seq 50); do tmux has-session -t "$E2E_SESSION" 2>/dev/null || return 0; sleep 0.1; done
  return 1
}

# ---------------------------------------------------------------- part A: fake coordinators
sed -i 's/^coordinator = "claude"/coordinator = "fake-a"/' "$cfg"
cat >> "$cfg" <<CFG

[acp]
turn_idle_timeout_secs = 3
startup_timeout_secs = 5

[[harnesses]]
id = "fake-a"
name = "Fake A"
command = ["$fake"]
color = "#888888"
coordinator = true
env = { FAKE_MODE = "late", FAKE_NAME = "fake-a", FAKE_LOG = "$flog" }

[[harnesses]]
id = "fake-b"
name = "Fake B"
command = ["$fake"]
color = "#999999"
coordinator = true
env = { FAKE_MODE = "echo", FAKE_NAME = "fake-b", FAKE_LOG = "$flog" }

[[harnesses]]
id = "fake-worker"
name = "Fake Worker"
command = ["$fake"]
color = "#aaaaaa"
coordinator = false
CFG

# 1. a new project shows the empty-state explainer, the header and the first message
tui_start 120 40 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"
type_text "hello there coordinator"; press Enter
wait_for '← Projects' 10 || fail "project screen not opened"
assert_screen 'Tell the coordinator what you want' || fail "empty-state copy missing"
wait_for 'coordinator: fake-a ▾' 5 || fail "coordinator dropdown missing from the header"
assert_screen 'hello-there-coordinator' || fail "project name missing from the header"
wait_for 'hello there coordinator' 5 || fail "first message not in the chat"
assert_screen 'You' || fail "no 'You' label"
pid="$(ctl projects | jq -r '.projects[0].id')"

# 2. the first message went to the coordinator (started on create, in its own folder);
#    fake-a hangs on it → busy indicator, then the idle timeout ends the turn with an error
wait_for 'thinking' 10 || fail "streamed coordinator text not shown"
assert_screen '◉ Coordinator' || fail "no coordinator label"
assert_screen 'coordinator is working' || fail "busy indicator not shown"
wait_for 'no activity from fake-a' 15 || fail "turn error not shown"
coord_dir="$XDG_DATA_HOME/swarm/projects/$pid/coordinator"
grep -qx "cwd=$coord_dir" "$flog" || fail "coordinator session cwd is not its own folder: $(cat "$flog")"
grep -qx "proc_cwd=$coord_dir" "$flog" || fail "coordinator process cwd is not its own folder"

# 3. idle timeout permits one reconnect. The next message reuses the replacement
#    session, and cancellation chunks from either attempt must stay out of chat.
type_text "second message"; press Enter
wait_for 'fake-a heard: second message' 15 || fail "second reply missing"
sleep 2
screen | grep -q 'LATE-LEAK' && fail "late chunk of the cancelled turn leaked into the next turn"
db "select body from messages" | grep -q 'LATE-LEAK' && fail "late chunk stored"
[ "$(grep -c '^cwd=' "$flog")" = 2 ] || fail "expected one coordinator reconnect: $(cat "$flog")"
wait_db "select body from messages where project_id=$pid and role='coordinator' order by id desc limit 1" \
  '^fake-a heard: second message$' 5 || fail "final coordinator body not persisted"
screen | grep -q 'coordinator is working' && fail "busy indicator stuck after the turn ended"

# 4. the dropdown lists only coordinator-capable harnesses; picking one takes effect next message
c="$(col_of '▾')"; r="$(row_of '▾')"; click "$c" "$r"
wait_for 'Fake B' 5 || fail "dropdown did not open"
for n in Claude Codex Copilot Antigravity 'Fake A'; do assert_screen "$n" || fail "dropdown lacks $n"; done
screen | grep -q 'OpenCode' && fail "dropdown lists OpenCode (not coordinator-capable)"
screen | grep -q 'Fake Worker' && fail "dropdown lists a harness that is not coordinator-capable"
click_on 'Fake B' || fail "Fake B not clickable"
wait_for 'coordinator: fake-b ▾' 5 || fail "header did not switch to fake-b"
[ "$(db "select coordinator from projects where id=$pid")" = fake-b ] || fail "coordinator choice not saved"
type_text "after the switch"; press Enter
wait_for 'fake-b heard: after the switch \[with history\]' 15 || fail "new coordinator did not get the transcript summary"

# 5. mouse wheel scrolls the chat; ← Projects goes back
tmux send-keys -t "$E2E_SESSION" -l "$(printf '\033[<64;20;10M')"
sleep 0.3
tmux send-keys -t "$E2E_SESSION" -l "$(printf '\033[<65;20;10M')"
click_on '← Projects' || fail "back button missing"
wait_for 'your projects' 10 || fail "← Projects did not return Home"
quit_tui || fail "q did not quit from Home"

if [ -n "${E2E_FAKE_ONLY:-}" ]; then echo "PASS m2_project (fake only)"; exit 0; fi

# ---------------------------------------------------------------- part B: real coordinator
kill "$(cat "$XDG_RUNTIME_DIR/swarm/swarm.pid")"; sleep 0.5
cp "$E2E_ROOT/tests/e2e/config.test.toml" "$cfg"
work2="$E2E_TMP/work2"; mkdir -p "$work2"
tui_start 120 40 "$work2"
wait_for 's w a r m' 15 || fail "Home not shown (part B)"
type_text "what is 2+2? answer in one word"; press Enter
wait_for '← Projects' 10 || fail "project screen not opened (part B)"
wait_for 'coordinator: claude ▾' 5 || fail "default coordinator is not claude"
pid2="$(ctl projects | jq -r '.projects[0].id')"
wait_db "select body from messages where project_id=$pid2 and role='coordinator'" '[Ff]our|4' 120 \
  || fail "coordinator reply lacks four/4"
reply="$(db "select body from messages where project_id=$pid2 and role='coordinator' order by id desc limit 1")"
echo "[claude coordinator] $reply"
wait_for "$(echo "$reply" | head -1 | cut -c1-20 | sed 's/[][\.*^$?+(){}|]/\\&/g')" 10 || fail "reply not on screen"
sid="$(db "select acp_session_id from projects where id=$pid2")"
[ -n "$sid" ] && [ "$sid" != None ] || fail "coordinator session id not saved"
mkdir -p "$E2E_ROOT/.superpowers/sdd/2026-12-01-swarm-milestones"
sleep 1; tmux capture-pane -t "$E2E_SESSION" -e -p > "$E2E_ROOT/.superpowers/sdd/2026-12-01-swarm-milestones/task-2.2-project.ansi"

# 5b. the coordinator never edits project files itself, even when asked to: since M3 it
#     hands the request to a thread (its own edit permissions are rejected, see m3_threads)
n0="$(db "select count(*) from messages where project_id=$pid2 and role='coordinator'")"
type_text "Create a file named x.txt containing hi in this folder."; press Enter
for _ in $(seq 1200); do
  [ "$(db "select count(*) from messages where project_id=$pid2 and role='coordinator'")" -gt "$n0" ] && break; sleep 0.1
done
[ "$(db "select count(*) from messages where project_id=$pid2 and role='coordinator'")" -gt "$n0" ] \
  || fail "coordinator did not reply to the edit request"
for _ in $(seq 600); do screen | grep -q 'coordinator is working' || break; sleep 0.1; done
screen | grep -q 'coordinator is working' && fail "edit-request turn did not end"
echo "[claude coordinator, edit request] $(db "select body from messages where project_id=$pid2 and role='coordinator' order by id desc limit 1" | tr '\n' ' ' | cut -c1-200)"
nthreads="$(db "select count(*) from threads where project_id=$pid2")"
if [ "$nthreads" = 0 ]; then
  [ -z "$(ls -A "$work2")" ] || fail "the coordinator changed the project folder itself: $(ls -A "$work2")"
else
  echo "[edit request] handed to $nthreads thread(s)"
  wait_db "select count(*) from threads where project_id=$pid2 and status='working'" '^0$' 180 \
    || fail "the edit thread did not finish"
fi

# 6. quit with q from Home, stop the daemon too, restart → history is still there
press Escape; wait_for 'your projects' 10 || fail "Esc did not go Home"
quit_tui || fail "q did not quit (part B)"
kill "$(cat "$XDG_RUNTIME_DIR/swarm/swarm.pid")"; sleep 0.5
tui_start 120 40 "$work2"
wait_for 'your projects' 15 || fail "Home not shown after restart"
name2="$(db "select name from projects where id=$pid2")"   # the coordinator renames it (M3)
click_on "$name2" || fail "project $name2 not listed after restart"
wait_for '← Projects' 10 || fail "project did not open after restart"
wait_for 'what is 2\+2\? answer in one word' 10 || fail "user message gone after restart"
screen | grep -m1 -A1 '◉ Coordinator' | tail -1 | grep -qF -- "$(echo "$reply" | head -1 | cut -c1-20)" || fail "coordinator reply gone after restart"
screen | grep -q 'coordinator is working' && fail "opening a project started a turn"
press Escape; wait_for 'your projects' 10
click_on 'hello-there-coordinator' || fail "first project not listed"
wait_for 'fake-b heard: after the switch' 10 || fail "first project's history gone after restart"

echo "PASS m2_project"
