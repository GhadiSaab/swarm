#!/usr/bin/env bash
# End-to-end verification (zero tokens) of roadmap Phase 4:
#  1. Worktrees share heavy gitignored dependency folders (node_modules) instead of duplicating
#     them; the link never shows up as a change; `ctl usage` reports worktree disk usage.
#  2. Token guardrail: a thread past `[budget] pause_tokens` is paused with a note.
#  3. PR-first finish: push the branch and open a PR (stub gh, local bare origin); after the PR
#     merges, "clean up" removes the worktree and branch and updates the local folder.
#  4. Lead handoff: the lead writes a summary and its next session starts from it.
#  5. Daemon restart: a thread that was working resumes automatically where it left off.
#  6. A non-git folder too large to copy gets a zero-copy read-only thread instead of failing.
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

fake="$E2E_ROOT/tests/e2e/fake-acp-agent.py"
cfg="$XDG_CONFIG_HOME/swarmy/config.toml"
llog="$E2E_TMP/lead.log"

wait_cmd() { # <timeout_s> <shell condition>
  local t="$1" i=0; shift
  while [ "$i" -lt $((t * 10)) ]; do eval "$*" >/dev/null 2>&1 && return 0; sleep 0.1; i=$((i + 1)); done
  echo "wait_cmd timed out: $*" >&2; return 1
}
status_of() { ctl threads "$pid" | jq -r ".threads[] | select(.number == $1) | .$2"; }
transcript() { swarm ctl thread-messages "$pid" "$1"; }

# a stub `gh` first on PATH (the daemon inherits it), and a local bare `origin`
bin="$E2E_TMP/bin"; mkdir -p "$bin"; cp "$E2E_ROOT/tests/e2e/stub-gh" "$bin/gh"; chmod +x "$bin/gh"
export PATH="$bin:$PATH" STUB_GH_LOG="$E2E_TMP/gh.log" STUB_GH_FAILS="$E2E_TMP/gh.fails"
echo 0 > "$STUB_GH_FAILS"
bare="$E2E_TMP/origin.git"; git init -q --bare -b master "$bare"
work="$E2E_TMP/work"; git clone -q "$bare" "$work" 2>/dev/null
git -C "$work" config user.email t@example.com; git -C "$work" config user.name Tester
git -C "$work" checkout -q -b master 2>/dev/null || true
printf 'node_modules/\n' > "$work/.gitignore"
printf '# demo\n' > "$work/README.md"
git -C "$work" add -A; git -C "$work" commit -qm init; git -C "$work" push -q origin master
mkdir -p "$work/node_modules/left-pad"; printf 'module.exports = 1\n' > "$work/node_modules/left-pad/index.js"

sed -i 's/^coordinator = "claude"/coordinator = "fake-lead"/' "$cfg"
cat >> "$cfg" <<CFG

[budget]
warn_tokens = 500
pause_tokens = 1000

[worktrees]
max_copy_mb = 1

[[harnesses]]
id = "fake-lead"
name = "Fake Lead"
command = ["$fake"]
color = "#10a37f"
coordinator = true
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-lead", FAKE_LOG = "$llog" }

[[harnesses]]
id = "fake-dev"
name = "Fake Dev"
command = ["$fake"]
color = "#aaaaaa"
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-dev", FAKE_ON = "swarm restarted while you were working=>echo resumed > RESUMED.txt" }
CFG

swarm ctl status >/dev/null || fail "daemon did not start"
tui_start 120 40 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"
type_text 'CALL start_thread {"title":"Shared deps","harness":"fake-dev","task":"APPEND src.txt hello\nTURN_TOKENS 1500"}'
press Enter
wait_for '← Projects' 10 || fail "project not opened"
pid="$(ctl projects | jq -r '.projects[0].id')"
wait_cmd 20 '[ "$(status_of 1 status)" = needs_you ] && [ "$(status_of 1 budget_state)" = 2 ]' \
  || fail "thread #1 did not pause at its token budget: $(ctl threads "$pid")"
wt="$(status_of 1 workdir)"

# ---- 1. shared dependency folder, invisible to git; disk usage
[ -L "$wt/node_modules" ] || fail "node_modules was not linked into the worktree"
[ -f "$wt/node_modules/left-pad/index.js" ] || fail "linked node_modules is not usable"
[ "$(status_of 1 changes | cut -f1)" = src.txt ] || fail "changes are not just src.txt: $(status_of 1 changes)"
transcript 1 | grep -q 'Shared node_modules from the project folder' || fail "no note about the shared folder"
swarm ctl usage "$pid" | grep -q 'in 1 worktree' || fail "usage not reported: $(swarm ctl usage "$pid")"

# ---- 2. token guardrail
ctl messages "$pid" | grep -q 'paused at its token budget' || fail "no budget pause note: $(swarm ctl messages "$pid")"
[ "$(status_of 1 budget_state)" = 2 ] || fail "budget_state not paused"

