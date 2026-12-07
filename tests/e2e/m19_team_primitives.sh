#!/usr/bin/env bash
# End-to-end verification (zero tokens) of roadmap Phase 3:
#  1. Shared task board: the lead plans work as tasks with dependencies; two named teammates
#     pull ready tasks automatically as they finish, in dependency order, never double-claiming.
#  2. Plan-approval gate: a plan-mode thread researches read-only, waits for approval, and edits
#     only after the lead approves.
#  3. Named team mailbox: @name direct messages wake the recipient; @all broadcasts reach idle
#     teammates at their next turn; everything shows up in the mailbox and the chat.
#  4. Ctrl+T opens the board overlay (Tasks + Mailbox tabs).
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

fake="$E2E_ROOT/tests/e2e/fake-acp-agent.py"
cfg="$XDG_CONFIG_HOME/swarmy/config.toml"
dlog="$E2E_TMP/dev.log"
lead_script="$E2E_TMP/lead_script.json"

wait_cmd() { # <timeout_s> <shell condition>
  local t="$1" i=0; shift
  while [ "$i" -lt $((t * 10)) ]; do eval "$*" >/dev/null 2>&1 && return 0; sleep 0.1; i=$((i + 1)); done
  echo "wait_cmd timed out: $*" >&2; return 1
}
tasks_json() { swarm ctl tasks "$pid" --json; }
task_field() { tasks_json | jq -r ".tasks[] | select(.number == $1) | .$2"; }
transcript() { swarm ctl thread-messages "$pid" "$1"; }
said() { ctl thread-messages "$pid" "$1" | jq -r '.messages[] | select(.role == "thread") | .body'; }
status_of() { ctl threads "$pid" | jq -r ".threads[] | select(.number == $1) | .$2"; }

