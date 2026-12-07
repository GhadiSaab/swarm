#!/usr/bin/env bash
# M4 scenario: finish policy merge-request, against a local bare `origin` and a stub `gh`
# (tests/e2e/stub-gh): push the branch, open a PR, wait for CI, merge, update the local
# folder; a CI failure goes back to the same thread to fix. Fake agents only (no tokens).
# The live run against a real GitHub/GitLab repo is separate (needs the user's OK).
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

# a stub `gh` first on PATH, for the daemon too
bin="$E2E_TMP/bin"; mkdir -p "$bin"; cp "$E2E_ROOT/tests/e2e/stub-gh" "$bin/gh"; chmod +x "$bin/gh"
export PATH="$bin:$PATH" STUB_GH_LOG="$E2E_TMP/gh.log" STUB_GH_FAILS="$E2E_TMP/gh.fails"
echo 0 > "$STUB_GH_FAILS"

bare="$E2E_TMP/origin.git"; git init -q --bare -b master "$bare"
work="$E2E_TMP/work"; git clone -q "$bare" "$work" 2>/dev/null
git -C "$work" config user.email t@example.com; git -C "$work" config user.name Tester
git -C "$work" checkout -q -b master 2>/dev/null || true
printf '# demo\n' > "$work/README.md"; git -C "$work" add -A; git -C "$work" commit -qm init; git -C "$work" push -q origin master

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
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-dev", FAKE_ON = "CI failed=>echo fixed > FIX.txt" }
CFG

tui_start 120 45 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"
type_text 'SAY ready'; press Enter
wait_for '← Projects' 10 || fail "project screen not opened"
pid="$(ctl projects | jq -r '.projects[0].id')"
swarm ctl policy "$pid" merge-request >/dev/null || fail "ctl policy merge-request"

# 1. CI passes: pushed, PR opened, merged, local folder updated, URL in the chat
type_text 'CALL start_thread {"title":"Add hello","harness":"fake-dev","task":"APPEND README.md hello"}'; press Enter
wait_cmd 30 '[ "$(status_of 1 finish)" = merged ]' || fail "not merged: $(ctl threads $pid); gh: $(cat $STUB_GH_LOG 2>/dev/null)"
grep -q '^gh pr create .*--head swarm/' "$STUB_GH_LOG" || fail "no PR created: $(cat $STUB_GH_LOG)"
grep -q -- '--title Add hello' "$STUB_GH_LOG" || fail "PR title is not the thread title"
grep -qiE 'claude|co-authored|generated' "$STUB_GH_LOG" && fail "PR carries attribution"
git --git-dir="$bare" show master:README.md | grep -qx hello || fail "origin/master lacks the change"
wait_cmd 10 'grep -qx hello "$work/README.md"' || fail "local folder not updated after the merge"
wait_for 'https://github.com/me/demo/pull/7' 10 || fail "PR URL not in the chat"
wait_cmd 5 'card_col | grep -q "✔ Merged"' || fail "card not Merged: $(card_col)"

# 2. CI fails once: the log goes back to the thread, it fixes, CI passes, merged
echo 1 > "$STUB_GH_FAILS"
type_text 'CALL start_thread {"title":"Add bye","harness":"fake-dev","task":"APPEND README.md bye"}'; press Enter
wait_cmd 60 '[ "$(status_of 2 finish)" = merged ]' || fail "second not merged: $(ctl threads $pid)"
ctl thread-messages "$pid" 2 | jq -r '.messages[].body' | grep -q '^CI failed, fix it:' || fail "CI failure not sent to the thread"
ctl thread-messages "$pid" 2 | jq -r '.messages[].body' | grep -q 'assert 1 == 2' || fail "CI log not in the fix request"
git --git-dir="$bare" show master:FIX.txt | grep -qx fixed || fail "the fix did not land on origin"

press Escape; wait_for 'your projects' 10 || fail "Esc did not go Home"
echo "PASS m4_merge_request"
