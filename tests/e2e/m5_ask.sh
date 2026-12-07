#!/usr/bin/env bash
# M5 scenario: permission policy "ask". A thread's permission request makes its card wait;
# the thread screen shows the request with Allow / Deny; Allow lets it through, Deny
# refuses; a long wait for the answer does not time the turn out. Fake agents only.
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
card_col() { screen | cut -c80-; }
status_of() { ctl threads "$pid" | jq -r ".threads[] | select(.number == $1) | .status"; }
click_card() { # click the card whose title is <text> (right column); waits up to 5 s for it
  local n line prefix try
  for try in $(seq 50); do
    n=0
    while IFS= read -r line; do
      n=$((n + 1)); case "$line" in *"$1"*) ;; *) continue ;; esac
      prefix="${line%%"$1"*}"; [ "${#prefix}" -ge 79 ] && { click $(( ${#prefix} + 1 )) "$n"; return 0; }
    done < <(screen)
    sleep 0.1
  done
  return 1
}
click_text() { # click the last occurrence of <text>
  local n line prefix
  n="$(screen | grep -n -- "$1" | tail -1 | cut -d: -f1)"; [ -n "$n" ] || return 1
  line="$(screen | sed -n "${n}p")"; prefix="${line%%"$1"*}"
  click $(( ${#prefix} + 2 )) "$n"
}

work="$E2E_TMP/work"; mkdir -p "$work"
sed -i 's/^coordinator = "claude"/coordinator = "fake-coord"/' "$cfg"
cat >> "$cfg" <<CFG

[acp]
turn_idle_timeout_secs = 4

[[harnesses]]
id = "fake-coord"
name = "Fake Coord"
command = ["$fake"]
color = "#888888"
coordinator = true
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-coord" }

[[harnesses]]
id = "fake-dev"
name = "Copilot"
command = ["$fake"]
color = "#aaaaaa"
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-dev" }
CFG

tui_start 120 40 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"
type_text 'SAY ready'; press Enter
wait_for '← Projects' 10 || fail "project not opened"
pid="$(ctl projects | jq -r '.projects[0].id')"
# 0. policy auto (the default): a permission request goes through, nothing waits
type_text 'CALL start_thread {"title":"Auto W","harness":"fake-dev","task":"PERM edit Write W.txt\nSLEEP 3"}'; press Enter
wait_cmd 10 'ctl thread-messages "$pid" 1 | jq -r ".messages[].body" | grep -q "perm Write W.txt -> allowed"' || fail "auto policy: request not answered"
[ "$(status_of 1)" = working ] || fail "auto policy: thread shown as waiting while it works: $(ctl threads $pid)"
wait_cmd 15 '[ "$(status_of 1)" = done ]' || fail "auto policy: thread did not finish on its own: $(ctl threads $pid)"
ctl thread-messages "$pid" 1 | jq -r '.messages[].body' | grep -q 'perm Write W.txt -> allowed' || fail "auto policy: not allowed"
ctl threads "$pid" | jq -e '.threads[0].error == null' >/dev/null || fail "auto policy: left an 'asks for your OK': $(ctl threads $pid)"

swarm ctl permissions "$pid" ask >/dev/null || fail "ctl permissions ask"

# 1. the thread asks to write X.txt: its card waits for the user
type_text 'CALL start_thread {"title":"Make X","harness":"fake-dev","task":"PERM edit Write X.txt"}'; press Enter
wait_cmd 10 '[ "$(status_of 2)" = needs_you ]' || fail "card not waiting: $(ctl threads $pid)"
wait_cmd 5 'card_col | grep -q "Waiting for your answer"' || fail "card text: $(card_col)"
wt="$(ctl threads "$pid" | jq -r '.threads[1].workdir')"

# 2. the thread screen shows the request with Allow / Deny; waiting longer than the idle
#    timeout (4 s) must not end the turn
click_card 'Make X' || fail "Make X card not clickable"
wait_for '◆ Make X' 5 || fail "thread did not open"
wait_for 'Write X.txt' 5 || fail "permission request not shown"
assert_screen ' Allow ' || fail "no Allow button"
assert_screen ' Deny' || fail "no Deny button"
sleep 6
[ "$(status_of 2)" = needs_you ] || fail "turn timed out while waiting for the answer: $(ctl threads $pid)"
click_text ' Allow ' || fail "Allow not clickable"
wait_cmd 10 '[ -e "$wt/X.txt" ]' || fail "X.txt not written after Allow"
wait_cmd 10 '[ "$(status_of 2)" = done ]' || fail "not Done after Allow"
wait_for 'perm Write X.txt -> allowed' 5 || fail "agent did not get 'allowed'"
wait_for 'back to the project' 5 || fail "allowed thread did not leave its working state"
press Escape; wait_for '← Projects' 5 || fail "Esc did not return to the project"

# 3. Deny refuses
type_text 'CALL start_thread {"title":"Make Y","harness":"fake-dev","task":"PERM edit Write Y.txt"}'; press Enter
wait_cmd 10 '[ "$(status_of 3)" = needs_you ]' || fail "second card not waiting"
click_card 'Make Y' || fail "second card not clickable: $(ctl threads $pid | jq -c '[.threads[] | {number,title,status}]')"
wait_for '◆ Make Y' 5 || fail "second thread did not open"
wait_for ' Deny' 5 || fail "no Deny button"
wait_for 'Coordinator asked' 5 || fail "thread screen did not load"; sleep 0.5   # let the layout settle
click_text ' Deny' || fail "Deny not clickable"
wait_cmd 10 '[ "$(status_of 3)" = done ]' || fail "not Done after Deny"
wt2="$(ctl threads "$pid" | jq -r '.threads[2].workdir')"
[ -e "$wt2/Y.txt" ] && fail "Y.txt written despite Deny"
wait_for 'perm Write Y.txt -> rejected' 5 || fail "agent did not get 'rejected'"

wait_for 'back to the project' 5 || fail "finished thread did not leave its working state"
press Escape; wait_for '← Projects' 5 || fail "Esc did not return to the project"
press Escape; wait_for 'your projects' 10 || fail "Esc did not go Home"
echo "PASS m5_ask"
