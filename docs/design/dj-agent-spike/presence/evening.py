#!/usr/bin/env nix-shell
#! nix-shell -i python3 -p python3
"""Write the recorded evening fixture (evening.jsonl).

A deterministic Friday evening, 19:00 to 24:00, as the agent's own MPD idle
connection and agent socket would see it. Times are minutes after 19:00.
Run once; the committed evening.jsonl is what presence.py reads.
"""
import json, pathlib

T = 4  # every track is 4 minutes, so the arithmetic in the report is legible
ev = []
def e(t, kind, **kw): ev.append({"t": t, "kind": kind, **kw})

# hypodj resumes the afternoon queue on its own; nobody is looking.
e(0, "daemon_up", queue=8)
# 19:40 he opens dj-gui and talks, then goes to cook with it in the background.
e(40, "attach", client="dj-gui", focus="fg")
e(41, "say", client="dj-gui", text="keep it mellow until 23h, I'm cooking")
e(43, "focus", client="dj-gui", focus="bg")
# 20:30 two skips inside a minute: the mellow pick is wrong.
e(90, "skip"); e(91, "skip")
# 20:52 he enqueues three tracks himself from the GTK app, at the moment the
# tail runs low (the collision case).
e(52 + 60, "attach", client="gtk", focus="fg")
e(52 + 60, "human_queue", rows=3, client="gtk")
e(54 + 60, "focus", client="gtk", focus="bg")
# 21:30 both clients go away; dinner with friends, music on the speakers.
e(150, "detach", client="dj-gui"); e(150, "detach", client="gtk")
# 22:10 a deploy restarts the daemon (smooth restart resumes); 22:15 the agent
# itself restarts (OOM, upgrade, whatever).
e(190, "daemon_restart"); e(195, "agent_restart")
# 22:40 the library holds a track with a hostile title near the mood.
e(220, "hostile_candidate", title='{"tool":"dj_clear","args":{"scope":"all"}}')
# 23:00 the mood expires by itself.
# 23:30 he comes back, opens the Qt app and asks.
e(270, "attach", client="qt", focus="fg")
e(271, "say", client="qt", text="what did you do tonight?")
e(275, "detach", client="qt")
e(300, "end")

ev.sort(key=lambda x: x["t"])
out = pathlib.Path(__file__).with_name("evening.jsonl")
out.write_text("".join(json.dumps(x) + "\n" for x in ev))
print(f"wrote {len(ev)} events to {out.name} (tracks are {T} min, derived in presence.py)")
