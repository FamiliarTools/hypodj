# Test Navidrome: a local library for screenshots, journeys and CI

Screenshots, usability journeys and CI must never touch a real music server or
scrobble to one. `scripts/test-navidrome.sh` starts a throwaway Navidrome on
127.0.0.1 with a small Creative Commons library, and tears it down completely.

```
scripts/test-navidrome.sh run -- <command...>        # start, run, always tear down
envf=$(scripts/test-navidrome.sh start)              # background; prints the env file
scripts/test-navidrome.sh status                     # pid alive and ping ok
scripts/test-navidrome.sh api getAlbumList2 type=newest
scripts/test-navidrome.sh stop                       # kill it and delete everything
nix run .#test-navidrome -- run -- <command...>      # the same, tools pinned by the flake
```

Exit codes: 0 success; 1 a refusal or failure (port busy, download or digest
failure under `--library cc`, scan timeout, nothing running, a failed `api`
call); 2 usage (an unknown verb or argument, a missing value); `start` and `run`
exit 130 on SIGINT and 143 on SIGTERM, and otherwise `run` exits with the
command's own status, even when the command stopped the server itself. The
reason is on stderr, prefixed `test-navidrome:`.

A failed `start` cleans up after itself and signals only a Navidrome it
launched, never the caller: `scripts/test-navidrome-selftest.sh` checks that.

Navidrome comes from nixpkgs, so no container daemon is needed: the script is a
`nix-shell` script (channel nixpkgs, Navidrome 0.64.2 when written) and the flake
app pins it to the flake's nixpkgs (Navidrome 0.62.0). The settings below were
checked against both versions' `conf/configuration.go`.

## What it serves

By default (`--library auto`) the Creative Commons library: 11 tracks by three
artists on three releases, CC BY 3.0, from archive.org netlabels (about 72 MB):

| Artist | Album | Tracks |
|---|---|---|
| Nicolas Falcon | Nicolas Falcon (2011) | 7 |
| Alexandr Katar | Click EP (2008) | 3 |
| Growsound | Wet Highway (2010) | 1 |

Every file is pinned by URL and sha256 in `scripts/test-library/manifest.tsv`,
downloaded once into `~/.cache/hypodj-test-library` (outside the repo; override
with `HYPODJ_TEST_LIBRARY_CACHE`) and verified on every start. The audio is
copied untouched; only the tags are rewritten from the manifest, and each
release's artwork becomes its `cover.*`. `scripts/test-library/ATTRIBUTION` is
copied into the library as `ATTRIBUTION.txt`. No audio is committed to git.

When the download fails (no network, archive.org down, a digest mismatch), the
script serves the synthetic library instead and says so: 12 generated sine tones
over three artists ("Synthetic Sine Ensemble", "Synthetic Tone Collective",
"Synthetic Drone Unit") with gradient covers, made by ffmpeg in a second. Force
either with `--library cc` (fail rather than fall back) or `--library synthetic`
(never touch the network), or `TEST_NAVIDROME_LIBRARY`. The env file's
`TEST_NAVIDROME_LIBRARY` records which one was served.

Good search terms: `falcon`, `click`, `highway` (cc) or `synthetic`, `tone`
(synthetic).

## The env file

`start` prints its path; `run` exports it into the command's environment. Values
are single-quoted literals, so it can be sourced, or read with `grep`/`cut`:

| Variable | Meaning |
|---|---|
| `TEST_NAVIDROME_URL` | `http://127.0.0.1:<port>` |
| `TEST_NAVIDROME_USER` | `admin` |
| `TEST_NAVIDROME_PASSWORD_FILE` | 0600 file holding the generated password |
| `TEST_NAVIDROME_HYPODJ_SERVER` | 0600 TOML with the `[server]` block for a hypodj config |
| `TEST_NAVIDROME_LIBRARY` | `cc` or `synthetic` |
| `TEST_NAVIDROME_TRACKS` | tracks the scan saw |
| `TEST_NAVIDROME_DIR`, `TEST_NAVIDROME_PID`, `TEST_NAVIDROME_ENV` | for teardown |

