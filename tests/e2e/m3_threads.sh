#!/usr/bin/env bash
# M3 scenario: coordinator tools (swarm mcp-shim) and the thread lifecycle.
# Part A drives fake ACP agents (no tokens): a fake coordinator that calls the real MCP
# shim, fake worker threads. Part B is the brief's scenario with the real claude
# coordinator (haiku) and real copilot / claude threads. E2E_FAKE_ONLY=1 skips part B.
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

fake="$E2E_ROOT/tests/e2e/fake-acp-agent.py"
flog="$E2E_TMP/fake.log"
cfg="$XDG_CONFIG_HOME/swarmy/config.toml"
out_dir="$E2E_ROOT/.superpowers/sdd/2026-12-01-swarm-milestones"

db() { python3 -c 'import sqlite3,sys; c=sqlite3.connect(sys.argv[1]); r=c.execute(sys.argv[2]).fetchall(); print("\n".join("|".join(map(str,x)) for x in r))' "$XDG_DATA_HOME/swarmy/swarm.db" "$1"; }
wait_cmd() { # <timeout_s> <shell condition>
  local t="$1" i=0; shift
  while [ "$i" -lt $((t * 10)) ]; do eval "$*" >/dev/null 2>&1 && return 0; sleep 0.1; i=$((i + 1)); done
  echo "wait_cmd timed out: $*" >&2; return 1
}
threads() { ctl threads "$1"; }
nthreads() { threads "$1" | jq '.threads | length'; }
status_of() { threads "$1" | jq -r ".threads[] | select(.number == $2) | .status"; }  # <project> <#number>
chat() { ctl messages "$1" | jq -r '.messages[] | "[\(.role)] \(.body)"'; }
finished() { ctl messages "$1" | jq '[.messages[] | select(.role == "thread" and (.body | test("finished:")))] | length'; }
idle() { ! screen | grep -q 'coordinator is working'; }
row_of() { screen | grep -nF -- "$1" | head -1 | cut -d: -f1; }
col_of() {
  local line; line="$(screen | grep -F -- "$1" | head -1)"
  local prefix="${line%%"$1"*}"; echo $(( ${#prefix} + 1 ))
}
click_on() { local r c; r="$(row_of "$1")"; c="$(col_of "$1")"; [ -n "$r" ] || return 1; click "$c" "$r"; }
say() { type_text "$1"; press Enter; }
prompts() { grep '^prompt=' "$flog" | sed 's/^prompt=//' | jq -r .; }

# ---------------------------------------------------------------- part A: fake agents
work="$E2E_TMP/work"; mkdir -p "$work"; echo "# hello" > "$work/README.md"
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
id = "fake-coord2"
name = "Fake Coord Two"
command = ["$fake"]
color = "#777777"
coordinator = true
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-coord2", FAKE_LOG = "$flog" }

[[harnesses]]
id = "fake-w1"
name = "Fake One"
command = ["$fake"]
color = "#aaaaaa"
env = { FAKE_MODE = "echo", FAKE_NAME = "fake-w1", FAKE_DELAY = "0.5" }

[[harnesses]]
id = "fake-w2"
name = "Fake Two"
command = ["$fake"]
color = "#bbbbbb"
env = { FAKE_MODE = "echo", FAKE_NAME = "fake-w2", FAKE_DELAY = "0.2" }
CFG

tui_start 120 45 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"

# A1. first message: rename, two threads on two workers (named by id and by name), then
#     the coordinator stays busy 3 s so both reports arrive mid-turn and must be batched
say 'CALL rename_project {"name":"Fake demo"} ;; CALL start_thread {"title":"Count words","harness":"fake-w1","task":"count words"} ;; CALL start_thread {"title":"Better title","harness":"Fake Two","task":"suggest title"} ;; CALL start_thread {"title":"Nope","harness":"nosuch","task":"x"} ;; SLEEP 3'
wait_for '← Projects' 10 || fail "project screen not opened"
pid="$(ctl projects | jq -r '.projects[0].id')"
wait_cmd 10 '[ "$(nthreads $pid)" = 2 ]' || fail "expected 2 threads: $(threads $pid)"
threads "$pid" | jq -e '[.threads[].harness] == ["fake-w1","fake-w2"]' >/dev/null || fail "thread harnesses wrong: $(threads $pid)"
grep -q '^tools=add_task,approve_plan,archive_thread,delete_task,delete_thread,diff_thread,inspect_thread,list_tasks,list_threads,mark_needs_you,message_thread,open_pr,read_mailbox,read_thread,reject_plan,rename_project,send_message,start_thread,stop_thread,switch_thread,update_memory,update_task$' "$flog" \
  || fail "shim tool list wrong: $(grep '^tools=' "$flog")"
wait_for 'Started thread #1 "Count words" on Fake One' 10 || fail "thread start note missing"
wait_for 'Started thread #2 "Better title" on Fake Two' 10 || fail "second start note missing"
wait_for 'start_thread -> ERROR unknown harness `?nosuch`?' 10 || fail "unknown harness not reported to the coordinator"
wait_for 'Fake demo' 10 || fail "header not renamed"
wait_cmd 15 '[ "$(status_of $pid 1)" = done ] && [ "$(status_of $pid 2)" = done ]' || fail "threads not done: $(threads $pid)"
wait_cmd 10 '[ "$(finished $pid)" = 2 ]' || fail "expected 2 finished reports: $(chat $pid)"
wait_for '✔ Thread "Count words" finished' 10 || fail "report #1 not on screen"
assert_screen 'fake-w1 heard: count words' || fail "report #1 body not on screen"
assert_screen 'Open thread' || fail "report has no Open thread button"
# both reports went to the coordinator in ONE turn, after the busy turn
wait_cmd 15 idle || fail "coordinator stuck"
n_reports="$(prompts | grep -c '^\[thread reports\]')"
[ "$n_reports" = 1 ] || fail "expected 1 batched report turn, got $n_reports"
prompts | awk '/^\[thread reports\]/{p=1} p' | grep -q 'Thread #1 "Count words" finished:' || fail "batch lacks #1"
prompts | awk '/^\[thread reports\]/{p=1} p' | grep -q 'Thread #2 "Better title" finished:' || fail "batch lacks #2"
# the hint names the harnesses the user named (by id and by name)
prompts | grep -qx '\[user named harness: fake-w1\]' || fail "no hint for fake-w1"
prompts | grep -qx '\[user named harness: fake-w2\]' || fail "no hint for Fake Two"
prompts | grep -q 'call rename_project' || fail "first prompt does not ask for a rename"
# the coordinator runs in its own folder under the data dir, never in the project
grep -q "^cwd=$XDG_DATA_HOME/swarmy/projects/.*/coordinator$" "$flog" || fail "coordinator cwd wrong: $(grep cwd= "$flog")"
grep -qx "cwd=$work" "$flog" && fail "coordinator ran in the project folder"

# A2. permission policy (ruling G): swarm tools + read-only pass, edits / commands don't
say 'PERM other mcp__swarm__list_threads ;; PERM read Read README.md ;; PERM edit Write x.txt ;; PERM execute touch x.txt'
wait_for 'perm touch x.txt -> rejected' 15 || fail "permission turn did not finish"
assert_screen 'perm mcp__swarm__list_threads -> allowed' || fail "swarm tool permission not allowed"
assert_screen 'perm Read README.md -> allowed' || fail "read permission not allowed"
assert_screen 'perm Write x.txt -> rejected' || fail "edit permission not rejected"

# A3. forwarding to an existing thread: no new thread, a second report from #1; a second
#     message queued behind it keeps the thread Working after the first report
say 'CALL message_thread {"thread_id":1,"text":"also count lines"} ;; CALL message_thread {"thread_id":1,"text":"and the bytes"} ;; CALL list_threads {}'
wait_for 'message_thread -> \{"queued":true\}' 10 || fail "second message was not queued"
wait_cmd 15 '[ "$(finished $pid)" = 3 ]' || fail "no report for the forwarded message: $(chat $pid)"
[ "$(status_of $pid 1)" = working ] || fail "thread shows $(status_of $pid 1) while a queued message runs"
wait_cmd 15 '[ "$(finished $pid)" = 4 ]' || fail "no report for the queued message: $(chat $pid)"
wait_cmd 5 '[ "$(status_of $pid 1)" = done ]' || fail "thread not done after its inbox emptied"
[ "$(nthreads $pid)" = 2 ] || fail "forwarding created a thread"
wait_for 'fake-w1 heard: also count lines' 10 || fail "forwarded report not on screen"
chat "$pid" | grep -q 'list_threads -> \[{"id":1,"title":"Count words","harness":"fake-w1",.*"status":"working"[^}]*},{"id":2,.*"status":"done".*}\]' \
  || fail "list_threads output wrong: $(chat $pid | grep list_threads)"

# A4. read_thread, mark_needs_you, stop_thread, memory
wait_cmd 15 idle || fail "coordinator stuck before A4"
say 'CALL read_thread {"thread_id":2} ;; CALL mark_needs_you {"thread_id":2,"question":"Which title style?"} ;; CALL update_memory {"text":"this repo is a demo"} ;; CALL read_thread {"thread_id":99} ;; CALL read_thread {"thread_id":2}'
wait_for '● Better title needs you: Which title style\?' 15 || fail "needs-you question not in the chat"
[ "$(status_of $pid 2)" = needs_you ] || fail "thread 2 not needs_you"
chat "$pid" | grep -q 'read_thread -> {.*"last_report":"Thread #2 \\"Better title\\" finished:\\nfake-w2 heard: suggest title"' \
  || fail "read_thread lacks the last report: $(chat $pid | grep 'read_thread ->')"
wait_for 'read_thread -> ERROR no thread #99' 10 || fail "bad thread id not reported"
# after mark_needs_you, read_thread still returns the real report, not the question
wait_cmd 10 'chat $pid | grep -q "read_thread -> {\"id\":2,.*\"status\":\"needs_you\""' || fail "second read_thread missing"
chat "$pid" | grep 'read_thread -> {"id":2,.*"status":"needs_you"' | grep -q '"last_report":"Thread #2 \\"Better title\\" finished:' \
  || fail "read_thread after mark_needs_you lost the report: $(chat $pid | grep 'read_thread -> {"id":2')"
grep -q 'demo' "$XDG_DATA_HOME/swarmy/projects/$pid/memory.md" || fail "memory.md lacks demo"
ctl projects | jq -e '.projects[0].needs_you == 1' >/dev/null || fail "project summary does not count needs-you"
wait_cmd 15 idle || fail "coordinator stuck after A4"
say 'CALL message_thread {"thread_id":1,"text":"slow one"} ;; CALL stop_thread {"thread_id":1}'
wait_for 'Thread #1 "Count words" stopped\.' 15 || fail "stop note missing"
sleep 2
[ "$(finished $pid)" = 4 ] || fail "a stopped turn still reported"
[ "$(status_of $pid 1)" = done ] || fail "stopped thread not done"

# A5. a new coordinator session gets the memory and no rename request (already renamed)
c="$(col_of '▾')"; r="$(row_of '▾')"; click "$c" "$r"
wait_for 'Fake Coord Two' 5 || fail "dropdown did not open"
click_on 'Fake Coord Two' || fail "Fake Coord Two not clickable"
wait_for 'coordinator: fake-coord2 ▾' 5 || fail "coordinator not switched"
say 'hello again'
wait_for 'fake-coord2 done' 15 || fail "new coordinator did not answer"
last="$(grep '^prompt=' "$flog" | tail -1 | sed 's/^prompt=//' | jq -r .)"
echo "$last" | grep -q 'this repo is a demo' || fail "memory not in the new session's prompt"
echo "$last" | grep -q 'call rename_project with' && fail "renamed project still asked to rename"
echo "$last" | grep -q 'Threads in this project: #1 "Count words" on fake-w1' || fail "thread list not in the prompt"

# A6. Home shows the new name
press Escape; wait_for 'your projects' 10 || fail "Esc did not go Home"
wait_for 'Fake demo' 5 || fail "Home does not show the new name"
quit_tui() { press q; for _ in $(seq 50); do tmux has-session -t "$E2E_SESSION" 2>/dev/null || return 0; sleep 0.1; done; return 1; }
# A7. thread numbers are per project: a second project's first thread is #1
work_b="$E2E_TMP/work-b"; mkdir -p "$work_b"
quit_tui || fail "q did not quit"
tui_start 120 45 "$work_b"
wait_for 's w a r m' 15 || fail "Home not shown (A7)"
say 'CALL start_thread {"title":"Other","harness":"fake-w2","task":"other task"}'
wait_for '← Projects' 10 || fail "second project not opened"
wait_for '\{"thread_id":1,' 15 || fail "second project's first thread is not #1"
wait_for 'Started thread #1 "Other" on Fake Two' 10 || fail "start note does not use the per-project number"
pid_b="$(ctl projects | jq -r '.projects[0].id')"
threads "$pid_b" | jq -e '.threads[0].number == 1 and .threads[0].id == 3' >/dev/null || fail "numbering wrong: $(threads $pid_b)"
wait_for '✔ Thread "Other" finished' 15 || fail "report does not use the per-project number"
press Escape; wait_for 'your projects' 10
quit_tui || fail "q did not quit"
echo "part A passed"

if [ -n "${E2E_FAKE_ONLY:-}" ]; then echo "PASS m3_threads (fake only)"; exit 0; fi

# ---------------------------------------------------------------- part B: real agents
kill "$(cat "$XDG_RUNTIME_DIR/swarmy/swarm.pid")"; sleep 0.5
cp "$E2E_ROOT/tests/e2e/config.test.toml" "$cfg"
work2="$E2E_TMP/demo-repo"; mkdir -p "$work2"
printf '# demo\n\nA tiny demo repository used to test swarm threads.\n' > "$work2/README.md"
(cd "$work2" && git init -q && git add README.md && git -c user.name=t -c user.email=t@t commit -qm init)
tui_start 120 50 "$work2"
wait_for 's w a r m' 15 || fail "Home not shown (part B)"
say "Do two things: with copilot, count the words in README.md; with claude, suggest a better title for README.md."
wait_for '← Projects' 10 || fail "project screen not opened (part B)"
pid2="$(ctl projects | jq -r '.projects[0].id')"
wait_cmd 90 '[ "$(nthreads $pid2)" -ge 2 ]' || fail "two threads not started within 90s: $(threads $pid2); chat: $(chat $pid2)"
[ "$(nthreads $pid2)" = 2 ] || fail "expected exactly 2 threads: $(threads $pid2)"
threads "$pid2" | jq -e '[.threads[].harness] | sort == ["claude","copilot"]' >/dev/null || fail "harnesses not copilot+claude: $(threads $pid2)"
threads "$pid2" | jq -e '[.threads[].number] == [1,2]' >/dev/null || fail "part B threads not numbered #1, #2: $(threads $pid2)"
wait_for 'on Copilot\.' 10 || fail "'on Copilot' not in the chat"
wait_for 'on Claude\.' 10 || fail "'on Claude' not in the chat"
wait_cmd 240 '[ "$(threads $pid2 | jq "[.threads[] | select(.status == \"done\")] | length")" = 2 ]' \
  || fail "threads did not both finish: $(threads $pid2)"
wait_cmd 30 '[ "$(finished $pid2)" -ge 2 ]' || fail "two finished reports missing: $(chat $pid2)"
wait_cmd 180 idle || fail "coordinator did not settle after the reports"
name="$(ctl projects | jq -r ".projects[] | select(.id == $pid2) | .name")"
[ "$name" != "do-two-things-with" ] || fail "project was not renamed"
echo "[renamed] $name"
sleep 1; tmux capture-pane -t "$E2E_SESSION" -e -p -S -200 > "$out_dir/task-3.1-chat.ansi"

# B2. a question about done work: answered without a new thread
say "what's the word count again?"
wait_cmd 5 '! idle' ; wait_cmd 180 idle || fail "word-count question turn did not end"
[ "$(nthreads $pid2)" = 2 ] || fail "a question started a new thread: $(threads $pid2)"
echo "[word count answer] $(db "select body from messages where project_id=$pid2 and role='coordinator' and scope='chat' order by id desc limit 1" | tr '\n' ' ' | cut -c1-200)"

# B3. more work on an existing subject goes to the copilot thread
cop="$(threads $pid2 | jq -r '.threads[] | select(.harness == "copilot") | .id')"
before="$(db "select count(*) from messages where thread_id=$cop and scope='thread' and role='coordinator'")"
say "with copilot, also count the lines"
wait_cmd 180 '[ "$(db "select count(*) from messages where thread_id=$cop and scope='"'"'thread'"'"' and role='"'"'coordinator'"'"'")" -gt '"$before"' ]' \
  || fail "the copilot thread got no new message: $(chat $pid2 | tail -5)"
[ "$(nthreads $pid2)" = 2 ] || fail "forwarding created a thread: $(threads $pid2)"
wait_cmd 240 '[ "$(finished $pid2)" -ge 3 ]' || fail "no report for the forwarded request: $(chat $pid2 | tail -5)"
wait_cmd 180 idle || fail "coordinator did not settle after the line count"
[ "$(nthreads $pid2)" = 2 ] || fail "a report made the coordinator start a thread: $(threads $pid2)"

# B4. memory
say "remember that this repo is a demo"
wait_cmd 180 'grep -qi demo "$XDG_DATA_HOME/swarmy/projects/$pid2/memory.md"' || fail "memory.md lacks demo: $(chat $pid2 | tail -3)"
wait_cmd 180 idle || fail "memory turn did not end"
[ "$(nthreads $pid2)" = 2 ] || fail "remembering started a thread"
[ -z "$(cd "$work2" && git status --porcelain)" ] || echo "note: project folder changed by threads: $(cd "$work2" && git status --porcelain | tr '\n' ' ')"
echo "--- chat ---"; chat "$pid2"
echo "PASS m3_threads"
