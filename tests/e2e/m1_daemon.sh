#!/usr/bin/env bash
# M1 scenario: daemon auto-spawn, status, harness listing, client death isolation.
set -u
. "$(dirname "$0")/lib.sh"
e2e_setup

[ ! -S "$XDG_RUNTIME_DIR/swarmy/swarm.sock" ] || fail "socket exists before any command"

# 0. concurrent cold start: 3 clients race to auto-spawn, exactly one daemon must result
for i in 1 2 3; do ctl status >"$E2E_TMP/race$i.out" 2>&1 & done
wait
for i in 1 2 3; do [ "$(cat "$E2E_TMP/race$i.out")" = '{"running":true}' ] || fail "racing client $i: $(cat "$E2E_TMP/race$i.out")"; done
daemons=""
for p in $(pgrep -x swarm); do
  tr '\0' ' ' < /proc/$p/cmdline 2>/dev/null | grep -Eq '(^| |/)swarm daemon $' || continue
  tr '\0' '\n' < /proc/$p/environ 2>/dev/null | grep -qx "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR" && daemons="$daemons $p"
done
set -- $daemons
[ "$#" = 1 ] || fail "expected exactly 1 daemon after concurrent start, found $#:$daemons"
[ "$(cat "$XDG_RUNTIME_DIR/swarmy/swarm.pid")" = "$1" ] || fail "pid file does not match the surviving daemon"

# 1. ctl status auto-spawns the daemon
out="$(ctl status)" || fail "ctl status exited non-zero"
[ "$out" = '{"running":true}' ] || fail "unexpected status output: $out"
[ -S "$XDG_RUNTIME_DIR/swarmy/swarm.sock" ] || fail "socket missing after auto-spawn"
[ -d "$XDG_DATA_HOME/swarmy" ] && [ -f "$XDG_DATA_HOME/swarmy/swarm.db" ] || fail "swarm.db not created in data dir"

# Daemon errors remain machine-readable and produce a failing exit status.
if ctl send 999999 test >"$E2E_TMP/daemon-error.json" 2>"$E2E_TMP/daemon-error.stderr"; then
  fail "ctl --json returned success for a daemon error"
fi
jq -e '.error | type == "string" and length > 0' "$E2E_TMP/daemon-error.json" >/dev/null \
  || fail "ctl --json did not preserve the daemon error payload"

# 2. harnesses: 5 ids, available flag, reason for unavailable
h="$(ctl harnesses)" || fail "ctl harnesses failed"
for id in claude codex copilot agy opencode; do
  echo "$h" | jq -e --arg id "$id" '.harnesses[] | select(.id==$id) | has("available")' >/dev/null \
    || fail "harness $id missing or lacks available: $h"
done
[ "$(echo "$h" | jq '.harnesses | length')" = 5 ] || fail "expected 5 harnesses"
echo "$h" | jq -e 'all(.harnesses[]; .available or ((.reason|type)=="string" and (.reason|length)>0))' >/dev/null \
  || fail "unavailable harness without reason: $h"
echo "$h" | jq -e '.harnesses[] | select(.id=="claude") | .coordinator == true' >/dev/null || fail "claude should be coordinator-capable"
echo "$h" | jq -e '.harnesses[] | select(.id=="codex") | .coordinator == true' >/dev/null || fail "codex should be coordinator-capable"
# every unavailable harness names the missing command
echo "$h" | jq -e 'all(.harnesses[]; .available or (.reason|startswith("command not found: ")))' >/dev/null \
  || fail "reason format wrong: $h"
# an entry whose command cannot exist must be reported unavailable with a reason
printf '\n[[harnesses]]\nid = "ghost"\nname = "Ghost"\ncommand = ["swarm-no-such-binary-xyz"]\ncolor = "#000000"\n' >> "$XDG_CONFIG_HOME/swarmy/config.toml"
kill "$(cat "$XDG_RUNTIME_DIR/swarmy/swarm.pid")"; sleep 0.3
echo "$(ctl harnesses)" | jq -e '.harnesses[] | select(.id=="ghost") | .available==false and .reason=="command not found: swarm-no-such-binary-xyz"' >/dev/null \
  || fail "ghost harness not reported unavailable with reason"

# 3. killing a ctl client leaves the daemon alive
pid="$(cat "$XDG_RUNTIME_DIR/swarmy/swarm.pid")"
kill -0 "$pid" 2>/dev/null || fail "daemon pid not alive"
setsid swarm ctl harnesses --json >/dev/null 2>&1 &
cp=$!
kill -9 "$cp" 2>/dev/null; wait "$cp" 2>/dev/null
kill -0 "$pid" 2>/dev/null || fail "daemon died when a client was killed"
out="$(ctl status)" || fail "status after client kill failed"
[ "$out" = '{"running":true}' ] || fail "status after client kill: $out"

# 4. stale socket recovery: kill daemon -9, ctl respawns
kill -9 "$pid"; sleep 0.3
out="$(ctl status)" || fail "status after daemon kill (stale socket) failed"
[ "$out" = '{"running":true}' ] || fail "respawn status: $out"
npid="$(cat "$XDG_RUNTIME_DIR/swarmy/swarm.pid")"
[ "$npid" != "$pid" ] || fail "daemon was not respawned"

# 5. no TCP listeners owned by the daemon
if command -v ss >/dev/null; then
  ss -ltnp 2>/dev/null | grep -q "pid=$npid," && fail "daemon has a TCP listener"
fi

# 6. non-JSON output is short human text
t="$(swarm ctl status)"; echo "$t" | grep -qi running || fail "human status text: $t"

echo "PASS m1_daemon"
