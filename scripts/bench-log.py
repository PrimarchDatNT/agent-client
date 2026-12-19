#!/usr/bin/env python3
"""Measures agent-client's session log with a stand-in agent (scripts/fake-agent.py): a node of its own
(AGENT_CLIENT_DIR, never the user's), one turn of N streamed chunks, then

- the node's memory (RSS) after the turn,
- an attach from 1 over the node's socket: lines, bytes, seconds,
- with --window: a window of BIN opening that session (it selects the latest), its CPU and wall seconds until
  it is idle; the window shows on screen for a few seconds and is closed by its pid,
- with --restart: the node stopped and started again, then the list and the attach again.

  scripts/bench-log.py --bin target/release/agent-client --chunks 250000 --window --restart

The node and the window are stopped by their own pids; the folder is left for a look (--dir, default a new
one under $TMPDIR).
"""
import argparse
import collections
import json
import os
import signal
import socket
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))


class Node:
    def __init__(self, path):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.connect(path)
        self.sock.settimeout(0.2)
        self.buf = b""
        self.pending = collections.deque()
        self.send({"t": "Hello", "version": 4})

    def send(self, m):
        self.sock.sendall((json.dumps(m) + "\n").encode())

    def lines(self, quiet=1.0, until=None, limit=600.0):
        """Lines as they come, until `until(msg)` is true or nothing came for `quiet` seconds. Lines received
        and not yet given stay queued for the next call."""
        start = last = time.time()
        while time.time() - start < limit:
            while self.pending:
                l = self.pending.popleft()
                yield l
                if until:
                    try:
                        if until(json.loads(l)):
                            return
                    except ValueError:
                        pass
            if time.time() - last >= quiet:
                return
            try:
                b = self.sock.recv(1 << 20)
            except socket.timeout:
                continue
            if not b:
                return
            last = time.time()
            self.buf += b
            *done, self.buf = self.buf.split(b"\n")
            self.pending.extend(done)

    def close(self):
        self.sock.close()


def short(d):
    """The folder as the node and the window are given it: relative to the working folder (its parent), since a
    Unix socket's path must fit in ~104 bytes on macOS."""
    return os.path.basename(d)


def rss_mb(pid):
    out = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()
    return int(out) / 1024 if out else 0.0


def heap_mb(pid):
    """What the process has malloced and not freed (macOS `heap`): unlike RSS, not what the allocator kept."""
    out = subprocess.run(["heap", "-s", str(pid)], capture_output=True, text=True).stdout
    for l in out.splitlines():
        if l.startswith("All zones:") and "bytes)" in l:
            return round(int(l.split("(")[1].split()[0]) / 1e6, 1)
    return None


