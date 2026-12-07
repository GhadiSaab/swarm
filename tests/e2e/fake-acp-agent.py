#!/usr/bin/env python3
"""Minimal ACP agent for timeout / error / coordinator scenarios (spends no tokens).
FAKE_MODE:
  hang-init  never answers initialize
  auth       session/new needs login (code -32000)
  hang-turn  streams one chunk, then goes silent during the prompt
  author     every prompt fails with a non-auth error that contains "author"
  echo       answers "<FAKE_NAME> heard: <last line of the prompt>", plus
             " [with history]" when the prompt carries a transcript summary
  late       like echo, except the first prompt hangs; on session/cancel it waits
             1.5 s, sends a stale "LATE-LEAK" chunk, then answers the first prompt
  tools      a fake coordinator: runs the prompt's command lines, in order, then answers
             "<FAKE_NAME> done". Lines (each must start the line):
               CALL <tool> <json args>  call a tool on the first mcpServers entry; the
                                        result is streamed as "<tool> -> <text>"
               PERM <kind> <title>      ask the client for permission; streams
                                        "perm <title> -> allowed|rejected"; an allowed
                                        `PERM edit Write <file>` writes <file>
               PERMSTOP <kind> <title>  like PERM, but a rejection streams "Info: Operation
                                        cancelled by user" and ends the turn normally (copilot)
               PERMABORT <kind> <title> like PERM, but a rejection ends the whole turn with
                                        the error "Operation cancelled by user" (copilot)
               SLEEP <seconds>          stay in the turn that long
               SAY <text>               stream "<text>" as a line of the reply
               APPEND <path> <text>     append "<text>\n" to <path> in the session cwd
               SH <shell command>       run it in the session cwd (output not shown)
FAKE_SCRIPT: a JSON file [{"when": "<substring>", "do": "<command lines>"}, ...]: in
  tools mode, a prompt containing an entry's substring runs that entry's commands (the
  first match) instead of its own lines; no match → "<FAKE_NAME> done" only. For demos.
FAKE_MODES: "agent,read-only": advertise these session modes (first = current) and
  accept session/set_mode (logged as "mode=<id>"). Like codex, APPEND/SH never ask for
  permission; in mode "read-only" they are refused instead.
FAKE_ON: "<substring>=><shell command>": in tools mode, when a prompt contains the
  substring, run the shell command in the session cwd before the prompt's commands.
             CAPTURE <shell command>: show captured stdout and exit status.
             Several commands may share a line, separated by " ;; ".
             Every prompt is appended to FAKE_LOG as "prompt=<json string>".
FAKE_LOG: append "cwd=<session cwd>" and "proc_cwd=<process cwd>" lines there.
FAKE_DELAY: seconds between the two chunks of an echo reply (default 0.3).
FAKE_ACTIVITY: seconds; in echo mode, before the reply: say "Reading the code.", report
  an edit of src/app.py (+2 -1) and a write of notes.md (+3 -0) as diffs (files are not
  touched), then run a "Running tests" tool call for that long."""
import json, os, subprocess, sys, time

mode = os.environ.get("FAKE_MODE", "")
name = os.environ.get("FAKE_NAME", "fake")
log = os.environ.get("FAKE_LOG")
delay = float(os.environ.get("FAKE_DELAY", "0.3"))
sessions = 0
pending = None  # id of the hung first prompt in "late" mode
prompts = 0


def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n"); sys.stdout.flush()


def note(line):
    if log:
        with open(log, "a") as f:
            f.write(line + "\n")


def chunk(sid, text):
    send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid,
          "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}}})


def update(sid, u):
    send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": u}})


def activity(sid, secs):
    chunk(sid, "Reading the code.")
    cwd = os.getcwd()
    diffs = [("t2", "src/app.py", "a\nb\nc\n", "a\nB\nB2\nc\n"), ("t3", "notes.md", None, "x\ny\nz\n")]
    for tid, path, old, new in diffs:
        d = {"type": "diff", "path": os.path.join(cwd, path), "newText": new}
        if old is not None:
            d["oldText"] = old
        update(sid, {"sessionUpdate": "tool_call", "toolCallId": tid, "title": f"Edit {path}", "kind": "edit",
                     "status": "completed", "content": [d]})
    update(sid, {"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Running tests", "kind": "execute",
                 "status": "in_progress"})
    time.sleep(secs)
    update(sid, {"sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed"})


def echo(mid, sid, text):
    act = os.environ.get("FAKE_ACTIVITY")
    if act:
        activity(sid, float(act))
    last = [l for l in text.strip().splitlines() if l.strip()][-1].strip() if text.strip() else ""
    extra = " [with history]" if ("Conversation so far" in text or "Your previous report" in text) else ""
    chunk(sid, f"{name} heard:")
    time.sleep(delay)
    chunk(sid, f" {last}{extra}")
    send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})


mcp_servers = []
mcp_proc = None
backlog = []  # client messages read while waiting for a permission reply


