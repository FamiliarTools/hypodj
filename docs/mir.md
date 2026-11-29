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
loadavg, MemAvailable minus a 3 GiB reserve over the measured per-worker peak),
`--jobs` is only the ceiling. It runs at nice 19 and defers on battery unless
`--allow-battery`.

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
`CPUQuota=200%` (two cores), `MemoryHigh=3G` / `MemoryMax=4G`, only on AC
(`ConditionACPower=true`), and `hypodj-mir` still admits each worker by measured
headroom inside those bounds. `models = false` is the classic extractor only.
On NixOS it runs as the daemon's dynamic user with no network. Watch a run with
`journalctl --user -u hypodj-mir` (Home-Manager).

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
a wrong-size file is mid-copy or another song. Measured on canned-ideapad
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

## Measured (bubble-gum, 2026-11-25, 7 mirror copies, 1762 s of audio)

| Run | child CPU / track | CPU real-time factor | wall (7 tracks) | peak child RSS |
|---|---|---|---|---|
| classic only, 2 workers | 9.3 s | 0.037 | 35 s | 296 MiB |
| classic + TF heads, 2 cores per worker | 23.9 s | 0.095 | 97 s (load ~5: worker 2 mostly yielded) | 1408 MiB (2.1 GB on one unpinned run) |

Extrapolated to the 422-track mirror: about 3 CPU-hours with the heads.

## Not yet

- No-vocals curation (`voice < 0.35`, design decision 5): the scalar is stored and
  shown, not yet a `CurateFilter`.
- Similar re-rank by the embedding (0ginfsh item 1), PullField voice/bpm axes,
  transition planner reading beats/key.
- `djc features` counts coverage over the mirror only, so library-wide files for
  unmirrored songs do not show in its number yet.
