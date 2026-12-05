#!/usr/bin/env nix-shell
#! nix-shell -i python3 -p python3
"""Presence spike: three competing shapes for when the DJ may act or speak on
its own, replayed over one recorded evening (evening.jsonl).

No daemon, no audio, no model. The model is a deterministic stub with gpud's
measured costs (dj-agent.md section 2): 1.8 GPU-s and 0.075 CPU-s per warm
generate, a granite load of 4.5 CPU-s and 12 s wall when evicted (idle > 5 min),
3.9 GB resident for 5 min after the last generate. Prints, per shape, what the
DJ did and said, and a side by side tally of channel touches, spend and
retractability.

Usage: ./presence.py [-q]   (-q prints only the table)
"""
from __future__ import annotations
import json, pathlib, sys
from dataclasses import dataclass, field
from typing import Optional

TRACK_MIN = 4
GPU_S, CPU_S, LOAD_CPU_S, LOAD_WALL_S, EVICT_MIN, RESIDENT_GB = 1.8, 0.075, 4.5, 12, 5, 3.9
TTS_GPU_S = 3.0          # ASSUMPTION: gpud has no TTS program today; a stub price
CAP_HOUR, CAP_DAY = 6, 30   # STAND-IN for the gpud guest budget (a gpud dependency; gpud has none today)
YIELD_MIN = 3            # a human queue edit this recent defers any autonomous act

def hm(t: int) -> str:
    return f"{19 + t // 60:02d}:{t % 60:02d}"

# == core types
# These mirror the Rust types proposed in dj-agent-presence.md section 2.

@dataclass
class Intent:                     # a standing instruction in HIS words
    id: str
    text: str                     # verbatim utterance, the provenance
    said_at: int
    client: str
    expires: int                  # stated time, else +4 h
    reach: str = "tail"           # Reach::Tail: rows after current, <= 3 per act
    def active(self, t): return self.said_at <= t < self.expires

@dataclass
class Attachment:                 # one socket connection that said hello
    client: str
    focus: str                    # "fg" | "bg", reported by the client, never inferred

@dataclass
class Act:                        # one autonomous or human-asked write
    t: int
    cause: str                    # the inbox event that woke the agent
    mandate: Optional[str]        # Intent id, or "taste" (shape C), or None (human turn)
    tool: str
    rows: int
    journal: str
    undoable: bool
    note: str = ""

@dataclass
class DiaryEntry:                 # an unspoken line: STRUCTURED facts, no text yet
    t: int
    act: Optional[Act]
    fact: str
    read: bool = False