def mcp_rpc(proc, obj):
    proc.stdin.write(json.dumps(obj) + "\n"); proc.stdin.flush()
    if "id" not in obj:
        return None
    while True:
        line = proc.stdout.readline()
        if not line:
            raise RuntimeError("mcp server closed")
        r = json.loads(line)
        if r.get("id") == obj["id"]:
            return r


def mcp_call(tool, args):
    global mcp_proc
    if mcp_proc is None:
        srv = mcp_servers[0]
        env = dict(os.environ)
        for e in srv.get("env") or []:
            env[e["name"]] = e["value"]
        mcp_proc = subprocess.Popen([srv["command"]] + list(srv.get("args") or []), stdin=subprocess.PIPE,
                                    stdout=subprocess.PIPE, text=True, env=env)
        mcp_rpc(mcp_proc, {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "fake", "version": "0"}}})
        mcp_rpc(mcp_proc, {"jsonrpc": "2.0", "method": "notifications/initialized"})
        tools = mcp_rpc(mcp_proc, {"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
        note("tools=" + ",".join(sorted(t["name"] for t in tools["result"]["tools"])))
    r = mcp_rpc(mcp_proc, {"jsonrpc": "2.0", "id": int(time.time() * 1000), "method": "tools/call",
                           "params": {"name": tool, "arguments": args}})
    res = r.get("result") or {}
    text = "".join(c.get("text", "") for c in res.get("content", []))
    if res.get("isError") or "error" in r:
        return "ERROR " + (text or json.dumps(r.get("error")))
    return text


def ask_permission(sid, kind, title):
    pid = f"perm-{time.time()}"
    tool_call = {"toolCallId": pid, "title": title, "kind": kind}
    if kind == "edit" and title.startswith("Write "):
        tool_call["locations"] = [{"path": os.path.join(session_cwd or os.getcwd(), title[6:].strip())}]
    if kind == "execute":
        tool_call["rawInput"] = {"command": title}
    send({"jsonrpc": "2.0", "id": pid, "method": "session/request_permission", "params": {
        "sessionId": sid, "toolCall": tool_call,
        "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"},
                    {"optionId": "no", "name": "Reject", "kind": "reject_once"}]}})
    while True:
        line = sys.stdin.readline()
        if not line:
            break
        try:
            m = json.loads(line)
        except ValueError:
            continue
        if m.get("id") == pid and "method" not in m:
            out = (m.get("result") or {}).get("outcome") or {}
            return "allowed" if out.get("optionId") == "yes" else "rejected"
        backlog.append(m)
    return "rejected"


def sleep_cancellable(secs):
    """Sleep up to `secs`, returning True early when the client sends session/cancel."""
    import select
    end = time.time() + secs
    while time.time() < end:
        r, _, _ = select.select([sys.stdin], [], [], min(0.1, max(0.0, end - time.time())))
        if r:
            line = sys.stdin.readline()
            if not line:
                return False
            try:
                m = json.loads(line)
            except ValueError:
                continue
            if m.get("method") == "session/cancel":
                return True
            backlog.append(m)
    return False


session_cwd = None
modes = [m for m in os.environ.get("FAKE_MODES", "").split(",") if m]
current_mode = modes[0] if modes else None
models = [m for m in os.environ.get("FAKE_MODELS", "").split(",") if m]
current_model = models[0] if models else None


