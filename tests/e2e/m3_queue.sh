#!/usr/bin/env bash
# M3 scenario: messages that arrive while the coordinator or a thread is busy are queued,
# shown as queued, and answered in the order they were sent. Fake agents only (no tokens).
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

fake="$E2E_ROOT/tests/e2e/fake-acp-agent.py"
cfg="$XDG_CONFIG_HOME/swarmy/config.toml"

wait_cmd() { # <timeout_s> <shell condition>
  local t="$1" i=0; shift
  while [ "$i" -lt $((t * 10)) ]; do eval "$*" >/dev/null 2>&1 && return 0; sleep 0.1; i=$((i + 1)); done
  echo "wait_cmd timed out: $*" >&2; return 1
}
msgs() { ctl messages "$pid" | jq -r '.messages[] | "\(.role)|\(.body)"'; }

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
id = "fake-slow"
name = "Fake Slow"
command = ["$fake"]
color = "#aaaaaa"
env = { FAKE_MODE = "echo", FAKE_NAME = "fake-slow", FAKE_DELAY = "3" }

[[harnesses]]
id = "fake-cancel"
name = "Fake Cancel"
command = ["$fake"]
color = "#66cc99"
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-cancel" }
CFG

tui_start 120 45 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"

# 1. a slow thread is started
type_text 'CALL start_thread {"title":"Slow job","harness":"fake-slow","task":"list every file"}'
press Enter
wait_for 'on Fake Slow' 10 || fail "slow thread card missing"
pid="$(ctl projects | jq -r '.projects[0].id')"

# 2. right away: two coordinator messages (the second forwards to the busy thread),
#    and one direct message to the thread; all sent before anything finished
swarm ctl send "$pid" 'SLEEP 1 ;; SAY coord one' >/dev/null || fail "ctl send 1"
swarm ctl send "$pid" 'SAY coord two ;; CALL message_thread {"thread_id":1,"text":"forwarded job"}' >/dev/null || fail "ctl send 2"
swarm ctl thread-send "$pid" 1 'direct job' >/dev/null || fail "ctl thread-send"

# 3. queued messages are immediately visible in the thread transcript (and chat)
ctl thread-messages "$pid" 1 | jq -e '.messages | any(.role == "user" and .body == "direct job")' >/dev/null \
  || fail "direct queued message not shown immediately in thread transcript"
wait_for 'queued for "Slow job"' 15 || fail "no 'queued for \"Slow job\"' in the chat"
ctl thread-messages "$pid" 1 | jq -e '.messages | any(.role == "coordinator" and .body == "forwarded job")' >/dev/null \
  || fail "coordinator queued message not shown immediately in thread transcript"

# 4. everything is answered, in send order
wait_cmd 40 'msgs | grep -q "fake-slow heard: direct job"' || fail "direct thread message never answered"
wait_cmd 20 '[ "$(ctl threads $pid | jq -r ".threads[0].status")" = done ]' || fail "thread not Done"
order="$(msgs | grep -E 'coord one|coord two|fake-slow heard: (list every file|forwarded job|direct job)' | grep -oE 'coord one|coord two|list every file|forwarded job|direct job' | tr '\n' ',')"
case "$order" in
  *"coord one,"*"coord two,"*) ;;
  *) fail "coordinator replies out of order: $order" ;;
esac
t="$(ctl thread-messages "$pid" 1 | jq -r '.messages[] | select(.role == "thread") | .body' | grep -oE 'list every file|forwarded job|direct job' | tr '\n' ',')"
# order of arrival at the thread: the direct message lands at once, the forwarded one
# only when the coordinator reaches message 2 (after message 1's SLEEP 1)
[ "$t" = "list every file,direct job,forwarded job," ] || fail "thread answers out of order: $t"
# queued prompts were shown immediately and must not be duplicated when they later run
[ "$(ctl thread-messages "$pid" 1 | jq '[.messages[] | select(.role == "coordinator" and .body == "forwarded job")] | length')" = 1 ] \
  || fail "forwarded job was duplicated in thread transcript"
[ "$(ctl thread-messages "$pid" 1 | jq '[.messages[] | select(.role == "user" and .body == "direct job")] | length')" = 1 ] \
  || fail "direct job was duplicated in thread transcript"

# 5. a burst of coordinator messages keeps its order
for i in 1 2 3 4 5 6; do swarm ctl send "$pid" "SAY burst $i" >/dev/null || fail "ctl send burst $i"; done
wait_cmd 30 'msgs | grep -q "^coordinator|burst 6"' || fail "burst not answered"
b="$(msgs | grep '^coordinator|' | grep -oE 'burst [0-9]' | tr '\n' ',')"
[ "$b" = "burst 1,burst 2,burst 3,burst 4,burst 5,burst 6," ] || fail "burst out of order: $b"

# 6. nothing is missing: every user message is stored
n="$(msgs | grep -c '^user|')"
[ "$n" -ge 9 ] || fail "expected >= 9 user messages, got $n"

# 7. inside a thread: Ctrl+S ("send now") interrupts the running step and jumps ahead of queued messages
swarm ctl send "$pid" 'CALL start_thread {"title":"Urgent lane","harness":"fake-cancel","task":"SLEEP 20\nSAY slow never"}' >/dev/null || fail "start Urgent lane"
wait_cmd 10 '[ "$(ctl threads $pid | jq ".threads | length")" = 2 ]' || fail "thread #2 not created"
wait_cmd 10 'ctl thread-messages "$pid" 2 | jq -e ".messages | any(.body | contains(\"SLEEP 20\"))" >/dev/null' || fail "thread #2 did not start"
wait_for 'Started thread #2' 10 || fail "project pane did not show thread #2"
wait_for 'Working…' 10 || fail "project pane did not show thread #2 working"
# Open thread #2 in the TUI
press S-Down
wait_for 'Ctrl\+X interrupt' 10 || fail "thread #2 screen did not open"
wait_for '◆ Urgent lane' 5 || fail "thread #2 title missing"
wait_for 'send now' 5 || fail "send now hint missing in thread footer"
# First queue a normal message with Enter, then send an urgent message now with Ctrl+S
type_text 'SAY queued second'
press Enter
wait_for 'Message queued for "Urgent lane"' 10 || fail "queued note missing for Urgent lane"
type_text 'SAY urgent first'
press C-s
wait_for '⚡ Sent now' 10 || fail "Sent now indicator missing in thread transcript"
wait_cmd 15 'ctl thread-messages "$pid" 2 | jq -e ".messages | any(.role == \"thread\" and (.body | contains(\"queued second\")))" >/dev/null' \
  || fail "queued message never finished after urgent preemption: $(ctl thread-messages "$pid" 2)"
order_now="$(ctl thread-messages "$pid" 2 | jq -r '.messages[] | select(.role == "thread") | .body' | grep -oE 'slow never|urgent first|queued second' | tr '\n' ',')"
[ "$order_now" = "urgent first,queued second," ] || fail "urgent Ctrl+S did not preempt active+queued turns: $order_now"

wait_for 'esc back to the project' 10 || fail "thread #2 did not return to idle"
press Escape; wait_for '← Projects' 10 || fail "Esc did not return to project screen"
press Escape; wait_for 'your projects' 10 || fail "Esc did not go Home"
echo "PASS m3_queue"
