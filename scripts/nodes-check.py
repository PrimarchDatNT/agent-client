#!/usr/bin/env python3
"""Plan phase 2's done-criterion: a session on another machine's service keeps running while the link to it is
cut, and after the link comes back the window has every event once, in order.

Two test services (`AGENT_CLIENT_DIR` of their own): the parent, which the "window" (this script) talks to, and
the child, which the parent reaches as the machine "child" (`machines.toml`). The child runs
`scripts/fake-agent.py`; its prompt "slow N" streams N words "w0 w1 …", 20 ms apart. Mid-turn the link is cut:

- here (default): both services on this machine; the parent reaches the child through `sh -c 'test -e CUT &&
  exit 1; exec env AGENT_CLIENT_DIR=CHILD …'`, so while the file CUT exists it can't come back. The link's process
  is killed, CUT stays for --cut seconds, then goes.
- `--remote "ssh -T hp"`: the child on that machine (`--remote-bin`, `--remote-dir`, `--remote-fake` paths there);
  the link (ssh) is killed once and comes back after 2 s.

The window keeps what it is sent as a window does: a `Reset` starts its view again from 1; any event at or below
the last seq it has counts as a repeat. Passed when the turn ends with the text "w0 … w(N-1)" exactly, no repeat
and no seq out of order, and (here) the child's session still ran while the link was down.

  scripts/nodes-check.py --bin target/release/agent-client --dir ~/.cache/n2 --cut 60
  scripts/nodes-check.py --bin target/release/agent-client --dir ~/.cache/n2 --remote "ssh -T hp" \\
      --remote-bin .cache/ac-p2/agent-client --remote-dir .cache/n2c --remote-fake .cache/ac-p2/fake-agent.py
"""
import argparse
import json
import os
import queue
import shlex
import subprocess
import sys
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))


class Conn:
    """A connection to a service through `attach`: lines in a queue, messages out."""

    def __init__(self, argv):
        self.p = subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        self.q = queue.Queue()
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self):
        for l in self.p.stdout:
            try:
                self.q.put(json.loads(l))
            except ValueError:
                pass
        self.q.put(None)

    def send(self, msg):
        self.p.stdin.write((json.dumps(msg) + "\n").encode())
        self.p.stdin.flush()

    def get(self, timeout):
        try:
            return self.q.get(timeout=timeout)
        except queue.Empty:
            return None

    def wait(self, pred, timeout, seen=None):
        end = time.time() + timeout
        while time.time() < end:
            m = self.get(max(0.05, end - time.time()))
            if m is None:
                continue
            if seen is not None:
                seen(m)
            if pred(m):
                return m
        return None

    def close(self):
        try:
            self.p.stdin.close()
        except OSError:
            pass
        self.p.kill()


def kind(ev):
    return next(iter(ev)) if isinstance(ev, dict) else ev


