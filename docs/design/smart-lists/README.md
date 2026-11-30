# Smart lists: shelves the library already knows

- **Status:** draft
- **Created:** 2026-11-30
- **Updated:** 2026-11-30
- **Candidates:** [A, living rules](candidate-a.md) - [B, fixed shelves](candidate-b.md) - [C, journeys](candidate-c.md)

## Context

The first row of the Albums index (`handler.rs`, `lsinfo` on `albums/all`) is
"Smart lists (newest, recent, ...)". It opens `Lists`, five hardcoded
`list/<type>` directories, each a raw `getAlbumList2` passthrough capped at
`Some(100)`. None of them use anything hypodj owns: the taste lanes
(`taste_lanes.json`, served offline), the measured energy x valence plane
(`intelligence::nearest_measured`), the saved arcs (`arcs.json`), the offline
store (`offline_albums`), or per-song last-played (`Song::played`). None says
why an album is there, and none works offline.

What Guilherme actually does: browse what is playable, often with no network;
replay curated emotional arcs (Warm Room); avoid anything that needs setting up.
So a smart list must be something the system names and explains, that works from
disk, and that costs him zero configuration.

## The decided model

A smart list is a **shelf**: a fixed, system-named reading of data hypodj
already holds, with one line of why generated from the same values that chose
its rows. There is no rule editor and no config table. The set is small and
closed; adding a kind means adding a `ShelfId` variant in code.

Six kinds:

| Shelf | Reads | Offline |
|---|---|---|
| **On this device** | albums complete in the offline store | exact (store scan) |
| **Your arcs** | saved arcs, each with on-disk coverage | exact (arcs.json + store) |
| **For right now** | `Mood` for the local hour, `nearest_measured` | exact if features cached; pool = on-disk |
| **Lane: <name>** (0 to 6) | `TasteLanes` from `taste_lanes.json` | snapshot |
| **Forgotten favourites** | starred songs whose `played` is over 180 days ago, grouped by album | snapshot |
| **New to you** | `getAlbumList2 newest` with `play_count == None` | snapshot |

"Your arcs" is a shelf of journeys, not albums: its rows are `SavedArc`s, and
playing one is today's `Selector::Arc` (frozen replay). Re-casting an arc's
shape with fresh tracks is the later step 4, not part of the base.

Offline is the first-class case, not a fallback: every row carries
`on_device`, rows not on device are dimmed (never hidden), and a shelf served
from the last snapshot says so in its header with its age.

```rust
// crates/hypodj-core/src/shelves.rs (new; pure, fixture-tested, sandbox safe)

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ShelfId { OnDevice, Arcs, RightNow, Lane(u8), Forgotten, NewToYou }

impl ShelfId {
    /// Wire token: "on-device", "arcs", "right-now", "lane-2", "forgotten", "new".
    pub fn token(self) -> String { todo!() }
    pub fn parse(s: &str) -> Option<ShelfId> { todo!() }
}

pub enum Row {
    Album { album: Album, on_device: bool, why: Option<String> },
    Arc   { name: String, tracks: usize, on_disk: usize, summary: String },
}

pub enum Freshness { Live, Snapshot { age_secs: u64 } }

pub struct Shelf {
    pub id: ShelfId,
    pub name: String,         // system-authored; for lanes, Lane::name()
    pub why: String,          // exactly one line, built from the selecting values
    pub rows: Vec<Row>,
    pub left_out: u32,        // candidates with no measurement / no history: never a match
    pub as_of: Freshness,
}

pub struct ShelfInputs<'a> {
    pub lanes: Option<&'a TasteLanes>,
    pub starred: &'a [Song],             // carries Song::played and play_count
    pub newest: &'a [Album],
    pub measured: &'a [MeasuredPoint],
    pub arcs: &'a [SavedArc],
    pub stored_song_ids: &'a HashSet<String>,
    pub now_unix: u64,                   // from clock.rs, never wall-clock
    pub local_hour: u8,
    pub online: bool,
}

pub const MIN_SHELF: usize = 3;          // a thinner shelf is not rendered ("Your arcs" exempt)
pub const SHELF_CAP: usize = 40;
pub const FORGOTTEN_AFTER_DAYS: u64 = 180;

pub fn mood_for_hour(hour: u8) -> Mood { todo!() }
pub fn build(inputs: &ShelfInputs<'_>) -> Vec<Shelf> { todo!() }
```

Rules the type encodes:

