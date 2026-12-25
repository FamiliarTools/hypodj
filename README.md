# hypodj - The DJ Underneath

<img src="crates/hypodj-search/data/icons/hicolor/scalable/apps/hypodj.svg" alt="HypoDJ icon: an ember-lit record" width="96">

A single Rust daemon that speaks the **MPD text protocol** to clients (ncmpcpp,
mpc, its own tools) and is itself an **OpenSubsonic client + mpv audio player**.
It replaced a mopidy + mopidy-subidy Python stack in one process: MPD commands in,
OpenSubsonic REST (browse / search / star / scrobble) and mpv-streamed audio out.

The name is from the Roman **hypocaust** (*hypo-* "beneath" + *kaustos* "burnt") -
the furnace under the bath, tended out of sight. hypodj is the DJ underneath: it
does the real work below while your client lounges in the warm room.

```
MPD client ──MPD text/TCP──▶ hypodj daemon ──OpenSubsonic REST──▶ Navidrome
(ncmpcpp, djc, dj-gui)            │                               (or any
                                  ▼                                OpenSubsonic
                             libmpv audio                          server)
```

![HypoDJ (dj-gui), the Queue view under the Deck: a sixel cover of the playing album in the left rail with title, artist, album, position and the next song, a 32-song queue with the cursor on the marked playing row and every row labelled stream only in one aligned column, and the level meter along the bottom](Screenshots/dj-gui-queue.png)

*HypoDJ (`dj-gui`) on a wide terminal: the Deck rail on the left (real cover art over sixel, what is playing, what is next) and the Queue beside it.*

## Ethos

Driving music should be human-native and **natural-language-first**: say what you
want in plain words ("play something calmer", "fade out in 20 minutes") and the
server handles the complexity. Natural language is translated server-side into a
validated plan, announced with what it will do and when, and acted after a
short countdown unless someone says no - never a surprise. Playback is
**startle-safe**: pause, resume, and skip fade instead of cutting, and volume
moves like a physical fader, not a step function.

## Clients

### HypoDJ (`dj-gui`) - the flagship

A ratatui terminal jukebox, pure MPD/TCP (no libmpv), event-driven via the
daemon's idle-push socket with worker-thread IO so the UI never blocks on network.

- The Deck: a now-playing strip that nothing covers - cover, title, artist and
  album, the transport line with a physical volume fader, the next song with
  whether it is on disk, and every held timer or plan in words. At 110 columns and
  wider it becomes a rail on the left with a bigger cover. Info, help, the heard
  ledger, the journal and the row menu all open in the body below it,
  so what is playing stays in sight while you dig
- One body view at a time, switched with `Tab` / `Shift`+`Tab` or `1`-`6`: Queue /
  Albums / Artists / Lists / DJ / Find (`F1`-`F6` still work for this release). The view line
  steps down to first letters on a narrow terminal and always keeps the server word
- The cover is drawn only for the album it was fetched for: skip into an album whose
  cover has not arrived (or cannot, the server being gone) and the deck shows the
  album's neutral swatch, never the last album's cover
- Albums is a COVER GRID: each album a square cover (drawn in cells, so any
  terminal shows it) with its name and whether it is on disk under it. Arrows and
  `j`/`k` move in two dimensions, `l` opens, `Enter` plays. An album with no cover -
  or one whose cover has not arrived, or the server's stock placeholder - shows its
  own deterministic sigil, so the grid stays readable offline
- Find ranks its hits by precision first (an exact title or artist match always
  leads), then by what you play and star, from the server's own counters - see
  `docs/design/find-ranking.md`
- Vim-like navigation: `j`/`k`, `g`/`G`, scrolloff; `Shift`+`P` jumps the Queue
  cursor to the currently-playing song
- `r` starts an endless radio from the row under the cursor - a song, an album, an
  artist, anywhere including the search hits - and the queue keeps refilling itself
