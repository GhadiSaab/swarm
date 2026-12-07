#!/usr/bin/env bash
# Final-review safety scenario (no tokens). Each part is one finding:
#  C2  a coordinator whose agent edits without asking (like codex) is put in read-only mode
#  I1  a read-only thread can't change the project folder (mode + permissions)
#  C1  Apply never aborts the user's own unfinished merge
#  C3  a folder that contains swarm's own data dir (e.g. ~) is never copied into itself
#  I3  a fresh `git init` folder (no commits): .git is never copied, listed or applied
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

fake="$E2E_ROOT/tests/e2e/fake-acp-agent.py"
cfg="$XDG_CONFIG_HOME/swarmy/config.toml"
flog="$E2E_TMP/fake.log"
wait_cmd() { # <timeout_s> <shell condition>
  local t="$1" i=0; shift
  while [ "$i" -lt $((t * 10)) ]; do eval "$*" >/dev/null 2>&1 && return 0; sleep 0.1; i=$((i + 1)); done
  echo "wait_cmd timed out: $*" >&2; return 1
}
status_of() { ctl threads "$pid" | jq -r ".threads[] | select(.number == $1) | .$2"; }
tmsgs() { ctl thread-messages "$pid" "$1" | jq -r '.messages[].body'; }
card_col() { screen | cut -c80-; }
click_apply() {
  local n line prefix
  n="$(screen | grep -n ' Apply ' | tail -1 | cut -d: -f1)"; [ -n "$n" ] || return 1
  line="$(screen | sed -n "${n}p")"; prefix="${line%% Apply *}"
  click $(( ${#prefix} + 2 )) "$n"
}
newproj() { # <folder> <first message>
  tui_start 120 45 "$1"; wait_for 's w a r m' 15 || fail "Home not shown"
  type_text "$2"; press Enter; wait_for '← Projects' 10 || fail "project not opened"
  pid="$(ctl projects | jq -r '.projects[0].id')"
}
mkrepo() { mkdir -p "$1"; git -C "$1" init -q -b main; git -C "$1" config user.email t@example.com; git -C "$1" config user.name Tester; }

sed -i 's/^coordinator = "claude"/coordinator = "fake-cx"/' "$cfg"
cat >> "$cfg" <<CFG

[[harnesses]]
id = "fake-cx"
name = "Fake Codex"
command = ["$fake"]
color = "#10a37f"
coordinator = true
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-cx", FAKE_MODES = "agent,read-only", FAKE_LOG = "$flog" }

[[harnesses]]
id = "fake-dev"
name = "Fake Dev"
command = ["$fake"]
color = "#aaaaaa"
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-dev", FAKE_MODES = "agent,read-only" }
CFG

# ---- C2: a coordinator that writes its working folder without asking can't touch the project
work="$E2E_TMP/repo"; mkrepo "$work"
printf '# demo\n' > "$work/README.md"; printf 'a\n' > "$work/other.txt"; git -C "$work" add -A; git -C "$work" commit -qm init
newproj "$work" 'APPEND x.txt hi ;; SAY ok'
wait_for 'fake-cx done' 15 || fail "C2: no reply"
[ -e "$work/x.txt" ] && fail "C2: the coordinator wrote into the project folder"
grep -q "cwd=$XDG_DATA_HOME/swarmy/projects/" "$flog" || fail "C2: coordinator not in its own folder: $(grep cwd= "$flog")"
grep -q "never change anything in it" "$flog" || fail "C2: prompt lacks the project-folder rule"

# ---- I1: a read-only thread can't change the folder either
type_text 'CALL start_thread {"title":"Look around","harness":"fake-dev","task":"APPEND y.txt hi\nPERM edit Write z.txt","readonly":true}'; press Enter
wait_cmd 20 '[ "$(status_of 1 status)" = done ]' || fail "I1: read-only thread did not finish"
[ -e "$work/y.txt" ] || [ -e "$work/z.txt" ] && fail "I1: a read-only thread changed the project folder"
tmsgs 1 | grep -q 'refused in read-only mode' || fail "I1: thread not in read-only mode"
tmsgs 1 | grep -q 'perm Write z.txt -> rejected' || fail "I1: edit permission not rejected"

# ---- C1: Apply while the user is in the middle of an unrelated merge
git -C "$work" checkout -q -b side; printf 'side\n' > "$work/other.txt"; git -C "$work" commit -qam side
git -C "$work" checkout -q main; printf 'main\n' > "$work/other.txt"; git -C "$work" commit -qam main
type_text 'CALL start_thread {"title":"Add hello","harness":"fake-dev","task":"APPEND README.md hello"}'; press Enter
wait_cmd 20 '[ "$(status_of 2 status)" = done ]' || fail "C1: thread did not finish"
git -C "$work" merge side >/dev/null 2>&1 && fail "C1: setup: merge should conflict"
printf 'resolved\n' > "$work/other.txt"; git -C "$work" add other.txt     # resolved, not committed yet
wait_for ' Apply ' 10 || fail "C1: no Apply button"
click_apply || fail "C1: Apply not clickable"
wait_cmd 10 '[ "$(status_of 2 status)" = needs_you ]' || fail "C1: Apply did not stop: $(ctl threads $pid)"
status_of 2 error | grep -q 'middle of a merge' || fail "C1: reason: $(status_of 2 error)"
[ -e "$(git -C "$work" rev-parse --absolute-git-dir)/MERGE_HEAD" ] || fail "C1: the user's merge was aborted"
[ "$(git -C "$work" show :other.txt)" = resolved ] || fail "C1: the user's resolved file was reset"
[ "$(cat "$work/other.txt")" = resolved ] || fail "C1: other.txt changed"
press Escape; wait_for 'your projects' 10; press C-c; sleep 0.5

# ---- C3: a non-git folder that contains swarm's data dir (like ~) is never copied
home="$E2E_TMP"   # XDG_DATA_HOME lives inside it
newproj "$home" 'CALL start_thread {"title":"Tidy","harness":"fake-dev","task":"APPEND notes.txt hi"}'
wait_cmd 15 '[ "$(status_of 1 status)" = needs_you ]' || fail "C3: thread not stopped: $(ctl threads $pid)"
status_of 1 error | grep -q "contains swarm's own data" || fail "C3: reason: $(status_of 1 error)"
[ -z "$(ls -A "$XDG_DATA_HOME/swarmy/worktrees/$pid" 2>/dev/null)" ] || fail "C3: something was copied: $(ls "$XDG_DATA_HOME/swarmy/worktrees/$pid")"
press Escape; wait_for 'your projects' 10; press C-c; sleep 0.5

# ---- I3: a fresh git repo without commits
fresh="$E2E_TMP/fresh"; mkrepo "$fresh"; printf 'x\n' > "$fresh/seed.txt"
newproj "$fresh" 'CALL start_thread {"title":"Scaffold","harness":"fake-dev","task":"APPEND app.txt hi"}'
wait_cmd 20 '[ "$(status_of 1 status)" = done ]' || fail "I3: thread did not finish"
wt="$(status_of 1 workdir)"
[ -e "$wt/.git" ] && fail "I3: .git was copied into the thread's folder"
status_of 1 changes | grep -q '\.git' && fail "I3: .git listed as changed: $(status_of 1 changes)"
wait_for ' Apply ' 10 || fail "I3: no Apply"
click_apply || fail "I3: Apply not clickable"
wait_cmd 10 '[ -e "$fresh/app.txt" ]' || fail "I3: app.txt not applied"
git -C "$fresh" status --porcelain >/dev/null 2>&1 || fail "I3: the repo is broken after Apply"

press Escape; wait_for 'your projects' 10; press C-c; sleep 0.5

# ---- a folder inside some other repo that doesn't track it (e.g. ~/code/repo/tmp/x)
outer="$E2E_TMP/outer"; mkrepo "$outer"; printf 'x\n' > "$outer/tracked.txt"; git -C "$outer" add -A; git -C "$outer" commit -qm init
inner="$outer/tmp/play"; mkdir -p "$inner"; printf 'hi\n' > "$inner/notes.txt"
newproj "$inner" 'CALL start_thread {"title":"Play","harness":"fake-dev","task":"APPEND notes.txt more"}'
wait_cmd 20 '[ "$(status_of 1 status)" = done ]' || fail "untracked folder: thread did not run: $(ctl threads $pid)"
[ "$(status_of 1 kind)" = copy ] || fail "untracked folder: expected a plain copy, got $(status_of 1 kind)"
git -C "$outer" branch --list 'swarm/*' | grep -q . && fail "untracked folder: a branch was left in the outer repo"
wait_for ' Apply ' 10 || fail "untracked folder: no Apply"
click_apply || fail "untracked folder: Apply not clickable"
wait_cmd 10 'grep -qx more "$inner/notes.txt"' || fail "untracked folder: not applied"

press Escape; wait_for 'your projects' 10 || fail "Esc did not go Home"
echo "PASS final_safety"
