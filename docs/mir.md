# hypodj-mir: measured audio features

First slice of docs/design/audio-features/design.md. `hypodj-mir` is an offline
batch that analyses audio files and writes one `<song_id>.json` per song into a
features directory. It has two sources: the offline mirror (`--store`, a single
machine) or the whole library on the music server (`--library`, below), whose
output a laptop mirrors with `hypodj-mir pull`. The daemon only READS that
directory (`[features].dir`, default `<state_dir>/features`, a sibling of
`store/`, never inside it) and re-reads it when its mtime moves.

## What it computes

| Field | Source | Notes |
|---|---|---|
| `bpm`, `key`/`scale`, beat positions | Essentia classic `streaming_extractor_music` 2.1_beta2 | always |
| `replay_gain_db`, `danceability_dfa`, `onset_rate`, `dynamic_complexity` | same | 2.1_beta2 has no EBU R128 LUFS; `replay_gain_db` is what it measures |
| `voice` = P(voice) | `voice_instrumental-discogs-effnet-1` | optional models |
| `relaxed`, `danceable` | `mood_relaxed-` / `danceability-discogs-effnet-1` | optional models |
| `arousal`, `valence` (DEAM, 1..9) | `msd-musicnn-1` + `deam-msd-musicnn-2` | optional models |
| embedding (1280-d, mean-pooled) | `discogs-effnet-bs64-1` | optional models; not consumed yet |

Energy, the number the `Calmer` selector ranks by: DEAM arousal mapped to 0..1
when present, otherwise a documented classic proxy (mean of normalised loudness,
danceability and onset density, `features::FeatureFile::energy`). A song with no
valid file keeps the old genre heuristic, and `djc features` says which one it got.

Validity key: song id + the store's fingerprint (size, suffix, created) +
`EXTRACTOR_VERSION` + model set. A run skips valid files, so it is resumable and a
re-run is a no-op. A file made with more models than the current run asks for is
kept (a classic-only run never overwrites learned heads).

## Running it

Classic only (packaged, no model, no network):

```
hypodj-mir --store ~/.local/state/hypodj/store --out ~/.local/state/hypodj/features
```

The store is read-only to it; it never writes there. Each worker is admitted by
measured headroom before every track (`features::workers_for`: free cores from
loadavg, MemAvailable minus a 3 GiB reserve over the per-worker memory budget),
`--jobs` is only the ceiling. It runs at nice 19 and defers on battery unless
`--allow-battery`. A running worker is held to a memory budget too: see Memory.

With the learned heads add `--models DIR --tf-python PY --tf-script
tools/mir/mir_tf.py`. The TF helper needs the `essentia-tensorflow` wheel, which
is not in nixpkgs; the flake packages it as `.#mir-tf-python`
(`nix/essentia-tensorflow.nix`: the upstream cp314 manylinux wheel, about 290 MB,
patched with autoPatchelfHook, so no venv and no nix-ld). The package installs the
helper at `share/hypodj/mir_tf.py`:

```
nix build .#mir-tf-python .#mir-models
hypodj-mir ... --models ./result-1 --tf-python ./result/bin/python3 \
  --tf-script $(dirname $(readlink -f $(which hypodj-mir)))/../share/hypodj/mir_tf.py
```

### As a timer (declarative)

`services.hypodj.features` in the NixOS / Home-Manager module runs the batch as a
oneshot `hypodj-mir.service` on `hypodj-mir.timer` (default `03:30` daily,
`Persistent`, so a laptop asleep at that time catches up on wake), reading
`<state_dir>/store` and writing `<state_dir>/features` (both follow
`settings.store.dir` / `settings.features.dir`, or `storeDir` / `outDir`):

```nix
services.hypodj.features = {
  enable = true;
  models = true;   # learned heads: MTG models (CC BY-NC-SA 4.0) + the TF env
};
```

