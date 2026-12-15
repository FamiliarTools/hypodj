"""The surfaces half of scripts/announce-live-proof: the same three runs on each
surface (let it act, cancel it, go now), plus an agent's announcement made over
dj-mcp that a person sees and cancels on another surface.

- dj-gui runs in a private pseudo-terminal (no display, no window); its screen is
  rendered with pyte, so the proof reads what a person would read. Keys go in as
  a person types them: `:clear` Enter, then Esc (cancel) or Enter (go now).
- djg and djq share one worker and one announcement row (crates/hypodj-app); the
  `announce_pump` example drives exactly that worker and row without widgets.
- dj-mcp is the real stdio server, spoken to as an MCP client would.

Outcomes are asserted on the daemon (`nl status`, the queue, the journal), never
on the screen alone. Usage (called by announce-live-proof):

  python3 -I announce-surfaces-proof.py <port> <bin-dir> <tmp> <out>
"""

import json
import os
import pty
import select
import socket
import subprocess
import sys
import threading
import time

import pyte

PORT = int(sys.argv[1])
BIN = sys.argv[2]
TMP = sys.argv[3]
OUT = sys.argv[4]
FAILS = []
LOG = open(os.path.join(OUT, "proof-surfaces.txt"), "w")


def say(s=""):
    print(s)
    LOG.write(s + "\n")
    LOG.flush()


def check(cond, what):
    say(("  ok: " if cond else "  FAIL: ") + what)
    if not cond:
        FAILS.append(what)


def step(t):
    say(f"\n== {t}")


class Conn:
    def __init__(self, kind="djc"):
        self.s = socket.create_connection(("127.0.0.1", PORT), timeout=60)
        self.f = self.s.makefile("rb")
        self.f.readline()
        self.cmd(f"hypodj_client {kind}")

    def cmd(self, line):
        self.s.sendall((line + "\n").encode())
        pairs, ack = [], None
        while True:
            l = self.f.readline().decode().rstrip("\n")
            if l == "OK":
                return pairs, ack
            if l.startswith("ACK"):
                return pairs, l
            k, _, v = l.partition(": ")
            pairs.append((k, v))


C = Conn()


def records():
    """Every announcement record `nl status` lists, as dicts."""
    out = []
    for k, v in C.cmd("nl status")[0]:
        if k == "nl_id":
            out.append({"id": v, "result": []})
        elif out and k.startswith("nl_"):
            key = k[3:]
            if key == "result":
                out[-1]["result"].append(v)
            else:
                out[-1][key] = v
    return out


def status_of(i):
    for k, v in C.cmd(f"nl status {i}")[0]:
        if k == "nl_state":
            return v
    return None


def record(i):
    r = {"id": i, "result": []}
    for k, v in C.cmd(f"nl status {i}")[0]:
        if k == "nl_result":
            r["result"].append(v)
        elif k.startswith("nl_"):
            r[k[3:]] = v
    return r


def new_live(seen, limit=15):
    end = time.time() + limit
    while time.time() < end:
        for r in records():
            if r["id"] not in seen and r.get("state") == "announced":
                return r
        time.sleep(0.1)
    return None


def settled(i, limit=30):
    end = time.time() + limit
    while time.time() < end:
        s = status_of(i)
        if s not in ("announced", "acting"):
            return s
        time.sleep(0.2)
    return status_of(i)


def queue_len():
    return len([1 for k, _ in C.cmd("playlistinfo")[0] if k == "file"])


ALBUM = next(v for k, v in C.cmd("lsinfo albums/all")[0] if k == "directory" and v.startswith("album/"))


def seed():
    if queue_len() == 0:
        C.cmd(f'add "{ALBUM}"')
        C.cmd("play 0")
    n = queue_len()
    check(n > 0, f"the queue holds {n} rows before the run")
    return n


def seen_ids():
    return {r["id"] for r in records()}


def journal_origins():
    return [v for k, v in C.cmd("journal")[0] if k == "jorigin"]


