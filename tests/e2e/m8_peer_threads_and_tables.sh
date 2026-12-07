#!/usr/bin/env bash
# M8 scenario: thread-to-thread communication (list_threads, read_thread, message_thread)
# via thread-scoped MCP shim, plus adaptive Markdown table / <br> / *italic* rendering.
# Fake ACP agents only (no tokens).
set -u
export LC_ALL=C.UTF-8
. "$(dirname "$0")/lib.sh"
e2e_setup

work="$E2E_TMP/work"; mkdir -p "$work"
fake="$E2E_ROOT/tests/e2e/fake-acp-agent.py"
cfg="$XDG_CONFIG_HOME/swarmy/config.toml"

wait_cmd() {
  local t="$1" i=0; shift
  while [ "$i" -lt $((t * 10)) ]; do eval "$*" >/dev/null 2>&1 && return 0; sleep 0.1; i=$((i + 1)); done
  echo "wait_cmd timed out: $*" >&2; return 1
}

cat > "$E2E_TMP/agy.json" <<'JSON'
[
  {
    "when": "From thread #2",
    "do": "SAY Confirmed 4K is $0.240"
  },
  {
    "when": "pricing",
    "do": "SAY | Tier | Mult | Notes |\nSAY | :--- | :--- | :--- |\nSAY | Standard | 1.0x | Normal |\nSAY | Batch | 0.5x | Async<br>24h |\nSAY ---\nSAY | Model | Input (Text/Image) per 1M Tokens | Input Image Token Weight | Cache Read per 1M Tokens | Text / Thinking Output per 1M Tokens | Image Output per 1M Tokens | Effective Standard Cost per Generated Image |\nSAY | :--- | :--- | :--- | :--- | :--- | :--- | :--- |\nSAY | Gemini 3 Pro (`g3`) | $2.00 | 560 tokens (~$0.0011) | $0.20 | $12.00 *(thinking)* | $120.00 | • 1K: $0.134<br>• 4K: $0.240 |"
  }
]
JSON

cat > "$E2E_TMP/haiku.json" <<'JSON'
[
  {
    "when": "check #1",
    "do": "CALL list_threads {}\nCALL read_thread {\"thread_id\":1}\nCALL message_thread {\"thread_id\":2,\"text\":\"self\"}\nCALL message_thread {\"thread_id\":1,\"text\":\"Double check 4K price\"}"
  }
]
JSON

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
id = "fake-agy"
name = "Fake Agy"
command = ["$fake"]
color = "#4285f4"
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-agy", FAKE_SCRIPT = "$E2E_TMP/agy.json" }

[[harnesses]]
id = "fake-haiku"
name = "Fake Haiku"
command = ["$fake"]
color = "#d97757"
env = { FAKE_MODE = "tools", FAKE_NAME = "fake-haiku", FAKE_SCRIPT = "$E2E_TMP/haiku.json" }
CFG

tui_start 120 42 "$work"
wait_for 's w a r m' 15 || fail "Home not shown"

# 1. Start thread #1 (Fake Agy) emitting a compact table + wide 7-col table + <br> + *italic* + ---
type_text 'CALL start_thread {"title":"Pricing Research","harness":"fake-agy","readonly":true,"task":"research pricing"}'
press Enter
wait_for '← Projects' 10 || fail "project screen not opened"
pid="$(ctl projects | jq -r '.projects[0].id')"
wait_cmd 15 '[ "$(ctl threads "$pid" | jq -r ".threads[0].status")" = done ]' || fail "thread #1 did not finish"

# 2. Start thread #2 (read-only Fake Haiku) that inspects #1 via list_threads + read_thread,
#    tries self-message (must error) & messages #1 directly!
type_text 'CALL start_thread {"title":"Haiku Review","harness":"fake-haiku","readonly":true,"task":"check #1"}'
press Enter
wait_cmd 15 '[ "$(ctl threads "$pid" | jq -r ".threads[1].status")" = done ]' || fail "thread #2 did not finish"
wait_cmd 15 'swarm ctl thread-messages "$pid" 1 | grep -q "Confirmed 4K is \$0.240"' || fail "thread #1 did not reply to peer message"
wait_cmd 15 '[ "$(ctl threads "$pid" | jq -r ".threads[0].status")" = done ]' || fail "thread #1 did not finish peer reply"

# 3. Verify thread #2 really read thread #1's pricing report and could not self-message
t1_msgs="$(swarm ctl thread-messages "$pid" 1)"
echo "$t1_msgs" | grep -q 'From thread #2 "Haiku Review":' || fail "thread #1 did not receive peer message: $t1_msgs"
echo "$t1_msgs" | grep -q 'Confirmed 4K is \$0.240' || fail "thread #1 did not process peer message: $t1_msgs"
swarm ctl messages "$pid" | grep -q 'Thread #2 "Haiku Review" messaged #1 "Pricing Research"' \
  || fail "project chat did not log peer message"

# Verify read_thread tool works directly for thread #2 (and self-message is blocked)
python3 - "$XDG_RUNTIME_DIR/swarmy/swarm.sock" "$pid" <<'PY'
import json, socket, sys
sock, pid = sys.argv[1], int(sys.argv[2])
def call(req):
    s = socket.socket(socket.AF_UNIX)
    s.connect(sock)
    s.sendall((json.dumps(req) + "\n").encode())
    return json.loads(s.makefile().readline())
threads = call({"cmd": "list_threads", "project": pid})["threads"]
t2_id = threads[1]["id"]
r = call({"cmd": "tool", "project": pid, "from_thread": t2_id, "name": "read_thread", "args": {"thread_id": 1}})
assert "Confirmed 4K is $0.240" in str(r["tool_result"]["last_report"]), f"read_thread missing report: {r}"
self_err = call({"cmd": "tool", "project": pid, "from_thread": t2_id, "name": "message_thread", "args": {"thread_id": 2, "text": "loop"}})
assert "cannot message itself" in self_err.get("error", ""), f"expected self-message error: {self_err}"
coord_err = call({"cmd": "tool", "project": pid, "from_thread": t2_id, "name": "start_thread", "args": {"title": "x", "harness": "fake-agy", "task": "y"}})
assert "threads may only call" in coord_err.get("error", ""), f"expected coord-only error: {coord_err}"
PY
[ $? -eq 0 ] || fail "peer tool assertions failed"

# 4. Open thread #1 screen and verify adaptive Markdown rendering (box table + card view + peer label)
press Down; press Enter
wait_for '◆ Pricing Research' 5 || fail "thread #1 screen did not open"
wait_for '┌─' 5 || fail "compact table not rendered with Unicode box borders"
assert_screen '▸ Gemini 3 Pro \(g3\)' || fail "wide 7-col table not rendered as structured card"
assert_screen 'Text / Thinking Output per 1M Tokens: \$12.00 \(thinking\)' || fail "italic marker not stripped cleanly"
assert_screen '◆ Peer thread' || fail "incoming peer message lacks '◆ Peer thread' label"
screen | grep -q ':---' && fail "raw markdown separator ':---' still visible on screen"
screen | grep -q '<br>' && fail "raw '<br>' tag still visible on screen"

echo "PASS m8_peer_threads_and_tables"
