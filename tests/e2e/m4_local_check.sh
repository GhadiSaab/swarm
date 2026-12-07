#!/usr/bin/env bash
# M4 scenario: finish policy local-check. A thread's changes merge on their own when the
# project's check passes; when it fails the thread gets the output to fix it, and after
# ci_fix_attempts (2) fixes the card waits for the user. Fake agents only (no tokens).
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
status_of() { ctl threads "$pid" | jq -r ".threads[] | select(.number == $1) | .$2"; }
card_col() { screen | cut -c80-; }

work="$E2E_TMP/work"; mkdir -p "$work"
git -C "$work" init -q -b master
git -C "$work" config user.email t@example.com; git -C "$work" config user.name Tester
printf '# demo\n' > "$work/README.md"; git -C "$work" add -A; git -C "$work" commit -qm init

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
id = "fake-dev"
name = "Fake Dev"
command = ["$fake"]
color = "#aaaaaa"
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-dev" }
CFG

tui_start 120 45 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"
type_text 'SAY ready'; press Enter
wait_for '← Projects' 10 || fail "project screen not opened"
pid="$(ctl projects | jq -r '.projects[0].id')"

# 1. the check passes: merged without a click
swarm ctl policy "$pid" local-check --command 'test -f DONE' >/dev/null || fail "ctl policy local-check"
ctl projects | jq -e ".projects[0].finish_policy.kind == \"local-check\"" >/dev/null || fail "policy not stored: $(ctl projects)"
type_text 'CALL start_thread {"title":"Make done","harness":"fake-dev","task":"SH touch DONE"}'; press Enter
wait_cmd 30 '[ -e "$work/DONE" ]' || fail "not merged after the check passed"
wait_cmd 10 '[ "$(status_of 1 finish)" = merged ]' || fail "thread not marked merged: $(ctl threads $pid)"
wait_cmd 5 'card_col | grep -q "✔ Merged"' || fail "card does not say Merged: $(card_col)"
git -C "$work" log --format=%s | grep -qx 'Make done' || fail "no commit named after the thread"

# 2. the check keeps failing: two fixes, then the user decides
swarm ctl policy "$pid" local-check --command 'echo "3 tests failed"; false' >/dev/null || fail "ctl policy 2"
type_text 'CALL start_thread {"title":"Break it","harness":"fake-dev","task":"APPEND README.md broken"}'; press Enter
wait_cmd 60 '[ "$(status_of 2 status)" = needs_you ]' || fail "never gave up: $(ctl threads $pid)"
fixes="$(ctl thread-messages "$pid" 2 | jq -r '.messages[].body' | grep -c '^The check failed, fix it:')"
[ "$fixes" = 2 ] || fail "expected 2 fix requests, got $fixes"
ctl thread-messages "$pid" 2 | jq -r '.messages[].body' | grep -q '3 tests failed' || fail "fix request lacks the check output"
wait_cmd 5 'card_col | grep -q "Waiting for your answer"' || fail "card not waiting: $(card_col)"
ctl messages "$pid" | jq -r '.messages[].body' | grep -q 'needs you: The check .* still fails after 2 fixes' || fail "no plain-words reason in the chat"
assert_screen 'Break it needs you: The check' || fail "reason not on screen"
grep -qx broken "$work/README.md" && fail "failing change was merged"

press Escape; wait_for 'your projects' 10 || fail "Esc did not go Home"
echo "PASS m4_local_check"
