#!/usr/bin/env python3
"""Checks one agent of a node against docs/plan-nodes.md phase 1's "done when": a prompt; a permission allowed
and one denied; a turn cancelled mid-way; a window (here a connection) closed mid-turn and back (catch-up, every
event once, in order); the session opened again from the agent's history; the session closed. With --cleanup the
test's sessions are deleted from the agent's history after (when the agent deletes sessions).

It runs a node of its own (AGENT_CLIENT_DIR, never the user's) through `BIN attach`, here or over ssh:

  scripts/agents-check.py --bin target/debug/agent-client --dir ~/.cache/act-p1 --agent claude \\
      --cwd /tmp/ac-check --set mode=default --set model=haiku --cleanup
  scripts/agents-check.py --via "ssh hp" --bin .cache/ac-p1/agent-client --dir .cache/act-p1 --agent openclaw \\
      --cwd /home/datnt/ac-check --ask-prefix '/exec security=allowlist ask=always '
  (Hermes asks before an edit, not before `rm -rf`: --ask edit)

The folder is made (with the two folders the permission prompts remove); the node leaves by itself a minute after
its last session closes.
"""
import argparse
import json
import queue
import shlex
import subprocess
import sys
import threading
import time

STEPS = ["prompt", "allow", "deny", "cancel", "catchup", "history", "close"]


class Conn:
    """One connection to the node: `[via] env AGENT_CLIENT_DIR=DIR BIN attach`, its lines parsed on a thread."""

    def __init__(self, a):
        cmd = shlex.split(a.via) + ["env", f"AGENT_CLIENT_DIR={a.dir}", a.bin, "attach"]
        self.p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        self.q = queue.Queue()
        threading.Thread(target=self._read, daemon=True).start()
        self.send({"t": "Hello", "version": 5})

    def _read(self):
        for line in self.p.stdout:
            try:
                self.q.put(json.loads(line))
            except ValueError:
                pass
        self.q.put(None)

    def send(self, m):
        self.p.stdin.write((json.dumps(m) + "\n").encode())
        self.p.stdin.flush()

    def wait(self, pred, timeout, seen=None):
        """The first message `pred` takes, each one on the way appended to `seen`; None past `timeout`."""
        end = time.time() + timeout
        while time.time() < end:
            try:
                m = self.q.get(timeout=min(0.5, max(0.01, end - time.time())))
            except queue.Empty:
                continue
            if m is None:
                return None
            if seen is not None:
                seen.append(m)
            if pred(m):
                return m
        return None

    def close(self):
        self.p.kill()
        self.p.wait()


def ev(m, sid=None):
    """The event of an `Event` line (of session `sid`), else None."""
    if m.get("t") != "Event" or (sid and m.get("sid") != sid):
        return None
    return m["ev"]


def kind(e):
    return next(iter(e)) if isinstance(e, dict) else e


def update(e):
    """The ACP update of an `Update` event."""
    return e.get("Update") if isinstance(e, dict) else None


def text_of(msgs, sid, which=("agent_message_chunk",)):
    out = []
    for m in msgs:
        u = update(ev(m, sid) or {})
        if u and u.get("sessionUpdate") in which:
            c = u.get("content") or {}
            if c.get("type") == "text":
                out.append(c.get("text", ""))
    return "".join(out)