def cpu_s(pid):
    out = subprocess.run(["ps", "-o", "time=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()
    if not out:
        return None
    s = 0.0
    for part in out.replace("-", ":").split(":"):
        s = s * 60 + float(part)
    return s


def start_node(binary, d):
    log = open(os.path.join(d, "bench-node.log"), "ab")
    env = dict(os.environ, AGENT_CLIENT_DIR=short(d))
    p = subprocess.Popen([binary, "daemon"], env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=True)
    sock = os.path.join(short(d), "agentd.sock")
    for _ in range(100):
        if os.path.exists(sock):
            try:
                n = Node(sock)
                return p, n
            except OSError:
                pass
        time.sleep(0.05)
    sys.exit("the node didn't come up; see " + os.path.join(d, "bench-node.log"))


def sessions_of(node):
    for l in node.lines(quiet=1.0, until=lambda m: m.get("t") == "Sessions"):
        m = json.loads(l)
        if m.get("t") == "Sessions":
            return m["list"]
    return []


def attach(node, sid):
    t = time.time()
    n = size = events = 0
    kinds = {}
    for l in node.lines(quiet=1.5):
        n += 1
        size += len(l) + 1
        try:
            m = json.loads(l)
        except ValueError:
            continue
        if m.get("t") == "Event" and m.get("sid") == sid:
            events += 1
            ev = m["ev"]
            k = next(iter(ev)) if isinstance(ev, dict) else ev
            kinds[k] = kinds.get(k, 0) + 1
    took = time.time() - t - 1.5
    node.send({"t": "Detach", "sid": sid})
    return {"lines": n, "events": events, "MB": round(size / 1e6, 2), "s": round(max(took, 0), 2), "kinds": kinds}


def window(binary, d):
    env = dict(os.environ, AGENT_CLIENT_DIR=short(d))
    agent = [sys.executable, os.path.join(HERE, "fake-agent.py")]
    t0 = time.time()
    p = subprocess.Popen([binary, "--cwd", d, "--", *agent], env=env, stdin=subprocess.DEVNULL,
                         stdout=subprocess.DEVNULL, stderr=open(os.path.join(d, "bench-window.log"), "ab"))
    last, still_since, settled_at = None, None, None
    try:
        while time.time() - t0 < 120:
            time.sleep(0.1)
            c = cpu_s(p.pid)
            if c is None:
                break
            if c != last:
                last, still_since = c, time.time()
            elif time.time() - t0 > 1.0 and time.time() - still_since >= 2.0:
                settled_at = still_since
                break
        return {"cpu_s": last, "wall_s": round((settled_at or time.time()) - t0, 2), "rss_MB": round(rss_mb(p.pid), 1)}
    finally:
        p.send_signal(signal.SIGTERM)
        try:
            p.wait(5)
        except subprocess.TimeoutExpired:
            p.kill()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", required=True)
    ap.add_argument("--chunks", type=int, default=250000)
    ap.add_argument("--dir")
    ap.add_argument("--window", action="store_true")
    ap.add_argument("--restart", action="store_true")
    a = ap.parse_args()
    binary = os.path.abspath(a.bin)
    d = a.dir or tempfile.mkdtemp(prefix="agent-client-bench-")
    os.makedirs(d, exist_ok=True)
    os.chmod(d, 0o700)
    os.chdir(os.path.dirname(d))
    print(f"folder {d}")
    proc, node = start_node(binary, d)
    report = {}
    try:
        hello = json.loads(next(node.lines(quiet=2.0)))
        pid = hello.get("pid", proc.pid)
        node.send({"t": "New", "agent": [sys.executable, os.path.join(HERE, "fake-agent.py")], "cwd": d})
        sid = None
        for l in node.lines(quiet=10.0, until=lambda m: m.get("t") == "Sessions" and any(s["status"] == "Ready" for s in m["list"])):
            m = json.loads(l)
            if m.get("t") == "Opened":
                sid = m["sid"]
        print(f"node pid {pid}, session {sid}, rss before the turn {rss_mb(pid):.1f} MB")
        t = time.time()
        node.send({"t": "Prompt", "sid": sid, "text": f"stream {a.chunks}"})
        done = lambda m: m.get("t") == "Sessions" and any(s["sid"] == sid and s["status"] == "Ready" and s["prompts"] == 1 for s in m["list"])
        for _ in node.lines(quiet=60.0, until=done, limit=1800):
            pass
        time.sleep(1.0)
        report["turn_s"] = round(time.time() - t - 1.0, 1)
        report["node_rss_MB"] = round(rss_mb(pid), 1)
        report["node_heap_MB"] = heap_mb(pid)
        node.send({"t": "Attach", "sid": sid, "from": 1})
        report["attach"] = attach(node, sid)
        if a.window:
            report["window"] = window(binary, d)
        if a.restart:
            node.close()
            os.kill(pid, signal.SIGTERM)
            proc.wait(10)
            proc, node = start_node(binary, d)
            hello = json.loads(next(node.lines(quiet=2.0)))
            pid = hello.get("pid", proc.pid)
            listed = sessions_of(node)
            report["after_restart"] = {"sessions": [(s["sid"], s["status"], s.get("closed", "")) for s in listed], "node_rss_MB": round(rss_mb(pid), 1), "node_heap_MB": heap_mb(pid)}
            if listed:
                node.send({"t": "Attach", "sid": listed[0]["sid"], "from": 1})
                report["after_restart"]["attach"] = attach(node, listed[0]["sid"])
            if a.window:
                report["after_restart"]["window"] = window(binary, d)
    finally:
        node.close()
        try:
            os.kill(pid, signal.SIGTERM)
        except (ProcessLookupError, NameError):
            pass
    print(json.dumps(report, indent=1))


if __name__ == "__main__":
    main()