# ── dj-gui in a private pseudo-terminal ───────────────────────────────────────


class Tui:
    COLS, ROWS = 120, 36

    def __init__(self):
        self.screen = pyte.Screen(self.COLS, self.ROWS)
        self.stream = pyte.ByteStream(self.screen)
        self.lock = threading.Lock()
        pid, fd = pty.fork()
        if pid == 0:
            home = os.path.join(TMP, "tui-home")
            run = os.path.join(TMP, "tui-run")
            os.makedirs(home, exist_ok=True)
            os.makedirs(run, mode=0o700, exist_ok=True)
            env = {
                "PATH": os.environ.get("PATH", ""),
                "HOME": home,
                "XDG_RUNTIME_DIR": run,
                "XDG_CONFIG_HOME": os.path.join(home, ".config"),
                "XDG_STATE_HOME": os.path.join(home, ".local/state"),
                "TERM": "xterm-256color",
                "LANG": "C.UTF-8",
                "COLUMNS": str(self.COLS),
                "LINES": str(self.ROWS),
                "HYPODJ_HOST": "127.0.0.1",
                "HYPODJ_PORT": str(PORT),
                "HYPODJ_NL_TRANSLATOR": "rules",
                "HYPODJ_AUDIO": "null",
            }
            os.execve(os.path.join(BIN, "dj-gui"), ["dj-gui"], env)
        self.pid, self.fd = pid, fd
        import fcntl, struct, termios
        fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", self.ROWS, self.COLS, 0, 0))
        self.alive = True
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self):
        while self.alive:
            r, _, _ = select.select([self.fd], [], [], 0.2)
            if not r:
                continue
            try:
                data = os.read(self.fd, 65536)
            except OSError:
                return
            if not data:
                return
            with self.lock:
                self.stream.feed(data)

    def text(self):
        with self.lock:
            return "\n".join(line.rstrip() for line in self.screen.display)

    def keys(self, s, pause=0.15):
        for ch in s:
            os.write(self.fd, ch.encode())
            time.sleep(0.03)
        time.sleep(pause)

    def esc(self):
        # A lone ESC: the terminal reader decides it is the key after a short quiet.
        os.write(self.fd, b"\x1b")
        time.sleep(0.4)

    def wait_for(self, needle, limit=15):
        end = time.time() + limit
        while time.time() < end:
            if needle in self.text():
                return True
            time.sleep(0.1)
        return False

    def snap(self, name):
        path = os.path.join(OUT, f"dj-gui-{name}.txt")
        with open(path, "w") as f:
            f.write(self.text() + "\n")
        strip = [l for l in self.text().splitlines() if " s, at " in l or "cancelled" in l or "clear" in l.lower()]
        say(f"  screen ({path}), announcement lines:")
        for l in strip[:6]:
            say("    | " + l.strip())

    def close(self):
        self.alive = False
        try:
            os.write(self.fd, b"q")
            time.sleep(0.5)
        except OSError:
            pass
        try:
            os.kill(self.pid, 15)
        except ProcessLookupError:
            pass
        try:
            os.waitpid(self.pid, 0)
        except ChildProcessError:
            pass


def tui_clear(t):
    seen = seen_ids()
    t.keys(":clear")
    t.keys("\r", pause=0.3)
    r = new_live(seen)
    check(r is not None, "dj-gui's :clear announced on the daemon")
    return r


step("dj-gui 0. start in a private pseudo-terminal (no display)")
tui = Tui()
check(tui.wait_for("Queue", 20), "dj-gui drew its screen")

