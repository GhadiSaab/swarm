#!/usr/bin/env bash
# M7 scenario: Home coordinator + model pickers, runtime coordinator & thread model
# switching (including live-discovered & custom models), + New thread model selection,
# and `swarm ctl model` / `thread-model` / `coordinator`. Fake agents only (no tokens).
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

work="$E2E_TMP/work"; mkdir -p "$work"
fake="$E2E_ROOT/tests/e2e/fake-acp-agent.py"
flog="$E2E_TMP/fake.log"
cfg="$XDG_CONFIG_HOME/swarmy/config.toml"

row_of() { screen | grep -nF -- "$1" | head -1 | cut -d: -f1; }
col_of() {
  local line; line="$(screen | grep -F -- "$1" | head -1)"
  local prefix="${line%%"$1"*}"; echo $(( ${#prefix} + 1 ))
}
click_on() { local r c; r="$(row_of "$1")"; c="$(col_of "$1")"; [ -n "$r" ] || return 1; click "$c" "$r"; }
db() { python3 -c 'import sqlite3,sys; c=sqlite3.connect(sys.argv[1]); r=c.execute(sys.argv[2]).fetchall(); c.commit(); print("\n".join("|".join(map(str,x)) for x in r))' "$XDG_DATA_HOME/swarmy/swarm.db" "$1"; }

sed -i 's/^coordinator = "claude"/coordinator = "fake-a"/' "$cfg"
cat >> "$cfg" <<CFG

[[harnesses]]
id = "fake-a"
name = "Fake A"
command = ["$fake"]
models = ["alpha-fast", "alpha-pro"]
color = "#888888"
coordinator = true
env = { FAKE_MODE = "echo", FAKE_NAME = "fake-a", FAKE_DELAY = "0", FAKE_LOG = "$flog", FAKE_MODELS = "alpha-fast,alpha-pro" }

[[harnesses]]
id = "fake-b"
name = "Fake B"
command = ["$fake"]
models = ["beta-mini"]
color = "#999999"
coordinator = true
env = { FAKE_MODE = "echo", FAKE_NAME = "fake-b", FAKE_DELAY = "0", FAKE_LOG = "$flog", FAKE_MODELS = "beta-default,beta-mini,beta-live" }

[[harnesses]]
id = "fake-ghost"
name = "Fake Ghost"
command = ["no-such-binary-xyz"]
color = "#666666"
coordinator = true

[[harnesses]]
id = "fake-worker"
name = "Fake Worker"
command = ["$fake"]
models = ["work-fast", "work-deep"]
color = "#44aa88"
coordinator = false
env = { FAKE_MODE = "echo", FAKE_NAME = "fake-worker", FAKE_DELAY = "0", FAKE_LOG = "$flog", FAKE_MODELS = "work-default,work-fast,work-deep" }
CFG

# 1. Home shows coordinator and model pickers at top right
tui_start 120 38 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"
wait_for 'coordinator: fake-a ▾' 5 || fail "Home lacks coordinator picker"
wait_for 'model: default ▾' 5 || fail "Home lacks model picker"

# 2. Picking an unavailable coordinator on Home shows a clear notice and keeps fake-a
click_on 'coordinator: fake-a ▾' || fail "Home coordinator picker not clickable"
wait_for 'Fake Ghost' 5 || fail "Home coordinator menu did not open"
click_on 'Fake Ghost' || fail "Fake Ghost not clickable"
wait_for "Fake Ghost isn't installed" 5 || fail "missing notice for unavailable coordinator on Home"
assert_screen 'coordinator: fake-a ▾' || fail "coordinator changed to unavailable harness"

# 3. Pick Fake B + beta-mini on Home BEFORE creating the project
click_on 'coordinator: fake-a ▾' || fail "Home coordinator picker not clickable (2)"
wait_for 'Fake B' 5 || fail "Fake B missing from Home menu"
click_on 'Fake B' || fail "Fake B not clickable"
wait_for 'coordinator: fake-b ▾' 5 || fail "Home coordinator did not switch to fake-b"

click_on 'model: default ▾' || fail "Home model picker not clickable"
wait_for 'beta-mini' 5 || fail "beta-mini missing from Home model menu"
click_on 'beta-mini' || fail "beta-mini not clickable"
wait_for 'model: beta-mini ▾' 5 || fail "Home model did not switch to beta-mini"

# 4. Create the project: starts immediately on fake-b + beta-mini (not default fake-a!)
type_text "hello from home picker"; press Enter
wait_for '← Projects' 10 || fail "project screen not opened"
wait_for 'coordinator: fake-b ▾' 5 || fail "project did not start on fake-b"
wait_for 'model: beta-mini ▾' 5 || fail "project header did not show beta-mini"
wait_for 'fake-b heard: hello from home picker' 15 || fail "fake-b did not answer first turn"
pid="$(ctl projects | jq -r '.projects[0].id')"
[ "$(db "select coordinator, coordinator_model from projects where id=$pid")" = "fake-b|beta-mini" ] \
  || fail "DB coordinator/model wrong: $(db "select coordinator, coordinator_model from projects where id=$pid")"
grep -qx 'model=beta-mini' "$flog" || fail "fake-b did not receive model=beta-mini: $(cat "$flog")"

# 5. Live-discovered model (beta-live) now appears in Project model picker!
click_on 'model: beta-mini ▾' || fail "Project model picker not clickable"
wait_for 'beta-live' 5 || fail "live-discovered model beta-live missing from Project model menu"
click_on 'beta-live' || fail "beta-live not clickable"
wait_for 'model: beta-live ▾' 5 || fail "Project header did not switch to beta-live"
type_text "second turn on beta-live"; press Enter
wait_for 'fake-b heard: second turn on beta-live' 15 || fail "second turn failed"
grep -qx 'model=beta-live' "$flog" || fail "fake-b did not switch to model=beta-live: $(cat "$flog")"

# 6. Custom model input inside Project model picker
click_on 'model: beta-live ▾' || fail "Project model picker not clickable (custom)"
wait_for 'custom model' 5 || fail "custom model row missing"
type_text "custom-beta-9"; press Enter
wait_for 'model: custom-beta-9 ▾' 5 || fail "Project header did not switch to custom-beta-9"
[ "$(db "select coordinator_model from projects where id=$pid")" = "custom-beta-9" ] \
  || fail "custom model not stored in DB"

# 7. + New thread modal: pick Fake Worker and cycle Model to work-deep
click_on '+ New thread' || fail "+ New thread not clickable"
wait_for 'Which AI should do it\?' 5 || fail "New thread form did not open"
click_on 'Fake Worker' || fail "Fake Worker not clickable"
wait_for 'Model: default' 5 || fail "Model row missing in New thread form"
click_on 'Model: default' || fail "Model row not clickable (1)"
wait_for 'Model: work-fast' 5 || fail "Model did not cycle to work-fast"
click_on 'Model: work-fast' || fail "Model row not clickable (2)"
wait_for 'Model: work-deep' 5 || fail "Model did not cycle to work-deep"
type_text "check the logs"; press Enter
wait_for 'on Fake Worker · work-deep' 10 || fail "thread card missing model work-deep"
wait_for '✔ Done' 15 || fail "thread did not finish"
grep -qx 'model=work-deep' "$flog" || fail "worker did not receive model=work-deep: $(cat "$flog")"

# 8. Thread screen: open thread, switch model via header dropdown to work-fast, verify next turn
click_on 'Check the logs' || fail "thread card not clickable"
wait_for 'on Fake Worker · work-deep ▾' 5 || fail "thread header lacks model work-deep"
click_on 'on Fake Worker · work-deep ▾' || fail "thread model picker not clickable"
wait_for 'work-fast' 5 || fail "work-fast missing from thread model menu"
assert_screen 'harness stays fixed per thread' || fail "footer missing from thread model menu"
click_on 'work-fast' || fail "work-fast not clickable"
wait_for 'on Fake Worker · work-fast ▾' 5 || fail "thread header did not update to work-fast"
type_text "follow up on work-fast"; press Enter
wait_for 'fake-worker heard: follow up on work-fast' 15 || fail "follow-up turn failed"
grep -qx 'model=work-fast' "$flog" || fail "worker did not switch to model=work-fast: $(cat "$flog")"

# 9. CLI: `swarm ctl model` and `swarm ctl thread-model` reset back to default
swarm ctl model "$pid" default >/dev/null || fail "ctl model default failed"
swarm ctl thread-model "$pid" 1 default >/dev/null || fail "ctl thread-model default failed"
wait_for 'on Fake Worker ▾' 5 || fail "thread header did not reset to default after ctl thread-model"
[ "$(db "select coordinator_model from projects where id=$pid")" = "None" ] \
  || fail "ctl model default did not clear coordinator_model"

press Escape
wait_for 'model: default ▾' 5 || fail "project header did not reflect ctl model default"
press Escape
wait_for 'your projects' 10 || fail "Esc did not return Home"

echo "PASS m7_home_picker_models"
