# What leaves your machine (egress)

HypoDJ is local-first. Nothing leaves the machine without an explicit, echoed
opt-in, except traffic to your own servers: your music server, which is the
product itself, and, when you configure it, your NAS's trash door.

This document is the inventory every outbound path is checked against. A new
outbound path is added here, to the catalogue in
`crates/hypodj-setup/src/egress.rs`, and behind the gate, in the same change. The
guard test `crates/hypodj-setup/tests/egress_guard.rs` enforces it as far as a
source scan can (see "What the guard enforces" below), and the live proof
`scripts/egress-live-proof` backs it where a scan cannot see.

## Classes

- **your-server**: a machine of yours that you configured. The OpenSubsonic server
  (`[server] url`) is the product: browsing, searching, streaming, cover art,
  stars, scrobbles, saved stations and offline downloads all go there. The NAS
  trash door (`[acquire.door]`) moves a removed or restored song on the machine
  that holds your library. Listed, never gated.
- **user-directed**: you typed or clicked the destination yourself (a radio stream
  you added, a URL you pasted, a link you opened). Listed, not gated.
- **third-party**: HypoDJ chooses the destination on your behalf (a recognition
  service, a planner, a catalogue). Off until you turn it on, one switch per path.
- **local**: loopback, Unix sockets, D-Bus and local tools. Not egress; listed so
  the inventory is complete.

## Inventory

