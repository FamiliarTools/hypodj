# Acquire: media from plain sentences

Status: design, 2026-12-04, revision 3 (with the hypodj-lead must-holds: store-disjoint paths, the narrowed start grant, slskd and scan as human-only writes). Rev 2 folded in the hypodj-lead review (SSRF by resolved address, agent-surface invariant as tests). Rev 3: hypodj, the voice app and gpud are three self-contained packages with hypodj a guest of gpud; the executor host for a fetch (the hypodj host, or the NAS behind a door) is presented as two options to be picked by spike numbers; MTP noted on the gpud track. Nothing here is built. Spike results are recorded at the end by whoever runs them.

## 1. Context and goal

Guilherme wants to type a sentence and have the thing arrive:

- "add to my library: https://www.youtube.com/watch?v=oNQ6r1tdzTc"
- "download <url>"
- "add the radio stream: https://www.bbc.co.uk/sounds/play/live/bbc_1xtra"

Constraints that shape everything:

- Understanding reuses gpud, the one shared local inference daemon, and gpud becomes a core piece of the NixOS configuration instead of a side effect of the voice app.
- Kind to the machine: idle cost zero, the laptop only asks, the NAS (the media server) does the work.
- hypodj invariants hold: the agent's only write channel is `plan::Action` through `run_action_outcome`; Navidrome writes live only in `subsonic.rs`; hypodj never links the voice app's or gpud's crates (gpud is AGPL-3.0, the wire client stays hypodj's own, written from the protocol doc).
- Reuse what exists inside hypodj (the `station add` / `station rm` verb, the `nl` translate/confirm handshake, the Subsonic client), and reuse the DECISIONS the media-get scripts carry (ranking, stall rule, finish checks) without depending on the scripts: hypodj is one self-contained package, and `~/.claude` skills may later be replaced by it.
- Three packages with clean edges: hypodj, the voice app, gpud. hypodj is a guest of gpud and has no dependency on the voice app.
- Personal library only. This fetches audio for his own listening on his own server; nothing is shared onward or published.

One sentence of shape: **the sentence is parsed by rules in the hypodj daemon; stations are resolved and saved there; Soulseek is orchestrated there through slskd's HTTP API while slskd moves the bytes on the NAS; a URL fetch runs in a sandboxed system unit of hypodj's own helper, on the hypodj host (option A) or on the NAS behind a door (option B), the pick left to measurements; gpud is asked only when there is no URL and the rules cannot split the words.**

## 2. Measured facts (2026-12-04, from the dev workstation unless said)

Today's behaviour, live daemon, `nl "<sentence>"` with no confirm sent:

- "add to my library: https://www.youtube.com/watch?v=oNQ6r1tdzTc" -> `ACK {nl} not understood` after 18.0 s (gpud was inactive: start plus model reload).
- "add the radio stream: https://www.bbc.co.uk/sounds/play/live/bbc_1xtra" -> `ACK {nl} not understood` after 4.0 s (warm).
- Those two asks moved gpud's `CPUUsageNSec` from 1.29 s to 3.69 s. So today a URL sentence costs seconds of wall, about a CPU-second, a 4 GB model load, and gets nothing. A rule that sees the URL first is a strict gain.

gpud:

- Units come from the voice app's home-manager module, gated on its GPU processing option. The host configuration has no gpud declaration of its own; it exists on the dev workstation only because the voice app is enabled.
- Unit: `Slice=<voice-app>.slice`, `Nice=19`, `CPUWeight=idle`, `IOSchedulingClass=idle`, `CPUAffinity=0 2 4 6`, `Restart=on-failure`. Socket `%t/<voice-app>/gpu.sock`, mode 0600, directory 0700.
- Before the asks: `ActiveState=inactive` (idle really is zero processes). After: `MemoryCurrent` 4.11 GB with granite-4.2-3b loaded.
- **`<voice-app>.slice` reports `MemoryHigh=infinity`, `MemoryMax=infinity` while active.** The module option's default says 8G / 12G; the live slice has no cap. This is a gap the "core" work must close.
- Config defaults: `idle_s` 300, `exit_s` 600, `reserve_mb` 1024. Documented cost of a warm generate: 0.16 CPU-s, about 6 GPU-s, 6.5 s wall; reload 4 to 5 CPU-s; first-ever pack about 53 CPU-s. GPU slices 4 ms typical, 50 ms hard stop.
- gpud, a separate local GPU inference daemon (AGPL-3.0), already has its own repo with a flake that exports packages only, no module.
- hypodj's Nix package already builds with `hypodj-daemon/llm-gpud` (`nix/package.nix` line 45); `crates/hypodj-nl/src/gpud.rs` is the own-written client, 25 s deadline, `status` read before `generate`.

Rules vs model on the stated examples (throwaway regex prototype, 11 sentences):

- All three stated examples and three more URL sentences classify correctly with no model: host table for youtube/youtu.be/bandcamp/soundcloud, a path pattern for `bbc.co.uk/sounds/play/live/<id>`, a stream-ish suffix or the words radio/station/stream for the rest.
- A bare URL with no words classifies too.
- The prototype WRONGLY took "get me something calmer" as an acquisition. "get" alone is not a trigger.
- `rules.rs` already owns "download", "fetch", "save", "mirror", "cache" as offline-store words (lines 107, 135). "download this album" today means "mirror what I own for offline". So without a URL, "download X" is ambiguous by design and must be settled by ownership, not by vocabulary.

YouTube example:

- yt-dlp 2026.10.26, no cookies, lists audio formats: 251 opus 134k 48 kHz 53.1 MiB, 140 m4a AAC-LC 129k 51.2 MiB, lower tiers below.
- Metadata: title "Algarve DJ Curates the Deepest Afro House Set", uploader "SubsoloFM", duration 3315 s, category Music, and NO artist / track / album fields. The flagship example is a 55 minute DJ set, one file, not a tagged song.
- Listing worked from the dev workstation's home IP. The download itself, and anything from the media server's IP or through the VPN door, is unmeasured (spike S1).

BBC example:

- yt-dlp FAILS on `bbc.co.uk/sounds/play/live/bbc_1xtra` ("Unable to extract playlist data"). The BBC mediaselector JSON endpoint answers 404 `selectionunavailable`.
- `https://a.files.bbci.co.uk/ms6/live/3441A116-B12E-4D2F-ACA8-C1984642FA4B/audio/simulcast/hls/nonuk/pc_hd_abr_v2/ak/<service_id>.m3u8` answers 200 with a one-variant master playlist (BANDWIDTH 101760, `mp4a.40.5`, i.e. HE-AAC 96k) pointing at `as-hls-ww-live.akamaized.net/pool_92079267/live/ww/<id>/...norewind.m3u8`. Verified for `bbc_1xtra`, `bbc_6music`, `bbc_world_service`; a made-up id answers 404, so the URL validates the id for free.
- The media playlist is live (6.4 s segments) and a segment fetched 200, 81,592 bytes.
- `lsn.lv/bbcradio.m3u8?station=<id>&bitrate=96000` returns the same playlist; it is a third-party redirector over the same origin.
- The `uk/` variant of the same path answers 200 with a 339200 `mp4a.40.2` (320k AAC-LC) manifest from Portugal. Whether its segments serve outside the UK is unmeasured (spike S3).
- `https://rms.api.bbc.co.uk/v2/networks/bbc_1xtra` answers 200 with `long_title: "BBC Radio 1Xtra"`: the display name, no scraping.

Stations in hypodj today:

- `station add <url> <name>` / `station rm <name>` / `stations suggest` exist as `MpdCommand::Station(StationCmd)` (`mpd.rs` 435 to 470), idempotent under a write lock, stored as Navidrome internet radio stations through `subsonic.rs`. They are human verbs, not Actions.
- 22 stations are saved (the discovery-beyond doc's "zero saved stations" is stale), including an HLS one (RNE Radio 3 `.m3u8`), so HLS masters already play through mpv.
- Station identity (name, art), the Find tab's fourth result kind and auto-identify all read the Navidrome list. There is no second station store and none is needed.

The media server:

- 12 threads (Ryzen 5 5600U), 13.8 GB RAM with 8.0 GB available, `/mnt/storage` 4.5 T free of 7.3 T, linger on.
- `yt-dlp`, `ffmpeg`, `flac` are NOT on PATH (the media-get scripts fetch tools by `nixbin`). yt-dlp has to be declared.
- It has an iGPU node (`renderD128`, Vega 7 class), but it also serves NFS, Navidrome, slskd and the build offload under an 8 GB nix-daemon cap.
- `/mnt/storage/Music` is a flat directory of 266 release folders with mixed naming (`[1971] Hunky Dory`, `1994 - Parklife (...)`, `12 Little Spells (2018)`). Navidrome groups by tags, so folder naming is for humans only.
- `slskd-finish.sh` already proves an import by reading Navidrome's "Completed processing folder" journal line (`tracksImported`, `tracksMissing`).
- `lib.sh`'s `remote()` ships a bash body on stdin with `%q`-quoted args. Safe for an agent-driven skill; not the shape to expose to a daemon that takes text from a socket (section 5.5).

Measured for revision 3 (the dev workstation):

- `/mnt/nas` is autofs over NFS 4.2, mounted `soft` (`timeo=50`, `retrans=3`) against the media server's tailnet address. `/mnt/nas/Music` is owned by the user, mode 775, and `test -w` passes: the hypodj user can write the library from the laptop. A soft mount returns an error instead of hanging when the NAS is unreachable.
- slskd's `downloads` directory is `/mnt/storage/Music` itself (incomplete files in `/mnt/storage/Music.downloading`), so a finished Soulseek transfer is already inside the library without any copy.
- The dev workstation has 66 G free on `/home`; it was on AC at the time.
- `crates/hypodj-daemon/src/bin/mir.rs` already has `on_battery()` and a `MemAvailable` admission check for its analysis workers.
- S1 (recorded under Spike results by the agent that ran it): the example downloads from the media server in 16 s; yt-dlp's JS challenge solver failed with the unpinned runtime; `IPAddressDeny` is NOT enforced on a transient user unit.

Assumptions NOT measured, flagged where used: that YouTube keeps serving the fetch without a bot check; that Navidrome indexes `.opus` with an embedded cover the way it does FLAC; that an ssh exec to the media server is well under a second; that Navidrome notices files written through NFS; that slskd's API key route is enabled; that the BBC `nonuk` path stays open (the BBC has been narrowing Sounds outside the UK).

## 3. Design

### 3.1 Intents

```
enum AcquireIntent {
  AcquireUrl     { url, kind: Single | Collection },   // yt-dlp class sources
  AddStation     { url, name: Option<String> },        // a live stream, saved not downloaded
  AcquireRelease { query, artist?, title?, scope: Album | Track },  // Soulseek FLAC via slskd
  AcquireCurrent { scope: Album | Track },             // "the album this track is from"
  Status         { job: Option<JobId> },               // read side, answered at once
  Cancel         { job: JobId },
}
```

Out of scope here: films and TV (media-get keeps those; hypodj is a music server) and magnet links (refused with a line saying so).

### 3.2 What is deterministic and what needs gpud

Decision: **a URL in the sentence is decisive and never reaches a model.** Classification is a ladder in which evidence outranks vocabulary:

1. Extract the first `http(s)://` token; strip trailing punctuation; parse with a real URL parser; refuse userinfo, non-default exotic ports on known hosts, and non-http schemes.
2. Host table (data, not code; a small embedded TOML so adding a site is one row):
   - `youtube.com/watch`, `youtu.be/<id>`, `music.youtube.com`, `soundcloud.com`, `*.bandcamp.com`, `mixcloud.com` -> `AcquireUrl`. `list=` or `/album/` or `/playlist` -> `kind: Collection`, else `Single`.
   - `bbc.co.uk/sounds/play/live/<service_id>` -> `AddStation` through the BBC template (section 3.5).
   - `bbc.co.uk/sounds/play/<pid>` (on demand) -> refused in v1 with a plain line; it is neither a station nor something yt-dlp extracted in the measurement.
3. Unknown host: PROBE it (one GET, 3 s, read at most 64 KB) through the address-pinned fetch of section 5.5, never a plain client call. `audio/*` with no `Content-Length`, ICY headers, `mpegurl` without `#EXT-X-ENDLIST`, `.pls` / `.m3u` -> `AddStation`. A finite audio file or HTML -> go to 4.
4. Only now do the words vote: radio / station / stream -> try the station resolver ladder. Otherwise the URL is REFUSED with a line naming the host ("not a site I fetch from"). An unknown host is never handed to yt-dlp: its generic extractor stays off (5.5), so `AcquireUrl` exists only for hosts in the table.

Without a URL:

- `AcquireCurrent`: an acquire phrase plus a deictic ("this", "this track", "what's playing", "the album this is from"). Rules. The target comes from now-playing metadata (for a stream: the identified track from `heard`), never from a model.
- `AcquireRelease`, unambiguous phrasing: "add <X> to my library", "acquire <X>", "get me a copy of <X>", "find <X> on soulseek". Rules catch the frame; `<X>` goes to slskd search as free text, which is what `slskd-search.sh` takes anyway. Artist / title split is tried by rules (`<title> by <artist>`, `<artist> - <title>`) and is only needed for naming at finish time.
- `AcquireRelease`, ambiguous verb: "download <X>" / "fetch <X>" / "save <X>". Ownership decides: `search3` for `<X>`. Owned -> today's meaning stands (offline mirror), untouched. Not owned -> echo "not in your library - fetch from Soulseek?" as an acquire confirm. No model.
- **gpud is asked only when** an acquire frame matched but `<X>` cannot be used as is: long or conversational text ("can you find me that Burial record with the grey cover, the 2007 one"), or scope words tangled into the name. One `generate` with a dedicated extraction prompt returning `{artist, title, scope}`; every returned token must appear in the sentence (the existing `grounded` discipline), else refuse. gpud absent, busy, warming or on a policy refusal -> the echo falls back to the raw `<X>` as the search text and says so. The model can sharpen a query; it can never trigger an acquisition, pick a URL, or widen the request.
- No acquire frame at all -> the existing translator, unchanged. "get me something calmer" stays a listening request.

Rejected: sending every sentence through granite with an `acquire` action kind added to the plan few-shot. It would put a URL (opaque tokens) through a 3B model for no gain, cost 6 s on the commonest case, and risk regressing the plan prompt that already works. Also rejected: a model-chosen host classification; a wrong class there starts the wrong kind of job.

### 3.3 Retractability: Action or human verb

> Superseded in part by announce-then-act (docs/design/announce-then-act.md
> section 2, ADR 0005): a held station add and a library remove or restore are
> now ANNOUNCED and act after their countdown unless cancelled, so "a typed,
> confirmed sentence" below now reads "a typed sentence plus an unrefused
> countdown". The `nl confirm <token>` arm is replaced by the desk (`nl go`,
> `nl cancel`). Acquire from a URL or Soulseek stays a hard gate.