def tools_turn(mid, sid, text):
    wd = session_cwd or os.getcwd()
    on = os.environ.get("FAKE_ON")
    if on and "=>" in on:
        needle, cmd = on.split("=>", 1)
        if needle in text:
            subprocess.run(cmd, shell=True, cwd=wd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    # a new session's prompt carries the transcript: only the latest message counts
    text = text.split("The user says:\n")[-1].split("New thread reports:\n")[-1]
    script = os.environ.get("FAKE_SCRIPT")
    if script:
        entries = json.load(open(script))
        text = next((e["do"] for e in entries if e["when"] in text), "")
    turn_usage = None
    for l in [c.strip() for line in text.splitlines() for c in line.split(" ;; ")]:
        if l.startswith("USAGE "):
            # live context report: USAGE <used> <size>
            _, used, size = l.split()
            update(sid, {"sessionUpdate": "usage_update", "used": int(used), "size": int(size)})
        elif l.startswith("TURN_TOKENS "):
            # tokens billed for the whole turn (every request summed), sent with the prompt result
            n = int(l.split()[1])
            turn_usage = {"totalTokens": n, "inputTokens": n, "outputTokens": 0}
        elif l.startswith("CALL "):
            _, tool, *rest = l.split(" ", 2)
            args = json.loads(rest[0]) if rest else {}
            try:
                out = mcp_call(tool, args)
            except Exception as e:  # noqa: BLE001
                out = f"ERROR {e}"
            note(f"call={tool} {out}")
            if not os.environ.get("FAKE_SCRIPT"):
                chunk(sid, f"{tool} -> {out}\n")
        elif l.startswith("PERMSTOP "):
            # copilot's other style: a rejection ends the turn normally with a cancel notice
            _, kind, title = l.split(" ", 2)
            if ask_permission(sid, kind, title) != "allowed":
                note(f"stopped after rejecting {title}")
                chunk(sid, "Info: Operation cancelled by user\n")
                send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
                return
            chunk(sid, f"perm {title} -> allowed\n")
        elif l.startswith("PERMABORT "):
            _, kind, title = l.split(" ", 2)
            answer = ask_permission(sid, kind, title)
            if answer != "allowed":
                note(f"aborted after rejecting {title}")
                send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32603, "message": "Operation cancelled by user"}})
                return
            chunk(sid, f"perm {title} -> allowed\n")
        elif l.startswith("PERM "):
            _, kind, title = l.split(" ", 2)
            answer = ask_permission(sid, kind, title)
            # an allowed edit titled "Write <file>" really writes it
            if answer == "allowed" and kind == "edit" and title.startswith("Write "):
                with open(os.path.join(wd, title[6:].strip()), "w") as f:
                    f.write("written\n")
            chunk(sid, f"perm {title} -> {answer}\n")
        elif l.startswith("SLEEP "):
            if sleep_cancellable(float(l.split()[1])):
                note("cancelled during SLEEP")
                send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "cancelled"}})
                return
        elif l.startswith("SAY "):
            chunk(sid, l[4:] + "\n")
        elif l.startswith(("APPEND ", "SH ", "CAPTURE ")) and current_mode == "read-only":
            chunk(sid, f"refused in read-only mode: {l}\n")
        elif l.startswith("APPEND "):
            _, path, line_text = l.split(" ", 2)
            with open(os.path.join(wd, path), "a") as f:
                f.write(line_text + "\n")
        elif l.startswith("SH "):
            subprocess.run(l[3:], shell=True, cwd=wd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        elif l.startswith("CAPTURE "):
            result = subprocess.run(l[8:], shell=True, cwd=wd, capture_output=True, text=True)
            chunk(sid, f"{result.stdout}exit={result.returncode}\n")
    if not os.environ.get("FAKE_SCRIPT"):
        chunk(sid, f"{name} done")
    result = {"stopReason": "end_turn"}
    if turn_usage:
        result["usage"] = turn_usage
    send({"jsonrpc": "2.0", "id": mid, "result": result})


def messages():
    while True:
        while backlog:
            yield backlog.pop(0)
        line = sys.stdin.readline()
        if not line:
            return
        try:
            yield json.loads(line)
        except ValueError:
            continue


for msg in messages():
    method, mid = msg.get("method"), msg.get("id")
    params = msg.get("params") or {}
    if mid is None:
        if method == "session/cancel" and mode == "late" and pending is not None:
            time.sleep(1.5)
            chunk(params.get("sessionId", "fake-1"), "LATE-LEAK")
            send({"jsonrpc": "2.0", "id": pending, "result": {"stopReason": "cancelled"}})
            pending = None
        continue
    if method == "initialize":
        if mode == "hang-init":
            continue
        send({"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": False}}})
    elif method == "session/new":
        if mode == "auth":
            send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32000, "message": "Authentication required: run `fake login` first"}})
        else:
            sessions += 1
            note(f"cwd={params.get('cwd')}")
            session_cwd = params.get("cwd") or session_cwd
            note(f"proc_cwd={os.getcwd()}")
            mcp_servers = params.get("mcpServers") or []
            result = {"sessionId": f"fake-{sessions}"}
            if modes:
                result["modes"] = {"currentModeId": current_mode,
                                   "availableModes": [{"id": m, "name": m} for m in modes]}
            if models:
                result["configOptions"] = [{
                    "id": "model",
                    "name": "Model",
                    "type": "select",
                    "currentValue": current_model,
                    "options": [{"value": m, "name": m} for m in models],
                }]
            send({"jsonrpc": "2.0", "id": mid, "result": result})
    elif method == "session/set_mode":
        current_mode = params.get("modeId")
        note(f"mode={current_mode}")
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
    elif method == "session/set_config_option":
        if params.get("configId") == "model":
            current_model = params.get("value")
            note(f"model={current_model}")
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
    elif method == "session/prompt":
        prompts += 1
        sid = params.get("sessionId", "fake-1")
        text = "".join(b.get("text", "") for b in params.get("prompt", []) if isinstance(b, dict))
        if mode == "tools":
            note("prompt=" + json.dumps(text))
            tools_turn(mid, sid, text)
        elif mode == "author":
            send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32603, "message": "Internal error: unknown author field"}})
        elif mode == "quota":
            send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32603, "message": "You've hit your limit · resets 5pm"}})
        elif mode in ("echo",) or (mode == "late" and prompts > 1):
            echo(mid, sid, text)
        elif mode == "late":
            chunk(sid, "thinking...")
            pending = mid
        else:
            chunk(sid, "thinking...")
            # hang-turn: never answer
    else:
        send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "method not found"}})