The unit runs at `Nice=19`, `CPUSchedulingPolicy=idle`, `IOSchedulingClass=idle`,
`CPUQuota=200%` (two cores), `MemoryHigh=4G` / `MemoryMax=5G`, `OOMPolicy=continue`
(a worker the kernel kills costs that track, not the unit), only on AC
(`ConditionACPower=true`), and `hypodj-mir` still admits each worker by measured
headroom inside those bounds (the host's MemAvailable and the unit's own cgroup
room, whichever is tighter) and holds each running worker to `workerMemory`
(default `3G`) and `maxTrackSeconds` (default 2700). `workerMemory` plus 512M
above `memoryHigh` or `memoryMax` is refused at evaluation; keep `memoryHigh` above `workerMemory`, or a
worker is throttled before the batch's own cap can act. `models = false` is the classic extractor only.
On NixOS it runs as the daemon's dynamic user with no network. Watch a run with
`journalctl --user -u hypodj-mir` (Home-Manager).

## Memory

An analysis child (the classic extractor, the TF helper) is a separate process,
and until 3 Dec 2026 nothing watched it once it was running: admission looked at
the host only before a worker started. On the media server one child, named
`streaming_extra` by the kernel (that is the classic Essentia
`streaming_extractor_music`, not the TF script), reached 5.2 GiB resident plus
3.9 GiB swapped while `--jobs 4` had the other workers yielding, and the kernel OOM
killer took the whole host down (the CI runners first). That happened on four
nights.

**Root cause.** The classic extractor loads the whole file and keeps its
frame-level pools for it, so its memory is proportional to the track's length and
nothing capped the length. Measured on the dev workstation, 3 Dec 2026 (synthetic
tone-plus-noise, one core): 0.16 GiB for 120 s of audio, 0.45 GiB for 480 s,
1.0 GiB for 1200 s and 2.9 GiB for 3600 s, about 0.8 MiB per second, 2.9 GiB an
hour. So 5.2 GiB resident is a track of about 1.8 hours and 9 GiB (with the swap)
about 3.2 hours: a DJ mix or long recording, which matches the hour-long mixes that
failed analysis before. The extractor's own `startTime`/`endTime` profile keys
bound the audio analysed but not the memory (a 300 s window of the one-hour file
still took 1.4 GiB, about 0.4 MiB per second of FILE), so they are not a fix. The
TF helper is the lighter child: about 1.1 GiB to load plus 0.2 MiB per second
(1.25, 1.35 and 1.46 GiB for 120, 480 and 1200 s before this change). The earlier
"peaks near 2.1 GiB" figure was one run on a 170 s track, not a bound. Real music
may differ from the synthetic files; the budget below does not depend on the
slope being exact.

**What bounds it now**, from the inside out:

1. *The TF helper runs the models on 60 s segments* (`HYPODJ_MIR_SEGMENT_S`), keeping
   only a running sum of each model's per-patch output, so the mean is the one the
   whole-track call gave up to the few patches that straddle a segment boundary,
   and no Python list of every embedding is built. That lowers the constant and the
   transient peak (the musicnn model peaked 1.4 GiB on 60 s segments against
   2.3 GiB on 300 s ones; the 20-minute file went 1.46 to 1.29 GiB), but the
   slope per second of audio is unchanged: it is not what makes a long track safe.
   Beyond `HYPODJ_MIR_TF_MAX_S` (default 7200 s, only reachable if the track cap is raised) it reads evenly spaced segments
   across the whole track instead of all of it, so the heads' time is bounded.
