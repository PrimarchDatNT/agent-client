#!/usr/bin/env python3
"""A stand-in ACP agent for measuring agent-client's log (scripts/bench-log.py): it streams as Hermes does.

A prompt "stream N" answers with N text chunks (thoughts and message, a tool call every few hundred), each a
`session/update` notification, then the turn's usage; "slow N" with N message chunks 20 ms apart (a turn to
stop the node in the middle of); "ask …" asks the window's leave for a command (`session/request_permission`)
and answers once it has it; any other prompt gets a one-line answer. `session/load`
replays a short history; `session/list` lists the sessions made here. Stdlib only.

With FAKE_AGENT_STORE=FILE its sessions outlive it, as an agent's own history does (scripts/history-check.py):
they are kept in FILE ({"sessions": [[id, cwd, title], …], "news": how many session/new made}), and it says it
lists and deletes them (`session/delete`).
"""
import json
import os
import sys
import time

out = sys.stdout
sessions = []
STORE = os.environ.get("FAKE_AGENT_STORE", "")
news = 0
if STORE and os.path.exists(STORE):
    with open(STORE) as f:
        kept = json.load(f)
    sessions = [tuple(x) for x in kept.get("sessions", [])]
    news = kept.get("news", 0)


def keep():
    if STORE:
        with open(STORE + ".tmp", "w") as f:
            json.dump({"sessions": sessions, "news": news}, f)
        os.replace(STORE + ".tmp", STORE)


def send(msg):
    out.write(json.dumps(msg) + "\n")


def update(sid, u):
    send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": u}})


def chunk(sid, kind, text):
    update(sid, {"sessionUpdate": kind, "content": {"type": "text", "text": text}})


def stream(sid, n):
    """n chunks in steps: thinking, a tool call, then the message part of the step."""
    step, sent, tool = 0, 0, 0
    while sent < n:
        for i in range(min(200, n - sent)):
            chunk(sid, "agent_thought_chunk", f"thinking {step}.{i} ")
            sent += 1
        if sent < n:
            tool += 1
            tid = f"call-{tool}"
            update(sid, {"sessionUpdate": "tool_call", "toolCallId": tid, "title": f"ls step {step}", "kind": "execute", "status": "pending",
                         "rawInput": {"command": f"ls -1 /tmp/step-{step}"}})
            update(sid, {"sessionUpdate": "tool_call_update", "toolCallId": tid, "status": "completed",
                         "content": [{"type": "content", "content": {"type": "text", "text": "a\nb\nc"}}]})
        for i in range(min(300, n - sent)):
            chunk(sid, "agent_message_chunk", f"word{step}_{i} ")
            sent += 1
        step += 1
        out.flush()


def main():
    global sessions, news
    for line in sys.stdin:
        try:
            m = json.loads(line)
        except ValueError:
            continue
        mid, method, p = m.get("id"), m.get("method"), m.get("params") or {}
        if mid is None:
            continue  # notifications (session/cancel): nothing to stop
        if method == "initialize":
            caps = {"loadSession": True}
            if STORE:
                caps["sessionCapabilities"] = {"list": {}, "delete": {}}
            r = {"protocolVersion": 1, "agentCapabilities": caps, "agentInfo": {"name": "fake-agent", "version": "1"}}
        elif method == "session/new":
            sid = f"fake-{int(time.time() * 1000)}-{len(sessions)}"
            sessions.append((sid, p.get("cwd", "/"), "fake"))
            news += 1
            keep()
            r = {"sessionId": sid}
        elif method == "session/delete":
            sessions = [x for x in sessions if x[0] != p.get("sessionId")]
            keep()
            r = {}
        elif method == "session/load":
            sid = p["sessionId"]
            chunk(sid, "user_message_chunk", "stream 3")
            chunk(sid, "agent_message_chunk", "loaded again")
            r = {}
        elif method == "session/list":
            r = {"sessions": [{"sessionId": x[0], "cwd": x[1], "title": x[2] if len(x) > 2 else "fake"} for x in sessions]}
        elif method == "session/prompt":
            sid = p["sessionId"]
            text = "".join(b.get("text", "") for b in p.get("prompt", []))
            words = text.split()
            if len(words) == 2 and words[0] == "stream" and words[1].isdigit():
                stream(sid, int(words[1]))
            elif len(words) == 2 and words[0] == "slow" and words[1].isdigit():
                for i in range(int(words[1])):
                    chunk(sid, "agent_message_chunk", f"w{i} ")
                    out.flush()
                    time.sleep(0.02)
            elif words[:1] == ["ask"]:
                rid = f"perm-{time.time()}"
                send({"jsonrpc": "2.0", "id": rid, "method": "session/request_permission", "params": {
                    "sessionId": sid,
                    "toolCall": {"toolCallId": "call-ask", "title": " ".join(words[1:]) or "rm -rf build", "kind": "execute", "status": "pending"},
                    "options": [{"optionId": "allow", "name": "Allow", "kind": "allow_once"}, {"optionId": "reject", "name": "Reject", "kind": "reject_once"}]}})
                out.flush()
                answer = {}
                for l in sys.stdin:
                    try:
                        a = json.loads(l)
                    except ValueError:
                        continue
                    if a.get("id") == rid:
                        answer = a.get("result") or {}
                        break
                chunk(sid, "agent_message_chunk", f"answered: {json.dumps(answer.get('outcome'))}")
            else:
                chunk(sid, "agent_message_chunk", f"you said: {text}")
            r = {"stopReason": "end_turn", "usage": {"inputTokens": 1200, "outputTokens": 300, "totalTokens": 1500}}
        elif method == "session/set_config_option":
            r = {"configOptions": []}
        else:
            send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": f"{method}: not here"}})
            out.flush()
            continue
        send({"jsonrpc": "2.0", "id": mid, "result": r})
        out.flush()


if __name__ == "__main__":
    main()
