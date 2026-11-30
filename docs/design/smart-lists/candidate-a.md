# Smart lists as living queries (candidate A)

## What exists

The first row of the Albums index opens `lsinfo Lists`: five hardcoded
`list/<type>` passthroughs to Navidrome `getAlbumList2`, capped at 100. Nothing
hypodj itself knows (measured features, taste lanes, the heard ledger, the
offline store) reaches that screen, although all of it already drives
`Selector`.

## What a smart list IS

A named, saved **rule**, never a saved result. Rows are recomputed on every
open, and every row can say why it is there. A rule is a conjunction of
clauses, each a claim about one observable fact: something a person can read
aloud.

```rust
// crates/hypodj-core/src/lists.rs (new; pure, no wire types)
pub struct SmartList {
    pub name: String,          // unique, slugged for list/<slug>
    pub unit: Unit,            // Album | Song
    pub rule: Vec<Clause>,     // AND
    pub order: Order,          // LeastRecentlyHeard | MostPlayed | Added | Name | Shuffle
    pub limit: u32,            // clamped, default 100
    pub said: Option<String>,  // the plain words it was made from, kept verbatim
}

pub enum Source { Builtin(AlbumListKind), Rule(SmartList) } // the five stay passthrough

pub enum Clause {
    Starred,
    Plays(Cmp<u32>),
    LastHeard(Age),            // OlderThan(span) | Within(span) | Never
    Added(Age),
    Energy(Band), Valence(Band), Danceable(Band), Bpm(Band), // Band = lo..hi, measured only
    Voice(Voicing),            // Instrumental | Vocal, same threshold as Selector::Instrumental
    Genre(String), Year(Band),
    OnDisk,                    // offline store holds it, valid
    Lane(String),              // a taste lane by its derived name
    Mood(Mood),
}

/// Three-valued on purpose: an unmeasured song is Unknown, never a match.
pub enum Verdict { Holds(Evidence), Fails, Unknown(Missing) }

pub struct Evidence { pub clause: usize, pub text: String } // "energy 0.31 (7 of 9 tracks measured)"

pub struct Row { pub id: ItemId, pub title: String, pub why: Vec<Evidence> }

pub struct Listing {
    pub rows: Vec<Row>,
    pub unknown: u32,          // excluded because unmeasured / no history
    pub as_of: Freshness,      // Live | Snapshot { age_secs }
}

pub trait Facts { // one seam over Navidrome counts, heard ledger, features, taste, store
    fn item(&self, id: &ItemId) -> Option<ItemFacts>;
    fn universe(&self, unit: Unit) -> Vec<ItemId>;
}

pub fn judge(c: &Clause, f: &ItemFacts, now_unix: u64) -> Verdict { todo!() }
pub fn evaluate(list: &SmartList, facts: &dyn Facts, now_unix: u64) -> Listing { todo!() }
pub fn render_rule(list: &SmartList) -> String { todo!() } // the daemon's own words
pub fn parse_rule(dsl: &str) -> Result<SmartList, ListError> { todo!() } // total inverse of render_rule
```

An album judges a measured clause by the median of its measured tracks and is
`Unknown` under half coverage. `now` is an argument, so spans are fake-clocked.

## Where it lives

The daemon. Definitions persist in `<state_dir>/lists.json` with the
`plan_store` atomic-write pattern. Results are never persisted. The universe is
a `LibraryIndex` snapshot (id, album, starred, play count, last played, added,
genre, year) refreshed from Navidrome in the background and written to disk, so
**offline a list still evaluates** against the last snapshot and says so
(`as_of: Snapshot`). `OnDisk` reads the store index directly, so "on disk"
lists are exact with no server at all.

Last-heard is the max of Navidrome's last-played and the heard ledger. The
ledger is pruned by `keep_sessions`, so it cannot answer "6 months" alone.

## dj-gui

The existing row stays where the cursor already lands. Inside, user lists come
first, built-ins after:

```
 Albums > Smart lists
 ==========================================================
 > Loved, gone quiet        14 albums   starred, not heard 6mo
   Low tide                 31 albums   instrumental, on disk, energy < 0.4
   Sunday lane              22 albums   lane "ECM / ambient jazz"
   ..........................................................
   newest   recent   frequent   highest   random
 ==========================================================
 n new list in plain words   e edit   Enter open   p play
```

