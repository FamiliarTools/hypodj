# Smart lists, candidate C: lists are journeys, not sets

## Thesis

Today a "smart list" is five `getAlbumList2` types (`list/frequent|newest|recent|highest|random`)
behind the `Lists` row of `albums/all` (`handler.rs`): server-side SETS of 100 albums that use
nothing hypodj knows.

hypodj already owns a better primitive. `arc.rs` reads the heard ledger back as sessions with
MOVEMENTS (runs of measured energy x valence), keeps `SavedArc`s in `arcs.json`, and replays one
through the journaled `Action::PlayNow`. A saved arc is a journey with frozen membership.

So: a smart list is an arc whose SHAPE is kept and whose TRACKS are re-chosen. Same file, same
verb, same replay path; the one new idea is separating shape (`Path`) from cast (`tracks`).

## Domain model

Lives in `crates/hypodj-core/src/arc.rs` (pure) plus a resolver beside it. No new store.

```rust
/// A point in the listening plane. Measured units only, the ones Movement already shows.
pub struct Waypoint { pub energy_pct: u8, pub valence_pct: u8 }

/// One leg: hold or glide between two states for a number of tracks.
pub struct Leg {
    pub label: String,          // the Movement label it was lifted from
    pub from: Waypoint,
    pub to: Waypoint,
    pub tracks: usize,
}

/// The shape of a journey, with no track ids in it.
pub struct Path {
    pub legs: Vec<Leg>,         // start state = legs[0].from, end = last.to
    pub band: Option<TimeBand>, // when it was walked; a hint, never a gate
}

/// Where the cast is drawn from.
pub enum Cast {
    Frozen,                     // today's SavedArc: replay tracks verbatim
    Lane(usize),                // a taste lane (taste::TasteLanes)
    Starred,
    Unheard { days: u32 },      // not in the heard ledger for N days
    Library,
}

/// SavedArc grows two serde-default fields; old arcs.json loads as Frozen.
pub struct SavedArc { /* name, saved_unix, summary, tracks */ pub path: Option<Path>, pub cast: Cast }

pub fn path_of(s: &Session) -> Option<Path> { todo!() }  // None when Basis::Genre

/// One chosen step, with the reason the why-journal prints.
pub struct Step { pub id: String, pub leg: usize, pub miss: f32, pub offline: bool }

pub struct Walk { pub steps: Vec<Step>, pub unfilled: Vec<usize> } // legs it could not cast

/// Pure: candidates in, ordered walk out. No clock, no network.
pub fn walk(
    path: &Path,
    pool: &[MeasuredPoint],            // intelligence::MeasuredPoint
    on_disk: &dyn Fn(&str) -> bool,    // offline store availability
    offline: bool,                     // true: pool is filtered to on_disk first
    recent: &dyn Fn(&str) -> bool,     // heard lately: demoted, not excluded
) -> Walk { todo!() }

/// Built-in journeys: Paths with no session behind them, defined in code.
pub fn builtins() -> Vec<SavedArc> { todo!() } // "wind down", "lift", "steady", "back from the edge"
```

`walk` is greedy per leg: interpolate the leg's target per slot, take the nearest unused
measured point (`nearest_measured` already does k-nearest in this plane), penalise recently
heard. A leg with no candidate inside tolerance goes into `unfilled` rather than being padded:
an honest short journey beats a full wrong one.

## Where it lives

- **Daemon only.** Clients never compute a walk. It resolves at play time: the Path is the
  list, the Walk is tonight's reading of it.
- **Persistence:** `arcs.json` as now, bounded by `MAX_SAVED_ARCS`. Builtins are code.
- **Replay stays one `Action::PlayNow { Selector::Exact }`** through `run_action_outcome`, fed
  the walk's ids. Journaled, undoable, agent-safe. No new Action variant, so no cross-crate
  match breaks.
- **Offline:** when Navidrome is unreachable, `offline = true` and the pool is the store scan.
  The summary line says so ("12 of 18 slots from disk, leg 3 unfilled"). Online, `on_disk`
  only breaks ties, so the mirror is preferred but never binding.