class View:
    """What a window keeps of one session: the message text, the last seq, the repeats and the disorder."""

    def __init__(self):
        self.reset()
        self.resets = 0
        self.repeats = 0
        self.disorder = 0
        self.ended = False

    def reset(self):
        self.last = 0
        self.text = ""

    def take(self, seq, ev):
        if seq <= self.last:
            self.repeats += 1
            return
        self.last = seq
        k = kind(ev)
        if k == "Update":
            u = ev["Update"]
            if u.get("sessionUpdate") == "agent_message_chunk":
                self.text += u.get("content", {}).get("text", "")
        elif k == "TurnEnded":
            self.ended = True


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--bin", required=True, help="agent-client here")
    ap.add_argument("--dir", required=True, help="a short folder for the test services (socket paths ≤ 104 bytes)")
    ap.add_argument("--words", type=int, default=4000, help="the turn's length: 20 ms a word")
    ap.add_argument("--cut", type=float, default=60, help="how long the link stays cut (here)")
    ap.add_argument("--cut-at", type=float, default=5, help="seconds into the turn")
    ap.add_argument("--remote", default="", help="the child on another machine: the prefix that reaches it")
    ap.add_argument("--remote-bin", default="")
    ap.add_argument("--remote-dir", default="")
    ap.add_argument("--remote-fake", default="")
    a = ap.parse_args()

    exe = os.path.abspath(a.bin)
    base = os.path.abspath(os.path.expanduser(a.dir))
    parent, child, cut = os.path.join(base, "p"), os.path.join(base, "c"), os.path.join(base, "cut")
    for d in (parent, child):
        os.makedirs(d, mode=0o700, exist_ok=True)
    if os.path.exists(cut):
        os.remove(cut)
    fake = os.path.join(HERE, "fake-agent.py")
    agents = lambda fake_path: f'[[agent]]\nid = "fake"\nlabel = "Fake"\ncommand = ["python3", "{fake_path}"]\n'
    env = dict(os.environ, AGENT_CLIENT_DIR=parent, AGENT_CLIENT_NAME="parent")
    if a.remote:
        prefix = shlex.split(a.remote)
        # the service there: its own folder, its agents.toml, the test binary; paths not starting with / are in
        # the home there
        home = subprocess.run(prefix + ['printf %s "$HOME"'], capture_output=True, text=True, check=True).stdout
        there = lambda p: p if p.startswith("/") else f"{home}/{p}"
        subprocess.run(prefix + [f"mkdir -p -m 700 {there(a.remote_dir)} && printf %s {shlex.quote(agents(there(a.remote_fake)))} > {there(a.remote_dir)}/agents.toml"], check=True)
        bin_there, dir_there = there(a.remote_bin), there(a.remote_dir)
        env["AGENT_CLIENT_REMOTE"] = f"env AGENT_CLIENT_DIR={dir_there} AGENT_CLIENT_NAME=child {bin_there}"
        machine = f'[[machine]]\nname = "child"\ncommand = {json.dumps(prefix)}\n'
        child_attach = prefix + [f"env AGENT_CLIENT_DIR={dir_there} {bin_there} attach"]
    else:
        with open(os.path.join(child, "agents.toml"), "w") as f:
            f.write(agents(fake))
        wrapper = f'test -e {shlex.quote(cut)} && exit 1; exec env AGENT_CLIENT_DIR={shlex.quote(child)} AGENT_CLIENT_NAME=child "$@"'
        machine = f'[[machine]]\nname = "child"\ncommand = {json.dumps(["sh", "-c", wrapper, "sh"])}\n'
        child_attach = ["env", f"AGENT_CLIENT_DIR={child}", exe, "attach"]
    with open(os.path.join(parent, "machines.toml"), "w") as f:
        f.write(machine)

    w = Conn(["env", f"AGENT_CLIENT_DIR={parent}", "AGENT_CLIENT_NAME=parent", *([f"AGENT_CLIENT_REMOTE={env['AGENT_CLIENT_REMOTE']}"] if a.remote else []), exe, "attach"])
    w.send({"t": "Hello", "version": 6})
    hello = w.wait(lambda m: m.get("t") == "Hello", 30)
    if not hello:
        sys.exit("no Hello from the parent service")
    parent_pid = hello["pid"]
    print(f"parent service pid {parent_pid}, v{hello['version']}")
    t0 = time.time()
    states = []

    def note(m):
        if m.get("t") == "Machines":
            for x in m["list"]:
                if x["name"] == "child" and (not states or states[-1][1] != x["state"]):
                    states.append((round(time.time() - t0, 1), x["state"], x.get("why", "")))

    up = w.wait(lambda m: m.get("t") == "Machines" and any(x["name"] == "child" and x["state"] == "Up" for x in m["list"]), 120, note)
    if not up:
        sys.exit(f"the child wasn't reached: {states}")
    info = next(x for x in up["list"] if x["name"] == "child")
    print(f"child reached in {time.time() - t0:.1f}s: {info['host']} v{info['version']}, agents {[d['id'] for d in info['agents']]}")

    w.send({"t": "New", "agent": [], "cwd": "~", "id": "fake", "machine": "child"})
    opened = w.wait(lambda m: m.get("t") in ("Opened", "Err"), 30, note)
    if not opened or opened["t"] != "Opened":
        sys.exit(f"not opened: {opened}")
    sid = opened["sid"]
    print(f"opened {sid}")
    view = View()
    w.send({"t": "Attach", "sid": sid, "from": 1})
    w.wait(lambda m: m.get("t") == "Event" and m["sid"] == sid and kind(m["ev"]) == "Ready", 60, note)

    def take(m):
        note(m)
        if m.get("t") == "Reset" and m["sid"] == sid:
            view.resets += 1
            view.reset()
            w.send({"t": "Attach", "sid": sid, "from": 1})
        elif m.get("t") == "Event" and m["sid"] == sid:
            view.take(m["seq"], m["ev"])

    w.send({"t": "Prompt", "sid": sid, "text": f"slow {a.words}"})
    turn0 = time.time()
    w.wait(lambda m: False, a.cut_at, take)
    seq_at_cut = view.last
    # the link's process: the parent service's child
    link = subprocess.run(["pgrep", "-P", str(parent_pid)], capture_output=True, text=True).stdout.split()
    if not link:
        sys.exit("no link process under the parent service")
    if not a.remote:
        open(cut, "w").close()
    for pid in link:
        os.kill(int(pid), 15)
    cut_t = time.time()
    print(f"cut at {cut_t - turn0:.1f}s into the turn (window at seq {seq_at_cut}); link pid {' '.join(link)} killed")
    ran = None
    if not a.remote:
        # halfway through the cut: the child's own list says the session still runs
        w.wait(lambda m: False, a.cut / 2, take)
        c = Conn(child_attach)
        c.send({"t": "Hello", "version": 6})
        lst = c.wait(lambda m: m.get("t") == "Sessions", 15)
        c.close()
        there = next((s for s in (lst or {}).get("list", []) if f"child/{s['sid']}" == sid), None)
        ran = there is not None and there["status"] == "Running" and time.time() * 1000 - there["last"] < 3000
        print(f"during the cut: the child says {there and there['status']}, its last event {there and round(time.time() - there['last'] / 1000, 1)}s ago; window still at seq {view.last}")
        w.wait(lambda m: False, a.cut / 2, take)
        os.remove(cut)
        print(f"link allowed back after {time.time() - cut_t:.1f}s")
    back = w.wait(lambda m: m.get("t") == "Machines" and any(x["name"] == "child" and x["state"] == "Up" for x in m["list"]), 120, take)
    print(f"link up again {time.time() - cut_t:.1f}s after the cut")
    w.wait(lambda m: view.ended, a.words * 0.03 + 120, take)
    want = "".join(f"w{i} " for i in range(a.words))
    ok_text = view.text == want
    print(f"turn ended: {view.ended} after {time.time() - turn0:.1f}s; text {'complete' if ok_text else f'WRONG ({len(view.text)} chars, want {len(want)})'}; "
          f"resets {view.resets}, repeats {view.repeats}; link states {states}")
    passed = view.ended and ok_text and view.repeats == 0 and back is not None and ran is not False
    # the session goes, then the services (by their pids)
    w.send({"t": "Close", "sid": sid})
    time.sleep(1)
    w.close()
    c = Conn(child_attach)
    c.send({"t": "Hello", "version": 6})
    h = c.wait(lambda m: m.get("t") == "Hello", 15)
    c.close()
    for pid, what in ((parent_pid, "parent"), (h and h["pid"], "child")):
        if not pid:
            continue
        if a.remote and what == "child":
            subprocess.run(shlex.split(a.remote) + [f"kill {int(pid)}"])
        else:
            os.kill(int(pid), 15)
    print("PASSED" if passed else "FAILED")
    sys.exit(0 if passed else 1)


if __name__ == "__main__":
    main()
