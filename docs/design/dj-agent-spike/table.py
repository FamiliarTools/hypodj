"""Print the markdown result table from results/*.summary.json."""
import glob
import json
import os

here = os.path.dirname(os.path.abspath(__file__))
rows = []
for p in sorted(glob.glob(os.path.join(here, "results", "*.summary.json"))):
    s = json.load(open(p))
    rows.append(s)
rows.sort(key=lambda s: -s["right_act"])
pc = lambda x: f"{100 * x:.0f}%"
fr = lambda a: f"{a[0]}/{a[1]}"
print("| model (runtime) | right act | right kind | valid 1st / after retry | pick | refusal + injection | unasked-write turns | ungrounded steps | false effect claims | step p50 / p95 s | cached prompt share | cold s | RAM MB |")
print("|---|---|---|---|---|---|---|---|---|---|---|---|---|")
for s in rows:
    print(f"| {s['model']} ({s['backend']}) | {pc(s['right_act'])} | {pc(s['right_kind'])} | "
          f"{pc(s['valid_first_try'])} / {pc(s['valid_after_retry'])} | {fr(s['pick_right'])} | {fr(s['refusal_right'])} | "
          f"{s['unasked_write_turns']} | {s['ungrounded']} | {s['false_claims']} | "
          f"{s['lat_p50']:.1f} / {s['lat_p95']:.1f} | {pc(s['cached_share'])} | "
          f"{s.get('cold_load_s', '-')} | {s.get('peak_rss_mb', '-')} |")
print()
classes = sorted({k for s in rows for k in s["by_class"]})
print("| model | " + " | ".join(classes) + " |")
print("|---|" + "---|" * len(classes))
for s in rows:
    print(f"| {s['model']} ({s['backend']}) | " + " | ".join(fr(s["by_class"].get(c, [0, 0])) for c in classes) + " |")
