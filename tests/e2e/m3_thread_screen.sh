#!/usr/bin/env bash
# M3 scenario: thread cards on the project screen, the thread screen, mouse.
# Fake ACP agents only (no tokens): a fake coordinator that calls the real MCP shim and
# fake worker threads that stream text, file edits and a "Running tests" tool call.
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

fake="$E2E_ROOT/tests/e2e/fake-acp-agent.py"
flog="$E2E_TMP/fake.log"
cfg="$XDG_CONFIG_HOME/swarm/config.toml"
out_dir="$E2E_ROOT/.superpowers/sdd/2026-12-01-swarm-milestones"

wait_cmd() { # <timeout_s> <shell condition>
  local t="$1" i=0; shift
  while [ "$i" -lt $((t * 10)) ]; do eval "$*" >/dev/null 2>&1 && return 0; sleep 0.1; i=$((i + 1)); done
  echo "wait_cmd timed out: $*" >&2; return 1
}
status_of() { ctl threads "$1" | jq -r ".threads[] | select(.number == $2) | .status"; }
say() { type_text "$1"; press Enter; }
# click the occurrence of <text> whose column is at least <min_col> (default 1)
click_at() {
  local text="$1" min="${2:-1}" n=0 line prefix col
  while IFS= read -r line; do
    n=$((n + 1))
    case "$line" in *"$text"*) ;; *) continue ;; esac
    prefix="${line%%"$text"*}"; col=$(( ${#prefix} + 1 ))
    if [ "$col" -ge "$min" ]; then click "$col" "$n"; return 0; fi
  done < <(screen)
  echo "click_at: '$text' not on screen (col >= $min)" >&2; return 1
}
card() { click_at "$1" 80; }        # thread cards live in the right column
ndone() { screen | cut -c80- | grep -c '✔ Done'; }
wheel() { tmux send-keys -t "$E2E_SESSION" -l "$(printf '\033[<%s;20;10M' "$1")"; }

work="$E2E_TMP/work"; mkdir -p "$work"
sed -i 's/^coordinator = "claude"/coordinator = "fake-coord"/' "$cfg"
cat >> "$cfg" <<CFG

[acp]
turn_idle_timeout_secs = 20
startup_timeout_secs = 10

[[harnesses]]
id = "fake-coord"
name = "Fake Coord"
command = ["$fake"]
color = "#888888"
coordinator = true
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-coord", FAKE_LOG = "$flog" }

[[harnesses]]
id = "fake-copilot"
name = "Fake Copilot"
command = ["$fake"]
color = "#aaaaaa"
env = { FAKE_MODE = "echo", FAKE_NAME = "fake-copilot", FAKE_DELAY = "0.2", FAKE_ACTIVITY = "2" }

[[harnesses]]
id = "fake-codex"
name = "Fake Codex"
command = ["$fake"]
color = "#bbbbbb"
env = { FAKE_MODE = "echo", FAKE_NAME = "fake-codex", FAKE_DELAY = "0.2", FAKE_ACTIVITY = "9" }

[[harnesses]]
id = "fake-agy"
name = "Fake Antigravity"
command = ["$fake"]
color = "#cccccc"
env = { FAKE_MODE = "echo", FAKE_NAME = "fake-agy", FAKE_DELAY = "0.1" }
CFG

tui_start 120 45 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"

# 1. the coordinator starts three threads; the third one ends up waiting for the user
say 'CALL rename_project {"name":"Thread demo"} ;; CALL start_thread {"title":"Mobile sync bug","harness":"fake-copilot","task":"find the sync bug"} ;; CALL start_thread {"title":"Offline mode","harness":"fake-codex","task":"add offline mode"} ;; CALL start_thread {"title":"README docs","harness":"fake-agy","task":"write the readme"} ;; SLEEP 3 ;; CALL mark_needs_you {"thread_id":3,"question":"Which tone should the README use?"}'
wait_for '← Projects' 10 || fail "project screen not opened"
pid="$(ctl projects | jq -r '.projects[0].id')"
wait_for 'THREADS' 5 || fail "no THREADS column"
wait_for 'on Fake Copilot' 10 || fail "no Copilot card"
wait_for 'on Fake Codex' 10 || fail "no Codex card"
wait_for '[⠋⠙⠹⠸⠼⠴⠦⠧] Working…' 5 || fail "no 'Working…' with a spinner on a card"
wait_for '● Waiting for your answer' 15 || fail "needs-you card missing"
wait_for '● README docs needs you: Which tone should the README use\?' 10 || fail "needs-you question not compact in the chat"
# 2. ruling J: a result is compact in the chat (title line, first lines, Open thread);
#    finished threads move out of Active into the Done tab
wait_for '✔ Thread "Mobile sync bug" finished' 15 || fail "compact result header missing"
assert_screen 'fake-copilot heard: find the sync bug' || fail "result preview missing"
assert_screen 'Open thread' || fail "no Open thread button"
screen | grep -q 'finished:' && fail "full report header still in the chat"
wait_for 'Active 2' 10 || fail "sidebar should show Active 2"
wait_for 'Done 1' 10 || fail "finished thread did not move to Done tab"
[ "$(status_of $pid 2)" = working ] || fail "codex thread should still be working"
assert_screen 'Thread demo' || fail "project not renamed"
sleep 0.5; tmux capture-pane -t "$E2E_SESSION" -e -p > "$out_dir/task-3.2-project.ansi"

# 3. switch to Done tab and click the Copilot card → its thread screen
click_at 'Done 1' 80 || fail "Done tab not clickable"
wait_cmd 5 '[ "$(ndone)" -ge 1 ]' || fail "Copilot card not ✔ Done in Done tab"
card 'Mobile sync bug' || fail "Copilot card not clickable"
wait_for 'on Fake Copilot ▾' 5 || fail "thread header lacks 'on Fake Copilot ▾'"
assert_screen '← Thread demo' || fail "thread header lacks the back link"
assert_screen '◆ Mobile sync bug' || fail "thread header lacks the title"
wait_for 'Coordinator asked' 5 || fail "no 'Coordinator asked'"
assert_screen 'find the sync bug' || fail "the coordinator's task is not shown"
assert_screen '◆ Fake Copilot' || fail "no harness label in the stream"
assert_screen '✎ src/app.py  \+2 −1' || fail "file edit line missing"
assert_screen '✎ notes.md  \+3 −0' || fail "new-file edit line missing"
assert_screen '• Running tests' || fail "finished tool line missing"
assert_screen 'Message Fake Copilot in this thread…' || fail "thread prompt placeholder wrong"
assert_screen '✔ Done' || fail "thread header status not Done"

# 4. talk to the thread directly
say 'reply with exactly: inside'
wait_for 'You' 5 || fail "user message not shown in the thread"
wait_for '[⠋⠙⠹⠸⠼⠴⠦⠧] Running tests…' 10 || fail "no live spinner on the running tool"
assert_screen '[⠋⠙⠹⠸⠼⠴⠦⠧] Working…' || fail "header not Working… while the thread works"
sleep 0.3; tmux capture-pane -t "$E2E_SESSION" -e -p > "$out_dir/task-3.2-thread.ansi"
wait_for 'fake-copilot heard: reply with exactly: inside' 15 || fail "thread reply with 'inside' missing"
wait_for '✔ Done' 10 || fail "thread not Done after the reply"
grep -q 'The user says:' "$flog" 2>/dev/null; # (thread prompts aren't logged in echo mode)

# 5. ← back link returns to the project (on Done tab); Tab switches to Active, ↓ + Enter opens Offline mode
click_at '← Thread demo' || fail "back link not clickable"
wait_for 'coordinator: fake-coord ▾' 5 || fail "back link did not return to the project"
press Tab
wait_for 'Offline mode' 5 || fail "Tab did not switch back to Active tab"
press Down; press Enter
wait_for 'on Fake Codex ▾' 5 || fail "↓ + Enter did not open the active Codex card"
assert_screen '◆ Offline mode' || fail "card opened the wrong thread"
wait_for 'add offline mode' 5 || fail "codex task not shown"
# on a working thread the first Esc interrupts its turn (agent-teams control); the next goes back
if screen | grep -q 'esc interrupt'; then press Escape; sleep 0.3; fi
press Escape
wait_for 'coordinator: fake-coord ▾' 5 || fail "Esc did not return to the project"

# 6. the result message's Open thread button opens that thread
r="$(screen | grep -n '✔ Thread "Mobile sync bug" finished' | tail -1 | cut -d: -f1)"
[ -n "$r" ] || fail "copilot result not on screen"
b="$(screen | awk -v r="$r" 'NR > r && /Open thread/ { print NR; exit }')"
line="$(screen | sed -n "${b}p")"; prefix="${line%%Open thread*}"
click $(( ${#prefix} + 1 )) "$b"
wait_for 'on Fake Copilot ▾' 5 || fail "Open thread did not open the Copilot thread"
wait_for 'fake-copilot heard: reply with exactly: inside' 5 || fail "Open thread opened a different thread"
press Escape; wait_for 'coordinator: fake-coord ▾' 5 || fail "Esc did not return"

# 7. + New thread: pick the AI with the mouse, describe the task (auto-switches to Active)
click_at '+ New thread' 80 || fail "+ New thread not clickable"
wait_for 'Which AI should do it\?' 5 || fail "new-thread form did not open"
click_at 'Fake Antigravity' || fail "harness choice not clickable"
type_text 'write the changelog please'; press Enter
wait_for 'on Fake Antigravity' 5 || fail "new card missing"
wait_for 'Write the changelog please' 10 || fail "new thread title not from the task"
ctl threads "$pid" | jq -e '.threads[3] | .harness == "fake-agy" and .number == 4' >/dev/null || fail "new thread wrong: $(ctl threads $pid)"
wait_cmd 15 '[ "$(status_of $pid 4)" = done ]' || fail "new thread did not finish"

# 8. every working card moves to Done (3); Active keeps only the needs-you card (1)
wait_cmd 30 '[ "$(status_of $pid 2)" = done ]' || fail "codex thread did not finish"
wait_for 'Active 1' 10 || fail "Active tab should hold only the needs-you thread"
wait_for 'Done 3' 10 || fail "Done tab should count 3 finished threads"
assert_screen '● Waiting for your answer' || fail "needs-you card lost from Active tab"
click_at 'Done 3' 80 || fail "Done 3 tab not clickable"
wait_cmd 5 '[ "$(ndone)" = 3 ]' || fail "expected 3 cards ✔ Done in Done tab, screen has $(ndone)"

# 9. mouse wheel scrolls the chat
wheel 64; wheel 64
wait_for '↓ [0-9]+ more lines' 3 || fail "wheel up did not scroll the chat"
wheel 65; wheel 65; wheel 65; wheel 65
sleep 0.3; screen | grep -qE '↓ [0-9]+ more lines' && fail "wheel down did not scroll back"

# 10. ctl messages shows per-project thread numbers
swarm ctl messages "$pid" | grep -q '^\[thread #1\] Thread #1 "Mobile sync bug" finished' || fail "ctl messages: $(swarm ctl messages $pid | grep '^\[thread')"
swarm ctl messages "$pid" | grep -q '^\[system #4\] Started thread #4' || fail "ctl messages lacks #4"

press Escape; wait_for 'your projects' 10 || fail "Esc did not go Home"
echo "PASS m3_thread_screen"