```
 Low tide   instrumental, on disk, energy under 0.4
 31 albums, 208 not measured yet (left out)          as of now
 ==========================================================
 > Stars of the Lid  And Their Refinement...   energy 0.18
   Hiroshi Yoshimura  Green                    energy 0.22
   Grouper  Ruins                              energy 0.29
 ==========================================================
 w  why:  voice 0.04 on 9 of 9 tracks - energy 0.18 - on disk, complete
```

`n` and `e` open the existing NL prompt. "albums I loved but have not played in
six months, call it gone quiet" goes through `nl`: the translator emits a
validated list definition (a third `NlHit` kind beside plan and query), the
daemon echoes `render_rule` **plus the live count** ("14 albums match now"),
and the token confirms it. Editing is the same path with the current rule in `NlContext`.

## Other clients

- **Wire**: `lsinfo Lists` grows `list/<slug>` rows with `X-Rule`, `X-Count`;
  `lsinfo list/<slug>` returns the usual `album/<id>` rows plus `X-Why`. djg and
  djq browse through `hypodj-client` and get lists for free. A `smartlist`
  verb (`ls | show | save <dsl> | forget | why <name> <id>`) carries the rest.
- **MPD playlists**: each list appears in `listplaylists` as `~ <name>` beside
  the synthetic `Starred`; `load` enqueues the current evaluation, so ncmpcpp
  and mpc can play it with no hypodj awareness.
- **Playing**: `Selector::List(String)`, a name and never an id, model-safe
  like `Selector::Arc`, resolved at execute time. It runs through
  `Enqueue` / `PlayNow`, hence `run_action_outcome`: journaled, undoable, and
  each pick's `Why` carries the clause evidence.
- **Agents**: `dj_lists` (read: names, rules, counts, rows with why) and
  `dj_play_list` (write, via the selector). **No define or edit tool**: saving
  a rule is a persistent write the journal cannot retract, so it stays outside
  the agent surface, like the Navidrome writes.

## Deliberately not built

OR / NOT / nesting; learned "for you" ranking (that is `Taste`); lists that
act on the queue by themselves; Navidrome playlist sync; client-side
evaluation; a rule-builder form (the prompt is the editor); cached results;
stations.

## Risks

- **Coverage honesty.** Measured clauses silently shrink lists while analysis
  is partial. Mitigated only by the three-valued verdict and the visible
  "left out" count.
- **Last-played truth.** Depends on Navidrome exposing last-played for songs
  and albums through `subsonic.rs`; not verified here. Without it, `LastHeard`
  degrades to ledger-depth and must refuse spans beyond it instead of guessing.
- **Evaluation cost.** A full scan per open; it must never page Navidrome on
  the request path.
- **NL drift.** A rule that parses but means something else; the echo with a
  live count is the guard, plus `said` kept verbatim.
- **Name collisions** with playlists, arcs and built-ins: one reserved-name
  check.

## Build order

1. **The rule engine.** `lists.rs` (clauses, `judge`, `evaluate`, DSL
   round-trip), `Facts` over the real sources, `lists.json`, the `smartlist`
   verb. *Done when:* a hand-saved "starred, not heard in 180 days" answered by
   `smartlist show` against live Navidrome returns rows whose why lines quote
   real numbers, a fake-clocked test flips a row in and out across the 180-day
   line, and an unmeasured song is proven never to match an energy clause.
2. **See and play.** `lsinfo` rows, `listplaylists`, `Selector::List`, the two
   dj-gui screens with `w`. *Done when:* opening "Low tide" in dj-gui and
   pressing `p` enqueues it, the journal shows one action with clause evidence,
   undo removes exactly those rows, and with the server unreachable the list
   still opens marked as a snapshot.
3. **Plain words and agents.** The NL list-definition hit with echo and count,
   edit-in-place, `dj_lists` / `dj_play_list`. *Done when:* a real-inference
   utterance creates a list whose echoed rule matches what was said, a second
   utterance narrows it, and a test asserts the dj-mcp catalog contains no tool
   that can save or forget a list.
