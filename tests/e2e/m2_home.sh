#!/usr/bin/env bash
# M2 scenario: Home screen, project creation, project list, mouse open, quit.
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

work="$E2E_TMP/work"
mkdir -p "$work"
# new projects start their coordinator: use a fake one here (no tokens)
cfg="$XDG_CONFIG_HOME/swarmy/config.toml"
sed -i 's/^coordinator = "claude"/coordinator = "fake-echo"/' "$cfg"
printf '\n[[harnesses]]\nid = "fake-echo"\nname = "Fake Echo"\ncommand = ["%s"]\ncolor = "#888888"\ncoordinator = true\nenv = { FAKE_MODE = "echo", FAKE_DELAY = "0" }\n' \
  "$E2E_ROOT/tests/e2e/fake-acp-agent.py" >> "$cfg"
# how Home shows a folder: $HOME collapsed to ~
shown_folder() { case "$1" in "$HOME"/*) echo "~${1#"$HOME"}" ;; *) echo "$1" ;; esac; }

# row (1-based) and column of the first screen line containing $1
row_of() { screen | grep -nF -- "$1" | head -1 | cut -d: -f1; }
col_of() {
  local line; line="$(screen | grep -F -- "$1" | head -1)"
  local prefix="${line%%"$1"*}"; echo $(( ${#prefix} + 1 ))
}
db() { python3 -c 'import sqlite3,sys; c=sqlite3.connect(sys.argv[1]); r=c.execute(sys.argv[2]).fetchall(); c.commit(); print("\n".join("|".join(map(str,x)) for x in r))' "$XDG_DATA_HOME/swarmy/swarm.db" "$1"; }

# 1. Home renders: wordmark, question, key hints; the TUI auto-spawns the daemon
tui_start 120 36 "$work"
wait_for 's w a r m' 15 || fail "wordmark not shown"
assert_screen 'What are you working on\?' || fail "question not shown"
assert_screen 'starts a new project in the current folder' || fail "prompt hint not shown"
assert_screen '⏎ new / open' && assert_screen '↑↓ pick project' && assert_screen '\? help' || fail "key hints not shown"
[ -S "$XDG_RUNTIME_DIR/swarmy/swarm.sock" ] || fail "TUI did not auto-spawn the daemon"

# Ruling F: on a fresh Home (prompt focus) q is typed, not quit
press q
wait_for '› q' 5 || fail "q on a fresh Home was not typed into the prompt"
tmux has-session -t "$E2E_SESSION" 2>/dev/null || fail "q on a fresh Home quit the TUI"
press Escape

# idle Home must not busy-loop (twinkle is throttled): < 30% of one core over 3s
tpid="$(tmux list-panes -t "$E2E_SESSION" -F '#{pane_pid}')"
cpu() { awk '{print $14 + $15}' "/proc/$tpid/stat"; }
c0="$(cpu)"; sleep 3; c1="$(cpu)"
[ $((c1 - c0)) -lt 90 ] || fail "idle Home used $((c1 - c0)) ticks of CPU in 3s"

# 2. typing + Enter creates a project and opens it
type_text "plan a birthday party"
press Enter
wait_for '← Projects' 60 || fail "project screen not opened"
name="$(ctl projects | jq -r '.projects[0].name')"
[ -n "$name" ] && [ "$name" != "untitled" ] && [ "$name" != "null" ] || fail "bad project name: '$name'"
assert_screen "$name" || fail "project name '$name' not on the project screen"
[ "$(ctl projects | jq -r '.projects[0].folder')" = "$work" ] || fail "project folder is not the TUI's cwd"
[ "$(db "select role, body from messages where role='user'")" = "user|plan a birthday party" ] || fail "first message not stored"

# 3. Esc goes back to Home, which lists the project with its folder
press Escape
wait_for 'your projects' 10 || fail "Home not shown after Esc"
row="$(row_of "$name")"
[ -n "$row" ] || fail "project not listed on Home"
screen | sed -n "${row}p" | grep -qF -- "$(shown_folder "$work")" || fail "folder not on the project row"
screen | sed -n "${row}p" | grep -q 'idle' || fail "new project row has no status word"

# 4. more projects: most recently active first, status words from thread state
press Escape   # back to the prompt
type_text "fix the flaky login tests please"; press Enter
wait_for '← Projects' 10 || fail "second project not opened"; press Escape; wait_for 'your projects' 10
press Escape
type_text "write the quarterly report"; press Enter
wait_for '← Projects' 10 || fail "third project not opened"; press Escape; wait_for 'your projects' 10
ids="$(ctl projects | jq -r '[.projects[].name] | join(",")')"
[ "$ids" = "write-the-quarterly-report,fix-the-flaky-login,$name" ] || fail "order/names wrong: $ids"
p1="$(ctl projects | jq -r --arg n "$name" '.projects[] | select(.name==$n) | .id')"
p2="$(ctl projects | jq -r '.projects[] | select(.name=="fix-the-flaky-login") | .id')"
p3="$(ctl projects | jq -r '.projects[] | select(.name=="write-the-quarterly-report") | .id')"
now="$(date +%s)"
db "insert into threads(project_id,title,harness,status,created_at,updated_at) values
  ($p1,'a','claude','working',$now,$now),($p1,'b','codex','working',$now,$now),($p1,'c','codex','done',$now,$now),
  ($p2,'d','copilot','needs_you',$now,$now)" >/dev/null
db "update projects set last_active_at = $((now - 3*86400 - 60)) where id = $p3" >/dev/null
wait_for "$name +2 working" 10 || fail "'2 working' not shown"
wait_for 'fix-the-flaky-login +1 needs you' 10 || fail "'1 needs you' not shown"
wait_for 'write-the-quarterly-report +idle · 3d' 10 || fail "'idle · 3d' not shown"
r1="$(row_of 'write-the-quarterly')"; r2="$(row_of 'fix-the-flaky-login')"
[ "$r2" -lt "$r1" ] || fail "projects not ordered by recent activity"

# 5. clicking a project row opens it; Esc returns
row="$(row_of 'fix-the-flaky-login')"; col="$(col_of 'fix-the-flaky-login')"
click "$col" "$row"
wait_for '← Projects' 10 || fail "click on project row did not open it"
assert_screen 'fix-the-flaky-login' || fail "clicked project's name not shown"
screen | grep -q 'your projects' && fail "still on Home after click"
press Escape
wait_for 'your projects' 10 || fail "Esc did not return Home"

# 6. keyboard: ↓ picks the first project, ⏎ opens it
press Escape; press Down; press Enter
wait_for '← Projects' 10 || fail "↓ ⏎ did not open a project"
assert_screen 'fix-the-flaky-login' || fail "↓ ⏎ opened the wrong project"
press Escape; wait_for 'your projects' 10

# 7. Ruling F: with text typed, q is just a letter (from the list too); Esc clears
press Escape; type_text "aq"
wait_for '› aq' 5 || fail "q with text typed did not go to the prompt"
tmux has-session -t "$E2E_SESSION" 2>/dev/null || fail "q quit while text was typed"
press Down; type_text "q"
wait_for '› aqq' 5 || fail "q from the list with text typed did not go to the prompt"
press Escape; press Escape   # list → prompt, clear
wait_for 'What are you working on' 5

# 8. a create in flight: a row click is ignored (no second project screen) and text
#    typed meanwhile survives; Esc goes straight back to Home
type_text "concurrent create"
row="$(row_of 'fix-the-flaky-login')"; col="$(col_of 'fix-the-flaky-login')"
tmux send-keys -t "$E2E_SESSION" Enter \; send-keys -t "$E2E_SESSION" -l "$(printf '\033[<0;%s;%sM\033[<0;%s;%sm' "$col" "$row" "$col" "$row")next one"
wait_for '← Projects' 10 || fail "created project not opened"
wait_for 'concurrent-create' 5 || fail "opened the clicked project instead of the created one"
press Escape
wait_for 'your projects' 10 || fail "Esc did not return Home (two project screens were stacked)"
wait_for '› next one' 5 || fail "text typed during the create was wiped"
press Escape   # clear the prompt (focus is on the list after coming back → Esc to prompt, Esc to clear)
press Escape
wait_for 'What are you working on' 5

# 9. q quits from Home with a project highlighted and nothing typed; daemon keeps running
press Down
press q
for _ in $(seq 50); do tmux has-session -t "$E2E_SESSION" 2>/dev/null || break; sleep 0.1; done
tmux has-session -t "$E2E_SESSION" 2>/dev/null && fail "q did not quit"
[ "$(ctl status)" = '{"running":true}' ] || fail "daemon died with the TUI"

echo "PASS m2_home"
