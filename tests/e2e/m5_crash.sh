#!/usr/bin/env bash
# M5 scenario: a thread's agent process dies mid-turn. Swarm reconnects and resumes
# its work. A follow-up reuses the replacement agent. Fake agents only.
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

work="$E2E_TMP/work"; mkdir -p "$work"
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
id = "fake-copilot"
name = "Copilot"
command = ["$fake"]
color = "#aaaaaa"
env = { FAKE_MODE = "echo", FAKE_NAME = "fake-copilot", FAKE_DELAY = "8" }
CFG

tui_start 120 40 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"
type_text 'CALL start_thread {"title":"Long job","harness":"fake-copilot","task":"do the long job","readonly":true}'
press Enter
wait_for 'on Copilot' 10 || fail "thread card missing"
pid="$(ctl projects | jq -r '.projects[0].id')"

# 1. kill the agent process mid-turn
wait_cmd 10 '[ "$(ctl threads $pid | jq -r ".threads[0].agent_pid // empty")" != "" ]' || fail "no agent pid: $(ctl threads $pid)"
apid="$(ctl threads "$pid" | jq -r '.threads[0].agent_pid')"
sleep 1; kill -9 "$apid" || fail "could not kill $apid"

# 2. Swarm retries the disconnected turn automatically with a new agent.
wait_cmd 25 '[ "$(ctl threads $pid | jq -r ".threads[0].status")" = done ]' || fail "retried turn did not finish: $(ctl threads $pid)"
replacement="$(ctl threads "$pid" | jq -r '.threads[0].agent_pid // empty')"
[ -n "$replacement" ] && [ "$replacement" != "$apid" ] || fail "agent was not replaced"
transcript="$(ctl thread-messages "$pid" 1)"
jq -e 'any(.messages[]; .role == "system" and (.body | contains("reconnecting"))) and
       any(.messages[]; .role == "thread" and (.body | contains("fake-copilot heard:")))' <<<"$transcript" >/dev/null \
  || fail "transcript did not capture reconnection and the replacement's reply: $transcript"
ctl status | jq -e '.running == true' >/dev/null || fail "daemon died with the agent"

# 3. A follow-up reuses the replacement session.
ctl thread-send "$pid" 1 "are you back?" >/dev/null || fail "follow-up request failed"
wait_cmd 25 'ctl thread-messages "$pid" 1 | grep -q "fake-copilot heard: are you back"' || fail "replacement did not answer the follow-up"
[ "$(ctl threads "$pid" | jq -r '.threads[0].agent_pid')" = "$replacement" ] || fail "follow-up launched another agent"
click_back || fail "Projects link was not clickable"
wait_for 'your projects' 10 || fail "did not return Home"
echo "PASS m5_crash"