| id | class | what triggers it | destination (owner) | what leaves | default before | default now | where you enable it | when off |
|---|---|---|---|---|---|---|---|---|
| `listenbrainz` | third-party | the similar ladder (radio, "more like this") when Navidrome and the local embeddings found nothing | `labs.api.listenbrainz.org` (MetaBrainz Foundation) | the MusicBrainz ids of the seed song and its artist, and your IP address. Those ids are the recording id and the artist id | off (`HYPODJ_SIMILAR_ON=listenbrainz` opted in) | off; `HYPODJ_SIMILAR_ON=listenbrainz` still honoured as "on (from environment)", `HYPODJ_SIMILAR_OFF=listenbrainz` still forces off | `djc egress enable listenbrainz`, dj-gui `E` page, djg/djq "What leaves this machine" page | the rung is skipped, the ladder falls to genre/random; no connection |
| `identify` | third-party | `identify`, `mark` on a stream, and auto-identify on a stream with no title (every 300 s by default) | `amp.shazam.com` (Apple, through the `songrec` tool); recognised cover from `*.mzstatic.com` (Apple) | an audio fingerprint of 12 seconds of the playing stream, a random request id, the time and a time zone, and your IP address; after a match, a request for the cover image (the request id, time and time zone are songrec's request fields) | auto ON (`[recognize] auto` defaulted true) | off; an explicit `[recognize] auto = true` is honoured as "on (from config)" | `djc egress enable identify`, panes as above | `identify` ACKs with the refusal sentence; auto-identify does not capture or spawn songrec |
| `claude` | third-party | a plain-words ask the built-in rules do not understand (djc, dj-gui DJ View), or `--nl-translator claude` | Anthropic, through the local `claude` CLI and its own login. Optional. It uses your own unmodified Claude Code install and your own account, billed by Anthropic under its terms (https://code.claude.com/docs/en/legal-and-compliance); an API key is the recommended route. HypoDJ is not affiliated with Anthropic. | your words, the queue length, whether something is playing, up to 20 matching artist, album and track names from your library, your genre list, and whatever the claude command sends under your Anthropic login for that request (usage data and error reports are switched off for it) | on whenever `claude` was on PATH | off | `djc egress enable claude`, dj-gui (asked once, in the DJ View, at the moment it would be needed), panes as above | the daemon's own rules answer; a miss prints the refusal sentence; `claude` is never spawned for a plan |
| `stations` | third-party | `stations suggest [lane]` | `all.api.radio-browser.info` (Radio Browser community), `www.nts.live` (NTS Radio), `musicbrainz.org` (MetaBrainz Foundation), and a header-only probe of each candidate stream host | the genre words of the lane, an artist name for the genre lookup, and your IP address. The genre words are the lane's tags, and the artist name goes to MusicBrainz | on | off | `djc egress enable stations`, panes as above | `stations suggest` ACKs with the refusal sentence; no connection |
| `station-identity` | third-party | a raw stream starts playing and no `[[stream]]` entry names it fully | `www.nts.live` (NTS Radio) for NTS streams; the saved station's own homepage host for its favicon | which NTS channel or mixtape is playing, the station homepage you saved, and your IP address | on | off | `djc egress enable station-identity`, panes as above | the station keeps its `[[stream]]` or saved name and no picture; no connection |
| `server` | your-server | everything the music library does: browse, search, play, cover art, star, scrobble, saved stations, the offline store, `djc setup`'s connection test | your `[server] url` (you) | your username, a salted token, and requests for your own library | on | on, never gated | `djc setup` | not applicable |
| `trash-door` | your-server | `remove` a song from your library, or `restore` one from its trash, and only when `[acquire.door]` sets both `ssh` and `key` | the host you set in `[acquire.door] ssh` (you), reached with `ssh -i <key> ... <ssh> music-trash-door` | one JSON line with the remove or restore request, the song's path in your library, its id, title and artist, whether it is starred, who asked and when, and the date of its trash folder, over ssh with the key you configured | on when configured | on when configured, not gated; the row says `configured` or `not configured` (the daemon's view) | you write `[acquire.door]` | without `[acquire.door]`, `remove` answers that the door is not configured and nothing is moved or sent |
| `streams` | user-directed | playing a radio stream URL you added or chose from a suggestion | that stream's host (the station) | an ordinary stream request and your IP address. If `yt-dlp` is installed, mpv may ask it to resolve a URL it cannot open, which contacts that same site | on | on, not gated | you add the station | not applicable |
| `pasted-url` | user-directed | a URL you paste into a sentence ("play this radio https://...") | the host you pasted, the hosts it redirects to (at most 3 hops, global addresses only), and for BBC Sounds pages the BBC networks API | an ordinary page or stream request and your IP address | on | on, not gated | you paste it | not applicable |
| `stream-logo` | user-directed | a `[[stream]]` entry with `logo = "https://..."` in your config | the host you wrote | an image request and your IP address | on | on, not gated | you write it | not applicable |
| `mir-pull` | user-directed | `hypodj-mir --from <url>`, run by hand | the listing host you named | a listing request, file downloads and your IP address | on | on, not gated | you run it | not applicable |
| `links` | user-directed | you choose a support or feedback link | your browser or mail client opens it (`xdg-open`, `mailto:`); HypoDJ itself sends nothing | nothing from HypoDJ; your browser or mail client sends what you choose | on | on, not gated | you click it | not applicable |
| (local) | local | MPD socket `127.0.0.1:6600`, the visualiser socket, the cover side channel, the local GPU daemon Unix socket, the in-process llama model, MPRIS on your session bus, `ffmpeg`/`ffprobe`/`pw-record`, the GNOME search provider's terminal launch, build-time `git` | this machine | nothing leaves | not applicable | not applicable | not applicable | not applicable |

### Local model backends

`hypodj-nl`'s `llm-llama` backend runs a GGUF file in process (`HYPODJ_NL_MODEL` is
a file path, never a URL). `llm-gpud` talks to the local GPU daemon over a Unix socket
(`HYPODJ_GPU_SOCKET` or `$XDG_RUNTIME_DIR`); a Unix socket cannot reach another
host. The DJ voice's spoken lines (`voice say text`, `crates/hypodj-core/src/tts.rs`)
are rendered by the same local GPU daemon over the same kind of Unix socket
(`[voice].gpud_socket`, else the same variables). `HYPODJ_NL_TRANSLATOR` only pins which of the local paths (or `claude`) a
client prefers. All three are local.

### The Claude Code feature stays compiled

`hypodj-cli` and `hypodj-tui` keep `default = ["cc"]`. Cargo unifies features
across a workspace build, so a "sold build" profile that drops `cc` is fragile: one
crate turning it back on silently restores it. The guarantee is therefore at
runtime, at the one function that spawns `claude` for a plan
(`hypodj_nl::cc::run_claude`), which refuses unless `claude` is turned on. The
`claude --version` presence probe stays ungated: it runs a local binary and sends
nothing.

What the person is told wherever `claude` is offered (the consent echo in djc
and the dj-gui DJ View, and the `terms` field of `egress --json`), the licence
decision of 17 Dec 2026 (`packaging/README.md`, "Claude Code"):

