# Smart lists, candidate B: subtract, the library already knows

## Position

A smart list is a reading of data hypodj already owns, named by the system,
with one line of why. The set is FIXED and small: no rule editor, no config key.
A shelf that needs more than its one line is the wrong shelf.

## What is deleted

Today `lsinfo list/` advertises five raw `getAlbumList2` types behind the row
"Smart lists (newest, recent, ...)", each capped at 100, none saying why.

- `frequent`: deleted. Taste lanes are "frequent" with structure and a name.
- `highest`: deleted. Starred already carries the favourite signal.
- `random`: deleted. Random is a verb (enqueue), not a place.
- `recent`: deleted. Lanes absorb it as seeds.
- `newest`: kept, sharpened into "New to you" (newest AND unplayed).

`list_type_from_dirname` stays (taste seeding uses the types); the five paths
simply stop being advertised.

## The fixed set (at most 10 rows)

- **Lanes** (0 to 6): one shelf per `taste::Lane`, named by `Lane::name()`.
  Why: "your starred and most played around <artists>".
- **For right now**: one `Mood` picked from local hour (Wake, Focus, Unwind,
  Night), albums nearest that target via `nearest_measured`.
  Why: "22:40, so night: lowest energy, neutral colour".
- **On this device**: albums fully present in the offline store.
  Why: "plays with no network, 41 albums".
- **Forgotten favourites**: starred or high play count, not played in 180 days.
  Why: "you starred these, last heard over six months ago".
- **New to you**: newest albums with `play_count` of none.
  Why: "added since March, never played".

A shelf under 3 albums is not rendered.

## Domain model

New file `crates/hypodj-core/src/shelves.rs`, pure over fixtures (sandbox safe).

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ShelfId { Lane(u8), RightNow, OnDevice, Forgotten, NewToYou }