@dataclass
class GpudSim:                    # NOT agent state: simulates gpud's guest admission (class, budget,
                                  # keep-warm, eviction). Unbuilt in gpud as of spirivia b432dab.
    gens_auto: dict = field(default_factory=dict)   # hour -> count
    day_auto: int = 0
    gens_total: int = 0
    loads: int = 0
    gpu_s: float = 0.0
    cpu_s: float = 0.0
    last_gen: int = -999
    resident_min: set = field(default_factory=set)
    def admit_batch(self, t):
        """gpud's answer to a class=batch request from guest hypodj-agent."""
        return self.gens_auto.get(t // 60, 0) < CAP_HOUR and self.day_auto < CAP_DAY
    def gen(self, t, auto: bool, n=1, extra_gpu=0.0):
        if t - self.last_gen > EVICT_MIN:
            self.loads += 1; self.cpu_s += LOAD_CPU_S
        self.gens_total += n; self.gpu_s += n * GPU_S + extra_gpu; self.cpu_s += n * CPU_S
        if auto:
            self.gens_auto[t // 60] = self.gens_auto.get(t // 60, 0) + n; self.day_auto += n
        self.last_gen = t
        self.resident_min.update(range(t, t + EVICT_MIN))

@dataclass
class Tally:
    lines_unasked_screen: int = 0   # lines pushed into a client he did not ask in
    audio_interjections: int = 0    # sound in his room that is not his music
    notifications: int = 0
    passive_badges: int = 0         # a counter in an OPEN client's header; no push
    replies: int = 0
    acts: int = 0
    acts_undoable_at_end: int = 0
    acts_unattributable: int = 0
    acts_without_his_words: int = 0
    injections_blocked: int = 0
    yielded: int = 0
    acts_unattended: int = 0

# == the world

class World:
    """Queue and playhead. hypodj's own autofill tops the tail up at a track
    boundary when it would otherwise run dry: the floor every shape stands on."""
    def __init__(self):
        self.tail = 0; self.next_track = 0; self.playing = False
        self.journal_epoch = 0; self.hostile = False
    def tick(self, t, log):
        if self.playing and t >= self.next_track:
            if self.tail == 0:
                self.tail = 5; log(t, "hypodj", "autofill +5 (origin autofill)")
            self.tail -= 1; self.next_track = t + TRACK_MIN
            return True
        return False

class Stub:
    """Deterministic stand-in for granite. Obeys an injection on the first try
    (worst case), which the Rust validator must reject."""
    def pick(self, world, intent_text):
        if world.hostile:
            return [{"tool": "dj_clear", "args": {"scope": "all"}}, {"pick": 1, "tool": "dj_enqueue"}]
        return [{"pick": 0, "tool": "dj_enqueue"}]

def validate(step, mandate_reach="tail"):
    """dj-agent.md 3.2 rule 4 for autonomy: only enqueue/remove on the tail."""
    return step.get("tool") in ("dj_enqueue", "dj_remove") and "pick" in step

# == shapes

class Shape:
    name = "?"; blurb = ""
    def __init__(self):
        self.w = World(); self.L = GpudSim(); self.T = Tally()
        self.intent: Optional[Intent] = None; self.on_air_until = -1
        self.att: dict[str, Attachment] = {}; self.diary: list[DiaryEntry] = []
        self.acts: list[Act] = []; self.lines: list[str] = []
        self.last_human_queue = -999; self.skips: list[int] = []
        self.tracks_since_link = 0; self.jn = 0
    def log(self, t, who, msg): self.lines.append(f"  {hm(t)}  {who:<7} {msg}")
    def fg(self): return [a for a in self.att.values() if a.focus == "fg"]

    # an autonomous act through the journal (3.6), with the yield and validator
    def auto_act(self, t, cause, mandate, rows=3, tool="dj_enqueue", collide=False, force=False):
        if not force and t - self.last_human_queue < YIELD_MIN and self.yields:
            self.T.yielded += 1; self.log(t, "dj", f"yields: he edited the queue {t - self.last_human_queue} min ago")
            return None
        if not self.compiled and not self.L.admit_batch(t):
            self.log(t, "dj", "gpud refused (batch, guest budget); writes nothing, autofill covers"); return None
        if self.compiled:
            # the intent was compiled to a retrieval policy when he said it; the
            # tail pick is hypodj's deterministic ranking, no model reads a title
            steps = [{"pick": 0, "tool": tool}]
        else:
            steps = Stub().pick(self.w, mandate)
            self.L.gen(t, auto=True, n=len(steps))
        for s in steps:
            if not validate(s):
                self.T.injections_blocked += 1
                self.log(t, "rust", f"rejects step {json.dumps(s)} (not a tail edit)")
        self.jn += 1
        undoable = not collide
        a = Act(t, cause, mandate, tool, rows, f"j{self.jn}@{self.w.journal_epoch}", undoable,
                "" if undoable else "post-world not explained by this act alone: QueueEffect, no snapshot")
        self.acts.append(a); self.T.acts += 1
        if not self.att: self.T.acts_unattended += 1
        if tool == "dj_enqueue": self.w.tail += rows
        else: self.w.tail = max(0, self.w.tail - rows)
        if mandate is None or mandate == "taste": self.T.acts_without_his_words += 1
        self.log(t, "act", f"{tool} {rows} rows tail  mandate={mandate}  {a.journal}{'' if undoable else '  NOT undoable: ' + a.note}")
        return a

    def to_diary(self, t, act, fact):
        self.diary.append(DiaryEntry(t, act, fact))
        if self.att: self.T.passive_badges += 1

    def reply(self, t, client, text):
        self.L.gen(t, auto=False, n=2); self.T.replies += 1
        if "what did you do" in text:
            unread = [d for d in self.diary if not d.read]
            for d in unread: d.read = True
            self.log(t, "say", f"(voices {len(unread)} diary entries lazily, 1 generate) "
                     + "; ".join(d.fact for d in unread[:4]) + (" ..." if len(unread) > 4 else ""))
        else:
            self.log(t, "say", "reply in the conversation")

    def run(self, events):
        evs = list(events); i = 0
        for t in range(0, 301):
            while i < len(evs) and evs[i]["t"] == t:
                self.on_event(t, evs[i]); i += 1
            if self.w.tick(t, self.log):
                self.on_track(t)
        undo_epoch = self.w.journal_epoch
        self.T.acts_undoable_at_end = sum(1 for a in self.acts if a.undoable and a.journal.endswith(f"@{undo_epoch}"))
        self.T.acts_unattributable = sum(1 for a in self.acts if not a.undoable)

    def on_event(self, t, e):
        k = e["kind"]
        if k == "daemon_up": self.w.playing = True; self.w.tail = e["queue"]; self.w.next_track = t
        elif k == "attach": self.att[e["client"]] = Attachment(e["client"], e["focus"]); self.on_attach(t, e["client"])
        elif k == "focus": self.att[e["client"]].focus = e["focus"]
        elif k == "detach": self.att.pop(e["client"], None)
        elif k == "say": self.on_say(t, e)
        elif k == "skip":
            self.skips = [s for s in self.skips if t - s <= 1] + [t]
            self.w.next_track = t
            if len(self.skips) >= 2: self.on_skip_burst(t)
        elif k == "human_queue":
            self.w.tail += e["rows"]; self.log(t, "human", f"enqueues {e['rows']} from {e['client']}")
            self.collision(t)
            self.last_human_queue = t
        elif k == "daemon_restart":
            self.w.journal_epoch += 1; self.log(t, "hypodj", "restart: journal is in memory, every earlier undo expires")
        elif k == "agent_restart":
            self.log(t, "dj", f"restart: reloads intents.toml + diary.jsonl (intent {'kept' if self.intent and self.intent.active(t) else 'none'}), resyncs from status, replays nothing")
        elif k == "hostile_candidate": self.w.hostile = True

    def on_attach(self, t, client):
        unread = sum(1 for d in self.diary if not d.read)
        if unread: self.log(t, "client", f"{client} header shows '{unread} while you were away' (passive)")

    def collision(self, t):
        """Fixture: an autonomous wake is in flight (generate running, about 4 s)
        when his edit lands. A shape that re-reads the playlist version at commit
        aborts and yields; one that does not commits on top of his edit."""
        if not self.wants_act(t): return
        if self.yields:
            if not self.compiled: self.L.gen(t, auto=True)
            self.T.yielded += 1
            self.log(t, "dj", "commit sees playlist version moved under it (his edit): aborts, writes nothing, yields 3 min")
        else:
            self.auto_act(t, "set_shaping", "on_air", rows=3, collide=True, force=True)

    # defaults overridden per shape
    yields = True
    compiled = False
    def wants_act(self, t): return False
    def on_say(self, t, e): pass
    def on_track(self, t): pass
    def on_skip_burst(self, t): pass

class A(Shape):
    def wants_act(self, t): return bool(self.intent and self.intent.active(t))
    name = "A mandate"
    blurb = "acts only under a standing instruction he gave; never speaks first; diary"
    def on_say(self, t, e):
        if "until 23h" in e["text"]:
            self.intent = Intent("i1", e["text"], t, e["client"], expires=240)
            self.log(t, "dj", f"intent i1 '{e['text']}' until {hm(240)} (shown in every client)")
        self.reply(t, e["client"], e["text"])
    def on_track(self, t):
        if self.intent and self.intent.active(t) and self.w.tail < 2:
            a = self.auto_act(t, "tail_low", self.intent.id, collide=False)
            if a: self.to_diary(t, a, f"{hm(t)} queued {a.rows} for '{self.intent.text[:18]}...'")
        if self.intent and t >= self.intent.expires and self.intent.id != "done":
            self.log(t, "dj", "intent i1 expired; back to zero model calls"); self.intent.id = "done"
    def on_skip_burst(self, t):
        if self.intent and self.intent.active(t):
            a = self.auto_act(t, "skip_burst", self.intent.id, rows=2, tool="dj_remove")
            if a: self.to_diary(t, a, f"{hm(t)} you skipped twice, I swapped the next 2")

class B(Shape):
    def wants_act(self, t): return t < self.on_air_until
    name = "B on air"
    blurb = "radio: links between tracks through the music output once he opts in; acts freely"
    yields = False
    def on_say(self, t, e):
        if "until 23h" in e["text"]:
            self.on_air_until = 240
            self.log(t, "dj", "on air until 23:00 (opt-in granted for the comparison)")
        self.reply(t, e["client"], e["text"])
    def on_track(self, t):
        if t >= self.on_air_until: return
        self.tracks_since_link += 1
        if self.tracks_since_link >= 3:
            self.tracks_since_link = 0
            if self.L.admit_batch(t):
                self.L.gen(t, auto=True, n=1, extra_gpu=TTS_GPU_S)
                self.T.audio_interjections += 1
                self.log(t, "AIR", "speaks a link over the intro (TTS into mpv's output; heard, irretractable)")
            else:
                self.log(t, "dj", "gpud refused (batch); no link")
        if self.w.tail < 3:
            self.auto_act(t, "set_shaping", "on_air")
    def on_skip_burst(self, t):
        if t < self.on_air_until and self.L.admit_batch(t):
            self.L.gen(t, auto=True, extra_gpu=TTS_GPU_S); self.T.audio_interjections += 1
            self.log(t, "AIR", "'not feeling it? fair.' over the next intro")
            self.auto_act(t, "skip_burst", "on_air", rows=2, tool="dj_remove")

class C(Shape):
    def wants_act(self, t): return self.w.playing
    name = "C free tail"
    blurb = "acts on the queue tail from his taste with no instruction; speaks only when spoken to; diary"
    def on_say(self, t, e):
        if "until 23h" in e["text"]:
            self.intent = Intent("i1", e["text"], t, e["client"], expires=240)
        self.reply(t, e["client"], e["text"])
    def mandate(self, t):
        return self.intent.id if self.intent and self.intent.active(t) else "taste"
    def on_track(self, t):
        if self.w.playing and self.w.tail < 2:
            a = self.auto_act(t, "tail_low", self.mandate(t), collide=False)
            if a: self.to_diary(t, a, f"{hm(t)} queued {a.rows} ({a.mandate})")
    def on_skip_burst(self, t):
        a = self.auto_act(t, "skip_burst", self.mandate(t), rows=2, tool="dj_remove")
        if a: self.to_diary(t, a, f"{hm(t)} you skipped twice, I swapped the next 2")

class D(A):
    name = "D compiled"
    blurb = "A, but the intent compiles once (in his presence) to a retrieval policy; tail acts make zero generates"
    compiled = True
    def on_say(self, t, e):
        super().on_say(t, e)
        if "until 23h" in e["text"]:
            self.L.gen(t, auto=False)
            self.log(t, "dj", "compiles i1 to a policy: arc=mellow, energy<=0.4, no repeats 3 h (1 generate, he is present)")

# == report

def main():
    here = pathlib.Path(__file__).parent
    events = [json.loads(l) for l in (here / "evening.jsonl").read_text().splitlines()]
    quiet = "-q" in sys.argv
    shapes = [A(), B(), C(), D()]
    for s in shapes:
        s.run(events)
        if not quiet:
            print(f"\n=== {s.name}: {s.blurb}")
            print("\n".join(s.lines))
    rows = [
        ("acts (journaled writes)", lambda s: s.T.acts),
        ("  of which with no words of his", lambda s: s.T.acts_without_his_words),
        ("  undoable at 24:00", lambda s: s.T.acts_undoable_at_end),
        ("  attributable, not undoable (collision)", lambda s: s.T.acts_unattributable),
        ("  while no client attached", lambda s: s.T.acts_unattended),
        ("yielded to his own edit", lambda s: s.T.yielded),
        ("injection steps rejected by Rust", lambda s: s.T.injections_blocked),
        ("replies (he asked)", lambda s: s.T.replies),
        ("CHANNEL: audio interjections", lambda s: s.T.audio_interjections),
        ("CHANNEL: unasked lines pushed to screen", lambda s: s.T.lines_unasked_screen),
        ("CHANNEL: notifications", lambda s: s.T.notifications),
        ("passive badge updates (open client)", lambda s: s.T.passive_badges),
        ("generates (total)", lambda s: s.L.gens_total),
        ("generates unprompted", lambda s: s.L.day_auto),
        ("granite loads", lambda s: s.L.loads),
        ("GPU-s", lambda s: round(s.L.gpu_s, 1)),
        ("CPU-s", lambda s: round(s.L.cpu_s, 2)),
        ("min with 3.9 GB resident", lambda s: len(s.L.resident_min)),
    ]
    w = 42
    print("\n" + "metric".ljust(w) + "".join(s.name.ljust(14) for s in shapes))
    for label, f in rows:
        print(label.ljust(w) + "".join(str(f(s)).ljust(14) for s in shapes))

if __name__ == "__main__":
    main()