> Optional. It uses your own unmodified Claude Code install and your own account, billed by Anthropic under its terms (https://code.claude.com/docs/en/legal-and-compliance); an API key is the recommended route. HypoDJ is not affiliated with Anthropic.

djg and djq never call Claude Code: their asks go to the daemon's `nl`, which is
the local rules (and a local model where built in). They still show and switch
every path, through the same core.

### Searched for and not found

The tree was searched (`reqwest`, `Client::builder`, `Client::new`, `TcpStream`,
`UdpSocket`, `Command::new`, every `http://` and `https://` literal, every
`build.rs`, and the dependency list) for update checks, telemetry, crash
reporting, analytics and licence calls. There are none:

- no crate depends on an update, telemetry, crash or analytics library
  (`sentry`, `self_update`, `opentelemetry`, `posthog` and the like are absent from
  `Cargo.lock`);
- the support and feedback flow (`hypodj-client/src/support.rs`, `feedback.rs`)
  only hands a URL or a `mailto:` draft to your own browser or mail client, after
  you choose it;
- `build.rs` files run `git` for the version string and the Qt/cxx code
  generators; none open a network connection.

## What the guard enforces

`crates/hypodj-setup/tests/egress_guard.rs` reads the CODE of every `.rs` file
under `crates/*/src`, `crates/*/tests`, `crates/*/benches` and
`crates/*/examples`, and every `crates/*/build.rs` (comments and the contents of
string and char literals are
masked out, so a doc comment neither counts nor hides anything) and every
`Cargo.toml` and `Cargo.lock`. Each finding must be in its allow-list with the
file, the exact count, a catalogue id or `local` / `test`, and a one-line reason;
a third-party entry must also call its gate. A new site, or one more in a listed
file, fails the test until it is reviewed. Names are resolved within one file,
through its `use` statements (plain, renamed, grouped, glob `::*`, and a crate
rename `use reqwest as rq;`) and its `type Name = path;` aliases, chains
included. It finds:

- every process spawn, `Command::new(..)` from `std::process` or
  `tokio::process`, written as `Command::new`, `process::Command::new`,
  `std::process::Command::new`, or through a renamed, grouped or glob import
  (`use std::process::Command as Proc;`) or a `type` alias, whose program is not
  a literal on the guard's
  local-tool list: a program held in a variable or read from config or the
  environment (the trash door's `argv[0]`, `[mpris] raise_command`,
  `HYPODJ_TERMINAL`), a shell (`sh -c`), a networked tool (`claude`, `songrec`,
  `ssh`, `xdg-open`, ...), or any literal it does not know;
- every reqwest client construction (`Client::new`, `Client::builder`,
  `Client::default`, `ClientBuilder::new`, `reqwest::get`) written as a full path
  or reached through an import or alias in the same file (`use reqwest::Client;`,
  `use reqwest::blocking::Client;`, `use reqwest::{self, Client as Http};`, `use
  reqwest as rq;`, `use reqwest::blocking;`, `use reqwest::*;`, `use
  reqwest::blocking::*;`, `type Http = reqwest::Client;`);
- every code reference to another network client crate (`ureq`, `hyper`,
  `hyper-util`, `isahc`, `surf`, `attohttpc`, `curl`, `tungstenite` and its
  async forms, `h2`, `h3`, `quinn`, `tonic`, `socket2`, the DNS resolvers,
  `libp2p`, `lettre`, `ssh2`, `russh`, `hf-hub`, `opensubsonic`) or to a crate
  that opens sockets itself as a server, database, message-queue or FTP client
  (`tiny_http`, `rouille`, `axum`, `warp`, `actix-web`, `redis`, `postgres`,
  `tokio-postgres`, `mysql`, `rumqttc`, `async-nats`, `suppaftp`); one list in
  the test;
- every socket and name lookup: `TcpStream::connect` and `connect_timeout`,
  `TcpListener::bind`, `UdpSocket`, `TcpSocket`, anything from `tokio::net`
  (also through imports), `lookup_host`, `to_socket_addrs`, and raw `libc`
  sockets and exec;
- every `Cargo.toml` (workspace and members, every dependency section, renamed
  with `package =` or not) that depends on a crate from that list, and the set of
  workspace crates that reach one through `Cargo.lock`, directly or through
  another dependency: a new crate or a new dependency edge fails until its reason
  is written down.

Every site found today is classified in the test. None reaches a third party
without its gate; the ones that are not your server, a place you chose, or a
gated path are `local` (loopback sockets, local tools, your own configured
commands) or `test` (loopback fakes).

What a source scan CANNOT see, and so the guard does not claim:

- anything outside those Rust files: the shell scripts under `scripts/` and the
  Nix expressions under `nix/` are reviewed, not scanned;
- whether a listed bind or connect stays on loopback (its reason says so, review
  checks it, the live proof observes it);
- a name that comes from another file: a `pub use` re-export or a `type` alias
  defined in another module (`crate::net::Http::new()`), or `Self::new()` inside
  an impl on such a type;
- a crate renamed in `Cargo.toml` (`http = { package = "reqwest" }`, then
  `http::Client::new()`): the dependency check fails on the edge, but the code
  scan does not see the call;
- a macro that expands to a spawn or a client, and `Command::new` passed as a
  function rather than called;
- a URL handed to mpv or ffmpeg, by a person or by the code (mpv opens what it
  is given, and may ask `yt-dlp` to resolve it);
- what a spawned tool, or a dependency, does inside itself beyond the crates on
  the list;
- code loaded at run time (a dynamic library, an mpv script, a model file).

The second line of defence is `scripts/egress-live-proof`: it runs the daemon,
`djc` and `dj-gui` in a network namespace that has only loopback, traces every
`connect(2)` with `strace`, puts fake `claude`, `songrec` and `ssh` first on
`PATH` so a spawn is observed rather than assumed, and fails if anything tried to
reach an address that is not loopback. It drives every third-party refusal, the
switches, and the trash door (`remove` against a fake destination: exactly one
`ssh` call, to the configured host with the configured key).

## The consent file

`$XDG_CONFIG_HOME/hypodj/egress.toml` (else `~/.config/hypodj/egress.toml`; on
macOS always `~/.config/hypodj/egress.toml`), or `$HYPODJ_EGRESS_DIR/egress.toml`.
It sits next to `config.toml` but is a separate file, because `config.toml` may be
managed by Nix and read-only. HypoDJ writes it atomically (a temp file renamed into
place), mode 0600. It holds no secrets.

```toml
schema = "hypodj.egress.v1"

[path.listenbrainz]
enabled = true
at = "2026-12-07T10:00:00Z"
by = "djc"
```

The daemon reads it at every gate check, so a switch applies to the running daemon
at once. Every client reads the same file.

## How a decision is made

Per third-party path, first match wins:

1. An environment variable that switches it off (`HYPODJ_SIMILAR_OFF=listenbrainz`)
   forces off. Reducing egress never needs a confirmation.
2. An entry in the consent file (on or off), with when and by which surface.
3. An old explicit opt-in: `HYPODJ_SIMILAR_ON=listenbrainz` ("on (from
   environment)"), `[recognize] auto = true` ("on (from config)"). Nothing that was
   only a default counts: a config without `[recognize]` stays off.
4. Otherwise off.

An unreadable consent file counts as every third-party path off, and the status
says so.

## Surfaces

- `djc egress` (`djc egress status`, `--json`): every path, its class, on or off,
  why, and where it goes. With a running daemon the rows are the daemon's own
  view (the `egress` MPD command), so environment and config opt-ins of the running
  process are included; without one, the file alone.
- `djc egress enable <id>`: echoes what leaves, to whom and when, and changes
  nothing (exit 3) unless `--yes` is given. `djc egress disable <id>` needs no
  `--yes` and still echoes.
- dj-gui: the page `What leaves this machine` (`E`, or `:egress`): the same rows,
  numbered; a digit switches one, an enable shows the same echo and waits for
  `y`. The DJ View asks for `claude` at the moment a plain-words ask would need
  it, and only until someone answers: `y` saves on through `egress::switch_at`
  (after the echo), `n`, `N` or `Esc` saves an explicit off (changeable on the
  Egress page and with `djc egress`), and any other key (`Enter` included) leaves
  it unanswered: nothing is written, `claude` stays off, and the next launch asks
  again. Within one run it is asked once; after that, answered or not, the
  refusal sentence is the whole answer, so it never nags. dj-gui reads keys only,
  so a click or a lost focus is no answer either. djg and djq never call Claude
  Code (below), so they have no such ask.
- djg and djq: the same page from the menu, a switch per third-party row, the
  same echo, and the two choices `Turn it on` / `Keep it off`.
- `djc setup` ends its summary on one line: "Nothing leaves your machine except to
  your own servers until you turn something on: djc egress."

All of them render the words the core produces; none composes its own.

## Pictures handed to the desktop

A recognised cover or a station picture is also handed to the desktop's media
controls as MPRIS `mpris:artUrl`, which the desktop shell fetches itself. The
daemon hands over such a URL only while its path (`identify` or
`station-identity`) is on, the same rule the `albumart` path follows; a `[[stream]]`
logo you configured is always handed over. A desktop that already cached a picture
may keep showing it until the next track.

## Paths that exist only when configured

`trash-door` is never gated, but it exists only when `[acquire.door]` sets both
`ssh` and `key`. Only the daemon reads that config, so its row carries the
daemon's view in the existing fields, on every surface (djc text and `--json`,
the MPD `egress` reply, dj-gui, djg and djq):