- **Why-journal:** each step's `leg` and `miss` render as "leg 2 calm -> warm, 4 pts off".

## dj-gui

The `Lists` row keeps its place and its five entries; journeys join them.

```
 Albums
 > Lists            journeys and smart lists
   Abbey Road                         The Beatles
   ...

 Lists
   JOURNEYS
 > wind down        bright 72 -> still 18    ~14 tracks   all on disk
   lift             low 30 -> bright 80      ~12 tracks   9 on disk
   Warm Room        saved 12 Nov, evening    17 tracks    frozen
   lane: dub        steady 45                ~15 tracks
   SETS
   newest / recent / frequent / highest / random
```

Enter on a journey previews tonight's walk before anything plays:

```
 wind down                       bright 72 -> still 18   offline
 energy  ▇▇▆▆▅▅▄▄▃▃▂▂▁▁
 leg 1  bright   Khruangbin - Maria Tambien          72  disk
                 Tinariwen - Sastanaqqam             68  disk
 leg 2  warm     Bonobo - Kerala                     51  disk
 leg 3  still    (unfilled: nothing measured on disk below 25)
 [enter] walk it   [r] recast   [s] keep this cast as a frozen arc
```

In the arc picker, saving a session gains one choice: keep the tracks or keep the shape.

## Other clients

- **Wire:** the `arc` verb grows `arc walk <name>` (preview lines) and `arc save <n> <name>
  shape`. `arc play` is unchanged in form.
- **MPD `listplaylists`:** each journey is `journey/<name>`; `listplaylistinfo` returns the
  current walk; `load` plays it. Always well-formed, never ACK.
- **djg / djq:** a "Journeys" group on the Albums page reading the same `arc all` lines.
- **MCP:** `dj_arcs` already lists arcs and `dj_play_arc` replays one. Journeys ride both
  unchanged. One read-only addition, `dj_walk_arc` (preview). The agent cannot save, forget or
  edit a Path: a file write is outside the `Action` layer and the journal cannot retract it.

## Deliberately not built

- No rule language or user-authored predicates. A Path comes from a session or a builtin.
- No Navidrome playlists, no server writes of any kind.
- No re-steering mid-walk: resolved once at play; autofill takes over when it ends.
- No journeys on the genre basis. Unmeasured sessions save as Frozen only.

## Risks

- **Coverage.** A walk is only as good as the measured fraction of the pool; below a floor
  the journey is drawn dim with the reason.
- **Two-axis poverty.** Energy x valence can match and still clash in genre or tempo;
  `Cast::Lane` narrows the pool and `miss` makes a bad fit visible.
- **Sameness.** Greedy nearest repeats nightly; the `recent` demotion is the only guard.
- **Pool cost.** Previews must reuse the cached measured points, never refetch.
- **Concept load.** "Arc" and "journey" must be one word in the UI, or the premise fails.

## Build order

1. **Shape extraction.** `Path`, `path_of`, serde-default fields on `SavedArc`.
   Done-test: an existing `arcs.json` loads byte-compatible as `Frozen`; a fixture session with
   three measured movements yields a three-leg Path whose endpoints equal the movements' means;
   a genre-basis session yields `None`.
2. **The walk.** Pure `walk` + `arc walk` + replay through `PlayNow`.
   Done-test: on a fixture pool, energy across the walk is monotone within each gliding leg; with
   `offline = true` every step satisfies `on_disk`; a leg with no candidate is reported in
   `unfilled`, not filled; live against Navidrome with `audio = null`, `arc play "wind down"`
   then `undo` restores the prior queue.
3. **Surfaces.** dj-gui Lists screen and preview, `listplaylists` rows, `dj_walk_arc`.
   Done-test: a headless dj-gui render shows the JOURNEYS group above SETS; `mpc lsplaylists`
   lists `journey/wind down` and `mpc load` queues the same ids `arc walk` printed; the MCP tool
   list contains no tool that writes `arcs.json`.