2. *`--worker-memory` (default 3G; env `HYPODJ_MIR_WORKER_MEMORY`; module option
   `features.workerMemory`) is the hard cap while the worker runs.* `hypodj-mir`
   polls `/proc` every 200 ms, for BOTH child kinds (the classic extractor and the
   TF helper), and `SIGKILL`s the child's process group when the
   resident set plus swap of the whole group (a wrapper's children included; a
   descendant that leaves the group with `setsid` is not seen) passes the budget. Swap counts: the
   media server's worker was at 5.2 GiB resident and 3.9 GiB in swap, and a worker that is
   merely being swapped is still hurting the host. It is measured, not set as
   `RLIMIT_AS`/`RLIMIT_DATA`: TensorFlow reserves a great deal of address space it
   never touches, so an address-space limit either kills a healthy worker or is set
   so high it guards nothing. A transient systemd scope per worker would be tighter
   but needs a user manager or a delegated cgroup that the batch does not always
   have. The child also dies with `hypodj-mir` (`PR_SET_PDEATHSIG`).
   Why 3 GiB: the heavier child, the classic extractor, needs about 2.2 GiB for
   the longest track allowed (45 minutes) and a TF worker 1.1 to 1.7 GiB, with
   transient peaks (2.3 GiB seen) inside it; and it sits comfortably under the
   5 GiB `MemoryHigh` / 6 GiB `MemoryMax` the media server runs with `jobs = 1`. It is also what admission assumes
   per worker, so `jobs` x 3 GiB is roughly the most the batch can hold (the poll
   can overshoot by what a worker allocates in 200 ms, and more when the batch's
   own idle-priority poll is starved; `MemoryMax` is the hard stop behind it, and
   `features.memorySwapMax` bounds what a late poll can push to swap). Admission
   assumes the full budget per worker for either child.
3. *`--max-track-seconds` (default 2700; env `HYPODJ_MIR_MAX_TRACK_S`; module option
   `features.maxTrackSeconds`).* A track longer than this is refused before any
   child loads it and recorded as `too_long`: the length comes from the library
   listing or the store's sidecar, and failing that from what the classic extractor
   measured (then the heads are refused, the extractor having already run under the
   budget). Such tracks get no feature file; to analyse them raise this and
   `--worker-memory` together (about 0.8 MiB per second of audio for the classic
   extractor).
4. *The host floor.* While workers run, if the host's MemAvailable falls under
   1.5 GiB (half the admission reserve) the youngest running worker is killed, the
   one that has cost the least to lose, and no other for 5 s while the memory
   comes back. That kill is not recorded against the track: the next run may have
   the room.

**Failures are recorded, not retried every night.** A track killed over budget, refused as too long, or whose extractor
exits non-zero, leaves `<out>/<id>.fail` beside the feature files (not a `.json` name, so the daemon and `hypodj-mir pull`
never read it). It holds the song id, the source fingerprint, extractor version,
model set, a `reason` (`memory_budget`, `too_long` or `error`), the `limit` in
force, a time and a count. The next run holds the track back (and says how many it
held):

| reason | held back until |
|---|---|
| `memory_budget` | `--worker-memory` is raised above the recorded budget, or 30 days pass |
| `too_long` | `--max-track-seconds` is raised above the recorded cap |
| `error` | 20 hours after the last failure, doubling each time, up to 30 days |

Not recorded, so tried again next run: a worker killed by the host floor, one ended
by a signal this batch did not send (the kernel OOM killer, a service stop), a
failure to start the extractor, unparseable output, a full disk. An `error`
(non-zero exit) is written only when the run shows the install works (it wrote a
feature file, or the library is otherwise up to date and only a few tracks failed),
or when that file already has an `error` record, so a broken extractor or wheel
cannot blacklist the library in one night. A
record dated in the future (a wrong clock) never holds anything.

A changed file, extractor version or model set makes a record stale and the track
is tried again; a successful analysis deletes it; a finished library pass removes
records for songs the library no longer has. Delete a `.fail` file to retry now.
Songs whose id is not a plain file name (letters, digits, `-`, `_`) are skipped,
as the store itself refuses them.

**The segmented helper against the old one** (the dev workstation, 3 Dec 2026, two real
FLAC tracks of 233 s and 249 s, all six models): embedding cosine 0.99991 and
0.99966; voice, relaxed and danceable within 0.009 (probabilities); arousal and
valence within 0.015 (a 1 to 9 scale). Small, and the same on both tracks, so
`EXTRACTOR_VERSION` is not bumped and existing feature files stay valid; a
re-analysis would write marginally different numbers, not different meanings.

## On the music server (the whole library)

The mirror holds a fraction of the library and a laptop is a poor batch host
(battery, sleep, a session cgroup). So the batch runs where the music lives:

```
hypodj-mir --library /mnt/storage/Music --subsonic-url http://127.0.0.1:4533 \
           --subsonic-user U --password-file FILE --out DIR [--models ...]
```