| `source` | `on` | state words | meaning |
|---|---|---|---|
| `configured` | true | `configured` | the running daemon has `[acquire.door]`; a remove or restore goes there |
| `not-configured` | false | `not configured` | the running daemon has no door; nothing can go |
| `unknown` | false | `unknown without the daemon` | no daemon answered, and a client cannot know the daemon's config |

These three `source` values were added within schema `hypodj.egress.v1`, like
the new row itself: additions keep the schema version. An older client reading a
newer daemon shows the row with its own fallback words.

## When a switch applies

Every row carries `applies`: `now` or `next-stream`, in the MPD `egress` reply
(after each `id`), in `djc egress --json`, and in the text status (", next
stream"). The field was added within schema `hypodj.egress.v1`: additions keep the
schema version, only a removed or redefined field bumps it. (The one reply-level
`applies: now` line of the unreleased first draft was replaced by the per-path
field.)

The daemon reads the consent file at every gate, so `listenbrainz`, `identify`,
`stations` and `claude` follow a switch at the next call. `station-identity` is
decided when a stream starts: a switch applies from the next stream (a running NTS
live loop stops at its next show boundary once it is turned off).

An unreadable consent file turns every third-party path off, old opt-ins
included (fail closed), and the message says how to repair it: fix the file, or
delete it.

## One file, two processes

The daemon and the clients find the file the same way (`HYPODJ_EGRESS_DIR`, else
next to the default `config.toml`), so a user service and the person's shell agree
by default. Where they do not (a daemon under another account, as the NixOS
system-service flavour with `DynamicUser`, or a different `XDG_CONFIG_HOME`),
`djc egress` shows the daemon's own `file`.

### The NixOS system service

The NixOS system service runs with `DynamicUser` and `ProtectHome=true`, so it
cannot read any person's file. The module gives it a consent file of its own,
`/var/lib/hypodj/egress/egress.toml` (`HYPODJ_EGRESS_DIR`), rendered from the
options `services.hypodj.egress.<id>` (`listenbrainz`, `identify`, `stations`,
`station-identity`) and copied in at every start. Only paths set to `true` are
listed, so the old `similar.listenbrainz` opt-in still counts. On that
deployment the configuration is the one place that decides: a switch made with
`djc egress` writes the person's own file, does not reach that daemon, and exits
5 saying so. The Home-Manager user service reads the person's own file as usual.

After every switch, each surface runs the same check against the running daemon's
view (`egress::check_daemon`) and shows the same notes:

| verdict | meaning | `djc` exit |
|---|---|---|
| `agrees` | the daemon reads this file and now decides the same | 0 |
| `no-daemon` | no daemon answered; it reads the file when it starts | 0 |
| `not-daemon` | the path runs in the client (`claude`), the daemon does not enforce it | 0 |
| `elsewhere` | the daemon reads a different consent file: the switch does not reach it | 5 |
| `refuses` | the daemon reads this file but a setting it started with wins (`HYPODJ_SIMILAR_OFF`) | 6 |

`djc egress enable|disable --json` carries the result as a `daemon` object:
`verdict`, the daemon's own `on`, `source` and `state` for the path, the consent
`file` it reads, and the `notes` the text mode prints. dj-gui shows the notes on the
page after the daemon's view arrives; djg and djq add them to what the page says.

