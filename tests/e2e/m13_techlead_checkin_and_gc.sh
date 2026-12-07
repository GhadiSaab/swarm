#!/usr/bin/env bash
# End-to-end verification (zero tokens) for:
#  1. Thread -> Coordinator check-ins (`ask_coordinator`), pause in NeedsYou, coordinator auto-answer & resume
#  2. Active Tech Lead coordinator: `diff_thread` inspection + bounded `max_auto_hops` guardrail
#  3. Smart Worktree Disk Management: `swarm ctl gc --strip-artifacts` (keeps source edits intact!),
#     auto-prune on Apply, lazy worktree re-creation on follow-up message, and orphan cleanup.
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

fake="$E2E_ROOT/tests/e2e/fake-acp-agent.py"
cfg="$XDG_CONFIG_HOME/swarmy/config.toml"
clog="$E2E_TMP/coord.log"
script_file="$E2E_TMP/coord_script.json"

wait_cmd() { # <timeout_s> <shell condition>
  local t="$1" i=0; shift
  while [ "$i" -lt $((t * 10)) ]; do eval "$*" >/dev/null 2>&1 && return 0; sleep 0.1; i=$((i + 1)); done
  echo "wait_cmd timed out: $*" >&2; return 1
}
status_of() { ctl threads "$pid" | jq -r ".threads[] | select(.number == $1) | .$2"; }
click_apply() {
  local n line prefix
  n="$(screen | grep -n ' Apply ' | tail -1 | cut -d: -f1)"; [ -n "$n" ] || return 1
  line="$(screen | sed -n "${n}p")"; prefix="${line%% Apply *}"
  click $(( ${#prefix} + 2 )) "$n"
}

cat > "$script_file" <<'JSON'
[
  {
    "when": "START_CHECKIN_TASK",
    "do": "CALL start_thread {\"title\":\"Settings loader\",\"harness\":\"fake-dev\",\"task\":\"CALL ask_coordinator {\\\"question\\\":\\\"Use TOML or JSON for settings?\\\"}\"}"
  },
  {
    "when": "[Question from thread #1",
    "do": "CALL message_thread {\"thread_id\":1,\"text\":\"APPEND app.txt format=toml\\nSH mkdir -p output && dd if=/dev/zero of=output/blob.bin bs=1024 count=1200 2>/dev/null\\nSAY Implemented TOML loader\"}"
  },
  {
    "when": "Implemented TOML loader",
    "do": "CALL diff_thread {\"thread_id\":1} ;; SAY Reviewed diff for #1"
  },
  {
    "when": "TEST_HOP_LIMIT",
    "do": "CALL start_thread {\"title\":\"Hop test\",\"harness\":\"fake-dev\",\"task\":\"SAY TRIGGER_TWO_HOPS\"}"
  },
  {
    "when": "TRIGGER_TWO_HOPS",
    "do": "CALL message_thread {\"thread_id\":2,\"text\":\"SAY hop1\"} ;; CALL message_thread {\"thread_id\":2,\"text\":\"SAY hop2\"} ;; CALL message_thread {\"thread_id\":2,\"text\":\"SAY hop3\"}"
  }
]
JSON

sed -i 's/^coordinator = "claude"/coordinator = "fake-lead"\nmax_auto_hops = 2/' "$cfg"
cat >> "$cfg" <<CFG

[[harnesses]]
id = "fake-lead"
name = "Fake Lead"
command = ["$fake"]
color = "#10a37f"
coordinator = true
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-lead", FAKE_SCRIPT = "$script_file", FAKE_LOG = "$clog" }

[[harnesses]]
id = "fake-dev"
name = "Fake Dev"
command = ["$fake"]
color = "#aaaaaa"
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-dev" }
CFG

# Set up git repo with .gitignore for output/
work="$E2E_TMP/repo"
mkdir -p "$work"
git -C "$work" init -q -b main
git -C "$work" config user.email t@example.com
git -C "$work" config user.name Tester
printf 'output/\n' > "$work/.gitignore"
printf 'seed=1\n' > "$work/app.txt"
git -C "$work" add -A
git -C "$work" commit -qm init

tui_start 120 45 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"

# ---- Part 1 + 2a: Thread calls ask_coordinator -> Coordinator auto-answers -> Thread finishes -> Coordinator calls diff_thread
type_text "START_CHECKIN_TASK"
press Enter
wait_for '← Projects' 10 || fail "project not opened"
pid="$(ctl projects | jq -r '.projects[0].id')"

wait_cmd 25 '[ "$(status_of 1 status)" = done ]' || fail "thread #1 did not resume and finish: $(ctl threads "$pid")"
wait_cmd 15 'ctl messages "$pid" | grep -q "Reviewed diff for #1"' || fail "coordinator did not review diff: $(ctl messages "$pid")"

# Confirm thread asked coordinator, coordinator answered without duplicate finished report, AND diff_thread returned real unified diff with app.txt + format=toml
ctl messages "$pid" | grep -q 'asks coordinator: Use TOML or JSON for settings?' || fail "chat missing ask_coordinator note"
if ctl messages "$pid" | grep -q 'ask_coordinator ->'; then
  fail "duplicate finished report posted after ask_coordinator: $(ctl messages "$pid")"
fi
grep -q 'call=diff_thread .*format=toml' "$clog" || fail "diff_thread output did not show format=toml: $(cat "$clog")"
grep -q 'tools=.*diff_thread' "$clog" || fail "coordinator MCP tools missing diff_thread"

# ---- Part 2b: Bounded max_auto_hops = 2 guardrail prevents runaway autonomous loops
# User message resets auto_hops to 0; thread #2 replies TRIGGER_TWO_HOPS; coordinator attempts 3 message_thread calls in report turn -> 3rd must fail with limit error.
ctl send "$pid" "TEST_HOP_LIMIT" >/dev/null
wait_cmd 25 'grep -q "autonomous follow-up limit (2) reached" "$clog"' || fail "hop limit guardrail did not trigger: $(cat "$clog")"
wait_cmd 15 '[ "$(status_of 2 status)" = done ]' || fail "thread #2 did not settle"

# ---- Part 3a: Strip disposable build artifacts via `swarm ctl gc --strip-artifacts` while keeping unapplied edits intact!
wt1="$(status_of 1 workdir)"
[ -f "$wt1/output/blob.bin" ] || fail "expected gitignored artifact output/blob.bin in $wt1"

dry="$(ctl gc --dry-run --strip-artifacts)"
[ "$(echo "$dry" | jq -r '.gc_report.dry_run')" = "true" ] || fail "gc dry-run flag wrong: $dry"
[ "$(echo "$dry" | jq -r '.gc_report.kept_unapplied')" -ge 1 ] || fail "gc dry-run should count unapplied thread: $dry"
[ "$(echo "$dry" | jq -r '.gc_report.freed_bytes')" -ge 1000000 ] || fail "gc dry-run should estimate >=1MB artifact: $dry"
[ -f "$wt1/output/blob.bin" ] || fail "gc dry-run deleted file!"

run_gc="$(ctl gc --strip-artifacts)"
[ "$(echo "$run_gc" | jq -r '.gc_report.stripped_artifacts')" -ge 1 ] || fail "gc did not strip artifacts: $run_gc"
[ "$(echo "$run_gc" | jq -r '.gc_report.freed_bytes')" -ge 1000000 ] || fail "gc freed <1MB: $run_gc"
[ ! -e "$wt1/output/blob.bin" ] || fail "output/blob.bin still exists after strip_artifacts"

# ---- Part 3b: Apply still lands thread #1's source edits cleanly AND auto-prunes its worktree + branch!
branch1="$(status_of 1 branch)"
wait_for ' Apply ' 10 || fail "Apply button not visible after artifact strip"
click_apply || fail "Apply not clickable"
wait_cmd 15 'grep -qx "format=toml" "$work/app.txt"' || fail "app.txt not applied to main repo after artifact strip"
wait_cmd 10 '[ "$(status_of 1 workdir)" = "null" ]' || fail "worktree was not auto-pruned after Apply: $(ctl threads "$pid")"
[ ! -e "$wt1" ] || fail "pruned worktree directory still exists: $wt1"
if git -C "$work" rev-parse --verify --quiet "refs/heads/$branch1" >/dev/null 2>&1; then
  fail "merged branch $branch1 was not deleted after Apply"
fi

# ---- Part 3c: Lazy worktree re-creation when messaging a pruned applied thread
ctl thread-send "$pid" 1 "APPEND app.txt second_edit=ok ;; SAY lazy recreated" >/dev/null
wait_cmd 20 '[ "$(status_of 1 status)" = done ] && [ "$(status_of 1 workdir)" != "null" ]' || fail "pruned thread did not lazily recreate worktree: $(ctl threads "$pid")"
wt1_new="$(status_of 1 workdir)"
[ -d "$wt1_new" ] || fail "lazily recreated workdir missing on disk: $wt1_new"
grep -qx "second_edit=ok" "$wt1_new/app.txt" || fail "follow-up edit missing in recreated worktree"

# ---- Part 3d: Orphan directory sweep via `swarm ctl gc`
orphan="$XDG_DATA_HOME/swarmy/worktrees/999/stale-orphan"
mkdir -p "$orphan"
dd if=/dev/zero of="$orphan/junk.bin" bs=1024 count=256 2>/dev/null
gc_orph="$(ctl gc)"
[ "$(echo "$gc_orph" | jq -r '.gc_report.removed_orphans')" -ge 1 ] || fail "orphan not removed: $gc_orph"
[ ! -e "$orphan" ] || fail "orphan dir still exists after gc"

press Escape
wait_for 'your projects' 10 || fail "Esc did not return Home"
echo "PASS m13_techlead_checkin_and_gc"
