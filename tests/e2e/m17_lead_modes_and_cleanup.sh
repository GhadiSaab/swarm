#!/usr/bin/env bash
# End-to-end verification (zero tokens) of roadmap Phase 1:
#  1. Active Lead (default): the lead runs in the project repo, makes a small edit to a free file,
#     and is refused (with a reason) when an active thread owns the file.
#  2. A policy refusal that the harness turns into "Operation cancelled by user" (copilot) is
#     explained to the agent and the turn continues — no fake user cancellation.
#  3. Delegate mode (`ctl lead-mode … delegate`) moves the lead back to its scratch folder.
#  4. Thread cleanup: archive-done / unarchive / delete (refuses unapplied changes unless --force).
#  5. `/exit` on Home quits instead of creating a project named "exit".
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

fake="$E2E_ROOT/tests/e2e/fake-acp-agent.py"
cfg="$XDG_CONFIG_HOME/swarmy/config.toml"
clog="$E2E_TMP/lead.log"
script_file="$E2E_TMP/lead_script.json"

wait_cmd() { # <timeout_s> <shell condition>
  local t="$1" i=0; shift
  while [ "$i" -lt $((t * 10)) ]; do eval "$*" >/dev/null 2>&1 && return 0; sleep 0.1; i=$((i + 1)); done
  echo "wait_cmd timed out: $*" >&2; return 1
}
status_of() { ctl threads "$pid" | jq -r ".threads[] | select(.number == $1) | .$2"; }
assert_delegation_brief() {
  local mode="$1" prompt
  prompt="$(sed -n 's/^prompt=//p' "$clog" | jq -r --arg mode "in **$mode** mode" 'select(split("\n")[0] | contains($mode))')"
  [[ "$prompt" == *"Use only enough inspection to identify starting points"* ]] ||
    fail "$mode prompt does not limit upfront investigation"
  [[ "$prompt" == *"the goal, starting file or issue pointers, non-obvious user constraints, and what done means"* ]] ||
    fail "$mode prompt does not define the delegation brief"
  [[ "$prompt" == *"Include a detailed interface contract only when splitting one coupled feature across parallel teammates"* ]] ||
    fail "$mode prompt does not scope the interface contract exception"
}