The rule in CLAUDE.md is "never surface to an agent an operation the journal cannot retract". Read as a seed: **a thing is an `Action` if and only if `run_action_outcome` can honestly take it back.**

- **Acquire (URL or release) is NOT an Action.** It is a human verb, `MpdCommand::Acquire(AcquireCmd)`, on the exact precedent of `MpdCommand::Station(StationCmd)`. Reasons: the effect lands minutes to hours after the action returns, partly on other machines (the NAS disk, a Soulseek peer), so no snapshot taken at execute time describes it; bytes pulled from YouTube or a Soulseek peer cannot be un-pulled; deleting library files from an in-memory undo that expires on world drift is itself a destructive act nobody should get by accident; and discovery-beyond.md already set the line that a suggestion is not consent to fetch. A typed, confirmed sentence is consent; an agent tool call is not. It stays off `dj-mcp` entirely.
- **AddStation is also a human verb in v1**, routed to the existing `station add`. It has a true inverse already (`station rm <name>`), and the confirm result line names it. It is the one that COULD become an Action later with a real journaled retraction, and the rule for that is written down now so the upgrade is mechanical: the journal records `StationCreated { id, url, name }` only when the action created the row (idempotent hit = no effect recorded), and undo deletes that id only if the row still has the same url and name. That is "put back only what this action alone took away" applied to a server row. Not built now because nobody asked for agents that add stations, and it adds a new journal dimension to core for no present user.
- Human undo for a finished download is explicit and manifest-based: `acquire remove <job>` deletes exactly the files the job's manifest lists, behind a confirm whose echo prints the count and every exact path first ("remove 1 file: /mnt/storage/Music/Web/...opus"); what is confirmed is that list, and the removal is refused if the manifest changed since. It exists so that the retraction is real when a human wants it, without pretending the journal owns it.

Consequence for the NL path: the translator still emits only validated Plan IR. Acquire sentences are recognised by a separate pure parser that runs BEFORE the translator in the daemon's `nl` handler and yields a held verb, not a plan. The wire reply reuses the pairs clients already render: `nl_echo` (what will happen, "via rules" or "via local model") and `nl_token`; `nl confirm <token>` executes the held verb and answers with the existing `result` pair. `Status` answers through the existing `nl_answer` pair, no token. So v1 needs **no `plan::Action` variant, no exhaustive-match fallout, and no client changes**, which also keeps it clear of `agents/tui-art-badge` and `agents/cover-cache-versioned-key`.

The agent-surface invariant, stated so it can be tested rather than trusted:

- The acquire parser's only input is the RAW argument of the `nl` wire command, as the tokenizer delivered it. It never sees translator output, a model's text, a plan field, a selector label or an `asked` claim. The gpud extraction leg receives the same raw sentence and returns only a search string for an intent the parser already produced.
- A held acquire verb lives in the token registry as its own variant. The ONLY code path that executes it is the `nl confirm <token>` wire arm. Nothing in `plan.rs`, the executor or `run_action_outcome` can name a token, confirm one, or call into `acquire.rs`; there is no Action whose effect is "confirm" or "send a wire line".
- `dj-mcp` has no acquire, station or `nl` tool, so the agent cannot mint or confirm a token. Both halves are mandatory tests in unit 1 (section 7).

Rejected: an `Action::Acquire` filtered by `origin` so agents cannot arm it. `origin` is a claim on an unauthenticated socket; a gate on it is the permission boundary the invariant explicitly says does not exist.

### 3.4 Flow: AcquireUrl

The fetch runs on the executor host: the hypodj host itself (option A) or the NAS behind hypodj's door (option B); section 4.1 sets out both and what decides. The flow is written for A, with B's difference noted.

```
sentence -> acquire::parse -> AcquireUrl{url, kind}
echo:   "fetch audio from youtube: <url> -> library (Web/) | via rules"   + token
confirm -> job_id = canonical_id(url)                 // yt-<videoid>, sc-<slug>, url-<sha256[:12]>
        -> known id? answer from the job table ("already in library: <title>" | current progress)
        -> admission (3.9): start now, or state deferred{battery|pressure}
        -> write <staging>/<id>/request.json; start the sandboxed fetch unit hypodj-fetch@<id>.service
result: "started yt-oNQ6r1tdzTc" | "deferred: on battery, starts on AC (acquire now yt-... to override)"
fetch unit: yt-dlp into <staging>/<id>/ only; progress lines into <staging>/<id>/status
daemon:  unit exits 0 -> tag check -> deliver into the library -> ask Navidrome -> song id
done:    "added: <title> (55 min, opus)"; nothing is enqueued by itself
```

The fetch unit (section 5.2) is the only thing that talks to the media site, and it can write nowhere but staging. Inside it:

1. Re-validate the URL against the fetch helper's own host table (the daemon's classification is for the echo; the helper is the authority).
2. yt-dlp with a fixed argv: `ignore-config`, `no-exec`, `use-extractors` limited to the allowed sites, `no-playlist` unless `collection`, `max-downloads` 50 for a collection, `max-filesize` 2G, `-f bestaudio`, `-x` with audio-format `best` (remux, no re-encode), `embed-metadata`, `embed-thumbnail`, `download-archive` in staging, a fixed output template under the job's staging dir, the URL as one argv element after the option terminator. The JS challenge solver and its runtime are part of hypodj's package (S1 found the unpinned one failing).
3. Tag (section 3.6) and a decode sanity check, still inside the sandbox.

Delivery is never the sandbox's. In option B the door moves the file into the library locally on the NAS (same filesystem, atomic) and there is no staging on the laptop. In option A it is the daemon's: copy `<staging>/<id>/<file>` from the sandbox's local scratch into a delivery staging dir ON THE LIBRARY'S OWN MOUNT, `<library>/<web_subdir>/.staging/<id>/`, fsync, then rename into `<library>/Web/<Uploader>/`, then remove both stagings. The rename must stay inside one export because a cross-directory rename is atomic only within one filesystem; a local-disk to NFS "rename" would be a copy that can tear. The `.staging` dot-directory must be invisible to Navidrome (S9 checks; else `ScanExclude`).

**The fetch target and the offline store are disjoint by construction.** The store reconciler converges `[store].dir` and deletes what it does not recognise there, so a fetched file inside it would be destroyed, and a store inside the fetch target would be scanned into the library. Config validation refuses to enable acquire when, after canonicalising both, `[store].dir` contains or is contained by any acquire path (`library_dir`, the `web_subdir` tree, delivery staging, local scratch); the daemon starts with acquire disabled and a line naming both paths. A test covers equal, parent, child and symlinked cases. No acquire path is ever passed to the reconciler or registered with the store. If the library path is not reachable (measured: `/mnt/nas` is an autofs NFS 4.2 soft mount over the tailnet, so away from the tailnet it errors instead of hanging), the job rests in `staged{waiting: library}` and delivery retries when the path answers. The download is never repeated for a delivery failure.

Format decision: **keep the source codec, never transcode.** Take format 251 (opus, about 134k, 48 kHz) remuxed from webm into an `.opus` Ogg file. Rejected: opus to FLAC (five times the bytes, zero added information, and it would lie about provenance in a library where FLAC means lossless); m4a 140 (AAC-LC at the same rate is the weaker codec; kept only as fallback when 251 is absent).

Where it lands: `<library>/Web/<Uploader>/<Title> [<source>-<id>].opus`, where `<library>` is `[acquire].library_dir` (`/mnt/nas/Music` on the dev workstation, a local path if hypodj ever runs on the NAS itself). One subtree for everything that came from a URL, so lossy web rips are visibly not releases, a job's files are trivially findable, and the id in the name makes "do I have this" a filename check.

Import proof: Navidrome is asked through the Subsonic client the daemon already holds (in `subsonic.rs` only): wait for the scanner (`getScanStatus`), nudge it with `startScan` if the watcher did not notice the file within 30 s, then `search3` must return a song whose path ends in the delivered filename. That observation, a `song/<id>`, is what "done" means. No journal reading on the NAS.

### 3.5 Flow: AddStation

Runs entirely in the hypodj daemon, in both executor options; it is two or three small GETs and one Subsonic write.

Resolver ladder (first hit wins; each rung yields `{stream_url, name?, homepage}`):

1. Site templates (the same embedded TOML). BBC: `service_id` from the path -> `https://a.files.bbci.co.uk/ms6/live/3441A116-B12E-4D2F-ACA8-C1984642FA4B/audio/simulcast/hls/nonuk/pc_hd_abr_v2/ak/{service_id}.m3u8`; name from `rms.api.bbc.co.uk/v2/networks/{service_id}` `long_title`, fallback the id.
2. The URL is itself a stream (probe from 3.2 step 3). `.pls` / `.m3u`: take the first entry, which is a NEW URL and goes through the pinned fetch from the top (parse, resolve, validate the resolved address).
3. HTML page: scan for an `<audio src>`, an `og:audio`, or a literal `.m3u8` / `.aac` / `.mp3` stream URL on the same registrable domain; probe the first, again through the pinned fetch. Every URL the ladder derives (playlist entry, scraped link, redirect target, HLS variant) is untrusted input and is validated by resolved address, not by name.
4. Not found: say so and offer `stations suggest`. No guess is saved.

Then: probe the resolved stream once (playlist parses and one segment or 16 KB of audio arrives), echo `save station "BBC Radio 1Xtra" -> <stream url> (HLS, AAC 96k)`, and on confirm call the existing `station add` path. Result line: `saved station BBC Radio 1Xtra - undo: station rm "BBC Radio 1Xtra"`.

Decisions:

- Save the STABLE master URL (`a.files.bbci.co.uk/...`), never the resolved `akamaized.net/pool_<n>` URL; the pool number is an implementation detail of their CDN.
- Do not depend on `lsn.lv`; it is someone else's redirector over the same origin and adds a party for nothing.
- Default to the `nonuk` 96k variant, which is what the BBC serves to Portugal. The `uk` 320k variant is an open decision (section 8) pending S3.
- Stations stay in Navidrome. A hypodj-owned station file was rejected: it would fork the source that identity, Find and other Subsonic clients already read.

### 3.6 Tags for URL audio

Mapping from yt-dlp fields, in order of preference:

- `title` = `track`, else the video title.
- `artist` = `artist`, else `uploader` with a trailing " - Topic" removed.
- `album` = `album`, else the title (so a lone set is its own one-track album and does not pile into a fake "Unknown Album").
- `albumartist` = `artist`. `date` = `release_date`, else `upload_date`.
- `comment` = the source URL. Custom tags `SOURCE_URL`, `SOURCE_ID` (`yt-<id>`), `ACQUIRED_BY=hypodj`, `ACQUIRED_AT`.
- Cover = the embedded thumbnail.

For the measured example that yields: title and album "Algarve DJ Curates the Deepest Afro House Set", artist "SubsoloFM", 55 min. Honest, not pretty. No model guesses at "real" artist names from titles in v1; a wrong tag in the library is worse than a plain one.

Known consequence: these tracks enter the same Navidrome library, so the endless walk and radio can pick a 55 minute set. Whether that is wanted is his call (section 8).

### 3.7 Flow: AcquireRelease (Soulseek)

slskd is a remote service: hypodj speaks its HTTP API (`[acquire.slskd] url`, API key from a secret file) through one new file, `slskd.rs`, the only place slskd wire types appear. The transfer itself happens inside slskd on the NAS, behind its VPN door, into slskd's download directory, which is Navidrome's music folder (`downloads = "/mnt/storage/Music"`, measured). So the laptop orchestrates and the bytes never cross it.