# ---- 3. PR-first finish, then clean up after the merge
note="$(swarm ctl pr "$pid" 1)" || fail "ctl pr failed"
echo "$note" | grep -q 'opened its pull request: https://github.com/me/demo/pull/7' || fail "PR not opened: $note"
[ "$(status_of 1 pr_url)" = https://github.com/me/demo/pull/7 ] || fail "pr_url not stored"
branch="$(status_of 1 branch)"
git --git-dir="$bare" rev-parse --verify --quiet "refs/heads/$branch" >/dev/null || fail "branch $branch not pushed to origin"
[ -d "$wt" ] || fail "opening a PR removed the worktree"
swarm ctl cleanup "$pid" 1 >/dev/null 2>&1 && fail "cleaned up before the PR was merged"
(cd "$work" && gh pr merge 7 >/dev/null) || fail "stub merge failed"
note="$(swarm ctl cleanup "$pid" 1)" || fail "cleanup after merge failed"
echo "$note" | grep -q 'was merged' || fail "unexpected cleanup note: $note"
[ ! -e "$wt" ] || fail "worktree still exists after cleanup"
[ "$(status_of 1 finish)" = merged ] || fail "thread not marked merged"
[ -f "$work/src.txt" ] || fail "local folder not updated after the merge"
[ -d "$work/node_modules/left-pad" ] || fail "cleanup touched the project's real node_modules"

# ---- 4. lead handoff
swarm ctl handoff-lead "$pid" >/dev/null || fail "handoff-lead failed"
wait_cmd 15 'ctl messages "$pid" | grep -q "Lead handed off"' || fail "lead did not hand off: $(swarm ctl messages "$pid")"
[ -s "$XDG_DATA_HOME/swarmy/projects/$pid/lead-handoff.md" ] || fail "no handoff summary saved"
ctl send "$pid" "SAY after handoff" >/dev/null
wait_cmd 15 'ctl messages "$pid" | jq -e ".messages | any(.role == \"coordinator\" and (.body | startswith(\"after handoff\")))"' \
  || fail "lead did not answer after handoff"
grep -q 'Handoff summary from your previous session' "$llog" || fail "fresh lead session lacks the handoff summary"

# ---- 5. daemon restart resumes a working thread
type_text 'CALL start_thread {"title":"Long job","harness":"fake-dev","task":"SAY started\nSLEEP 60"}'
press Enter
wait_cmd 15 '[ "$(status_of 2 status)" = working ] && transcript 2 | grep -q started' || fail "thread #2 did not start"
wt2="$(status_of 2 workdir)"
swarm ctl daemon-restart >/dev/null || fail "daemon restart failed"
wait_cmd 20 '[ -f "$wt2/RESUMED.txt" ]' || fail "thread #2 was not resumed after the restart: $(transcript 2)"
transcript 2 | grep -q 'Resuming after the swarm restart' || fail "no resume note"
ctl messages "$pid" | grep -q 'swarm restarted — resumed #2' || fail "chat lacks the resume note"
swarm ctl stop "$pid" 2 >/dev/null

# ---- 5b. no push access to origin (someone else's repo): the PR is opened from your fork
export STUB_GH_FORK="$E2E_TMP/fork.git"
swarm ctl daemon-restart >/dev/null || fail "daemon restart (fork env) failed"
type_text 'CALL start_thread {"title":"Fork change","harness":"fake-dev","task":"APPEND fork.txt hi"}'
press Enter
wait_cmd 20 '[ "$(status_of 3 status)" = done ]' || fail "thread #3 did not finish: $(ctl threads "$pid")"
mkdir -p "$bare/hooks"
printf '#!/bin/sh\necho "ERROR: Permission to me/demo.git denied to tester." >&2\nexit 1\n' > "$bare/hooks/pre-receive"
chmod +x "$bare/hooks/pre-receive"
note="$(swarm ctl pr "$pid" 3)" || fail "ctl pr (fork) failed"
echo "$note" | grep -q 'opened its pull request' || fail "fork PR not opened: $note"
branch3="$(status_of 3 branch)"
git --git-dir="$STUB_GH_FORK" rev-parse --verify --quiet "refs/heads/$branch3" >/dev/null || fail "branch not pushed to the fork"
git --git-dir="$bare" rev-parse --verify --quiet "refs/heads/$branch3" >/dev/null && fail "branch reached origin despite no access"
grep -q "pr create --repo me/demo --head tester:$branch3" "$STUB_GH_LOG" || fail "PR not opened from the fork head: $(tail -3 "$STUB_GH_LOG")"
rm -f "$bare/hooks/pre-receive"

# ---- 6. too large to copy → zero-copy read-only thread instead of an error
big="$E2E_TMP/big"; mkdir -p "$big"
for i in $(seq 1 1500); do printf '%01024d' 0 > "$big/f$i.txt"; done
press Escape; wait_for 'your projects' 10 || fail "Esc did not go Home"
tui_start 120 40 "$big"
wait_for 's w a r m' 15 || fail "Home not shown (big folder)"
type_text 'CALL start_thread {"title":"Big edit","harness":"fake-dev","task":"SAY looked"}'
press Enter
wait_for '← Projects' 10 || fail "big project not opened"
pid="$(ctl projects | jq -r '.projects[0].id')"
wait_cmd 20 '[ "$(status_of 1 status)" = done ]' || fail "big-folder thread failed: $(ctl threads "$pid")"
[ "$(status_of 1 kind)" = direct ] || fail "big-folder thread is not zero-copy: $(status_of 1 kind)"
transcript 1 | grep -q 'too large to copy' || fail "no zero-copy note"
echo "PASS m20_workspaces_and_recovery"
