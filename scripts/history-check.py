#!/usr/bin/env python3
"""HISTORY with no session open (proto v8): a service lists an agent's past sessions, and deletes one, by
starting the agent for that alone (`ToService::PastOf`, `DeletePastOf`); on another machine through that
machine's service.

Two test services, as scripts/nodes-check.py has them on this machine: the parent, which the "window" (this
script) talks to, and the child, which the parent reaches as the machine "child". Each runs
`scripts/fake-agent.py` with a store of its own (FAKE_AGENT_STORE), seeded with two sessions. Passed when:

- PastOf on each machine answers its two sessions, says the agent lists and deletes, and opens no session
  (the store's count of `session/new` stays 0);
- DeletePastOf on each machine answers with no error and the session is gone from that store;
- no fake agent is left running afterwards.

  scripts/history-check.py --bin target/debug/agent-client --dir ~/.cache/hc
"""
import argparse
import json
import os
import queue
import shlex
import shutil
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

    def send(self, msg):
        self.p.stdin.write((json.dumps(msg) + "\n").encode())
        self.p.stdin.flush()

    def wait(self, pred, timeout):
        end = time.time() + timeout
        while time.time() < end:
            try:
                m = self.q.get(timeout=max(0.05, end - time.time()))
            except queue.Empty:
                continue
            if pred(m):
                return m
        return None

    def close(self):
        try:
            self.p.stdin.close()
        except OSError:
            pass
        self.p.kill()


def store(path):
    with open(path) as f:
        return json.load(f)


def agents_left(path):
    out = subprocess.run(["pgrep", "-f", f"FAKE_AGENT_STORE={path}"], capture_output=True, text=True).stdout.split()
    return len(out)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--bin", required=True, help="agent-client here")
    ap.add_argument("--dir", required=True, help="a short folder for the test services (socket paths ≤ 104 bytes)")
    a = ap.parse_args()

    exe = os.path.abspath(a.bin)
    base = os.path.abspath(os.path.expanduser(a.dir))
    shutil.rmtree(base, ignore_errors=True)
    parent, child = os.path.join(base, "p"), os.path.join(base, "c")
    fake = os.path.join(HERE, "fake-agent.py")
    stores = {}
    for d, name in ((parent, "parent"), (child, "child")):
        os.makedirs(d, mode=0o700)
        stores[name] = os.path.join(d, "store.json")
        with open(stores[name], "w") as f:
            json.dump({"sessions": [[f"{name}-1", "/tmp", f"{name} one"], [f"{name}-2", "/tmp", f"{name} two"]], "news": 0}, f)
        with open(os.path.join(d, "agents.toml"), "w") as f:
            f.write(f'[[agent]]\nid = "fake"\nlabel = "Fake"\ncommand = {json.dumps(["env", f"FAKE_AGENT_STORE={stores[name]}", "python3", fake])}\n')
    wrapper = f'exec env AGENT_CLIENT_DIR={shlex.quote(child)} AGENT_CLIENT_NAME=child "$@"'
    with open(os.path.join(parent, "machines.toml"), "w") as f:
        f.write(f'[[machine]]\nname = "child"\ncommand = {json.dumps(["sh", "-c", wrapper, "sh"])}\n')

    w = Conn(["env", f"AGENT_CLIENT_DIR={parent}", "AGENT_CLIENT_NAME=parent", exe, "attach"])
    w.send({"t": "Hello", "version": 8})
    hello = w.wait(lambda m: m.get("t") == "Hello", 30)
    if not hello:
        sys.exit("no Hello from the parent service")
    parent_pid = hello["pid"]
    print(f"parent service pid {parent_pid}, v{hello['version']}")
    up = w.wait(lambda m: m.get("t") == "Machines" and any(x["name"] == "child" and x["state"] == "Up" for x in m["list"]), 60)
    if not up:
        sys.exit("the child wasn't reached")
    print(f"child reached, v{next(x for x in up['list'] if x['name'] == 'child')['version']}")

    ok = True

    def check(what, cond, detail):
        nonlocal ok
        ok &= bool(cond)
        print(f"  {'ok  ' if cond else 'FAIL'} {what}: {detail}")

    for machine, name in (("", "parent"), ("child", "child")):
        print(f"{name}:")
        t = time.time()
        w.send({"t": "PastOf", "machine": machine, "id": "fake", "agent": []})
        r = w.wait(lambda m: m.get("t") == "PastOf" and m.get("machine") == machine, 70)
        ids = [s["id"] for s in (r or {}).get("list", [])]
        check("listed", r and ids == [f"{name}-1", f"{name}-2"] and not r.get("error"), f"{ids} in {time.time() - t:.1f}s, error {(r or {}).get('error')!r}")
        caps = (r or {}).get("caps", {})
        check("says it lists and deletes", caps.get("list") and caps.get("delete"), caps)
        check("no session opened", store(stores[name])["news"] == 0, f"session/new {store(stores[name])['news']} times")
        w.send({"t": "DeletePastOf", "machine": machine, "id": "fake", "agent": [], "session": f"{name}-1"})
        d = w.wait(lambda m: m.get("t") == "DeletedOf" and m.get("machine") == machine, 70)
        left = [x[0] for x in store(stores[name])["sessions"]]
        check("deleted", d and not d.get("error") and left == [f"{name}-2"], f"error {(d or {}).get('error')!r}, left {left}")

    end = time.time() + 5
    while time.time() < end and any(agents_left(p) for p in stores.values()):
        time.sleep(0.2)
    check("no agent left running", not any(agents_left(p) for p in stores.values()), {n: agents_left(p) for n, p in stores.items()})

    # the services go, by their pids
    w.close()
    c = Conn(["env", f"AGENT_CLIENT_DIR={child}", exe, "attach"])
    c.send({"t": "Hello", "version": 8})
    h = c.wait(lambda m: m.get("t") == "Hello", 15)
    c.close()
    for pid in (parent_pid, h and h["pid"]):
        if pid:
            os.kill(int(pid), 15)
    time.sleep(0.5)
    shutil.rmtree(base, ignore_errors=True)
    print("PASSED" if ok else "FAILED")
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