- `s` stars the row under the cursor; `Ctrl`+`s` marks what is ON AIR - which on a
  stream also keeps its audio (see the tape below). The reply is one sentence and
  it always says what happened, including why no audio was kept when none was
- `t` opens the read-back: your marks, oldest first, each with the segment it kept,
  how long it is, how honestly it was cut, and the directory it is in. `:heard keep
  <n>` pins one against the sweep
- `/` incremental search with `n`/`N` match cycling and matched-substring highlight
- `:` command line - verbs plus natural language, announced then acted: a
  countdown strip shows what will happen and when, `Esc` cancels, `Enter` goes now
- Physical-potentiometer volume knob: perceptual dB detents, off-click pause
- Queue markers on albums (fully / partially enqueued) and songs

![dj-gui DJ view: "play something calmer" announced by the rules as "play 5 calmer tracks NOW (enqueue + start playback)", with the announcement strip under the ask line counting down "in 4 s, at 20:59:19" and naming its keys, esc: no and enter: go now](Screenshots/dj-gui-dj.png)

*The DJ view: a plain-words ask is announced, and the strip counts down to the act. Esc says no, Enter goes now, and otherwise it acts at the deadline.*

![dj-gui Albums cover grid: albums as square cell-drawn covers with name and "stream only" under each, albums without a cover shown as their own sigil pattern, the Deck rail beside it](Screenshots/dj-gui-albums.png)

*Albums as a cover grid; an album with no cover gets its own deterministic sigil.*

![dj-gui Find view: the misspelled query "espranza" finds nothing exact, and three "did you mean?" rows offer the artist Esperanza Spalding (9 albums) and two albums with their track counts](Screenshots/dj-gui-find.png)

*Find falls back to fuzzy "did you mean?" hits when the server has no exact match.*

### `djg` (GNOME) and `djq` (Qt) - the desktop apps

The same HypoDJ over the same MPD/TCP client core (`hypodj-app`), no libmpv:
`djg` is GTK4 + libadwaita, `djq` is Qt 6 / QML. Playing / Albums / Artists / Search pages,
the ask-or-tell line for natural language, type-to-search, and offline rows greyed
and skipped when the server is unreachable.

![djg, the GNOME app, on the Playing page: a large cover, title, artist and album, previous / pause / next, a volume slider, an Up Next list marked stream only, the ask-or-tell entry and an Online status](Screenshots/djg-playing.png)

![djg Search page for "love": albums and songs in one list, each with its artist](Screenshots/djg-search.png)

![djq, the Qt app, on the Playing page: cover, title, artist and album, transport buttons, a volume slider, the Up Next list, the ask-or-tell entry and an Online status](Screenshots/djq-playing.png)

*`djg` (top two) and `djq` (bottom), each captured against its own silent test daemon.*

### `djc` - the CLI, and `dj` - the listening shell

Pure MPD/TCP, no libmpv. Bare `djc` prints a now-playing card; `djc next`,
`djc pause`, `djc vol 40` are quick verbs; anything else is natural language with
the same announce-then-act: `djc "play something calmer"` prints what will happen
and acts after a short countdown unless cancelled (`djc cancel`, `djc go`). `djc radio` starts
the endless radio from whatever is playing (`djc radio random` from cold, `djc radio
off` to stop). `djc mark` is the press; `djc heard` reads the ledger back with each
marked row's tape segment beside it, and `djc heard keep <n>` / `djc heard drop <n>`
pin and release one.

`dj` is the one name to type: on an interactive terminal with no arguments it
opens HypoDJ (`dj-gui`); given arguments, or run from a script or pipe, it is
exactly `djc`. (In 0.3.0 only, `dj <args>` also prints a one-line notice that the
CLI moved to `djc`.)

### GNOME Activities search (`dj-search-provider`)