It pages the library with search3 (empty query), building each song's store
fingerprint exactly as the mirror would (`subsonic::LibraryEntry`), so the
validity key, and every existing feature file, is unchanged. Each song's bytes are
found under the music dir: the reported `path` when it is a regular file of the
reported size, confined under the root (no absolute path, no `..`, no symlink
out). Navidrome reports the real path only to a player with "report real path"
on; otherwise `path` is a synthesized `artist/album/nn - title.suffix`, and the
file is the ONE file of the reported size and suffix under the root (among
several, the one with the reported basename, or the first when all hold the same
bytes, a duplicated album). Anything else is skipped and logged, never analysed:
a wrong-size file is mid-copy or another song. Measured on the media server
2026-11-29 (`scripts/mir-library-paths`): 2140 of 2140 songs resolve. After a
pass that FINISHED (complete, non-empty listing, no `--limit` truncation, every
job attempted) it deletes files for ids the library no longer has and then writes
`pass.complete` (`{"pass", "songs", "files"}`); a partial pass prunes nothing and
leaves the marker alone.

The module: `features.source.library = { musicDir; url; username; passwordFile; }`
(NixOS: static `hypodj-mir` user, `/var/lib/hypodj-mir/features`, password as a
systemd credential, loopback-only network, no AC condition, no daemon needed), and
`features.publish = { enable = true; caddyHost = "..."; }`, a `/hypodj-features/`
route on an existing Caddy vhost (`file_server browse`) that answers 403 to every
client outside the tailnet (100.64.0.0/10, fd7a:115c:a1e0::/48).

The laptop sets `features.pull.url = "https://HOST/hypodj-features/"` instead of
`features.enable` (the module refuses both: one writer per features dir). The
hourly `hypodj-features-pull` unit reads the JSON listing, fetches only files
whose size or mod_time changed (recorded in `.pull-index`), validates each as the
feature file it is named for before an atomic rename, and removes local files the
listing no longer names, but only when the listing carries `pass.complete` and
still holds at least the `files` that pass left. Before the server's first
finished pass (or with the dir mid-rewrite) the pull only adds and updates. Unreachable server: exit 0, nothing touched; the daemon
keeps serving what it has. A file stale against the laptop's copy of a song is
still caught by the daemon's own size/suffix check.

Migration from a laptop batch: copy its features dir to the server's once
(`rsync -a ~/.local/state/hypodj/features/ server:/var/lib/hypodj-mir/features/`,
then `chown -R hypodj-mir:hypodj-mir`); the server counts them fresh when the
fingerprints match and re-analyses otherwise.

## Models and licence

The model weights are MTG's, **CC BY-NC-SA 4.0** (https://essentia.upf.edu/models):
personal, non-commercial use only. hypodj never ships them. The flake output
`.#mir-models` fetches the six `.pb` files pinned by hash, only when built:

```
nix build .#mir-models   # re-fetch; result/ is the --models DIR
```

Essentia itself (the classic extractor and the wheel) is AGPL-3.0 and runs only
as a child process; nothing of it is linked into hypodj.

## Measured (the dev workstation, 2026-11-25, 7 mirror copies, 1762 s of audio)

| Run | child CPU / track | CPU real-time factor | wall (7 tracks) | peak child RSS |
|---|---|---|---|---|
| classic only, 2 workers | 9.3 s | 0.037 | 35 s | 296 MiB |
| classic + TF heads, 2 cores per worker | 23.9 s | 0.095 | 97 s (load ~5: worker 2 mostly yielded) | 1408 MiB (2.1 GB on one unpinned run; it is not a bound, see Memory) |

Extrapolated to the 422-track mirror: about 3 CPU-hours with the heads.

## Not yet

- No-vocals curation (`voice < 0.35`, design decision 5): the scalar is stored and
  shown, not yet a `CurateFilter`.
- Similar re-rank by the embedding (0ginfsh item 1), PullField voice/bpm axes,
  transition planner reading beats/key.
- `djc features` counts coverage over the mirror only, so library-wide files for
  unmirrored songs do not show in its number yet.