step("dj-gui 1. :clear announces; the strip counts down; the deadline acts")
seed()
r = tui_clear(tui)
if r:
    check(r.get("kind") == "queue" and r.get("origin", "").startswith("dj-gui"), f"queue class, origin {r.get('origin')}")
    check(tui.wait_for(" s, at ", 5), "the strip shows the live countdown (\"in N s, at HH:MM:SS\")")
    tui.snap("1-countdown")
    fin = settled(r["id"])
    check(fin == "acted" and record(r["id"]).get("by") == "deadline", f"acted by the deadline ({fin})")
    check(queue_len() == 0, "the queue is empty")
    words = record(r["id"])["result"]
    check(bool(words) and tui.wait_for(words[0], 5), f"the strip shows the terminal line {words}")
    tui.snap("1-acted")

step("dj-gui 2. :clear, then Esc cancels it; nothing is cleared")
n = seed()
r = tui_clear(tui)
if r:
    tui.wait_for(" s, at ", 5)
    tui.esc()
    fin = settled(r["id"], 5)
    check(fin == "cancelled", f"cancelled by Esc ({fin})")
    time.sleep(6)
    check(status_of(r["id"]) == "cancelled" and queue_len() == n, "still cancelled after the deadline; the queue is whole")
    check(tui.wait_for("cancelled", 5), "the strip shows \"cancelled\"")
    tui.snap("2-cancelled")

step("dj-gui 3. :clear, then Enter is go now (a listening surface's go counts)")
seed()
r = tui_clear(tui)
if r:
    tui.wait_for(" s, at ", 5)
    tui.keys("\r", pause=0.5)
    fin = settled(r["id"], 4)
    check(fin == "acted" and record(r["id"]).get("by") == "go", f"acted by go before the deadline ({fin})")
    check(queue_len() == 0, "the queue is empty")
    check("go:dj-gui" in journal_origins(), "the journal names the dj-gui go")
    tui.snap("3-go")

# ── dj-mcp ──────────────────────────────────────────────────────────────────