An `org.gnome.Shell.SearchProvider2` D-Bus service. Type `next song`, `pause`,
`louder`, `vol 30` or an artist/album name into Activities: transport rows run on
the spot, a library hit is enqueued and played (an artist starts its radio), and
`dj <anything>` offers "Ask the DJ", which opens `djc <phrase>` in a terminal so
the plan is announced there with its countdown before it acts. Enable it with
`services.hypodj.searchProvider.enable = true;` (it is started by D-Bus on the
first search and exits when idle; `HYPODJ_TERMINAL` picks the terminal).

Any stock MPD client (ncmpcpp, mpc) also works unchanged against the daemon.

## What the daemon does

| Area | What |
| --- | --- |
| MPD server | Hand-rolled TCP server: full ncmpcpp command surface, `idle` push, binary `albumart`/`readpicture`, `sticker` ratings, `find`/`search`, playlists |
| Library | OpenSubsonic browse/search3, smart album lists, genres, first-class favorites (songs / albums / artists), scrobbling, TTL+LRU listing cache |
| Playback | libmpv actor; startle-safe fades on pause/resume/skip; graduated + humanized absolute volume; sleep / wind-down / wake; smooth restart |
| Endless radio | `radio` starts a never-ending radio from a thing (`radio`, `radio random`, `radio song/<id>`, `radio album/<id>`, `radio artist/<id>`): it plays what you pointed at - bare `radio` picks the deck up where it stands (resumes a paused one, starts a stopped one, never restarts what is already playing) - prefetches one batch of similar library tracks behind it, and hands the end-of-queue edge to the continuation walk, which re-seeds from what just played and so keeps moving through your own library. `radio on` arms the walk without touching the queue; `radio off` disarms and restores the configured continuation mode |
| Keeping what you heard | `mark` names the moment, stars it when you own it, writes one ledger row - and KEEPS THE SOUND. mpv is already holding the whole past of the stream in RAM, so a press dumps the last few minutes to `~/.local/state/hypodj/tape/` in about 6 ms with zero network. Read it back with `djc heard`; pin one with `heard keep <n>` |
| Intent | Deterministic capability core + typed Plan IR; the NL front-end (rules-first, optional local model) only ever emits a validated plan |
| Desktop | MPRIS, so GNOME media controls work |

### The tape, and what a filename is allowed to claim

There is no separate capture verb. One press does everything, because a two-key
choice in the moment is exactly the cleverness that goes wrong.

A press dumps a generous window FIRST and reasons afterwards, on a local file -
the RAM cache is destroyed by every skip and station change, and it was measured
returning `"error":"success"` while writing a zero-byte file. So the dump is
proved by evidence at two layers (bytes on disk, then an `ffprobe` duration) and
only a file that clears both ever gets a name.

Two filename shapes, and the shape IS the claim:

- `20260805-2317-nts-2-w312s` - on this station, around this minute, 312 seconds
  that certainly contain what you heard and also contain other things. No artist,
  no title, ever - not while an ICY line is standing, not after a recognition
  names it. A Shazam offset narrows a search; it never authorises a cut, so it
  never earns a name.
- A track-shaped name is earned only by a position-stamped ICY start edge, and it
  is currently GATED OFF pending one measurement (does the ICY flip land at the
  playhead or at the read position?). Until that is measured the cut still trims -
  the file really is narrower - but the name stays a window.

If the press starred a copy you already own, the rip is deleted: you have the
studio master, and a radio rip of it is a worse copy with worse provenance. So the
tape fills up with exactly the case nothing else can solve.

The tape is a ROLLING CACHE, not an archive. `[tape].max_bytes` (2 GiB by default,
about ten weeks of five-presses-an-evening) evicts oldest-first, skipping anything
you flagged `heard keep`. A ledger row outliving its audio is designed for, and
says so when you read it back.

```toml
[tape]
enable = true         # substrate; the safety bound is max_bytes, not this
# dir = "..."         # defaults to <state_dir>/tape, a SIBLING of store/ and heard/
max_bytes = 2147483648
back_secs = 300       # how much past a press asks for
max_secs = 1200       # hard span cap per dump
```