```
confirm -> library check (search3: already owned? -> "already in library")
        -> POST search; collect responses; rank folders in-process
           (FLAC only; folder's flac count vs the modal count = likely tracklist; skip incomplete, dupes, failed_imports leftovers)
        -> auto-pick ONLY IF the top row is: FLAC, count equal to the modal count, not flagged, and the folder name contains the query's title tokens
             -> enqueue the folder's files with that peer
           else -> state needs_choice{candidates[]}; "acquire pick <job> <n>" resumes
        -> follow transfer state (poll the API every 10 s while the job is live, nothing otherwise)
           stall rule: one file then 70 s idle, or a lone failed file -> re-enqueue once, then cancel and try the next peer with an identical rip (same file sizes), else needs_choice
        -> finish, through the executor (A: over the library path from the laptop; B: locally on the NAS): verify every file decodes (`flac -t`), rename the folder to the release name read from the files' ALBUM tag, Navidrome proof as in 3.4
```

This re-implements, in Rust, the decisions `slskd-search.sh` / `slskd-get.sh` / `slskd-finish.sh` carry today. hypodj does not call those scripts and does not depend on `~/.claude`; once this path is proven the music half of the media-get skill can shrink to "ask hypodj". The judgment calls the skill leaves to a model (which edition, is this the parent release of a single) are NOT automated: anything short of an unambiguous top row is `needs_choice`. A guess may rank and suggest; it never starts a transfer.

This reverses one line of discovery-beyond.md ("hypodj gets no slskd key"). The reason that line gave still holds and is kept: a recommender's suggestion is not consent, so nothing but a typed, confirmed sentence can start a transfer, and the agent surface cannot reach it (3.3).

`AcquireCurrent` resolves to an `AcquireRelease` whose query is built from now-playing tags (`album` + `albumartist` for scope Album). For a stream, the identified track; if nothing is identified, it says so.

Link to Beyond: `wants.toml` (discovery-beyond.md stage 3) is the natural queue for this verb. "acquire wanted" is a later, small addition.

### 3.8 Job model

```
JobId: deterministic from the target, so resubmitting is a lookup, not a second download
  yt-<videoid> | sc-<user>-<slug> | bc-<artist>-<slug> | url-<sha256(canonical_url)[:12]> | slsk-<sha256(norm(query))[:12]>
  charset [A-Za-z0-9_-], first character after the prefix [A-Za-z0-9], at most 64 characters: it is also a systemd instance name and a directory name. Ids keep their case (yt ids are case-sensitive), and `-` and `_` are valid unescaped in systemd instance names

states:
  deferred{battery | pressure | disk}   (admission said not now; rechecked on a fake-clockable timer and on power change)
  fetching{pct, bytes, of}              (URL: the fetch unit is running. Release: slskd is transferring)
  staged{waiting: library}              (URL only: bytes are local, the library path is not reachable)
  verifying -> importing -> done{files[], song_ids[], title}
  needs_choice{candidates[]}            (release only; waits for pick, expires after 24 h)
  landed_unverified{files[]}            (files are in the library, Navidrome did not show them in 2 min)
  failed{stage, kind, message, retryable}
  cancelled

failure kinds:
  unsupported_url | unavailable (private, removed, geo) | bot_check (sign-in wall) | solver (JS challenge not solved)
  too_large | disk_low | network | tool_error | sandbox_missing (the fetch unit is not installed) | slskd_down | no_candidates
```

The job table is hypodj's own: `acquire.toml` in the daemon's state dir on `resume.rs`'s discipline (schema gate, atomic write, empty on any read problem, never blocks startup), holding non-terminal jobs and a manifest per finished job (the exact library paths it created). A daemon restart re-attaches: for a `fetching` URL job it reads the unit's state and the status file (the unit is not a child of the daemon and keeps running across a daemon restart); for a release job it asks slskd.

Idempotency: a known id answers from the table. `done` answers "already in library" while its manifest files exist. yt-dlp's download archive in staging lets a stopped collection resume without refetching finished items. A `failed{retryable}` job restarts on resubmit and resumes partial files.

Progress: one status line, e.g. `acquire: Algarve DJ Curates... 62% (33/53 MB)`, then `added: ... (55 min, opus)` or `failed: YouTube asked for sign-in (bot check)`. `acquire status` lists live and recent jobs. Nothing plays or enqueues by itself.

### 3.9 Admission: the executor host's headroom decides

In option A the work runs on a machine he is sitting at, so every start asks first. (In option B the NAS job only checks disk and runs idle-class; the battery and pressure rules below do not apply.) Measured inputs, read at the moment of the decision (the readers already exist in `crates/hypodj-daemon/src/bin/mir.rs`: `on_battery()`, `MemAvailable`; acquire REUSES those same functions, moved once to a shared module that mir also calls, never a second copy):

- Power: `/sys/class/power_supply/*/online`.
- Pressure: `/proc/pressure/{memory,io,cpu}` `some avg10`.
- Disk: free bytes on the staging filesystem (66 G free on the dev workstation today) and, when reachable, on the library.
- Size: the item's size from yt-dlp's metadata when known (the example: 53 MB).

Rule (starting values, to be replaced by what S8 and S9 measure, not defended as constants):

- On AC and `some avg10` under 10 on memory and io -> start.
- On battery: a single item of known size up to 200 MB starts (the measured example costs about 16 s of network and a remux); collections and unknown sizes are `deferred{battery}` and say so, with `acquire now <id>` as his override. Release jobs always start: the transfer is slskd's, on the NAS; only the final `flac -t` pass over NFS waits for AC.
- Pressure over the line -> `deferred{pressure}`, rechecked every 30 s.
- Staging free under 2 GB or under the item's size times two -> `deferred{disk}`.
- A running collection that sees AC drop finishes its current item, then the unit is stopped and the job returns to `deferred{battery}`.
- One fetch unit at a time.

The honest cost: an acquisition can now wait for a plug, and a closed lid pauses it. That is the price of running where the human is, and it is paid in latency, not in his battery or his foreground.

## 4. Architecture

### 4.1 One design, two possible executor hosts

Everything up to the moment a URL fetch starts is the same wherever it runs: the sentence is parsed, echoed and confirmed in the hypodj daemon; stations are resolved and saved there; Soulseek is orchestrated there over slskd's HTTP API. What is still open is **which machine executes a URL fetch and the final file operations in the library**. Guilherme's direction was "route through the computer running hypodj", then "that might not apply", so both are designed and the numbers pick.

The split is one trait in the daemon:

```
trait Executor {            // one job = one sandboxed run of the same helper, hypodj-fetch
  submit(job) -> state;  follow(id) -> stream of state;  cancel(id);  remove(id, manifest);
  finish_release(folder, release_name) -> files     // flac -t + rename, for the Soulseek path
}
LocalExecutor   // option A: unit on the hypodj host, daemon delivers into the library path
DoorExecutor    // option B: the same helper on the NAS behind an ssh forced command
```

In both options the helper, its sandbox unit, its yt-dlp and solver are **hypodj's own package**. Option B does not use the media-get scripts either; it installs hypodj's executor role on the media server.

**Option A - the hypodj host fetches and writes the library path.**
- yt-dlp runs on the dev workstation in `hypodj-fetch@<id>.service`, writes local staging; the daemon copies into `/mnt/nas/Music/Web/...` and renames; Soulseek finish (`flac -t`, rename) reads and renames over NFS.
- Nothing is installed on the media server. No key, no remote capability. Works unchanged if hypodj itself ever runs on the NAS (the library path is then local).
- Away from the tailnet it can still fetch and hold the file in staging until the library answers.
- Costs: the laptop's network, a little CPU, staging disk; a closed lid pauses the job; battery policy (3.9) can defer it; library writes ride a soft NFS mount.

**Option B - the hypodj host routes, the media server executes.**
- hypodj sends one JSON line to `hypodj-fetch door` on the media server over a forced-command ssh key (wire in 5.2); the job is a unit there, writes `/mnt/storage/Music/Web/...` locally, and outlives ssh and a sleeping laptop.
- Costs: hypodj's executor module deployed on a second host, a dedicated key (sops), one narrow remote capability, tailnet reachability at submit time, and a second place where job state lives.
- Only B can send yt-dlp through the VPN door, if that is ever wanted.

The criteria that decide, with what is known:

- **Laptop resources and responsiveness.** A spends them (bounded by 3.9 and the unit's weights); B spends none. Known cost of the example: 53 MB, 16 s wall on the media server (S1). Unknown: the same fetch on the dev workstation on battery (S8 measures energy and PSI).
- **Battery and lid.** A defers or pauses; B is immune. Decided by how often he acquires away from a plug, which only use shows; the 3.9 override keeps A usable.
- **VPN for slskd.** Neutral. In both, the Soulseek transfer is slskd's own on the NAS behind its door; hypodj only calls the API.
- **Sandbox enforcement.** S1 found `IPAddressDeny` is NOT enforced on transient USER units. So both options need a SYSTEM templated unit plus a narrow rule letting hypodj's user start it. Same mechanism, different host; in A it means hypodj's NixOS module installs a system unit and a polkit rule on the laptop, in B on the media server. Neutral on soundness, A is one host fewer.
- **NFS write.** A needs it. Measured: `/mnt/nas/Music` is writable by the user (mode 775, `test -w` passes), NFS 4.2, `soft`, over the tailnet address. Unknown: whether Navidrome notices a file written through NFS without a `startScan`, the group and mode Navidrome needs on the new file, and rename behaviour on a soft mount under a network blip (S9).
- **Door latency and liveness.** B only. Unmeasured (S4): submit round trip and follow-stream survival across suspend.
- **Import fidelity (S2)** is the same file either way, but its answer feeds the pick: if delivery over NFS needs a `startScan` every time or loses the group bit, that is a mark against A.
- **Footprint.** A: one package on one host. B: the same package in two roles on two hosts, plus a secret.

Decision rule, to be applied when S2, S4, S8 and S9 have numbers:

- Pick **A** if S9 shows clean delivery and import over NFS, and S8 shows the fetch unit on the dev workstation stays under the pressure line and costs little on battery for a single item.
- Pick **B** if S9 fails or is flaky, or if S8 shows the laptop visibly paying, and S4 shows submit under 1 s on LAN with a follow stream that recovers from suspend.
- Because the split is one trait, shipping A first does not close B: `[acquire] executor = "local" | "door"` is a config value, and the units in section 7 are ordered so that everything before the executor is common.

Previously rejected, now simply not needed in either option: an always-on HTTP job service on the media server; running a general remote shell (`remote()` bash over stdin) from the daemon.

### 4.2 Components

On the hypodj host, always:

- `hypodj-nl::acquire` - pure sentence -> `AcquireIntent` parser, URL classifier, the site table. No I/O, no model.
- `hypodj-nl::gpud` (existing) - the own-written gpud client, reused for the one extraction prompt.
- daemon `acquire` - held-verb registry entry, job table, admission, the `Executor` trait and its implementation, the `acquire` verb.
- daemon `station_resolve` - resolver ladder and `pinned_get`; ends in the existing `station add` path.
- daemon `slskd` - the slskd HTTP client and the folder ranking.

On the executor host (the dev workstation in A, the media server in B):

- `hypodj-fetch` - the helper: validates the request, runs yt-dlp with the fixed argv, tags, checks. In B it also has the `door` subcommand.
- `hypodj-fetch@.service` - the system templated sandbox unit, and the rule that lets hypodj's user start and stop instances of exactly that template.

Elsewhere: slskd and Navidrome on the NAS, reached only through their APIs; gpud on the hypodj host, reached only through its socket.

No new listening port in either option. No new resident process: units exist only while a job runs.

### 4.3 Package boundaries

Three packages, three flakes, three modules. None imports another's code.

- **gpud**, a separate local GPU inference daemon (AGPL-3.0). Ships: the daemon, the client crate, the protocol doc, and its own home-manager module `services.gpud`. Owns: the GPU, the socket, the slice and its caps, eviction, scheduling, the guest table. Knows nothing about the voice app or hypodj beyond what they declare as guests.
- **the voice app**. Ships its app, daemon, jobs service and module. A guest of gpud: declares its speech and text models and that its work is batch class. Stops defining gpud's units.
- **hypodj** (github:FamiliarTools/hypodj). ONE self-contained package: daemon, clients, `hypodj-fetch`, and its own modules (home-manager for the user service, NixOS for the sandbox template and its start rule). Its closure carries yt-dlp, the JS solver and runtime, ffmpeg and flac, pinned and tested by hypodj's own flake checks; they enter the closure only when `acquire.enable` is set. No dependency on `~/.claude` skills or the media-get scripts, no dependency on the voice app of any kind, no gpud flake input. A guest of gpud: it declares what it needs through gpud's option tree and talks to gpud only over the socket with its own wire client.
- **The host configuration** composes: imports the three modules, sets host facts (library path, slskd URL, secrets), and nothing else.

How a guest declares without depending on the host package: the guest module sets `services.gpud.guests.<name>` only when that option exists (`lib.optionalAttrs (options.services ? gpud)`), the pattern the voice app's host module already uses with `options`. If gpud's module is not imported, the guest declares nothing and its gpud-backed feature reports "engine not installed" at run time.

### 4.4 gpud standalone, and the guest interface

Today (measured): gpud's units are defined in the voice app's Nix module, named after that app, in its slice with no effective memory cap, socket `%t/<voice-app>/gpu.sock`. The gpud flake exports packages only.

Target module, in the gpud flake:

```
services.gpud = {
  enable; package;
  slice = { memoryHigh = "6G"; memoryMax = "8G"; };     # re-derived in S7
  idleSeconds = 300; exitSeconds = 600; reserveMb = 1024; cores = [ 0 2 4 6 ];
  onBattery = "interactive-only";                        # "serve" | "interactive-only" | "refuse"
  guests.<name> = {
    models  = { "<model>" = "<source>"; };               # what this guest may ask for
    class   = "interactive" | "batch";                   # default batch
    budget  = { maxQueue = 2; maxTokens = 256; gpuSecondsPerHour = null; };   # null = unmetered
    unit    = "hypodj.service";                          # optional: the systemd unit the guest runs as
  };
};
```

- gpud's config is DERIVED from the guests: the model set is the union of every guest's `models`; the guest table (class, budget, unit) is written into the daemon's JSON config. Nothing loads until asked.
- A request may carry `guest: "<name>"`. When the guest declared a `unit`, the daemon checks the claim against the peer's cgroup (`SO_PEERCRED` pid -> unit). An unknown or mismatched guest is served as `batch` with the smallest budget, not refused. This is fairness between cooperating programs of one user, not a security boundary: the socket is 0600 and everything on it is him.
- `class` drives two things: on battery, `interactive-only` answers batch work `busy` with a long `retry_after_s`; and between queues the device thread serves an interactive unit before a batch one. A typed hypodj sentence does not wait behind a transcription from the voice app.
- A user service, not a system one: the single user owns the session, the render node and `XDG_RUNTIME_DIR`. Rejected: a system unit with a service user in `render` and a group-ACL socket, for a one-user laptop.
- Optional request fields only; protocol version stays 1 provided today's worker ignores unknown fields (S11).
- hypodj as a guest: `guests.hypodj = { models."granite-4.2-3b" = <source>; class = "interactive"; budget = { maxQueue = 1; maxTokens = 96; }; unit = "hypodj.service"; }`. That is the whole coupling.
- The media server does not get gpud in either option: no sentence is understood there, its iGPU's kernel table is untuned, and it has 8 GB available with three other jobs.

Migration from the voice app's gpud units, each step leaving a working system:

1. **gpud ships the module.** The socket unit listens on BOTH `%t/gpud/gpud.sock` (new, `GPUD_SOCKET`) and the voice app's legacy socket path; one socket unit can hold two `ListenStream` lines, so old clients keep working untouched. Units are `gpud.socket` / `gpud.service` in `gpud.slice`. State moves to `%S/gpud`; blobs are content-addressed and rebuilt on first use (about 53 CPU-s per model, once), or `stateDir` points at the old directory to skip that.
2. **the voice app gains a `manageUnit` option** (default true, so nothing changes for anyone else). Its `gpu_unit` setting becomes configurable.
3. **Host configuration, one generation:** add the gpud input, a new `home/gpud.nix` with `services.gpud.enable = true`, set the voice app's `manageUnit = false` and `gpu_unit = "gpud.service"`, declare the voice app's guest by hand for now. Two units never bind the same socket path because the switch happens in one activation. Proof: the user manager reports the `MemoryMax` cap on `gpud.slice`, and a voice app job and a hypodj sentence both complete.
4. **the voice app's module declares its own guest entry** and drops the unit definitions; the hand-written guest in the host configuration is deleted.
5. **hypodj's module declares its guest entry**; its client reads `HYPODJ_GPU_SOCKET`, else `$XDG_RUNTIME_DIR/gpud/gpud.sock`; the host configuration points `HYPODJ_GPU_SOCKET` at the legacy path until gpud serves the new one.
6. **gpud drops the legacy `ListenStream`** once both guests ship step 4 and 5, and the voice app's old gpud state directory is removed.

### 4.5 MTP (gpud track, out of acquire v1)

Multi-Token Prediction decoding: the model carries extra heads that predict several next tokens per forward pass, and the main head verifies them, so the heads act as a built-in draft for speculative decoding. Memoria task `t:01m91dx` holds the spike.

- Why it may fit here: generation on the iGPU is memory-bandwidth bound, so the lever is accepted tokens per read of the weights.
- The caution on record (from the voice app's research notes): "avoid speculative decoding on UMA (severe slowdown)". That finding was about a SEPARATE draft model competing with the main model for the same shared-memory bandwidth. MTP heads share the trunk's weights and one pass, so the reason for the slowdown may not transfer. May, not does: nothing here is measured.
- The measure decides: tokens per second and CPU-seconds per call with acceptance rate, under the 50 ms hard slice per submission, against today's greedy decode.
- Prerequisite: a model with trained MTP heads that gpud can run (granite-4.2-3b has none), or a Medusa / EAGLE style head trained for the current model.
- Transparent to guests: a `generate` request and its reply do not change; `backend` in the `done` frame names the decode path, and greedy-equivalent verification keeps output identical where the guest asked for temperature 0. hypodj needs no change to benefit.
- Not in acquire v1's scope and not on its critical path: acquire asks for at most one 48-token extraction per fuzzy sentence.

## 5. Engineering architecture

### 5.1 hypodj crates and modules touched

- `crates/hypodj-nl/src/acquire.rs` (new): `parse(&str) -> Option<AcquireIntent>`, `classify_url`, `canonical_id`, the embedded `sites.toml`, `extract_prompt` + `parse_extract` for the gpud leg. Fixture-tested offline. Its sole input is the raw request string.
- `crates/hypodj-nl/src/gpud.rs`: one more public entry that runs a given chat with a given `max_tokens`; sends `guest: "hypodj"`, `class: "interactive"` once S11 confirms unknown fields are ignored by older workers; socket from `GPUD_SOCKET`, then the legacy variable and path.
- `crates/hypodj-core/src/acquire.rs` (new): `AcquireCmd`, held-verb entry, job table (`acquire.toml`), admission, `trait Executor`, `LocalExecutor`, and (if option B is picked or kept as config) `DoorExecutor`.
- `crates/hypodj-core/src/headroom.rs` (new, small): `on_battery`, PSI and `MemAvailable` readers lifted out of `hypodj-daemon/src/bin/mir.rs` so mir and acquire share one measurement.
- `crates/hypodj-core/src/station_resolve.rs` (new): ladder, `pinned_get`, the address predicate, on `station_identity.rs`'s shape.
- `crates/hypodj-core/src/slskd.rs` (new): the only file with slskd wire types; search, responses, enqueue, transfer state, cancel; pure ranking function tested on captured responses. Its base URL is configuration, not sentence-derived, so it is a trusted endpoint; it still uses a bounded-timeout client and never follows redirects.
- `crates/hypodj-core/src/subsonic.rs`: gains `start_scan` and `scan_status` (Navidrome calls stay in this file). The station write path is untouched.
- `crates/hypodj-core/src/mpd.rs`: `MpdCommand::Acquire(AcquireCmd)` with `parse_station`'s arity discipline: `acquire url <url>`, `acquire release <query>`, `acquire status [id]`, `acquire cancel <id>`, `acquire pick <id> <n>`, `acquire now <id>`, `acquire remove <id>`. No `ADVERTISED_MPD_VERSION` bump: that constant tracks the MPD surface, and this is a hypodj verb.
- `crates/hypodj-core/src/handler.rs`: two THIN calls only, no logic - the `nl` translate arm calls `acquire::on_translate(raw_req, owner)` before the translator, and the `nl confirm` arm calls `acquire::on_confirm(token, owner)`. This keeps clear of `agents/cover-cache-versioned-key`.
- `crates/hypodj-fetch` (new bin crate, no dependency on `hypodj-core`, so it never links libmpv): request validation, the yt-dlp argv, tagging, status lines; `door` subcommand for option B.
- `crates/hypodj-core/src/config.rs`: `[acquire] enable = false`, `executor = "local"`, `library_dir`, `web_subdir = "Web"`, `staging_dir` (local scratch; delivery staging is derived under the library, never configured); validation that every acquire path is disjoint from `[store].dir` (3.4); `[acquire.slskd] url`, `api_key_file`; for the door: `ssh_target`, `identity_file`, `known_hosts_file`. Disabled -> acquire sentences answer "acquisition is not configured".
- `crates/hypodj-mcp`, `crates/hypodj-tui`, `crates/hypodj-client/src/model.rs`: untouched (the echo, confirm and result pairs already render; the tui branch in flight is not disturbed).
- Nix, all inside hypodj's flake:
  - home-manager module (the deployment here: the USER service `hypodj.service`): `acquire.*` options; `systemd` and, for the door, `openssh` on the unit's `path` (a user unit does not inherit the login PATH; children are spawned by argv, never via a shell); secrets as home-manager sops paths readable by the user (mode 0400): the slskd API key, and for the door the ssh identity; a store file with the media server's pinned host key; the gpud guest declaration (4.3).
  - NixOS module `services.hypodj.fetchSandbox`: the `hypodj-fetch@.service` template, the staging directory (tmpfiles, owned by the configured user), and a polkit rule that allows ONLY the `start` verb, ONLY for the configured hypodj user, ONLY on a unit whose name is `hypodj-fetch@<instance>.service` with `<instance>` matching the canonical job-id pattern `^(yt|sc|bc|url|slsk)-[A-Za-z0-9][A-Za-z0-9_-]{0,58}$`. No `stop`, `restart`, `enable` or any other unit (a cancel is the helper noticing a `cancel` marker file in its job dir and exiting, so no stop grant is needed). The staging directory is mode 0700, owned by the hypodj user, so only that user can place a request. Imported on the executor host: the dev workstation in A, the media server in B.
  - Flake check: `hypodj-fetch` resolves the JS challenge against a recorded fixture with the pinned solver, so a nixpkgs bump that breaks the solver fails the build, not an acquisition.

Std-mutex rule: every executor call, probe, slskd call and file copy is an await; no `State` lock is held near them. The job table is its own small async mutex. Review checklist item: no `std::sync::Mutex<State>` guard is alive across a unit start, a status read, a library copy, an ssh spawn or any probe await.

Time: every timed thing (admission rechecks, the slskd 10 s poll and 70 s stall rule, the 24 h `needs_choice` expiry, the 30 s scan nudge and 2 minute import wait, door backoff) runs on `clock.rs` and is tested with `#[tokio::test(start_paused)]`, never wall-clock.

Live proofs: any probe daemon runs with `audio = null`, MPRIS off and `[store].enable = false`, and with `[acquire].web_subdir = "Web/_acquire-test"` so a proof never leaves a track in his library; it ends with `acquire remove` and an observed empty directory.

### 5.2 Wire: the fetch unit, and the door

Local (option A, and the inside of option B):

- Request: the daemon writes `<staging>/<id>/request.json`, then starts `hypodj-fetch@<id>.service` (`systemctl start`, by argv). The instance name is the job id and is the ONLY input the unit takes; it names the one file the helper will read. The helper trusts nothing about how it was started: it re-checks the instance against the canonical-id pattern, re-validates the request itself (site allowlist, resolved address, caps), and refuses on any mismatch.

```
{"v":1,"id":"yt-oNQ6r1tdzTc","kind":"url","url":"https://www.youtube.com/watch?v=oNQ6r1tdzTc","collection":false}
```

- The helper recomputes the id from the URL and refuses a mismatch, so a request file cannot aim one id at another target.
- Status: the helper appends JSON lines to `<staging>/<id>/status`; the daemon reads them (inotify, or a 2 s tick only while a job is live).

```
{"v":1,"id":"yt-oNQ6r1tdzTc","state":"fetching","pct":62,"bytes":34900000,"of":55690000,"title":"Algarve DJ Curates the Deepest Afro House Set"}
{"v":1,"id":"...","state":"fetched","files":["Algarve DJ ... [yt-oNQ6r1tdzTc].opus"],"duration_s":3315,"codec":"opus","uploader":"SubsoloFM"}
{"v":1,"id":"...","state":"failed","stage":"resolving","kind":"bot_check","retryable":true,"message":"YouTube asked for sign-in"}
```

- The unit: `User=<hypodj user>`, `ExecStart=hypodj-fetch run %i`, `NoNewPrivileges`, `ProtectSystem=strict`, `ProtectHome=yes`, `PrivateTmp`, `ReadWritePaths=<staging>` only (in B also the `Web/` subtree), `RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX`, `IPAddressDeny=` loopback, RFC 1918, CGNAT, link-local, unique-local, with `IPAddressAllow=127.0.0.53 127.0.0.54` so the resolver stub still answers, `MemoryMax=1G`, `TasksMax`, `CPUWeight=20`, `Nice=10`, `IOSchedulingClass=idle`. It cannot read his home, the MPD socket's host loopback, or gpud's socket.

Door (option B only): `ssh -T -i <identity> -o BatchMode=yes -o IdentitiesOnly=yes -o IdentityAgent=none -o ConnectTimeout=5 -o UserKnownHostsFile=<pinned> -o StrictHostKeyChecking=yes <ssh_target>`, spawned by argv. The key's `authorized_keys` entry is `command="<store path>/bin/hypodj-fetch door",restrict`. One JSON line on stdin, at most 4 KB, then EOF: the request above with `"op":"submit"`, or `status`, `follow` (one line per change, ends at a terminal state), `cancel`, `remove`, `finish_release`. The door writes the same request file and starts the same unit, locally on the media server, and moves the result into the library itself.

slskd: its documented HTTP API with an `X-API-Key` header over TLS (the configured slskd URL). Calls used: create search, read search responses, enqueue files for a user, read that user's transfers, cancel. No other slskd surface is touched.

### 5.3 Wire: gpud extraction

One `generate` on the existing protocol: system turn stating the task and the exact output shape, three few-shot pairs, the user sentence; `max_tokens` 48, temperature 0, seed 0, `stop` on newline. Expected output one line: `artist=<..>; title=<..>; scope=album|track`. Parsed strictly; any token not present in the sentence (case-folded) -> discard the extraction and fall back to raw text. Deadline 12 s for this leg: on `Warming` the echo is produced from the raw text at once and marked "via rules"; the user is not made to wait for a model reload to confirm a search string he typed himself.

### 5.4 Errors and retries

- Executor missing (`hypodj-fetch@.service` not installed, or the door unreachable): fail at once with `sandbox_missing` or "executor unreachable - not started". No hidden outbox. URL acquisition never falls back to running yt-dlp unsandboxed in the daemon.
- Inside a fetch, `network` and `tool_error` retry three times (30 s, 2 min, 10 min). `bot_check`, `solver`, `unavailable`, `unsupported_url`, `too_large` never auto-retry.
- Delivery failure (library path away, EIO on the soft mount, rename refused): the job is `staged{waiting: library}`; retry on a backoff of 30 s doubling to 10 min and on network change; the fetched bytes are kept. A partial `.part` file in the library is removed before each retry.
- Navidrome does not show the file within 2 minutes after a `startScan`: `landed_unverified`, files stay, `acquire status` re-checks on demand.
- slskd: unreachable -> `slskd_down`, nothing started. Lone failed file -> re-enqueue once; stall -> cancel and next identical rip; none -> `needs_choice`.
- gpud: `busy`, `paused`, absent socket, timeout, `Warming` -> fall back to raw text. Never blocks an acquisition; never an error to the user.
- Station probe fails after a successful resolve: do not save; show the URL tried and why.
- Daemon shutdown: every follower and poller selects on the existing shutdown token; a door follower kills its `ssh` child (`kill_on_drop`). A running fetch unit is left alone (it is not the daemon's child) and is re-attached at start. Daemon start with an empty `acquire.toml` does nothing at all.
- Door follower (B): reconnect 5 s doubling to 5 min, bounded by the job's lifetime, stale after 48 h without contact.

### 5.5 Security

- Two allowlists, the helper's authoritative. The daemon classifies for a good echo; `hypodj-fetch` re-parses the URL and applies its own site table before anything runs. Unknown hosts are refused, with no override flag. yt-dlp runs with `use-extractors` set to exactly the allowed sites' extractors, so the generic extractor (fetch any page, follow what it finds) is off by construction, not by URL filtering.
- **SSRF: validate the resolved ADDRESS, not the name, and connect to what was validated.** A public DNS name can resolve to 127.0.0.1, an RFC 1918 or tailnet address, or change between check and connect (rebinding). The probe runs inside the daemon on the dev workstation, next to 127.0.0.1:6600, gpud and everything else on loopback, so a name check alone would let a typed or pasted URL reach them. The one fetch primitive every probe and resolver rung uses (`station_resolve::pinned_get`):
  1. Parse the URL: http or https only, no userinfo, port 80 / 443 or absent. An IP-literal host is validated directly by step 3.
  2. Resolve the host ONCE (`tokio::net::lookup_host`), collecting every A and AAAA answer.
  3. Reject unless EVERY answer is a global unicast address. Denied: loopback (127/8, ::1), RFC 1918, CGNAT 100.64/10 (the tailnet), link-local (169.254/16, fe80::/10), unique-local fc00::/7, unspecified, multicast, broadcast, documentation ranges, and IPv4-mapped or NAT64 forms of any of these (unmap before checking). One denied answer rejects the whole name.
  4. Connect to a validated IP itself: a per-request reqwest client built with `resolve(host, addr)` so the socket goes to the checked address while TLS SNI and the Host header keep the name. No second lookup happens, so rebinding has nothing to race.
  5. Automatic redirects are OFF (`redirect::Policy::none()`). A 3xx is read by hand and its `Location` goes back to step 1 as a new URL, at most 3 hops. The same applies to every derived URL: a `.pls` / `.m3u` entry, an HLS variant line, a scraped link.
  6. Proxy environment variables are ignored (`no_proxy()` on the client), so the pin cannot be routed around.
  The address predicate is a pure function with a table test (each denied range, a mapped loopback, a name with one good and one bad answer). What gets SAVED is still the name-based URL: mpv re-resolves at play time, which is the pre-existing trust of any saved station and of `station add` today; this rule closes the daemon-side probe, not playback.
- The same rule for yt-dlp, enforced where it can be. yt-dlp cannot be pinned to one address across its own redirects and CDN hosts, and its solver executes the site's JavaScript, so its bound is the unit: before starting, the helper resolves the URL's host and refuses on any non-global answer; at connect time the SYSTEM unit's `IPAddressDeny` blocks loopback, private, CGNAT and link-local destinations. S1 measured that this filter is silently absent on a transient USER unit (a listener on 127.0.0.1 answered 200 from inside one), which is why the job is a system templated unit in both options and why "accept it and rely on the extractor allowlist" was rejected: with remote JavaScript in the loop, the sandbox is the control, not a nicety. The proof is an observation: a job aimed at a test name resolving to 127.0.0.1 fails with a connect error, and a `curl` of 127.0.0.1:6600 from inside the unit fails.
- No shell interpolation anywhere: children are spawned by argv; requests are JSON data in a file or on stdin; the URL is always a single argv element after the option terminator; `ignore-config` and `no-exec` keep yt-dlp from running anything it is told to by a file or an option.
- The sandbox writes only staging. The library is written by the daemon (A) or by the door after the unit exits (B), from a path it built itself: fixed template, path separators and leading dots stripped, the final path checked to be inside `<library>/<web_subdir>` before the rename.
- Secrets: the slskd API key (and in B the ssh identity) are files readable by the user service only, loaded by path, never logged, never echoed in an error. The fetch unit has no access to either.
- Said plainly about the start grant: the polkit rule means ANY process running as that user can write a request file and start a fetch unit, not just the hypodj daemon. That is why the helper re-validates everything and why the unit can reach only allowlisted sites and write only its scratch dir. The grant bounds damage (a fetch of an allowlisted URL into scratch); it is not a security boundary and nothing here pretends it separates hypodj from other programs of the same user.
- `slskd.rs` calls and Navidrome's `startScan` are direct server writes outside the journal. They are reachable only from the human `acquire` verb after its confirm: never a `plan::Action`, never a `dj-mcp` tool, and `startScan` is not exposed as a verb of its own.
- The slskd API key is read from its sops file at each use, held only for the request, and never stored in the job table. It never appears in a log line, a status line, an `ACK`, or an error: slskd errors are rendered from status code and a fixed message, not from the request or its headers, and a test feeds the renderer an error that embeds the key (URL, header dump, reqwest error text) and asserts the output does not contain it.
- The MPD socket is unauthenticated and stays so. What bounds acquisition is that it is confirm-gated, absent from `dj-mcp` and unreachable from a plan (3.3, tested), sandboxed, capped (one fetch at a time, size and count caps, allowlist), and every job is listed and removable. A bound on damage, not a security boundary.

### 5.6 Resource kindness, quantified

Idle (no sentence, no job), both options:

- hypodj host: 0 extra processes, 0 connections, 0 timers. gpud is a socket held by systemd. The fetch template is a unit file, not a process.
- The media server: nothing in A; in B likewise nothing until a job.

Per request on the hypodj host:

- URL sentence: one regex pass and a table lookup, microseconds, 0 model calls. Compare today's 4 to 18 s and about 1 CPU-s for a refusal.
- Station: 2 to 4 GETs under 100 KB total, one Subsonic list + create.
- Fuzzy release sentence: at most one `generate`: about 0.16 CPU-s and 6 GPU-s warm; plus 4 to 5 CPU-s and about 9.5 s wall if the model was evicted; about 4.1 GB resident for at most 300 s afterwards. Skipped when gpud answers busy or warming, and by gpud's own policy on battery only if the guest were batch (hypodj is interactive).
- Release job: API polls every 10 s while live, a few KB each.

A URL fetch:

- Option A, on the laptop: one yt-dlp process plus the solver runtime for a few seconds, remux only; `CPUWeight=20`, `Nice=10`, idle I/O, `MemoryMax=1G`; 53 MB down and 53 MB up to the NAS for the example; staging disk until delivered. Energy on battery is unmeasured (S8).
- Option B: none of that on the laptop; one idle ssh session while the job is live.
- Caps in both: one fetch at a time, 2 GB per file, 50 items per collection.

What yields, and when:

- On battery: in A, admission (3.9) defers everything but a small single item; in B nothing needs to. gpud serves interactive asks only.
- Memory or I/O pressure on the laptop: A defers the start and the unit loses every scheduling contest once running; gpud answers `busy` or evicts, and acquire falls back to rules.
- NAS busy: in A the NAS only receives a file over NFS and a scan; in B the job is idle-class there.
- Lid closed or away: A pauses and resumes, or holds the file in staging; B carries on unattended.

What each yield costs is stated in 3.9: latency.

## 6. Spike plan (re-derived; riskiest unknown first)

Ids S1 to S7 keep their meaning so results recorded under "Spike results" still line up. S4 changes status; S8 to S11 are new. Order to run: S8, S9, S4, S2, S10, S3, S11, S5, S6, S7.

**S8 (new, first) - The sandboxed fetch unit on the hypodj host.** Option A lives or dies here, and B needs the same unit on the media server.
- Question: a SYSTEM templated unit, started by the user through a polkit rule scoped to the template, (a) enforces `IPAddressDeny` (a loopback listener is unreachable from inside, while DNS through the stub still resolves), (b) downloads the example as format 251 with the pinned solver and no solver error, (c) stays under `some avg10` 10 on memory and io, and (d) on battery costs a measured, small energy (RAPL or the battery's `energy_now` delta over the run).
- Falsified if: the filter cannot be made to hold with DNS working, or the solver cannot run under `ProtectSystem=strict` with no home.

**S9 (new) - Delivering into the library over NFS.** Decides A against B together with S2 and S4.
- Question: a file copied to `/mnt/nas/Music/Web/_acquire-test/` and renamed is seen by Navidrome (with or without `startScan`), with a group and mode Navidrome can read, within 2 minutes; a rename of a folder slskd created works from the laptop; a dropped tailnet mid-copy yields an error and a clean retry, not a hang or a torn file; the `.staging` dot-directory under `Web/` is not scanned.
- Measure: `getScanStatus`, `search3`, `stat` on the NAS side, a copy with the interface taken down.

**S1 - Does YouTube serve the fetch?** Partly answered (see Spike results): yes from the media server on the home IP, 1 of 5 tries, with a solver failure that makes the pinned solver a packaging requirement. Still open: the remaining tries, and the same from the dev workstation on a non-home network (folded into S8).

**S2 - Does an opus web rip behave as a first-class library track?** Unchanged. A remuxed `.opus` with embedded cover and the 3.6 tags imports with the intended artist / album / cover, plays through hypodj with seek, and does not upset the analysis worker (55 min may trip the over-long guard). Falsified if cover or tags are lost (then m4a 140 becomes the default). Its numbers also feed the A or B pick.

**S3 - BBC streams through hypodj.** Unchanged. The `a.files` nonuk URL plays 15 minutes on a null-audio probe daemon and survives a reconnect; the template holds for 5 more service ids; do `uk` variant segments serve from Portugal.

**S4 - The door's latency and the follow stream.** No longer on the critical path of option A; it is now one of the inputs that decide A against B, and is obsolete only if A is picked outright. Question as before: submit under 1 s on LAN and 2 s on the tailnet; a follow session survives 30 idle minutes and a dead one is noticed within 60 s of a suspend.

**S10 (new) - slskd over its API from hypodj.**
- Question: with an API key, search, responses, enqueue, transfer state and cancel all work against the configured slskd URL, and the in-process ranking picks the same folder as `slskd-search.sh` on 10 recorded searches.
- Falsified if: the API key route is not enabled in his slskd config or a needed call is only reachable with the web token.

**S11 (new) - gpud guest plumbing.**
- Question: today's worker ignores unknown request fields (`guest`, `class`); one socket unit with two `ListenStream` paths activates the same service from either; `SO_PEERCRED` pid maps to the caller's unit for a user service.

**S5 - Does gpud earn its place in acquire?** Unchanged: 40 no-URL sentences, rules alone against rules plus extraction, usable = right release in slskd's top 5; gpud leg dropped from v1 if rules reach 90 percent.

**S6 - Can Soulseek be auto-picked?** Unchanged: replay the last 20 `DONE` rows of `music-tracker/queue.csv`; at least 16 of 20 and never an incomplete folder, else always `needs_choice`.

**S7 - gpud's caps.** Unchanged: 6G / 8G on the slice with a granite load and a transcription from the voice app, alone and overlapping; no `oom_kill`.

## 7. Implementation units (each lands on its own)

Owner tags: [hypodj] = the hypodj lead session, in the hypodj repo; [gpud] = the gpud repo; [voice] = the voice app's repo; [os] = the host configuration, this side.

Common to both executor options:

1. [hypodj] **`hypodj-nl::acquire` parser + site table**, pure, wired nowhere. Tests: the 11-sentence table of section 2 and the "download this album" ownership cases. MANDATORY here, before any verb exists to protect: (a) a `hypodj-mcp` test that the tool catalog has no tool whose name or emitted wire line is `acquire`, `station`, `nl`, or anything naming slskd or a library scan; (b) a `hypodj-core` handler test that a plan cannot execute a held acquire verb: mint a held token through the `nl` arm, arm every `Action` variant via `plan add` (including string selectors carrying the token and the words `nl confirm`), run them through `run_action_outcome`, assert the token is still pending and the executor stub saw zero calls; (c) the parser's signature accepts only the raw request string.
2. [hypodj] **AddStation from a sentence**: `station_resolve.rs` with `pinned_get` and its address-predicate table test, the held-verb entry, confirm -> existing `station add`. No executor, no NAS change. Live proof on a probe daemon: the BBC sentence saves and plays, `station rm` removes it, and a URL whose name resolves to 127.0.0.1 answers "refused: resolves to a local address".
3. [hypodj] **`hypodj-fetch` + the sandbox module**: the bin crate, the pinned yt-dlp and solver, `nixosModules` template and polkit rule, the flake check. Provable with no daemon: write a request file, start the unit, read the status file.
4. [hypodj] **`headroom.rs`**: move mir's battery and MemAvailable readers to a shared module that both mir and acquire call (one implementation, no fork); the PSI reader is added there. Pure refactor, mir's behaviour unchanged and its tests still pass.
5. [hypodj] **`acquire` verb, job table, admission, `Executor` trait** with a stub executor; fake-clocked tests for deferral, expiry and re-attach; the store-disjointness validation and its test.

The executor (one of, per the 4.1 rule; the other can follow as config):

6A. [hypodj] **`LocalExecutor` + delivery + Navidrome proof** (`start_scan`, `scan_status` in `subsonic.rs`). [os] import the sandbox module on the dev workstation, set `library_dir = /mnt/nas/Music`. Live proof: the example URL into `Web/_acquire-test/`, an observed `song/<id>`, then `acquire remove` listing the exact path and count.
6B. [hypodj] **`DoorExecutor` + `hypodj-fetch door`**. [os] import the sandbox module on the media server, the forced-command key through sops, the pinned host key. Same live proof.

Soulseek:

7. [hypodj] **`slskd.rs`** client and ranking, tested on captured responses, with the key-redaction test of 5.5; reachable only from the human verb. [os] an slskd API key in sops, exposed to hypodj as a file.
8. [hypodj] **AcquireRelease + AcquireCurrent**: frames in the parser, ownership disambiguation for "download X", `needs_choice` and `acquire pick`, the finish step through the executor.

gpud as its own package (independent of 1 to 8; can start today):

9. [gpud] **Module with guests, dual socket, own slice and caps** (4.4 step 1).
10. [voice] **`manageUnit` option** (step 2). [os] **the one-generation switch**: gpud input, `home/gpud.nix`, the voice app pointed at `gpud.service` (step 3).
11. [voice] guest declaration, unit definitions removed (step 4). [hypodj] guest declaration, `HYPODJ_GPU_SOCKET` (step 5). [gpud] legacy path dropped (step 6).
12. [gpud] `class` scheduling and `onBattery` policy.

Optional or deferred:

13. [hypodj] **Extraction leg**, only if S5 says it earns it.
14. [hypodj] **Status-line segment in dj-gui**: DEFERRED, after `agents/tui-art-badge` merges.
15. [gpud] **MTP spike** (4.5), its own track.
16. [os] **media-get skill**: once 8 is proven, its music half becomes "ask hypodj"; the film and TV half is untouched.

Units 2, 4 and 9 have no prerequisites. 1 then 3 then 5 then 6A or 6B is the URL path. 7 then 8 is the Soulseek path.

## Open decisions for Guilherme (revision 3)

Only the ones that are his; everything else above is decided, and the executor host is decided by the 4.1 rule once the spikes report.

1. **If the numbers do not separate A from B**: both work and it comes down to taste - a laptop that does its own fetching and waits for a plug (A), or a NAS that works unattended at the price of a second deployment and a key (B). The design defaults to A in a tie, because that is what he first asked for and it is one package on one host.
2. **Battery default in A**: small single fetches run on battery and everything else waits for AC (the default here), or nothing fetches on battery, or everything does.
3. **Fetching on foreign networks** (A only): away from home, fetch from whatever network the laptop is on and deliver when the library is reachable (the default here), or wait until home.
4. **Web rips inside the main library?** They live under `Music/Web/` in the same Navidrome library, so the endless walk and radio may pick a 55 minute YouTube set. Alternative: keep them out of autonomous picks while still searchable and playable on request.
5. **Soulseek from one sentence**: when the top result is unambiguous, start the transfer straight after his confirm (the default here), or always show the candidates first.
6. **BBC quality**: the `nonuk` 96k stream is what the BBC serves to Portugal. If S3 shows the `uk` 320k variant is reachable, using it is a terms question, not an engineering one.
7. **Agents and stations**: stay human-only (the default here), or build the journaled `AddStation` Action with its real retraction.
8. **The media-get skill's music half and `music-tracker/queue.csv`**: retire them once hypodj covers the path (hypodj keeps its own manifest per job), or keep the CSV log alive as well.

## 8. Spike results

**S1 (2026-12-04, the media server, yt-dlp 2026.10.26 from nixpkgs, no cookies, direct home IP)**
- YouTube: VERIFIED for the example. `-f 251` downloaded `oNQ6r1tdzTc` in 16 s wall, 55688365 bytes webm/opus, rc 0. Tries so far: 1 of the planned 5 across two days.
- Risk found: yt-dlp's JS challenge solver failed (`deno` provider: `TypeError: a.addOnDisposeCallback is not a function`; "Signature solving failed", "n challenge solving failed: Some formats may be missing"). Format 251 still served. The packaged yt-dlp needs a matching EJS solver distribution and JS runtime, or formats will disappear as YouTube tightens. Treat this as a packaging requirement of the door, pinned and tested.
- `IPAddressDeny` on a transient USER unit: NOT ENFORCED. Against a real `python -m http.server` listener on 127.0.0.1:18977, the control returned 200 and the unit with `IPAddressDeny=127.0.0.0/8` also returned 200 (rc 0). Consequence (per 5.5 fallback): acquisition jobs run as a SYSTEM templated unit (e.g. `media-acquire@.service`) where the BPF IP filter applies; the door starts it through a narrow polkit or sudo rule scoped to that template.

**S2 to S7 (2026-12-04, run from the dev workstation, the media server reached over the tailnet; probe daemon on 127.0.0.1:16601 with `HYPODJ_AUDIO=null`, MPRIS off, `[store].enable = false`, throwaway state dir, torn down afterwards). Context change during the run: acquisition is now planned on the hypodj host (the dev workstation) writing to `/mnt/nas/Music` over NFS, so S2 was run that way; S4 (the NAS door) was dropped and then restored for comparison.**

**S2 - opus web rip as a library track (rip on the dev workstation, written over NFS): VERIFIED for tags, cover, search, seek and removal; the mir worker is INCONCLUSIVE; two findings change the design.**
- Rip: yt-dlp 2026.10.26, `-f 251 -x audio-format opus`, embed-thumbnail (mutagen), the 3.6 mapping through parse-metadata. 14 s download, 55148540 bytes, `.opus` 3314.7 s, 133 kbit/s, 48 kHz stereo, embedded 1280x720 jpeg. The same EJS errors as S1 (`n challenge solving failed`, `Signature solving failed`) appeared and 251 was still served.
- Placed under `/mnt/nas/Music/Web/_acquire-test/SubsoloFM/`. `Web/` did not exist; the user owns `/mnt/nas/Music` (drwxrwxr-x), `mkdir` and `touch` over NFS worked, so there is no permission gap.
- Navidrome (journalctl -u navidrome on the media server): `Scanner: Completed processing folder ... audioCount=1 tracksImported=1 tracksMissing=0 folder=Web/_acquire-test/SubsoloFM` at 21:09:22. search3 through the probe (`search any "Afro House Set"`) returned song `7sitC3dAWukeV2ukWtAb7E`: Title and Album "Algarve DJ Curates the Deepest Afro House Set", Format 133kbps, Time 3314, X-Suffix opus, X-Type audio/ogg, X-SampleRate 48000, X-Channels 2.
- Cover: `albumart` on the probe returned `size: 106297`, byte-for-byte the length of the embedded `METADATA_BLOCK_PICTURE` jpeg, so the embedded cover is served.
- Seek on the probe (null audio): `seekcur 1800` gave elapsed 1800.000, `+30` gave 1830, `3000` and `3300` gave exact values. A `seekcur` issued the instant after `play` failed with `ACK [5@0] {seek} player backend: Raw(-12)` because the 55 MB stream had not opened yet (about 8 s over this link); the same call after it opened worked. A client must wait for `elapsed > 0`.
- FINDING 1, write-in-place triggers a premature scan: the Navidrome watcher scanned the folder 14 s into the copy (21:04:47, `audioCount=1 ... tracksImported=0`, a partial file) and only imported at 21:09:22 once the write ended. The copy of 55148540 bytes took 4 min 44 s (21:04:33 to 21:09:17, about 194 KB/s) because the media server is not on this machine's LAN here; it also cost the probe a 4.4 s "server unreachable" flap at 21:06:41 and inflated the concurrent S4 timings (below). Rule: the acquire step must stage on local disk, copy under a non-audio name (for example `.partial` inside the target folder) and rename in place, so the first scan Navidrome sees is a whole file. NOT tested here: that a rename of `x.opus.partial` to `x.opus` triggers exactly one good scan.
- FINDING 2, tag mapping defects in 3.6 as implemented with yt-dlp: (a) the `uploader` field carries a trailing space ("SubsoloFM "), so artist and albumartist have it, the folder became `SubsoloFM /`, and `find artist "SubsoloFM"` returned nothing; trim every mapped field and the path component. (b) the Vorbis `comment` key is the same field as DESCRIPTION: the source URL landed as `DESCRIPTION=https://...` beside the video's full description text, and Navidrome shows the description as Comment. Put the URL only in `SOURCE_URL`. (c) `genre=Music` comes from the YouTube category; drop or map it. `SOURCE_URL`, `SOURCE_ID`, `date` (20261126) and `album` came through as designed.
- Leading-dot state dir: a 5 s opus snippet in `/mnt/nas/Music/.acquire-dottest/` produced no Navidrome log line for 12 minutes, and the later deletion scan listed 4 targets (the three test paths and the library root), none of them the dot dir. Not scanned. (Navidrome also logs `Option 'ScanExclude' is not recognized and will be ignored`, so that option is not a fallback.)
- mir worker: INCONCLUSIVE. `hypodj-mir` is a nightly system unit on the media server (03:30, last pass wrote 214, failed 25) that the user cannot start (`/var/lib/hypodj-mir` is permission denied) and the track was deleted before the next run, so no log line for it exists. By the documented rule (`max-track-seconds 2700` in the live ExecStart, "refused before any child loads it and recorded as `too_long`") a 3314 s track gets no feature file; that is expected, not observed. Anything over 45 minutes, which a DJ set is, will be unanalysed.
- Removal: deleted `Web/_acquire-test`, `.acquire-dottest` and the `Web` directory I created. Navidrome logged `Scanner: Target folder does not exist` for the three paths, finished `Completed processing folder ... folder=.` at 21:18:14, and `search any "Afro House Set"` then returned 0 songs.

**S3 - BBC 1Xtra through hypodj: VERIFIED for playback, reconnect and the template; the `uk` 320k variant is NOT reachable from Portugal.**
- `station add <nonuk pc_hd_abr_v2 bbc_1xtra.m3u8> "ZZ acquire-probe 1Xtra"` answered `X-Station: created`; `add <url>` then `play 0` on the probe. Sampled every 30 s for 912 s (15.2 min): 31 of 31 samples `state=play`, elapsed advanced about 30 s per 30 s each time, no stall candidate, `err=None`. The status Title changed with the tracks on air ("Hold On (Bacardi Yardi)", then "Nakupenda - I Love You (KEVIN LNDN Remix)", then "Dali"), so HLS timed metadata gives now-playing with no ICY.
- Reconnect: at t=450 s `stop`, then `play 0`: elapsed passed 1 s after 10.0 s (poll granularity 1 s), playback continued normally afterwards.
- `uk` variant: the master answers 200 (BANDWIDTH 339200, `mp4a.40.2`) but its variant `http://as-hls-uk-live.akamaized.net/pool_92079267/live/uk/bbc_1xtra/bbc_1xtra.isml/bbc_1xtra-audio%3d320000.norewind.m3u8` answers `403 Access Denied` (Akamai reference page) from Portugal, so no segment can be fetched. Open decision 4 is closed by fact: 320k is not available outside the UK; stay on `nonuk` 96k.
- Template on 8 more ids, each master 200 with BANDWIDTH 101760, media playlist 200, first segment 200 and 81592 bytes (different `.ts` per id, md5 differs): `bbc_radio_one`, `bbc_radio_two`, `bbc_radio_three`, `bbc_radio_fourfm`, `bbc_asian_network`, `bbc_radio_scotland_fm`, `bbc_radio_cymru_2`, `bbc_6music`. A made-up `bbc_made_up_xyz` answers 404. So the URL validates the id for free, as designed.
- Name lookup defect: `rms.api.bbc.co.uk/v2/networks/<id>` gave `long_title` for 6 of the 8 (BBC Radio 1, 2, 3, Asian Network, Cymru 2, 6 Music) but `none` for `bbc_radio_fourfm` and `bbc_radio_scotland_fm`; the rms ids are `bbc_radio_four` and `bbc_radio_scotland` (both answered). The sounds-page service id and the rms network id are not always the same string, so the name fallback (the id) must be reachable and a missing name must not fail the add.
- Not measured: station art identity (only the name was exercised).
- Stations written to the real Navidrome by this session: exactly one, `ZZ acquire-probe 1Xtra` (the URL above, no homepageUrl, created about 21:01). My `station rm` at about 21:17 answered `no such station`: it was already gone, removed by another session. `BBC Radio 1Xtra` was never touched by this run.

**S4 - the NAS door: tailnet VERIFIED, LAN NOT MEASURED, suspend NOT MEASURED.**
- Throwaway ed25519 key, `restrict,command="/run/current-system/sw/bin/bash /tmp/acq-stub.sh"` entry in a newly created `~/.ssh/authorized_keys` on the media server (the file did not exist; sshd also reads `/etc/ssh/authorized_keys.d/%u`). The stub reads one line and answers one JSON line, so this times the transport, not the real door (a real door adds jq or Python start, a few hundred ms). Options: `IdentitiesOnly=yes IdentityAgent=none BatchMode=yes`. Both key and entry are removed (see the end of this section).
- Tailnet (100.80.162.123, direct path, `tailscale ping` 82 ms), 20 submits, one new ssh session each: min 0.946 s, median 1.021 s, p90 1.282 s, max 1.487 s. Under 2 s on every one.
- Contention matters: the same 20 submits while the 55 MB NFS copy of S2 saturated the uplink gave min 3.400, median 4.832, p90 9.681, max 11.767 s. A submit queued behind a large upload on the same link is slow.
- LAN: the media server has a LAN address in 192.168.1.0/24, but this laptop is currently on a different 192.168.1.0/24 network (`ping` 100% loss, `No route to host`), so the LAN number cannot be taken from here.
- ControlMaster (`ControlPersist=20`): first call (setup) 1.816 s, then 20 submits median 0.257 s, p90 0.324 s, max 0.339 s. The falsifier "connection setup dominates" is TRUE on this path (about 0.76 s of the 1.02 s is setup), but the criterion (under 2 s) holds without it.
- Idle follow, `ServerAliveInterval=15 ServerAliveCountMax=3`: run 1 died at 890 s with `Timeout, server 100.80.162.123 not responding.` (the tailnet path was unreachable for the 45 s window around 21:21:48, during heavy slskd searching). That is also a measured dead-detection time: 45 s, inside the 60 s target. Run 2 (21:30:54 to 22:00:54): one line at start, no traffic for 1800 s, the line `{"state":"done"}` arrived exactly 1800 s later and ssh exited cleanly, so a 30-minute idle follow survives. Keepalives are what make the dead case visible; without them a dead follow would hang silently.
- Suspend and detect-dead-after-suspend: NOT MEASURED (the laptop was in use and was not suspended).

**S5 - does gpud earn its place: NOT VERIFIED that rules alone reach 90 percent; gpud lifts usable by 27.5 points but arms wrong-but-grounded searches, so the "zero wrong" falsifier fails.**
- 40 sentences, no URL, each with an acquire frame (add/acquire/get me a copy of/find ... on soulseek/download): 20 plain ("X by Y", "Y - X") and 20 conversational. Rules prototype: strip frame words, split `X by Y` or `Y - X` when at most 9 words and no comma, else the stripped text is used as is and the sentence is routed to gpud. Usable = the right release (all title tokens and an artist token, accents folded) within the first 5 rows `slskd-search.sh` ranks. Search only, never enqueued.
- Rules only: 20 of 40 usable (50 percent): plain 19 of 20, conversational 1 of 20. The one plain miss ("Aphex Twin Selected Ambient Works 85-92") returned zero responses from the network, and so did "Aphex Twin Selected Ambient Works" on a fresh retry: a network or server filter, not a rules fault.
- Rules plus gpud extraction: 31 of 40 (77.5 percent): plain 19 of 20 (not routed), conversational 12 of 20. Lift +11 sentences, +27.5 points (threshold 10).
- Wrong-but-grounded extractions (every token present in the sentence, so the grounding check passes, yet the field is wrong): 5 of the 20 routed. 21 `title=Burial; scope=track` (artist put in title, wrong scope); 22 `title=first` ("the first Portishead album"); 24 `title=Talk Talk` (artist put in title); 34 `scope=track` for an album; 38 `title=self-titled`. Another 6 returned artist only or nothing (23, 30 artist only; 27, 37 `?;?`; 26 title truncated to "Selected Ambient Works"). So the dangerous class is not zero. Grounding does not catch role swaps.
- Cost per extraction on the live gpud: median wall 1.77 s warm (max 3.13 s, first of the run 3.13 s after the model was loaded by a test generate that took 16.8 s cold), CPU mean 0.075 s, GPU mean 1.69 s.
- Unknown field: a `generate` carrying `"class":"interactive"` and another carrying `"zzz_unknown":1` both returned `type: done` with the same text, no error. VERIFIED: today's worker ignores an unknown `class`.
- Effect on the design: gpud leg stays in, but its output is a SUGGESTION shown in the echo ("search: Burial"), never a silent override; a role-swap check (an extracted artist must not equal the extracted title, `scope` defaults to album and an extracted `track` must be echoed) and fall back to the raw text when either field is `?`. Because slskd search needs every word to match, conversational raw text almost never returns anything (1 of 20): the extraction is what makes those sentences work at all.

**S6 - auto-pick against the last 20 DONE rows: NOT VERIFIED (12 of 20, needs 16), but the "never incomplete" half holds.**
- Rows are the last 20 lines of `queue.csv` ending `-> DONE`. Search only. Rule: top ranked row, `vs` = `=`, no `!`, all title tokens in the folder path. "Taken" = the queue note plus bit depth and sample rate read with ffprobe from the folder on `/mnt/nas/Music`.
- Matches (12, two with an unverifiable edition): Gling-Gló, A Silver Mt. Zion (2000 CD), Poem 1 (24-bit), Leila, In the Fishtank 15, Stackridge (2001 Japan CD, as noted), Laura Nyro, Satie/Rogé (1984 CD), Seong-Jin Cho Debussy (2017), Tesseract, plus Mark Fry (picked "Bernie Grundman AA Master Tape Lacquer", note says "Master Tape Transfer") and Aphex Twin 26 Mixes for Cash (`?/?`) as plausible but unconfirmed.
- Wrong picks (6), all complete and unflagged, so none was a `-N` or `!` row: Loukeman Sd-2 (taken 44.1/24, picked a 16-bit folder), Kate Bush Never for Ever (taken 16-bit, picked a 24/44100 folder), Hood (taken the 1998 CD, picked a `WEB-FLAC-1997` scene release), Spirit Blue ps + dm (taken 96000/24, picked 16/44100), Joe Harvey-Whyte and Bobby Lee Last Ride (picked 24/48000, taken 16-bit), Crash Landing on You OST (he took 2 tracks; the rule would start CD1, 8 files).
- No pick (2, correct to hold back): The Brian Jonestown Massacre (the top row was a different album, "Give It Back!"), Rain Tree Crow (top rows were Graham Coxon albums).
- Effect: the unambiguous-top-row idea works for a plain release and fails on edition, bit depth, remaster and web-vs-CD, none of which the `=` and `!` rules see. Either the rule gains an edition and bit-depth preference (prefer the row whose year matches the requested release and CD over WEB, show 24-bit as such), or v1 keeps `needs_choice` for everything, which the design already allows. Zero incomplete or flagged picks in 20.

**S7 - gpud caps: VERIFIED that 6G/8G is never approached; FINDING that the cgroup cap does not see the model weights.**
- Throwaway drop-in `[Service] MemoryHigh=6G MemoryMax=8G` on the gpud service (put in a runtime drop-in under `/run/user/1000/systemd/user/`, not in the home directory), `daemon-reload`, `systemctl user show` read back `MemoryHigh=6442450944 MemoryMax=8589934592`. Each case started from a stopped service (cold load), `memory.peak` reset after start, read from the service cgroup.
- Generate alone (granite-4.2-3b, cold, 12.5 s): `memory.peak` 349 MB, gpud `status` resident_mb 3920.
- Transcribe alone (whisper-large-v3-turbo, 30 s clip of music so the text came back empty; cost cpu 0.40 s gpu 3.18 s; cold, 11.8 s): `memory.peak` 1.80 GB, resident_mb 2328.
- Overlapping (transcribe, a generate 3 s later): both `done`, transcribe 22.4 s, generate 20.1 s (alone 11.8 and 12.5), `memory.peak` 1.28 GB, resident_mb 5980 with both models loaded.
- `memory.events` at the end of every run: `high 0, max 0, oom 0, oom_kill 0`. No throttling.
- FINDING: resident_mb (3920 + 2328, summing to the 5980 seen overlapped) is device memory; the cgroup only charged 0.35 to 1.8 GB. So `MemoryHigh`/`MemoryMax` bound host-side memory only (page cache from the blob read, buffers); they cannot cap what the models occupy. The real bound on model memory stays gpud's own `reserve_mb` and MemAvailable sizing. The caps are still worth having as a backstop but 6G/8G is generous: the peaks suggest 3G/4G would not have fired, though only three runs back that. Also: the voice app's slice itself has a historical `memory.peak` of 17.8 GB and a nonzero `high` event count, because it also holds the voice app's jobs slice; a cap on that slice would hit the jobs, which is a reason for the planned separate `gpud.slice` rather than capping the voice app's slice.
- Speech was not used (a music clip transcribes to empty text), so the whisper decode memory for a long dense transcript is not measured.
- Teardown: drop-in directory removed, `daemon-reload`, `systemctl user show` back to `MemoryHigh=infinity MemoryMax=infinity DropInPaths=` (empty); gpud stopped again, so it is `inactive` with the socket listening, as it was before this session.

**Teardown of everything this run created:** probe daemon stopped (ports 16601 and 16602 closed); station `ZZ acquire-probe 1Xtra` gone; `Web/`, `Web/_acquire-test/` and `.acquire-dottest/` removed from `/mnt/nas/Music` and dropped by Navidrome; the ssh key pair and the `~/.ssh/authorized_keys` entry on the media server removed (the file did not exist before, and `ls` now answers No such file or directory), the stub `/tmp/acq-stub.sh` removed from the media server; the gpud drop-in removed; no `slskd` transfer was ever enqueued. Local scratch is in `/tmp/acq`.

**S8, S10, S11 (2026-12-04, run from the dev workstation; the media server reached over the tailnet only for the nix cache. Nothing appeared on screen, no audio, no sudo, no `systemd-run --system`.)**

**S8 - the sandboxed fetch unit on the hypodj host.** (a) enforcement VERIFIED in a NixOS VM; (b) cost VERIFIED for time, CPU, memory and pressure; (d) battery energy NOT MEASURED, so the S8 question as a whole is VERIFIED except for energy, which is INCONCLUSIVE.
- (a) Test: a throwaway `pkgs.testers.runNixOSTest` (nixpkgs from the system flake, kernel 6.18.63, systemd 260.5 in the VM), outside any repo, built with `nix build -L --cores 4 --max-jobs 1`, exit 0, "All checks passed". Result path (kept, the temp dir with its root is gone): `/nix/store/zahpi9bmknf3cyqccv1sygvswaizs5iy-vm-test-run-hypodj-fetch-sandbox`. First run hung because a `&` background listener held the test driver's shell open; the fix was `systemd-run --unit=srv-a` for the listeners (a test-harness lesson, not a design one).
- Unit `hypodj-fetch@.service` (Type oneshot, `User=alice`): `NoNewPrivileges`, `ProtectSystem=strict`, `ProtectHome`, `PrivateTmp`, `ReadWritePaths=/var/lib/hypodj-staging` (0700 alice), `RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX`, `IPAddressDeny=` 127.0.0.0/8 ::1/128 10/8 172.16/12 192.168/16 100.64/10 169.254/16 fe80::/10 fc00::/7, `IPAddressAllow=127.0.0.53 127.0.0.54`, `MemoryHigh=768M`, `MemoryMax=1G`, `TasksMax=256`, `CPUWeight=20`, `Nice=10`, `IOSchedulingClass=idle`. `systemctl show` read all of them back as set.
- Listeners: python `http.server` on 127.0.0.1:8001 and on the VM's private 192.168.1.1:8002. Control from outside the unit: both HTTP 200. From inside the unit (curl, 4 s cap): loopback `000` (refused), private `000` (refused). So `IPAddressDeny` IS enforced on a SYSTEM unit, closing the S1 gap for a user unit.
- DNS: `dig @127.0.0.53 probe.test` from inside the unit returned `192.0.2.7`, the same as the control, so allowing the two stub addresses inside the denied 127/8 works (allow wins over deny). `/etc` write: `Read-only file system`; staging write: ok; `NoNewPrivs: 1`.
- Polkit rule (section 5.1; action `org.freedesktop.systemd1.manage-units`, `subject.user == "alice"`, `verb == "start"`, unit regex `^hypodj-fetch@(yt|sc|bc|url|slsk)-[a-z0-9][a-z0-9-]{0,58}\.service$`): VERIFIED in the VM, run as alice with `--no-ask-password`. Allowed: `start hypodj-fetch@yt-onq6r1tdztc.service` rc 0 (the unit ran). Refused, each rc 1 "Access denied as the requested operation requires interactive authentication": `stop` and `restart` of a valid instance, instance prefix `evil-`, uppercase `yt-ABC`, `start sshd.service`, a 62-character instance. FINDING: job ids must be lowercase. The real YouTube id `yt-oNQ6r1tdzTc` has capitals and is REFUSED by this regex (confirmed: first attempt, rc 1), while `canonical_id` in 3.4 produces it verbatim. Either `canonical_id` lowercases the id into the unit instance (keeping the video id inside request.json), or the regex gains `A-Z`; but unit names are case-sensitive, so lowercasing would make two distinct YouTube ids collide, and widening the regex is the sound fix: `[A-Za-z0-9_-]` within the same length bound. Not re-run with the widened class here.
- Not covered by the VM: the pinned JS solver under `ProtectSystem=strict` with no home (S8 falsifier 2), and the real polkit agent-less path for a user session on the dev workstation (the VM's alice has no session; the rule matched on user, not on `subject.active`, so it should hold, but that is inferred).
- S8 re-run (widened regex `^hypodj-fetch@(yt|sc|bc|url|slsk)-[A-Za-z0-9][A-Za-z0-9_-]{0,58}\.service$`, throwaway nixosTest, 2026-12-04): VERIFIED. As alice, `start` of `yt-oNQ6r1tdzTc` and `yt-a_b-C9` was authorised (the unit ran; its job failed only because the sandboxed curl to 127.0.0.1 timed out, which is the intended block). Refused with "Access denied": `yt-`, `zz-abc`, a 70-character id, and `stop` of a valid instance. Loopback listener: control curl from outside succeeded, curl inside the unit timed out.
- (b) Cost on the dev workstation, example fetch, nixpkgs yt-dlp, `-f 251` then ffmpeg `-c copy` remux with the 3.6 tags (SOURCE_URL, SOURCE_ID, ACQUIRED_BY; thumbnail embed not done here, S2 did it with mutagen). Run as `systemd-run --user --scope -p CPUWeight=20 nice -n 10 ...` (`Nice=` is rejected for a scope: "Unknown assignment: Nice=10", so nice is applied by the wrapper), user scope only, on AC (ACAD online, battery 54 percent, charging).
  - Run 1 (tools resolved by `nix-shell` inside the scope): wall 18.8 s (yt-dlp 18.5 s, remux 0.31 s), cgroup `cpu.stat` usage 4.31 CPU-s (user 3.62, system 0.69), `memory.peak` 998 MB. This includes the nix-shell evaluation, so it overstates the fetch.
  - Run 2 (tool PATH resolved beforehand, so only the fetch is in the scope): wall 18.2 s (yt-dlp 18.0 s, remux 0.26 s), usage 2.16 CPU-s (user 1.79, system 0.38), `memory.peak` 350 MB. This is the figure to use. Bytes: 55688365 webm, 54946273 opus. The same two "solving failed" lines appeared and 251 was still served (rc 0).
  - `/proc/pressure` before and after run 2: cpu some avg10 2.31 to 1.25 (avg300 3.91 to 3.72), io some avg10 0.00 to 0.00, memory some avg10 0.00 to 0.00 (memory total unchanged). Run 1: cpu 5.73 to 3.33, io and memory 0.00. Nothing approached the section 3.9 line of 10.
  - Battery energy: NOT MEASURED. The laptop was on AC and unplugging it was not mine to do, so (d) is INCONCLUSIVE. An upper bound only: about 2.2 CPU-s plus 18 s of network is small next to what the display draws, but that is reasoning, not a reading. The 3.9 battery rule (single item up to 200 MB starts) stays a starting value.
  - Files deleted afterwards.
- Caveat for A that S2 measured and this run did not: the 55 MB delivery to the NAS over NFS took 4 min 44 s on the network S2 ran on (about 194 KB/s). The fetch itself is cheap; the upload is the slow part, and it is network-bound, not CPU-bound.

**S10 - slskd API from hypodj: NOT VERIFIED (an API key is not configured), read-only search and progress VERIFIED through the web token.**
- Config shape (the media server's `music-server.nix`, `services.slskd.settings`): only `shares.directories`, `flags.force_share_scan`, `remote_file_management` and `directories`. There is no `web.authentication.api_keys` block and no `SLSKD_API_KEY`. Key NAMES only in the sops env file (values never printed): `SLSKD_USERNAME`, `SLSKD_PASSWORD`, `SLSKD_SLSK_USERNAME`, `SLSKD_SLSK_PASSWORD`. So the only auth route today is the web login JWT that `slskd-login.sh` obtains (on the dev workstation from the sops file, on the media server through `slskd-client-token` as the slskd user).
- Upstream docs (slskd `config.md`): `web.authentication.api_keys.<name>` takes `key` (16 to 255 characters) and optional `cidr` (default any), sent as the `X-API-Key` header; roles are `Administrator` and `ReadOnly` (a primary key defaults to Administrator, others to ReadOnly). The environment form exists only for the PRIMARY key: `SLSKD_API_KEY="role=ReadOnly;cidr=0.0.0.0/0,::/0;<16 to 255 chars>"`. The docs do not say which endpoints a role may call; a ReadOnly key almost certainly cannot POST a search or an enqueue, so hypodj needs a role that can write, which in slskd's model means Administrator. That is the cost of the API-key route: a key that can do everything, not a scoped one. Whether a finer role exists in the running version is NOT checked (I did not read `/options`, which would expose config).
- What hypodj would need: add `SLSKD_API_KEY="role=Administrator;cidr=<tailnet or LAN range>;<random 32+ chars>"` to the existing `slskd/env` sops value (no Nix settings change, nothing in the store; the `restartUnits` on that secret restarts slskd), and a second sops entry on the dev workstation, readable by the user mode 0400, holding the bare key for `[acquire.slskd].api_key_file`. Calls per 5.2: `POST /api/v0/searches`, `GET /searches/{id}` and `/responses`, `POST /transfers/downloads/{user}`, `GET /transfers/downloads`, `DELETE` to cancel. Caveat: `cidr` is checked against the address slskd sees; behind Caddy that is the proxy's, so it needs checking before relying on it.
- Read-only probe with the existing token, through the media-get scripts only: `slskd-login.sh` reported the cached token still valid (`GET /application` 200); `slskd-progress.sh --all` returned 129 lines of transfer history and `slskd-progress.sh` listed a live folder (`soulseek59120 20/29 163/196 MB 97 KB/s`, with Queued, Rejected and Cancelled states), i.e. the transfers read works. Search was exercised in S5 through `slskd-search.sh` (40 sentences, results ranked). Nothing was enqueued in this spike.
- Not done: the falsifier "ranking picks the same folder as `slskd-search.sh` on 10 recorded searches" (needs the Rust ranker, which does not exist yet), and an actual API-key request (no key exists).
- Verdict: the key route is NOT enabled, which is the doc's falsifier; the fallback is the JWT login from `[acquire.slskd]` with username and password files, which works today but puts the account password in the daemon's reach and needs token refresh. Decision for Guilherme: enable the key (one sops edit and a slskd restart) or accept the password login.

**S11 - gpud guest plumbing: concurrent second client VERIFIED, unknown request fields VERIFIED (again); one socket unit with two paths, SO_PEERCRED to unit, the module derivation and the caps are NOT VERIFIED (design only).**
- Today (measured): socket `/run/user/1000/<voice-app>/gpu.sock` (srw-------, the user), a gpud socket unit (active, listening) and its service (inactive until a client connects), defined in the voice app's Nix module, in that app's slice, `Nice=19`, `CPUWeight=idle`, `CPUAffinity=0 2 4 6`, `MemoryHigh` and `MemoryMax` infinity. The service cgroup while running: `.../user@1000.service/<voice-app>.slice/<voice-app>-gpud.service`.
- Second client: a first `hello` (version 1) activated the worker (pid 1913832); two unix connections held open at once both completed `hello` and both got `status` answers, connected in 0.096 s total. Reply fields: `attributed {cpu_s 0.0, gpu_s 0.0}`, `loaded []`, `paused []`, `queued 0`, `served 0`, `resident_mb 4`, `refused None`, `probe`, `pid`. A `status` carrying `"guest":"hypodj","class":"interactive","zzz":1` was answered identically, so unknown fields are ignored on this op too (S5 showed it for `generate`). No model was loaded. I then stopped the service; it returned to inactive with the socket still listening, as found. So hypodj can connect concurrently with the voice app today with no code change.
- Sketch of `services.gpud.guests.<name>` (prose): the module collects `guests` into one attrset; the model set the worker may load is `lib.unique (concatMap attrNames guests.*.models)` with the sources merged (two guests naming the same model with different sources is an evaluation error, not a silent pick); the worker config JSON gets `models` (that union), `guests` (class, budget, unit per name), and a `residentBudgetMb`. A separate `systemd.user.slices.gpud` holds the service; the socket unit declares both `ListenStream` lines for the migration. The guest table lives in the daemon config, so adding a guest in another module re-renders one file and restarts nothing but the idle worker.

```nix
services.gpud = {
  enable = true;
  slice = { memoryHigh = "3G"; memoryMax = "4G"; cpuWeight = "idle"; };  # host-side backstop only
  residentBudgetMb = null;   # null: derived below
  guests.hypodj = {
    models."granite-4.2-3b" = pkgs.granite-4_2-3b;   # source
    class = "interactive";
    budget = { maxQueue = 1; maxTokens = 96; };
    unit = "hypodj.service";
  };
  guests.voice = {
    models."whisper-large-v3-turbo" = pkgs.whisper-large-v3-turbo;
    class = "batch";
  };
};
# derived inside the module:
#   models            = foldl' (a: g: a // g.models) { } (attrValues cfg.guests);
#   residentBudgetMb  = cfg.residentBudgetMb
#                       // (sum of each model's declared residentMb) + cfg.reserveMb;
#   systemd.user.slices.gpud.Slice = { MemoryHigh = cfg.slice.memoryHigh; MemoryMax = cfg.slice.memoryMax; CPUWeight = cfg.slice.cpuWeight; };
#   systemd.user.services.gpud.Service.Slice = "gpud.slice";
```

- Caps and the S7 finding (cgroup `memory.peak` 0.35 to 1.8 GB against 2.3 to 3.9 GB resident per model, 5.98 GB with two loaded): the slice caps bound only host memory (blob page cache and buffers), so they must NOT be sold as the model cap. Proposal: (1) keep `MemoryHigh` and `MemoryMax` on `gpud.slice` as a backstop, sized from the host peaks rather than from the resident total, so 3G and 4G (peaks 1.8 GB leave margin; the earlier 6G and 8G fired nothing and bound nothing); (2) the real model cap is `residentBudgetMb`, enforced by gpud against its own `resident_mb` plus the planned load, refusing or evicting (LRU) before the load, on top of the existing `reserveMb` and MemAvailable and `VK_EXT_memory_budget` checks; (3) each model declares its measured resident size in the guest entry (granite 3920, whisper-large-v3-turbo 2328 here), so the budget derives from data instead of a constant, and a guest may only add a model whose declared size fits; (4) `status.resident_mb` is the accounting source for any monitor, not `memory.current`. S7's own caveat stands: the whisper decode memory on dense speech is unmeasured.
- NOT checked here: one socket unit with two `ListenStream` paths activating the same service from either path, and `SO_PEERCRED` pid mapping to the caller's user-service unit. Both need a throwaway gpud socket unit and were left out of this run's scope.

**A vs B pick (rule in 4.1, applied to S2, S4, S8, S9): A, the hypodj host fetches, with one caveat and one precondition.**
- S9 (answered by S2): delivery over NFS 4.2 works and Navidrome imported the file with tags, cover and search intact, with no permission gap; the one failure was a scan of the half-written file 14 s into the copy, and the design's non-audio temp name plus rename is the fix. That is "clean delivery and import" with a fix that is untested (a rename of `x.opus.partial` to `x.opus` yielding exactly one good scan is NOT verified). The dot-directory was never scanned in 12 minutes, so `.staging` is invisible.
- S8: the fetch unit on the dev workstation costs 2.16 CPU-s, 350 MB peak and 18 s, with PSI unmoved (cpu some avg10 at most 5.7 against a line of 10, io and memory 0.00), and the sandbox holds in a system unit with DNS working. The "laptop visibly paying" trigger for B is not met on AC; on battery it is not measured.
- B's own numbers do not overturn it: S4 gives a tailnet submit median 1.02 s (under the 2 s bar) and a 30 minute idle follow that survived, but LAN and suspend are unmeasured, and B costs a second host, a key and a remote capability for a laptop cost that is small. The one real mark against A is the upload: 4 min 44 s for 55 MB when the laptop was off the NAS's LAN, plus a 4.4 s "server unreachable" flap and S4 submits slowed to 4.8 s median while it ran. That is latency and link contention, not battery or foreground responsiveness, and the 3.9 `staged{waiting: library}` path already holds the file until the library answers.
- Precondition before building A: widen the instance regex to accept mixed-case YouTube ids (above). Keep `executor = "door"` as config, since the trait split means nothing here closes B.