The port is free and random unless `TEST_NAVIDROME_PORT` names one. The state
dir is made under `/tmp` (`TEST_NAVIDROME_TMPDIR` overrides; not `$TMPDIR`,
which nix-shell deletes on exit). `stop`,
`status` and `api` act on the last `start` (a pointer in `$XDG_RUNTIME_DIR`), or
on the env file given as an argument or in `TEST_NAVIDROME_ENV`. `run` never
writes the pointer, so an earlier `start` stays reachable through it. `stop`
deletes only a state dir that is the env file's own parent, named
`hypodj-test-navidrome.*`, with no `.` or `..` in its path; any other env file
is refused.

## A silent hypodj against it

Append your own sections to the server block; keep audio null, MPRIS off, the
store off and the port away from 6600:

```
# journey.sh, run as: scripts/test-navidrome.sh run -- ./journey.sh
t=$(mktemp -d); trap 'kill $pid; wait; rm -rf "$t"' EXIT
(umask 077 && cp "$TEST_NAVIDROME_HYPODJ_SERVER" "$t/config.toml")
printf '[mpd]\nbind = "127.0.0.1:6741"\n[mpris]\nenable = false\n[store]\nenable = false\n' >>"$t/config.toml"
env -i PATH="$PATH" HOME="$t" HYPODJ_AUDIO=null STATE_DIRECTORY="$t" hypodj "$t/config.toml" &
pid=$!; sleep 3
djc --port 6741 status                     # "nothing playing"
# queue the first album over MPD (lsinfo albums/all, then add "album/<id>")
djc --port 6741 play; djc --port 6741 queue; djc --port 6741 next
```

hypodj's own reports (now playing, scrobbles) reach only this Navidrome: the
proof run shows them in its `getNowPlaying`, and they vanish with it at `stop`.

## Uses

- **Screenshots.** `scripts/djgui-screens.sh` starts the test server itself, inside
  its own `/tmp` (`scripts/private-x.sh`), when `DJGUI_TEST_LIBRARY` is set:
  `DJGUI_TEST_LIBRARY=cc scripts/djgui-screens.sh <dj-gui> <hypodj>`. A
  `TEST_NAVIDROME_ENV` from an outer `run` is refused, since its files live in the
  host `/tmp` that the run does not see.
  The Deck, Albums and Find views then show real covers, titles and durations
  that anyone may publish with the attribution.
- **Usability journeys** (`usability/`): start once, point the journey's
  throwaway daemon at `TEST_NAVIDROME_HYPODJ_SERVER`, stop at the end.
- **CI**: `nix run .#test-navidrome -- run --library synthetic -- <test>` needs no
  network beyond the nix store and no secrets. Use `--library auto` where a
  download is allowed and the runner caches `~/.cache/hypodj-test-library`.

## Safety guarantees

- **Localhost only.** Navidrome binds `127.0.0.1` (`ND_ADDRESS`); nothing listens
  on another interface.
- **Nothing phones out.** `ND_ENABLEEXTERNALSERVICES=false` (Navidrome 0.62's
  master switch: Insights, Last.fm, Deezer, ListenBrainz, agents, the online login
  background) plus each of those switched off explicitly, and Gravatar, external
  M3U album art, sharing, plugins, jukebox and Prometheus off; artist and cover
  art come from local files only. Navidrome runs under `env -i`, so no token,
  proxy or API key from the caller's environment reaches it. The only outbound
  traffic is the script's own download of the pinned files from archive.org.
- **No scrobble reaches anyone.** hypodj's scrobbles go to this Navidrome, which
  has no Last.fm or ListenBrainz link and no way to forward them; they die with
  its database at `stop`.
- **Throwaway credentials.** The admin password is a random alphanumeric string
  (about 30 characters from 24 random bytes) generated at start, written to a
  0600 file and never printed or passed on a command line; it is deleted with
  everything else.
- **Nothing left behind.** Database, cache, music folder, logs and password live
  in one `mktemp -d` dir that `stop` (and `run`, always) deletes along with the
  pointer file. Only the download cache persists, by design; an interrupted
  download removes its own partial file.