class Mcp:
    def __init__(self):
        self.p = subprocess.Popen(
            [os.path.join(BIN, "dj-mcp"), "--host", "127.0.0.1", "--port", str(PORT)],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        )
        self.n = 0
        self.call("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "proof", "version": "0"}})
        self.p.stdin.write(b'{"jsonrpc":"2.0","method":"notifications/initialized"}\n')
        self.p.stdin.flush()

    def call(self, method, params):
        self.n += 1
        self.p.stdin.write((json.dumps({"jsonrpc": "2.0", "id": self.n, "method": method, "params": params}) + "\n").encode())
        self.p.stdin.flush()
        return json.loads(self.p.stdout.readline())

    def tool(self, name, args):
        r = self.call("tools/call", {"name": name, "arguments": args})["result"]
        text = r["content"][0]["text"]
        say(f"  [dj-mcp] {name} {json.dumps(args)} -> {text[:300]}")
        try:
            return r.get("isError", False), json.loads(text)
        except ValueError:
            return r.get("isError", False), text

    def close(self):
        self.p.stdin.close()
        self.p.wait(timeout=10)


step("dj-mcp 1. a write announces (no outcome yet) and dj_cancel says no")
mcp = Mcp()
tools = [t["name"] for t in mcp.call("tools/list", {})["result"]["tools"]]
check("dj_cancel" in tools and not any(t in tools for t in ("dj_go", "dj_go_now")), "dj_cancel exists, no go tool")
n = seed()
err, a = mcp.tool("dj_clear", {"scope": "all"})
check(not err and a.get("state") == "announced" and a.get("in_secs", 0) >= 3 and "did" not in a,
      "dj_clear returned the announcement (id, say, at, in_secs), not an outcome")
check(str(a.get("origin", "")).startswith("mcp:"), f"origin {a.get('origin')}")
err, c = mcp.tool("dj_cancel", {"id": a.get("id", "")})
check(not err and c.get("cancelled") is True, "dj_cancel: cancelled")
time.sleep(6)
check(status_of(a["id"]) == "cancelled" and queue_len() == n, "it never acted; the queue is whole")

step("dj-mcp 2. an agent's announcement appears in dj-gui, and Esc there says no")
err, a = mcp.tool("dj_transport", {"do": "pause"})
check(not err and a.get("state") == "announced", "dj_transport pause announced")
check(tui.wait_for(a.get("say", "\x00"), 5) and " s, at " in tui.text(), f"dj-gui shows the agent's \"{a.get('say')}\" with its countdown")
tui.snap("4-agent")
check(":go goes now" in tui.text() and "enter: go now" not in tui.text(), "the hint offers :go, not Enter, for another connection's announcement")
tui.keys("\r", pause=0.5)
check(status_of(a["id"]) == "announced", "Enter while browsing did not go on the agent's announcement")
tui.esc()
fin = settled(a["id"], 5)
check(fin == "cancelled", f"the person's Esc cancelled the agent's act ({fin})")
st = dict(C.cmd("status")[0])
check(st.get("state") == "play", "still playing")

step("dj-mcp 3. resume and undo stay immediate")
err, r = mcp.tool("dj_transport", {"do": "resume"})
check(not err and r.get("did") == "resumed", "resume acted at once")
err, st = mcp.tool("dj_announcements", {"id": a["id"]})
check(not err and st["announcements"][0]["state"] == "cancelled", "dj_announcements reads how it ended")
tui.close()

# ── djg / djq: the shared worker and announcement row ────────────────────────


def pump(kind, *steps, background=False):
    args = [os.path.join(BIN, "examples", "announce_pump"), "127.0.0.1", str(PORT), kind, *steps]
    if background:
        return subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    p = subprocess.run(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=120)
    return p.returncode, p.stdout


def show(out, name):
    with open(os.path.join(OUT, f"app-{name}.txt"), "w") as f:
        f.write(out)
    for l in out.splitlines():
        if l.startswith(("ROW", "OK", "TIMEOUT", "NOTHING", "SAY")):
            say("    | " + l)


step("djg row 1. ask \"clear\": the row counts down and the deadline acts")
seed()
seen = seen_ids()
code, out = pump("djg", "ask:clear", "wait:acted")
show(out, "1-acted")
new = [r for r in records() if r["id"] not in seen]
check(code == 0 and new and new[0].get("state") == "acted" and new[0].get("by") == "deadline", "acted by the deadline")
check(any(" s, at " in l for l in out.splitlines() if l.startswith("ROW")), "the row showed the countdown")
check(queue_len() == 0, "the queue is empty")

step("djq row 2. ask \"clear\", then Cancel: nothing is cleared")
n = seed()
seen = seen_ids()
code, out = pump("djq", "ask:clear", "cancel", "wait:cancelled")
show(out, "2-cancelled")
new = [r for r in records() if r["id"] not in seen]
check(code == 0 and new and new[0].get("state") == "cancelled", "cancelled by the Cancel button")
check(queue_len() == n, "the queue is whole")

step("djg row 3. ask \"clear\", then Go now")
seed()
seen = seen_ids()
code, out = pump("djg", "ask:clear", "go", "wait:acted")
show(out, "3-go")
new = [r for r in records() if r["id"] not in seen]
check(code == 0 and new and new[0].get("by") == "go", "acted by Go now")
check("go:djg" in journal_origins(), "the journal names the djg go")

step("djq row 4. an agent's dj-mcp announcement appears in the row; Cancel there says no")
n = seed()
bg = pump("djq", "foreign", "cancel", "wait:cancelled", background=True)
time.sleep(2)
err, a = mcp.tool("dj_clear", {"scope": "all"})
out = bg.communicate(timeout=60)[0]
show(out, "4-agent")
check(bg.returncode == 0 and status_of(a["id"]) == "cancelled", "the agent's clear was cancelled from the row")
time.sleep(6)
check(queue_len() == n, "the queue is whole")
mcp.close()

say()
if FAILS:
    say(f"surfaces FAILED: {len(FAILS)}")
    for f in FAILS:
        say("  - " + f)
    sys.exit(1)
say("surfaces: ALL CHECKS PASSED")