- **Unknown is never a match.** A song with no `played` is not "forgotten"; an
  unmeasured album is not "for right now". It counts in `left_out`, shown in
  the header (from A's three-valued verdict, cut down to a count).
- **The why line and the rows come from one function.** No decorative text.
- **Nothing persists that cannot be rebuilt.** Shelves are derived; the
  daemon caches the last `Vec<Shelf>` beside `taste_lanes.json` with
  `resume::atomic_write_bytes` only so a cold offline start has a snapshot.
  Deleting it loses nothing.

## Surfaces

### dj-gui

The Albums root keeps the first row; its label changes.

```
 Albums
 > Shelves     on this device, your arcs, for right now, 4 lanes ...
   Abbey Road                                        17
   Africa Brasil                                     11
```

```
 Shelves                                               offline
 > On this device      plays with no network, 41 albums
   Your arcs           Warm Room, Sunday drift, 3 more
   For right now       22:40, so night: lowest energy, neutral colour
   Jorge Ben / MPB     your starred and most played around Jorge Ben
   Burial / Ambient    your starred and most played around Burial
   Forgotten           you starred these, last heard over six months ago
   New to you          added since March, never played      as of 2 days
```

```
 Your arcs . journeys you saved, replayed as they were
 > Warm Room        evening, warm -> still     17 tracks   17 on disk
   Sunday drift     afternoon, steady          12 tracks    9 on disk
```

```
 For right now . 22:40, so night: lowest energy, neutral colour
 31 albums, 208 not measured yet (left out)
 > Stars of the Lid    And Their Refinement...      o
   Grouper             Ruins                        o
   Burial              Untrue                            o = on this device
```

No new keys. Enter opens, the existing play/enqueue keys act on the row,
starring a shelf keeps today's refusal.

### MPD wire

- `lsinfo Shelves` returns `directory: shelf/<token>`, `Album: <name>`,
  `X-Why: <line>`. `lsinfo shelf/<token>` returns the standard `album/<id>`
  rows plus `X-OnDevice`, or for `arcs` one `directory: arc/<name>` row each.
  A bad token is an empty well-formed response, never ACK.
- `Lists` and `list/<type>` stop being advertised; `list/<type>` still
  resolves for one release so stale ncmpcpp bookmarks do not ACK.
- Not in `listplaylists`: a playlist promises load, rename, delete and stable
  order, and a shelf promises none. (Saved arcs already have the `arc` verb.)

### djc, djg, djq, search provider

`djc shelves`, `djc shelf <token>`, one parser in `hypodj-client`; the other
clients get it from that parser.

### Agents (dj-mcp)

One read tool, `dj_shelves`. Playing a shelf is the existing `dj_enqueue` /
`dj_play_now` with `Selector::Shelf(ShelfId)`, resolved at execute time and so
through `run_action_outcome`: journaled, undoable. Arcs keep `dj_arcs` /
`dj_play_arc`. No agent tool writes any file.

## What is NOT built

Rule editor or DSL, NL list definitions, saved searches, per-shelf config,
pinning/hiding/reordering shelves, song-level shelves, shelves as MPD
playlists, LLM-named shelves, Navidrome writes, OR/NOT logic, shape re-cast
(until step 4).

## Open questions

1. **Lane token drift.** Lanes have no stable id (`TasteLanes.lanes` is a
   `Vec`; the warm start keeps order mostly stable). `Selector::Shelf(Lane(2))`
   resolved at execute time may name a different lane than the one shown.
   Proposal: the selector carries the lane's name too and refuses on mismatch.
2. **Forgotten albums.** `Album` has no `played`; only `Song::played` is
   mapped. Grouping starred songs by album covers starred songs, not starred
   albums. Mapping `AlbumID3.played` in `subsonic.rs` (if the wire type has it)
   would widen it; check the `opensubsonic` crate before step 2.
3. **Does "Your arcs" belong under Albums** or as its own screen? It sits under
   Shelves until he uses it and says otherwise.

## Build order

1. **`shelves.rs` core + wire for the offline-exact shelves.** `ShelfId`,
   `build` for On this device, Your arcs, Lane; `lsinfo Shelves` and
   `lsinfo shelf/<token>`; the Albums root row relabelled; `Lists` no longer
   advertised. *Done when:* against the live daemon, `mpc ls Shelves` lists
   every lane `taste` reports plus `on-device` and `arcs`, each with a
   non-empty `X-Why`; `mpc ls shelf/arcs` lists Warm Room with an on-disk
   count equal to the count of its kept ids present in the store index; with
   the server unreachable `shelf/on-device` returns the same albums as
   `dj store`'s offline album view; `mpc ls` no longer shows `Lists`.
2. **Forgotten, New to you, For right now.** *Done when:* a `start_paused`
   test moving the clock across day 180 moves an album into and out of
   Forgotten; a song with `played: None` is proven never to appear there;
   moving 21:59 to 23:01 changes the RightNow mood and its why line; an
   unmeasured album appears in `left_out`, never in rows.
3. **dj-gui and agents.** Shelves screen, header with why / left-out / as-of,
   `djc shelves`, `dj_shelves`, `Selector::Shelf`. *Done when:* a headless
   (Xvfb-free, TUI test backend) render of the Albums root shows "Shelves" and
   no "Smart lists"; `dj_enqueue shelf on-device` via MCP on an
   `audio = null`, `store.enable = false` probe daemon appears in `dj_journal`
   and `dj_undo` restores the queue exactly.
4. **Re-cast an arc (C's walk).** `Path` (legs of energy x valence lifted from
   `Movement`) as a serde-default field on `SavedArc`; pure greedy `walk` over
   `MeasuredPoint`s, on-disk pool when offline; "keep the shape" choice in the
   arc picker; replay through `Selector::Exact` in `PlayNow`. *Done when:* an
   existing `arcs.json` loads unchanged; on a fixture pool energy is monotone
   within each gliding leg; offline every step is on disk; an uncastable leg
   is reported unfilled, never padded.

## Synthesis decision

**Base: B.** It is the smallest surface for the most capability: zero
configuration, nothing persisted that is not derived, one new pure file, one
selector, one read tool. It answers his actual question ("what can I play,
especially offline") with a shelf whose rows come from the store scan.

**From C:** the arcs as a shelf (Warm Room is the thing he replays, and it was
invisible from the browse tree), offline-first resolution, and the shape
re-cast as step 4. C lost as the base because its value hangs on a new walk
algorithm over a two-axis plane with known sameness and coverage risks, and
it kept the five raw sets alive beside it.

**From A:** honesty mechanics, not the rule language. Unknown is never a match
with a visible `left_out` count, the `Snapshot { age }` freshness marker, and
execute-time name-safe selectors. A lost because a saved rule is configuration
ceremony even when typed in plain words, and a persistent user-authored write
needs a DSL that is a total inverse of its renderer plus an NL list-definition
path: the largest surface of the three for a feature he would use through a
handful of fixed views anyway.

**Rejected from B:** deleting `newest`'s raw passthrough outright (kept
resolving for one release), and the claim that Forgotten needs a new wire
mapping (it does not for songs; see verification).

## Claims verified against the code (2026-11-30)

| Claim | Source | Verdict |
|---|---|---|
| Lists row = five `getAlbumList2` passthroughs, cap 100 | A, B, C | verified (`handler.rs` `Some("Lists")`, `album_list(list_type, Some(100))`) |
| `Song` carries last-played | A (unverified), B says no, C | verified: `Song::played` mapped verbatim in `subsonic.rs` `map_song`, tested; B's "no last-played timestamp" is **false** |
| `Album` carries last-played | A | **false**: `Album` has `play_count`, `created`, `starred`, no `played` |
| Heard ledger is pruned by `keep_sessions` | A, B | verified (`config.rs` `heard.keep_sessions`) |
| `SavedArc { name, saved_unix, summary, tracks }` in `arcs.json`, `MAX_SAVED_ARCS` | C | verified (64) |
| Arc replay is journaled | C (says `PlayNow { Selector::Exact }`) | partly: replay is `Selector::Arc(name)` resolved at execute time, through the Action layer; not `Exact` |
| `Movement` exposes measured `energy_pct`/`valence_pct` | C | verified (`Option<u8>`) |
| Taste lanes persist | B | verified (`taste_lanes.json`, served offline) |
| Lanes have stable ids | B (`Lane(u8)`) | **false**: positional in `Vec<Lane>`; warm start only mitigates; no `id` field |
| `Lane::name()` exists | A, B | verified |
| `list_type_from_dirname` is used by taste seeding | B | **false**: only the `list/` lsinfo arm uses it; taste calls `album_list(AlbumListType::Frequent/Recent)` directly |
| `nearest_measured` k-nearest in energy x valence | B, C | verified (`intelligence.rs`) |
| `Selector::Arc`, `Selector::Mood`, `Selector::Instrumental` exist | A, C | verified; no `Selector::Lane` |
| Synthetic `Starred` playlist in `listplaylists` | A | verified |
| MCP has `dj_arcs`, `dj_play_arc` | C | verified; no write tool for arcs |
| Offline album view from the store | B | verified (`offline_albums` in `handler.rs`) |