impl ShelfId {
    /// Wire token: "lane-2", "right-now", "on-device", "forgotten", "new".
    pub fn token(self) -> String { todo!() }
    pub fn parse(s: &str) -> Option<ShelfId> { todo!() }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Shelf {
    pub id: ShelfId,
    pub name: String, // system-authored
    pub why: String,  // exactly one line
    pub albums: Vec<ShelfAlbum>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShelfAlbum { pub album: Album, pub on_device: bool }

/// No client handle: the caller gathers, this decides.
pub struct ShelfInputs<'a> {
    pub lanes: Option<&'a TasteLanes>,
    pub starred: &'a [Song],
    pub newest: &'a [Album],
    pub measured: &'a [MeasuredPoint],
    pub stored_song_ids: &'a HashSet<String>,
    pub now_unix: u64,
    pub local_hour: u8,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Shelves { pub built_unix: u64, pub key: u64, pub shelves: Vec<Shelf> }

pub const MIN_SHELF: usize = 3;
pub const SHELF_CAP: usize = 40;
pub const FORGOTTEN_AFTER_DAYS: u64 = 180;

pub fn mood_for_hour(hour: u8) -> Mood { todo!() }
pub fn build(inputs: &ShelfInputs<'_>) -> Shelves { todo!() }
/// Offline: recompute only what needs no server (OnDevice, on_device flags, RightNow).
pub fn refresh_local(prev: &Shelves, inputs: &ShelfInputs<'_>) -> Shelves { todo!() }
```

## Where it lives

- **Daemon, hypodj-core.** The handler gathers inputs (the same calls the taste
  build already makes, so mostly shared), calls `build`, caches in `dir_cache`
  keyed by `Shelves::key`. Clients never compute a shelf.
- **Persistence.** `Shelves` serialises whole to one file beside the taste lanes
  file (`resume::atomic_write_bytes`). Derived: deleting it loses nothing.
- **Offline.** Server unreachable: serve the last file through `refresh_local`.
  "On this device" and the per-album `on_device` flag stay exact because they
  read the store index. Rows not on device are dimmed, not hidden.
- **Time.** `local_hour` comes through `clock.rs`; "For right now" is never
  cached across an hour boundary. Tests are `start_paused`.

One gap found in grounding: `Song` carries `play_count` but no last-played
timestamp, and the heard ledger is a session-scoped RADIO record, not library
history. "Forgotten" therefore needs wire `played` mapped in `subsonic.rs` (one
file, by design). Without it the shelf does not ship; it is not faked from
play counts.

## dj-gui

Albums root, first row (replacing "Smart lists (newest, recent, ...)"):

```
 Albums
 > Shelves   for right now, 4 lanes, on this device ...
   Abbey Road                                   17
   Africa Brasil                                11
```

Opened:

```
 Shelves
 > For right now       22:40, so night: lowest energy, neutral colour
   Jorge Ben / MPB     your starred and most played around Jorge Ben
   Burial / Ambient    your starred and most played around Burial
   Forgotten           you starred these, last heard over six months ago
   New to you          added since March, never played
   On this device      plays with no network, 41 albums
```

A shelf is an ordinary album list; the why line stays pinned as its header:

```
 Forgotten . you starred these, last heard over six months ago
 > Clube da Esquina            21   o
   Untrue                      13
   Music for 18 Musicians       1   o        o = on this device
```

No new keys; starring a shelf keeps today's "can't star a smart list" refusal.

## Other clients

- **MPD wire.** `lsinfo shelves` returns `directory: shelf/<token>`, `Album:
  <name>`, `X-Why: <line>`; `lsinfo shelf/<token>` returns the standard album
  rows plus `X-OnDevice`. ncmpcpp browses it unchanged. A bad token is an empty
  well-formed response, never ACK.
- **`listplaylists`: NOT surfaced.** A playlist promises load, rename, delete
  and a stable order. A shelf promises none. Putting it there invites writes.
- **djc / dj, djg, djq.** `djc shelves` and `djc shelf <token>`, thin over the
  same `lsinfo` in `hypodj-client`; the Qt and search clients get it for free
  from that one parser.
- **Agents (dj-mcp).** One read tool, `dj_shelves`, returning name + why +
  albums. The only write is the existing `dj_enqueue` with a new
  `Selector::Shelf(ShelfId)`, so it runs through `run_action_outcome` and is
  retractable like every other agent effect.

## Deliberately not built

Rule editor, saved searches, per-shelf config, pinning or reordering shelves,
hiding a shelf, song-level shelves, a `[shelves]` config table, shelves as MPD
playlists, any LLM-named shelf.

## Risks

- **Lane identity drift.** A rebuild can renumber lanes; `lane-2` then means a
  different shelf. Warm-start mitigates; accepted.
- **Thin libraries.** With no analysis, "For right now" falls to the metadata
  lexicon and may be poor. The MIN_SHELF floor hides it rather than show noise.
- **Why lines that lie.** The line must be generated from the same values that
  selected the rows, in one function, or it becomes decoration.
- **A fixed set is an opinion.** That is the bet; a new kind replaces one.

## Build order

1. **`shelves.rs` pure core + wire.** `build` for Lanes, OnDevice, NewToYou;
   `lsinfo shelves` and `lsinfo shelf/<token>`; old `list/` row dropped.
   Done-test: against live Navidrome, `mpc ls shelves` lists every lane the
   `taste` summary reports, each with a non-empty `X-Why`, and `list/` no longer
   appears under `mpc ls`. With the network pulled, `shelf/on-device` returns
   the same albums as before.
2. **dj-gui Shelves row + shelf view, `djc shelves`.** Done-test: a headless
   render of the Albums root shows "Shelves" as row one and no "Smart lists"
   string; opening a shelf draws its why line as the header.
3. **RightNow + Forgotten + agent reach.** Map wire `played`; `mood_for_hour`
   fake-clocked; `dj_shelves` and `Selector::Shelf`. Done-test: a paused-clock
   test moving 21:59 to 23:01 changes the RightNow mood and its why line;
   `dj_enqueue shelf forgotten` via MCP appears in `dj_journal` and `dj_undo`
   restores the queue exactly.