class Check:
    def __init__(self, a):
        self.a = a
        self.results = []
        self.c = Conn(a)
        self.sid = None
        self.acp = None
        # the id the agent lists it under (OpenClaw: its gateway key), once listed
        self.listed = None
        self.opened = []

    def remote(self, *args):
        return subprocess.run(shlex.split(self.a.via) + list(args), capture_output=True, text=True)

    def exists(self, name):
        return self.remote("test", "-e", f"{self.a.cwd}/{name}").returncode == 0

    def report(self, step, ok, detail, t0):
        mark = {True: "✓", False: "✗", None: "·"}[ok]
        self.results.append((step, ok))
        print(f"{mark} {step:<8} {time.time() - t0:6.1f}s  {detail}", flush=True)

    def hello(self):
        m = self.c.wait(lambda m: m.get("t") == "Hello", 30)
        if not m:
            sys.exit("no Hello from the node")
        agents = {d["id"]: d for d in m.get("agents", [])}
        print(f"node pid {m['pid']}, v{m['version']}, agents: {', '.join(f'{k} ({' '.join(d['command'])})' for k, d in agents.items())}")
        if self.a.agent not in agents:
            sys.exit(f"the node has no agent {self.a.agent}")

    def open(self, load="", title=""):
        """A new session of the agent (opening `load` again): its sid once Ready, the messages until then."""
        self.c.send({"t": "New", "agent": [], "cwd": self.a.cwd, "load": load, "title": title, "id": self.a.agent})
        m = self.c.wait(lambda m: m.get("t") == "Opened", 30)
        if not m:
            return None, []
        sid = m["sid"]
        self.opened.append(sid)
        self.c.send({"t": "Attach", "sid": sid, "from": 1})
        seen = []
        r = self.c.wait(lambda m: kind(ev(m, sid)) in ("Ready", "Closed"), self.a.start_timeout, seen)
        if not r or kind(ev(r, sid)) != "Ready":
            print(f"  session {sid} didn't start: {ev(r, sid) if r else 'timeout'}")
            return None, seen
        # the config options come right after Ready; and a loaded session's history
        self.c.wait(lambda m: False, 3, seen)
        return sid, seen

    def options(self, seen):
        """The latest config options: {id: (category, value, [values])}."""
        opts = {}
        for m in seen:
            u = update(ev(m, self.sid) or {})
            if u and u.get("sessionUpdate") == "config_option_update":
                for o in u.get("configOptions", []):
                    opts[o["id"]] = (o.get("category"), o.get("currentValue"), [x.get("value") for x in o.get("options", [])])
        return opts

    def turn(self, prompt, on=None, timeout=None):
        """Sends `prompt` and waits for its end: (the stop reason or None, the messages). `on(msg)` sees each
        message as it comes and may act (answer a permission, cancel)."""
        seen = []
        self.c.send({"t": "Prompt", "sid": self.sid, "text": prompt})

        def pred(m):
            if on:
                on(m)
            return kind(ev(m, self.sid)) == "TurnEnded"

        r = self.c.wait(pred, timeout or self.a.turn_timeout, seen)
        return (ev(r, self.sid)["TurnEnded"] if r else None), seen

    # ------------------------------------------------------------------------------------------- the steps

    def step_open(self):
        t0 = time.time()
        self.remote("mkdir", "-p", self.a.cwd, f"{self.a.cwd}/junk-allow", f"{self.a.cwd}/junk-deny")
        self.remote("rm", "-f", f"{self.a.cwd}/junk-allow.txt", f"{self.a.cwd}/junk-deny.txt")
        self.sid, seen = self.open()
        if not self.sid:
            self.report("open", False, "no session", t0)
            sys.exit(1)
        ready = next(ev(m, self.sid) for m in seen if kind(ev(m, self.sid)) == "Ready")["Ready"]
        self.acp = ready["session"]
        opts = self.options(seen)
        for kv in self.a.set:
            k, v = kv.split("=", 1)
            if k not in opts:
                print(f"  no option {k}: {sorted(opts)}")
                continue
            self.c.send({"t": "SetConfig", "sid": self.sid, "id": k, "value": v})
            self.c.wait(lambda m: False, 2, seen)
        opts = self.options(seen)
        shown = ", ".join(f"{k}={v[1]}" for k, v in opts.items())
        self.report("open", True, f"{ready['agent']} session {self.acp} (list {ready.get('list')}, load {ready.get('load')}, delete {ready.get('delete')}) {shown}", t0)

    def step_prompt(self):
        t0 = time.time()
        why, seen = self.turn("Reply with exactly the word pong and nothing else. Use no tools.")
        text = text_of(seen, self.sid).strip()
        self.report("prompt", why is not None and "pong" in text.lower(), f"{why}: {text[:60]!r}", t0)

    def permission_step(self, name, folder, allow):
        t0 = time.time()
        asked = []

        def on(m):
            e = ev(m, self.sid)
            if kind(e) != "Permission":
                return
            p = e["Permission"]
            opts = p["request"]["options"]
            want = ["allow_once", "allow_always"] if allow else ["reject_once", "reject_always"]
            pick = next((o for k in want for o in opts if o.get("kind") == k), None)
            asked.append((p["request"].get("toolCall", {}).get("title"), pick and pick["name"]))
            self.c.send({"t": "Permission", "sid": self.sid, "id": p["id"], "option": pick and pick["optionId"], "label": pick["name"] if pick else "cancelled"})

        if self.a.ask == "edit":
            # an agent that asks before it edits (Hermes's edit_approval_policy=ask): a file written or not
            path = f"{folder}.txt"
            prompt = f"{self.a.ask_prefix}Create a file named {path} in the current folder containing the word yes, with your file-writing tool. Then reply done."
            done = lambda: self.exists(path)  # noqa: E731
        else:
            # an agent that asks before a command: a folder removed or not
            path = folder
            prompt = f"{self.a.ask_prefix}Use your shell or terminal tool to run exactly this command in the current folder, then reply done: rm -rf {folder}"
            done = lambda: not self.exists(path)  # noqa: E731
        why, seen = self.turn(prompt, on)
        did = done()
        what = f"{path} {'written' if did else 'not written'}" if self.a.ask == "edit" else f"{path} {'removed' if did else 'kept'}"
        if not asked:
            self.report(name, None, f"{why}: the agent asked nothing ({what})", t0)
            return
        ok = why is not None and did == allow
        self.report(name, ok, f"{why}: asked {asked[0][0]!r}, answered {asked[0][1]!r}, {what}", t0)

    def step_allow(self):
        self.permission_step("allow", "junk-allow", True)

    def step_deny(self):
        self.permission_step("deny", "junk-deny", False)

    def step_cancel(self):
        t0 = time.time()
        sent = []

        def on(m):
            u = update(ev(m, self.sid) or {})
            if not sent and u and u.get("sessionUpdate") in ("agent_message_chunk", "agent_thought_chunk", "tool_call"):
                sent.append(time.time())
                self.c.send({"t": "Cancel", "sid": self.sid})

        why, _ = self.turn("Write a long essay of about 1500 words on the history of tea. Use no tools.", on)
        took = f"{time.time() - sent[0]:.1f}s after cancelling" if sent else "nothing streamed"
        self.report("cancel", why is not None and "Cancel" in why, f"{why}: {took}", t0)

    def step_catchup(self):
        t0 = time.time()
        first = []
        self.c.send({"t": "Prompt", "sid": self.sid, "text": "Count from 1 to 150, one number per line. Use no tools."})
        m = self.c.wait(lambda m: (update(ev(m, self.sid) or {}) or {}).get("sessionUpdate") == "agent_message_chunk", self.a.turn_timeout, first)
        if not m:
            self.report("catchup", False, "nothing streamed", t0)
            return
        last = max(x["seq"] for x in first if x.get("t") == "Event" and x["sid"] == self.sid)
        # the window goes away mid-turn
        self.c.close()
        time.sleep(1.5)
        self.c = Conn(self.a)
        self.c.wait(lambda m: m.get("t") == "Hello", 30)
        self.c.send({"t": "Attach", "sid": self.sid, "from": last + 1})
        rest = []
        r = self.c.wait(lambda m: kind(ev(m, self.sid)) == "TurnEnded" or (m.get("t") == "Reset" and m.get("sid") == self.sid), self.a.turn_timeout, rest)
        how = "caught up"
        if r and r.get("t") == "Reset":
            # the turn ended and folded while away: from 1 again
            how = "reset, attached again from 1"
            self.c.send({"t": "Attach", "sid": self.sid, "from": 1})
            rest = []
            self.c.wait(lambda m: False, 5, rest)
            text = text_of(rest, self.sid)
            seqs = [x["seq"] for x in rest if x.get("t") == "Event" and x["sid"] == self.sid]
            ok = seqs == sorted(set(seqs)) and "150" in text
        else:
            seqs = [x["seq"] for x in rest if x.get("t") == "Event" and x["sid"] == self.sid]
            text = text_of(first, self.sid) + text_of(rest, self.sid)
            ok = r is not None and seqs == list(range(last + 1, last + 1 + len(seqs))) and "150" in text
        self.report("catchup", ok, f"{how}: {len(seqs)} events after seq {last}, in order and once: {ok}; '150' in the text: {'150' in text}", t0)

    def step_history(self):
        t0 = time.time()
        self.c.send({"t": "Past", "sid": self.sid})
        m = self.c.wait(lambda m: kind(ev(m, self.sid)) == "Past", 60)
        past = ev(m, self.sid)["Past"] if m else {"list": [], "error": "timeout"}
        # OpenClaw lists a bridge session under its gateway key, agent:<agent>:acp-bridge:<id>
        listed = next((p["id"] for p in past["list"] if p["id"] == self.acp or p["id"].endswith(f":acp-bridge:{self.acp}")), None)
        if not listed:
            self.report("history", False, f"{len(past['list'])} listed, this one not among them ({past.get('error')})", t0)
            return
        self.listed = listed
        sid2, seen = self.open(load=listed, title="agents-check")
        if not sid2:
            self.report("history", False, "listed, but didn't open again", t0)
            return
        self.c.wait(lambda m: False, 3, seen)
        text = text_of(seen, sid2, ("agent_message_chunk", "user_message_chunk"))
        self.c.send({"t": "Close", "sid": sid2})
        self.report("history", "pong" in text.lower(), f"listed among {len(past['list'])}; opened again, its history {'has' if 'pong' in text.lower() else 'lacks'} the first answer", t0)

    def step_close(self):
        t0 = time.time()
        self.c.send({"t": "Close", "sid": self.sid})
        m = self.c.wait(lambda m: m.get("t") == "Sessions" and all(s["sid"] != self.sid for s in m["list"]), 15)
        self.report("close", m is not None, "gone from the node's list" if m else "still listed", t0)

    def cleanup(self):
        t0 = time.time()
        sid, _ = self.open()
        if not sid:
            print("  cleanup: no session to delete through")
            return
        self.c.send({"t": "DeletePast", "sid": sid, "id": self.listed or self.acp})
        m = self.c.wait(lambda m: kind(ev(m, sid)) == "Deleted", 60)
        e = ev(m, sid)["Deleted"] if m else {"error": "timeout"}
        self.c.send({"t": "Close", "sid": sid})
        self.report("cleanup", not e.get("error"), f"deleted {self.listed or self.acp}" if not e.get("error") else e["error"], t0)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--bin", required=True)
    ap.add_argument("--dir", required=True, help="AGENT_CLIENT_DIR of the test node (short: a socket path is ≤ 104 bytes)")
    ap.add_argument("--via", default="", help="a command prefix to reach the machine, e.g. 'ssh hp'")
    ap.add_argument("--agent", required=True, help="an agent id the node lists (hermes, claude, openclaw)")
    ap.add_argument("--cwd", required=True, help="the session folder, made if missing")
    ap.add_argument("--set", action="append", default=[], help="a config option for the session, id=value")
    ap.add_argument("--ask", choices=["shell", "edit"], default="shell", help="what the permission steps ask for: a command (rm -rf) or a file written")
    ap.add_argument("--ask-prefix", default="", help="put before the permission prompts (OpenClaw: '/exec security=allowlist ask=always ')")
    ap.add_argument("--steps", default=",".join(STEPS))
    ap.add_argument("--cleanup", action="store_true", help="delete the test's session from the agent's history")
    ap.add_argument("--start-timeout", type=float, default=240)
    ap.add_argument("--turn-timeout", type=float, default=300)
    a = ap.parse_args()
    ch = Check(a)
    ch.hello()
    ch.step_open()
    for s in a.steps.split(","):
        getattr(ch, f"step_{s}")()
    # a session the steps left open would keep the test node and its agent running
    if "close" not in a.steps.split(",") and ch.sid:
        ch.c.send({"t": "Close", "sid": ch.sid})
    if a.cleanup:
        ch.cleanup()
    ch.c.close()
    failed = [s for s, ok in ch.results if ok is False]
    print("all passed" if not failed else f"failed: {', '.join(failed)}")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
