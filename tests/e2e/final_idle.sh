#!/usr/bin/env bash
# Final-review I4 (no tokens): a long tool call with no other activity (a slow build or
# test run) must not hit the turn's idle timeout.
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup
fake="$E2E_ROOT/tests/e2e/fake-acp-agent.py"
cfg="$XDG_CONFIG_HOME/swarmy/config.toml"
cat >> "$cfg" <<CFG

[acp]
turn_idle_timeout_secs = 3

[[harnesses]]
id = "fake-build"
name = "Fake Build"
command = ["$fake"]
color = "#aaaaaa"
env = { FAKE_MODE = "echo", FAKE_NAME = "fake-build", FAKE_DELAY = "0.1", FAKE_ACTIVITY = "7" }
CFG
out="$(timeout 60 swarm ctl chat --harness fake-build 'run the slow build' 2>&1)"; rc=$?
[ "$rc" = 0 ] || fail "turn failed during a long tool call (rc=$rc): $out"
echo "$out" | grep -q 'fake-build heard: run the slow build' || fail "no reply: $out"
echo "$out" | grep -q 'no activity' && fail "idle timeout hit during a tool call: $out"
echo "PASS final_idle"