### Naming a raw stream

A raw internet-radio stream often arrives with no name and no art. hypodj resolves
one off the playback path, merging tiers field by field (a higher tier wins, a
lower one only fills a gap): your own `[[stream]]` entries, then NTS (live channel
or mixtape catalogue), then the name of the matching Navidrome saved station, then
that station's homepage `/favicon.ico`. ICY `icy-name` sits below all of them. The
NTS and favicon tiers ask third parties, so they run only with
`djc egress enable station-identity`; your `[[stream]]` entries and your saved
stations always apply.

```toml
[[stream]]
url = "https://radio.example/live"   # exact, else longest prefix at a path boundary
name = "My Radio"
logo = "/srv/logos/my-radio.png"     # absolute png/jpg/webp/gif, or an https url

[[stream]]
host = "stream.other.example"        # any url on this host
name = "Other"
```

A local `logo` is the only file the cover path ever reads, and only while a
`[[stream]]` entry declares it (2 MiB cap). Honest gaps are listed in
`crates/hypodj-core/src/station_identity.rs`.

## Install without Nix

macOS (tarball, Homebrew, `HypoDJ.app`), Arch and Omarchy (AUR) and other Linux
(tarball), with checksums, updates and uninstall for each:
[packaging/INSTALL.md](packaging/INSTALL.md). Nothing is published to a store
yet, and the macOS builds are not notarised yet; that file says so per channel.

## First run: connect your music server

HypoDJ needs one thing from you: the address of your OpenSubsonic server
(Navidrome, Gonic, Airsonic...) and a login on it. Every HypoDJ surface asks for it
the same way, through one shared core (`crates/hypodj-setup`): it tests the server,
shows what it will write, and writes nothing until you say yes. The file, the
stored password and every refusal are the same whichever surface you used.

- `dj` / `dj-gui`: with no daemon answering and no config yet, HypoDJ opens on a
  first-run pane (server, user, password, where to keep it). After the yes it
  waits for the daemon and opens the jukebox when it answers; Esc skips setup
  and opens the jukebox anyway. "No config yet" means none anywhere the daemon
  could read one: the default path, `./hypodj.toml`, the Nix module's
  `$XDG_RUNTIME_DIR/hypodj/config.toml`, and the path named by any installed
  hypodj user unit or launchd agent. When that cannot be told (a unit that takes
  its path from a variable, a drop-in, a system unit), it is not a first run, so a
  stopped or restarting daemon never turns into a setup screen.
- `djc setup`: asks on the terminal for whatever flags you did not give.

For a script or an AI agent, flags alone, never a prompt:

```
printf '%s\n' "$PW" | djc setup --url https://music.example.com --user alice --password-stdin
printf '%s\n' "$PW" | djc setup --url https://music.example.com --user alice --password-stdin --yes
djc setup --check          # test the connection of the config on disk
```

Without `--yes` it prints the plan (the file, the secret store, what the server
answered) and changes nothing; with `--yes` it applies it. `--password-env VAR`
reads the password from the environment instead; it is never accepted as an
argument. `--json` prints one object with `"schema": "hypodj.setup.v1"`, and the
exit code says what went wrong: 0 ok, 2 usage or invalid input, 3 a config already
exists (`--replace` overwrites it), 4 secret store, 5 write failed, 6 no config,
7 password unresolved, 8 local failure (this machine cannot start the HTTP
client), 10 unreachable, 11 TLS, 12 wrong username or password,
13 not a Subsonic server, 14 server too old, 15 token sign-in unsupported, 16 other
server error. A server that is down blocks `--yes` (exit 10) unless you add
`--offline`: the config is written with the sign-in untested (the daemon starts
without its server and connects when it is back), and `djc setup --check` tests it
later. A server that answers and refuses still stops setup. `--replace` onto
another server or user leaves the old keyring entry (another config may sign in
with it) and names it, with the command that removes it.