cat > "$script_file" <<'JSON'
[
  {"when": "START_OWNED", "do": "CALL start_thread {\"title\":\"Owner\",\"harness\":\"fake-dev\",\"task\":\"APPEND owned.txt hello\\nSLEEP 8\\nSAY owner done\"}"},
  {"when": "LEAD_EDITS", "do": "PERM edit Write owned.txt ;; PERM edit Write free.txt ;; PERM execute git status ;; PERM execute git push origin main ;; SAY lead edits checked"},
  {"when": "BLOCKME", "do": "PERMABORT execute git push origin main"},
  {"when": "STOPME", "do": "SAY pushing now ;; PERMSTOP execute git push --force origin main"},
  {"when": "NOT the user cancelling", "do": "SAY recovered after block"},
  {"when": "PING_DELEGATE", "do": "SAY delegate pong"}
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
gated_writes = true
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-lead", FAKE_SCRIPT = "$script_file", FAKE_LOG = "$clog" }

[[harnesses]]
id = "fake-dev"
name = "Fake Dev"
command = ["$fake"]
color = "#aaaaaa"
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-dev" }
CFG

work="$E2E_TMP/repo"
mkdir -p "$work"
git -C "$work" init -q -b main
git -C "$work" config user.email t@example.com
git -C "$work" config user.name Tester
printf 'seed=1\n' > "$work/app.txt"
git -C "$work" add -A
git -C "$work" commit -qm init

tui_start 120 40 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"

# ---- 1. Active Lead is the default: it works in the repo and edits only free files
type_text "START_OWNED"
press Enter
wait_for '← Projects' 10 || fail "project not opened"
wait_for 'Active Lead' 5 || fail "lead mode chip not shown"
pid="$(ctl projects | jq -r '.projects[0].id')"
wait_cmd 10 '[ "$(status_of 1 status)" = working ]' || fail "thread #1 did not start: $(ctl threads "$pid")"
grep -q "^cwd=$work\$" "$clog" || fail "Active Lead did not run in the repo: $(grep cwd= "$clog")"
grep -q 'tools=.*archive_thread.*delete_thread' "$clog" || fail "lead lacks cleanup tools: $(grep tools= "$clog")"
assert_delegation_brief "Active Lead"

wait_cmd 10 '[ -f "$(status_of 1 workdir)/owned.txt" ]' || fail "thread #1 did not write owned.txt"
ctl send "$pid" "LEAD_EDITS" >/dev/null
wait_cmd 15 'ctl messages "$pid" | grep -q "lead edits checked"' || fail "lead edit turn did not finish: $(ctl messages "$pid")"
ctl messages "$pid" | grep -q 'perm Write owned.txt -> rejected' || fail "edit of a thread-owned file was not refused"
ctl messages "$pid" | grep -q 'perm Write free.txt -> allowed' || fail "edit of a free file was refused"
ctl messages "$pid" | grep -q 'perm git status -> allowed' || fail "safe check was refused"
ctl messages "$pid" | grep -q 'perm git push origin main -> rejected' || fail "git push was allowed"
[ -f "$work/free.txt" ] || fail "Active Lead edit did not land in the repo"
[ ! -f "$work/owned.txt" ] || fail "owned file was written by the lead"

# ---- 2. A refusal that aborts the turn ("Operation cancelled by user") is explained and resumed
ctl send "$pid" "BLOCKME" >/dev/null
wait_cmd 15 'ctl messages "$pid" | grep -q "recovered after block"' || fail "turn was not resumed after the block: $(ctl messages "$pid")"
grep -q 'aborted after rejecting git push origin main' "$clog" || fail "fake agent did not abort the turn"
grep -q 'not by the user' "$clog" || fail "continuation prompt did not explain the refusal"
if ctl messages "$pid" | grep -qi 'ran into a problem\|cancelled by user'; then
  fail "a false user-cancel surfaced in the chat: $(ctl messages "$pid")"
fi

# ---- 2b. same, when the harness ends normally with "Info: Operation cancelled by user" as text
n_before="$(ctl messages "$pid" | jq '[.messages[] | select(.body | contains("recovered after block"))] | length')"
ctl send "$pid" "STOPME" >/dev/null
wait_cmd 15 '[ "$(ctl messages "$pid" | jq "[.messages[] | select(.body | contains(\"recovered after block\"))] | length")" -gt "$n_before" ]' \
  || fail "turn was not resumed after a text-only cancel: $(swarm ctl messages "$pid")"
grep -q 'stopped after rejecting git push --force origin main' "$clog" || fail "fake agent did not stop the turn"
if ctl messages "$pid" | grep -q 'Operation cancelled by user'; then
  fail "the false cancel notice stayed in the lead's reply: $(swarm ctl messages "$pid")"
fi

# ---- 3. Delegate mode: scratch folder, mode chip flips
note="$(swarm ctl lead-mode "$pid" delegate)"
echo "$note" | grep -q 'Delegate' || fail "lead-mode did not report Delegate: $note"
wait_for 'Delegate' 5 || fail "mode chip did not switch to Delegate"
ctl send "$pid" "PING_DELEGATE" >/dev/null
wait_cmd 15 'ctl messages "$pid" | grep -q "delegate pong"' || fail "delegate lead did not answer"
grep -q "^cwd=$XDG_DATA_HOME/swarmy/projects/$pid/coordinator\$" "$clog" || fail "Delegate lead did not move to its scratch folder: $(grep cwd= "$clog")"
assert_delegation_brief "Delegate"
press BTab
wait_for 'Active Lead' 5 || fail "Shift+Tab did not toggle back to Active Lead"

# ---- 4. Thread cleanup
wait_cmd 20 '[ "$(status_of 1 status)" = done ]' || fail "thread #1 did not finish: $(ctl threads "$pid")"
wt1="$(status_of 1 workdir)"
out="$(swarm ctl archive-done "$pid")"
echo "$out" | grep -q '#1' || fail "archive-done did not archive #1: $out"
[ "$(ctl threads "$pid" | jq '.threads | length')" = 0 ] || fail "archived thread still listed: $(ctl threads "$pid")"
[ -d "$wt1" ] || fail "archiving removed the worktree"
swarm ctl unarchive "$pid" 1 >/dev/null || fail "unarchive failed"
[ "$(ctl threads "$pid" | jq '.threads | length')" = 1 ] || fail "unarchived thread not back"
if swarm ctl delete-thread "$pid" 1 >/dev/null 2>&1; then
  fail "delete-thread discarded unapplied changes without --force"
fi
swarm ctl delete-thread "$pid" 1 --force >/dev/null || fail "delete-thread --force failed"
[ ! -e "$wt1" ] || fail "deleted thread's worktree still exists: $wt1"
[ "$(ctl threads "$pid" | jq '.threads | length')" = 0 ] || fail "deleted thread still listed"

# ---- 5. /exit on Home quits and creates nothing
press Escape
wait_for 'your projects' 10 || fail "Esc did not return Home"
type_text "/exit"
press Enter
wait_cmd 5 '! tmux has-session -t "$E2E_SESSION"' || fail "/exit did not quit swarm"
[ "$(ctl projects | jq '.projects | length')" = 1 ] || fail "/exit created a project: $(ctl projects)"
echo "PASS m17_lead_modes_and_cleanup"