cat > "$lead_script" <<'JSON'
[
  {"when": "PLAN_BOARD", "do": "CALL add_task {\"title\":\"Schema\",\"detail\":\"SAY schema done\"} ;; CALL add_task {\"title\":\"API\",\"detail\":\"SAY api done\",\"depends_on\":[1]} ;; CALL add_task {\"title\":\"Docs\",\"detail\":\"SAY docs done\"} ;; CALL add_task {\"title\":\"Tests\",\"detail\":\"SAY tests done\",\"depends_on\":[2,3]} ;; CALL start_thread {\"title\":\"Backend work\",\"name\":\"backend\",\"harness\":\"fake-dev\",\"task\":\"SAY backend ready\",\"task_id\":1} ;; CALL start_thread {\"title\":\"Docs work\",\"name\":\"writer\",\"harness\":\"fake-dev\",\"task\":\"SAY writer ready\",\"task_id\":3}"},
  {"when": "PLAN_RISKY", "do": "CALL start_thread {\"title\":\"Risky refactor\",\"name\":\"refactor\",\"harness\":\"fake-dev\",\"plan\":true,\"task\":\"SAY plan: rename x to y\\nAPPEND risky.txt too-early\"}"},
  {"when": "proposes a plan", "do": "CALL approve_plan {\"thread_id\":\"@refactor\",\"note\":\"go ahead\"} ;; CALL message_thread {\"thread_id\":\"@refactor\",\"text\":\"APPEND risky.txt implemented\\nSAY refactor implemented\"}"},
  {"when": "MAIL_TEAM", "do": "CALL send_message {\"to\":\"@all\",\"text\":\"standup in five minutes\"} ;; CALL send_message {\"to\":\"@backend\",\"text\":\"SAY got the lead's mail\"}"}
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
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-dev", FAKE_MODES = "agent,read-only", FAKE_LOG = "$dlog" }
CFG

work="$E2E_TMP/repo"
mkdir -p "$work"
git -C "$work" init -q -b main
git -C "$work" config user.email t@example.com
git -C "$work" config user.name Tester
printf 'seed=1\n' > "$work/app.txt"
git -C "$work" add -A
git -C "$work" commit -qm init

tui_start 130 42 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"
type_text "PLAN_BOARD"
press Enter
wait_for '← Projects' 10 || fail "project not opened"
pid="$(ctl projects | jq -r '.projects[0].id')"

# ---- 1. the board drains in dependency order with two named teammates
wait_cmd 40 '[ "$(tasks_json | jq "[.tasks[] | select(.status == \"done\")] | length")" = 4 ]' \
  || fail "board did not drain: $(swarm ctl tasks "$pid")"
[ "$(status_of 1 role)" = backend ] || fail "thread #1 is not @backend: $(ctl threads "$pid")"
[ "$(status_of 2 role)" = writer ] || fail "thread #2 is not @writer"
for n in 1 2 3 4; do
  [ "$(task_field $n assignee)" != null ] || fail "T$n has no assignee"
done
[ "$(task_field 1 assignee)" = "$(status_of 1 id)" ] || fail "T1 not done by @backend"
[ "$(task_field 3 assignee)" = "$(status_of 2 id)" ] || fail "T3 not done by @writer"
# each task ran exactly once across the whole team
for word in "schema done" "api done" "docs done" "tests done"; do
  c="$( (said 1; said 2) | grep -c "$word")"
  [ "$c" = 1 ] || fail "\"$word\" ran $c times (double claim?)"
done
# T2 (needs T1) and T4 (needs T2, T3) only started after their dependencies were done
grep -q 'claimed T2\|picked up T2' <(swarm ctl messages "$pid") || fail "nobody claimed T2"
ctl messages "$pid" | jq -r '.messages[].body' | grep -q 'T4' || fail "T4 never handed out"

# ---- 2. plan-approval gate
ctl send "$pid" "PLAN_RISKY" >/dev/null
wait_cmd 20 '[ "$(status_of 3 plan_state)" = awaiting_approval ] || [ "$(status_of 3 plan_state)" = approved ]' \
  || fail "plan thread never proposed a plan: $(ctl threads "$pid")"
wt3="$(status_of 3 workdir)"
said 3 | grep -q 'refused in read-only mode: APPEND risky.txt too-early' || fail "plan mode did not block edits: $(transcript 3)"
wait_cmd 25 'said 3 | grep -q "refactor implemented"' || fail "approved plan was not implemented: $(transcript 3)"
[ "$(status_of 3 plan_state)" = approved ] || fail "plan not marked approved"
[ "$(cat "$wt3/risky.txt")" = implemented ] || fail "edit after approval missing or early edit leaked: $(cat "$wt3/risky.txt" 2>&1)"
ctl messages "$pid" | grep -q 'plan approved by the lead' || fail "chat lacks the approval"
grep -q 'mode=read-only' "$dlog" || fail "plan-mode session was not read-only"

# ---- 3. mailbox: direct mail wakes @backend; @all reaches idle @writer at its next turn
wait_cmd 15 '[ "$(status_of 1 status)" = done ] && [ "$(status_of 2 status)" = done ]' || fail "teammates not idle"
ctl send "$pid" "MAIL_TEAM" >/dev/null
wait_cmd 20 'said 1 | grep -q "got the lead.s mail"' || fail "@backend did not act on the direct mail: $(transcript 1)"
swarm ctl mail "$pid" | grep -q '@lead → @all: standup in five minutes' || fail "broadcast missing from mailbox: $(swarm ctl mail "$pid")"
swarm ctl mail "$pid" | grep -q '@lead → #1 @backend' || fail "direct mail missing from mailbox"
ctl messages "$pid" | grep -q '📣 @lead → @all' || fail "broadcast not shown in the chat"
swarm ctl mail-send "$pid" @writer "SAY writer saw mail" >/dev/null || fail "user mail-send failed"
wait_cmd 20 'said 2 | grep -q "writer saw mail"' || fail "@writer did not run the user's mail"
grep -q 'Team mailbox .* while you were idle' "$dlog" || fail "idle teammate never received the broadcast"
grep -q 'standup in five minutes' "$dlog" || fail "broadcast text did not reach the idle teammate"

# ---- 4. Ctrl+T board overlay with Tasks and Mailbox tabs
press C-t
wait_for 'Task board 4/4' 5 || fail "Ctrl+T board not shown"
wait_for 'Schema' 5 || fail "board lacks tasks"
press Tab
wait_for 'standup in five minutes' 5 || fail "mailbox tab lacks the broadcast"
press Escape
wait_for 'THREADS' 5 || fail "Esc did not close the board"
echo "PASS m19_team_primitives"
