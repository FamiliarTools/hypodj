# Similar-track source after Last.fm (task t:01m8ba6)

From 2026-12-01 Last.fm API keys need a paid Pro account, so Navidrome's
`getSimilarSongs` (Last.fm-backed) will go empty. The plan was to replace it
with Shazam related tracks, keyed by a Shazam track key per library song.

**Verdict: Shazam has no usable similarity source. Do not build the Shazam rung.**

## What was probed (2026-11-30, generic browser User-Agent, no identifiers)

Library excerpts (12 s, mono 16 kHz) recognized with `songrec 0.7.4
audio-file-to-recognized-song`:

| Song | `track.key` | `track.relatedtracksurl` |
| --- | --- | --- |
| Klangstof - Doolhof | 328633933 | `null`, no RELATED section |
| Massive Attack - Take It There | 308765695 | `https://cdn.shazam.com/shazam/v3/en/US/android/-/tracks/track-similarities-id-308765695?startFrom=0&pageSize=20&connected=` |

So getting a key per library song works (recognize a local excerpt). The
problem is what the key buys:

| Endpoint | Result |
| --- | --- |
| the advertised `relatedtracksurl` above (android path), browser and Dalvik UA | `204`, empty body |
| `cdn.shazam.com/shazam/v3/en/{US,GB}/web/-/tracks/track-similarities-id-{key}` with and without paging | `204`, empty body, for both keys |
| `cdn.shazam.com/song/v2/en-us/{US,PT}/web/shazam-song-lists/track-similarities-id-{key}` (what the website uses), with and without Origin/Referer | `401 {"message":"Unauthorized"}` |
| `www.shazam.com/track/{key}/{slug}` (server-rendered page) | `200`, but byte-identical (955196 B) for every key: a default page for an unrelated chart track ("DtMF" - Bad Bunny) whose 20 "Similar Songs" are that track's, not ours |
| `www.shazam.com/services/search/v4/...` (artist+title search) | `404 Not supported` |
| `www.shazam.com/services/amapi/v1/catalog/...` | `405 Not allowed` |

`songrec` exposes only recognition (`audio-file-to-recognized-song`,
`recognize`, `listen`, microphone/pulse modes); it has no related or search
command.

This agrees with upstream: ShazamIO PR #222 (Oct 2026) removed
`related_tracks` because the v3 endpoint answers 204 for every track, the
song-lists endpoint needs credentials only the official apps carry, and the
song page is markup (403 from datacentre addresses). No replacement exists.
Using an app credential would mean impersonating Apple's client, which is
fragile and not ours to take.

## Best alternative: ListenBrainz (free, no key)

`labs.api.listenbrainz.org/similar-artists/json?artist_mbids=<mbid>&algorithm=session_based_days_7500_session_300_contribution_5_threshold_10_limit_100_filter_True_skip_30`
answered `200` for Massive Attack with Portishead, Radiohead, Air, Moby,
Tricky, Daft Punk, Morcheeba, Bjork - sound neighbours, no account. ListenBrainz
Labs also has `similar-recordings` keyed by recording MBID. Navidrome already
stores MusicBrainz ids for tagged files, so the seam would be: Navidrome similar
-> ListenBrainz similar (artist MBID, then library songs by those artists via
the existing search/library_match) -> local audio-feature embeddings (P4, fully
offline) -> genre/random. The embedding rung alone already removes the network
dependency; ListenBrainz adds the cultural "people who play X play Y" signal
Last.fm gave.

## Status: opt-in, off by default

The ListenBrainz rung is built (`crates/hypodj-core/src/listenbrainz.rs`, rung 3 of
`similar::walk`) but is **off unless asked for**, because it is the one similar
source that sends data off the machine (the MusicBrainz ids of the playing
recording and artist). Local-first: the default ladder is Navidrome, local
embeddings, genre, random.

- On: `HYPODJ_SIMILAR_ON=listenbrainz`, or `services.hypodj.similar.listenbrainz = true;`
  in the Nix module (default `false`).
- Off always wins: `HYPODJ_SIMILAR_OFF=listenbrainz` beats the opt-in.
- The client is HTTPS only, follows no redirects, and refuses an answer over 2 MiB
  (read in chunks, never whole before the check).