Setup writes `~/.config/hypodj/config.toml` (on Linux `$XDG_CONFIG_HOME/hypodj/config.toml`
when set; macOS always uses `~/.config`, like the launchd agent), mode 0600, the path the packaged service reads. The password goes into
the OS keyring (Secret Service on Linux, the Keychain on macOS) under service
`hypodj`, account `<username>@<server url>`, and the config says
`password_source = "keyring"`. With no keyring reachable (a headless box) it goes
into a 0600 file next to the config, named after it (`config.password`), instead,
and setup says so; it never overwrites a file there that it did not write. A plain
`password = "..."` keeps working unchanged. See `config.toml.example`. Then start
the daemon: the first time, `djc service install --yes` installs and starts it as
your user service (systemd on Linux, launchd on macOS); a daemon that already runs
reads the new config after `systemctl --user restart hypodj.service` (Linux) or
`launchctl kickstart -k gui/$(id -u)/tech.familiartools.HypoDJ` (macOS); or run
`hypodj` by hand.

### HTTPS and certificates

An `https://` server is authenticated on every path: the library calls and
every audio stream check the server's certificate against the system's trusted
certificates, and a certificate that does not check out is refused. There is no
setting that turns the check off. It matters because a stream address carries
your sign-in token, so an unchecked stream would hand it to anyone between you
and the server. A station or stream address over `https://` is checked the
same way, so one whose certificate is broken will not play until its owner
mends it.

On Linux the streams trust a single bundle file: the one `SSL_CERT_FILE` names,
else the distribution's own (for example `/etc/ssl/certs/ca-certificates.crt` or
`/etc/pki/tls/certs/ca-bundle.crt`). They never read `SSL_CERT_DIR` or hashed
certificate directories. The library calls can trust more: they also read
`SSL_CERT_DIR`, and with neither variable set the distribution's certificate
directories too. So an authority found only in a directory is trusted for the
library calls and refused for the streams: put it in the bundle file. On macOS
the app and the tarballs use the system keychain for both; a Homebrew install
uses whatever trust Homebrew's FFmpeg was built with for the streams.

A server whose certificate comes from your own certificate authority (a
self-signed Navidrome on your home network) needs that authority trusted by the
system: on NixOS add it to `security.pki.certificateFiles`, on other Linux
distributions install it with `update-ca-certificates` or `update-ca-trust`, on
macOS add it to the System keychain as trusted. To trust it for HypoDJ alone,
point `SSL_CERT_FILE` in the daemon's environment at a PEM bundle that holds the
system's certificates as well as yours: the file replaces the system bundle
rather than adding to it, so a bundle with only your authority in it would stop
public `https://` stations playing.

## What leaves your machine

Nothing, except to your own servers, until you turn something on. Your music
server is the product, so it is never switched off here, and neither is the NAS
trash door, which runs `ssh` to the host you set in `[acquire.door]` only when you
remove or restore a song (`djc egress` says whether the running daemon has one
configured); a stream you add, a URL you paste or a link you open goes only where
you sent it. Everything that would go to a
third party is **off by default**, one switch each, and every surface shows what
would leave, to whom and when before it turns anything on:

| id | what it does | where it goes | what is sent |
|---|---|---|---|
| `listenbrainz` | similar picks when your library has none | labs.api.listenbrainz.org | MusicBrainz ids of the seed song and artist |
| `identify` | names what a stream plays (on an ask, and every 5 minutes on a stream with no title) | Shazam, through `songrec` | an audio fingerprint of 12 seconds |
| `claude` | the Claude Code planner, for plain words the built-in rules do not know | Anthropic, through the `claude` command | your words and up to 20 matching library names. Optional. It uses your own unmodified Claude Code install and your own account, billed by Anthropic under its terms (https://code.claude.com/docs/en/legal-and-compliance); an API key is the recommended route. HypoDJ is not affiliated with Anthropic. |
| `stations` | `stations suggest` | Radio Browser, NTS, MusicBrainz, the suggested stations | genre words, an artist name |
| `station-identity` | names and pictures for a radio stream | NTS, the saved station's homepage | which NTS channel plays |

```
djc egress                         # every path, on or off, and why
djc egress --json                  # the same, schema hypodj.egress.v1
djc egress enable identify         # shows what leaves; changes nothing (exit 3)
djc egress enable identify --yes   # turns it on
djc egress disable identify        # off again (no --yes needed)
```

In `dj-gui` press `E` (or type `:egress`); `djg` and `djq` have the same page in
their menu. The DJ View asks for `claude` at the moment a plain-words ask would
need it, and never before: `y` turns it on (after the echo), `n` or `Esc` keeps it
off for good, and any other key leaves the question open, so nothing is saved,
Claude stays off, and the next launch asks again (within one run it asks only
once). The choices live in `egress.toml` next to
`config.toml` (or in `$HYPODJ_EGRESS_DIR`), written by every surface, read by the
daemon at every call, so a switch applies at once. An older explicit opt-in
(`HYPODJ_SIMILAR_ON=listenbrainz`, `[recognize] auto = true`) is honoured and
shown as "on (from environment)" or "on (from config)". There are no update
checks, no telemetry and no crash reports. The full inventory, with every path
and how each fails when off, is `docs/design/egress.md`.

## Install and run (Nix)

```
nix run github:FamiliarTools/hypodj#dj       # the listening shell (default app)
nix run github:FamiliarTools/hypodj#djc      # the CLI
nix run github:FamiliarTools/hypodj#dj-gui   # HypoDJ, the TUI
```

The flake ships `packages.hypodj` (the daemon, libmpv wrapped),
`packages.hypodj-clients` (`djc`, `dj`, `dj-gui`, `dj-mcp`, `dj-search-provider`), and one shared `services.hypodj`
module for both NixOS and Home-Manager:

```nix
{
  inputs.hypodj.url = "github:FamiliarTools/hypodj";

  imports = [ hypodj.nixosModules.default ];   # or homeManagerModules.default

  services.hypodj = {
    enable = true;
    server.url = "https://navidrome.example.com";
    server.username = "you";
    server.passwordFile = config.sops.secrets."hypodj/password".path;
  };
}
```

The password is read at service start into a `0600` runtime config - never the
Nix store (`passwordCommand` is the alternative to `passwordFile`). The service
runs headless (`audio = "null"`) by default; set `audio = "device"` when hypodj
should own the speakers. Then point any client at `mpd.bind`
(default `127.0.0.1:6600`, the standard MPD port, so a bare `ncmpcpp` or `mpc`
finds it).

The natural-language front-end is rules-only in both packages. A daemon built
with the `hypodj-nl` feature `llm-llama` also asks a local model, only for what
the rules do not understand, when `HYPODJ_NL_MODEL` names a GGUF file. The
default model is Qwen2.5-1.5B-Instruct Q4_K_M (Apache-2.0, ~1.1 GB, ~2 GB
resident): `nix build .#nl-model` fetches it, pinned by hash. Every model plan is
refused unless its words and numbers appear in the request, and is echoed before
it arms, like any other.

### Run the daemon as a user service, without Nix

On Arch/Omarchy, macOS or any install without the Nix module, `djc` writes and
manages the per-user service itself: a systemd user unit on Linux
(`~/.config/systemd/user/hypodj.service`), a launchd agent on macOS
(`~/Library/LaunchAgents/tech.familiartools.HypoDJ.plist`, the same label the
packaged installer uses, logging to `~/Library/Logs/hypodj.log`, with its state
in `~/Library/Application Support/hypodj`). It plays through the real audio device
(`HYPODJ_AUDIO=device`), restarts on failure, and reads
`$XDG_CONFIG_HOME/hypodj/config.toml` (Linux) or `~/.config/hypodj/config.toml`
(macOS), so write that first.

```
djc service install          # shows what it would write and run; changes nothing
djc service install --yes    # does it: writes the file, enables and starts it
djc service status           # installed, whose file, enabled, running, pid, port
djc service uninstall --yes  # stops, disables and removes it
```

`--no-start` enables without starting, `--daemon <path>` names the `hypodj`
binary (default: the one next to `djc`, else `PATH`), and `--json` prints one
object with `"schema": "hypodj.service.v1"` (every key always present; the
field list is documented in `crates/hypodj-cli/src/service.rs`). Exit codes: 0
ok, 1 io error, 2 usage, 3 refused (the file is not djc's), 4 unsupported
platform, 5 the service manager failed, 6 daemon binary not found.

djc only ever replaces or removes a file it wrote (it carries a
`djc-service-marker` line). A unit it did not write, such as the one the Nix
module installs or one a package ships, is refused with exit 3 and left alone.

On Nix, the NixOS / Home-Manager module above remains the way. The canonical
unit and plist templates live in `service/`.

### Where "songs like this" comes from, and what leaves the machine

Radio, autofill and the continuation walk look for similar songs down one
ladder, stopping at the first rung that answers: your Navidrome server's own
similar list, then the local audio-embedding lookup (measured features, fully
offline), then ListenBrainz, then the seed's genre, then random songs from your
library. Only the ListenBrainz rung talks to anyone else, so **it is off by
default**. Nothing about what is playing leaves your machine unless you switch it
on:

- `djc egress enable listenbrainz --yes` turns the ListenBrainz rung on (see
  "What leaves your machine"). The older switch still works:
  `HYPODJ_SIMILAR_ON=listenbrainz` in the daemon environment, or with the Nix
  module `services.hypodj.similar.listenbrainz = true;` (default `false`), which
  sets that variable for you.
- When it is on, it is asked only after the Navidrome list and the embedding
  lookup both came up empty. It sends the MusicBrainz ids of the playing
  recording and its artist (no account, no email, no listening history) to
  `labs.api.listenbrainz.org` over HTTPS, redirects are not followed, and each
  answer is cached for a week under the state directory.
- `HYPODJ_SIMILAR_OFF=navidrome,embedding,listenbrainz` switches rungs off, and
  wins over `HYPODJ_SIMILAR_ON` and the egress switch. The daemon logs which
  third-party paths are on when it starts.

## Layout

| Crate | What |
| --- | --- |
| `crates/hypodj-core` | The library: config, model, subsonic, player, MPD handler, plan/executor, fade, MPRIS |
| `crates/hypodj-daemon` | `hypodj` daemon binary + `probe`/`play_probe` live provers |
| `crates/hypodj-nl` | Natural language to validated Plan IR (rules + optional local model) |
| `crates/hypodj-client` | Shared client lib (MPD connection, `nl` handshake, routing) |
| `crates/hypodj-cli` | `djc` (the CLI) and `dj` (the listening shell) |
| `crates/hypodj-tui` | `dj-gui` (product name HypoDJ) |
| `crates/hypodj-search` | `dj-search-provider`, the GNOME Shell search provider |
| `crates/hypodj-setup` | First-run onboarding: validate, test the server, plan, store the password, write the config (shared by every front and the daemon) |

Building, testing, and deploying are covered in [CLAUDE.md](CLAUDE.md); cutting a
tagged release is [docs/releasing.md](docs/releasing.md).

## License

hypodj is licensed under the [Functional Source License, Version 1.1, MIT Future
License](LICENSE.md) (FSL-1.1-MIT): use, modify and redistribute it for anything
except a competing commercial product or service, and each release becomes plain
MIT two years after it is published.

For a commercial license, support, or a use the FSL does not cover, get in touch
through [Familiar Tools](https://github.com/FamiliarTools) - an issue on this
repository reaches me.
