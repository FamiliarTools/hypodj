//! The tool surface: nine reads, nine writes, one cancel, and the four rules that
//! make the surface the whole of the agent's reach.
//!
//! 1. **`deny_unknown_fields` on EVERY args struct.** harn forwards the model's
//!    arguments to `tools/call` verbatim; it does not validate them against the
//!    `inputSchema` it advertised (`function_schema` only passes the schema along as
//!    advice). So `additionalProperties: false` is decoration, and the only thing
//!    that actually rejects an invented key is this attribute. It matters twice: an
//!    extra key is what pads a compact-JSON approval preview past the point where a
//!    human still reads it, and it is what would reach harn's `ApprovalPolicy`
//!    fall-through to `args["path"]`.
//! 2. **No control character reaches the wire.** `MpdConn::command` refuses one now,
//!    but the check lives here too so the model gets a sentence it can act on
//!    instead of a transport error.
//! 3. **Every DSL value goes through [`hypodj_dsl::dsl_value`].** Never a `format!`
//!    of a raw string: the daemon's `match`/`query` selectors take exactly ONE
//!    token, so an unquoted `good vibes` selects on `good` and acts on the wrong
//!    rows.
//! 4. **Every write is `plan announce trigger immediate action <...> origin
//!    mcp:<sess>`** (announce, then act: `docs/design/announce-then-act.md` section
//!    2.1). The daemon says what it will do and when, and acts at the deadline
//!    unless someone says no; the tool returns the ANNOUNCEMENT (id, say, at,
//!    in_secs), not an outcome, because there is none yet. There is no go tool: an
//!    MCP write always runs its full countdown, so the human always has the window.
//!    `dj_cancel` says no (open to anyone), `dj_announcements` reads how it ended.
//!    The trigger is always immediate (a deferred plan fires with nobody watching
//!    and nothing in the preview says when), and the origin is appended LAST so the
//!    daemon's own modifier stripper reads it as the origin rather than as part of
//!    the action.
//!
//! Two exemptions, stated rather than hidden, act at once:
//! - `dj_transport {"do":"resume"}` sends the wire verb `pause 0`. `plan::Action`
//!   has no resume, and `Play{Current}` reloads the track from zero, which is not
//!   what a human means by "unpause". It is ungated and unjournaled; it destroys
//!   nothing and its inverse is one keypress.
//! - `dj_undo` sends `undo <jid>`: the correction of an act, which puts back only
//!   what that act took, and a correction that waits is a second surprise.

use serde::Deserialize;
use serde_json::{json, Value};

use hypodj_client::announce::{self, Announcement};

use crate::rpc::tool_text;
use crate::wire::{blocks, find, parse_journal, Dj};

/// The longest string argument accepted, matching the advertised `maxLength`. A
/// query longer than this is a paste, not a search.
const MAX_STR: usize = 80;

// ── argument structs ────────────────────────────────────────────────────────────
// Every one carries `deny_unknown_fields` (rule 1). The numeric fields are `i64`
// rather than their natural narrow types so an out-of-range value produces OUR
// sentence ("count must be 1..=10") instead of serde's "invalid value: integer `40`,
// expected u8", which tells a model nothing about the real bound.

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WhyArgs {
    #[serde(default)]
    id: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueArgs {
    #[serde(default)]
    offset: i64,
    #[serde(default = "twenty")]
    limit: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    query: String,
    #[serde(default = "ten")]
    limit: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArcArgs {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HeardArgs {
    #[serde(default = "twenty")]
    limit: i64,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Query,
    Genre,
    Radio,
    SimilarCurrent,
}

impl Default for Kind {
    fn default() -> Self {
        Kind::Query
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AddArgs {
    #[serde(default)]
    what: Option<String>,
    #[serde(default)]
    kind: Kind,
    count: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QidArgs {
    qid: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VolumeArgs {
    to: i64,
    #[serde(default = "eight")]
    over_seconds: i64,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Transport {
    Pause,
    Stop,
    Resume,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TransportArgs {
    // `do` is a Rust keyword; the JSON key is what the schema advertises.
    #[serde(rename = "do")]
    act: Transport,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdArgs {
    id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MaybeIdArgs {
    #[serde(default)]
    id: Option<String>,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Scope {
    All,
    AfterCurrent,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClearArgs {
    scope: Scope,
}

fn eight() -> i64 {
    8
}
fn ten() -> i64 {
    10
}
fn twenty() -> i64 {
    20
}

// ── the catalog ─────────────────────────────────────────────────────────────────

/// Every tool, in the order a model should discover them: look first, then act.
///
/// `readOnlyHint` is HONEST - it is true only for tools that issue no write verb at
/// all - because harn's `auto_approve_read_only` trusts it and a false hint would
/// auto-run a mutation with nobody in the loop.
pub fn catalog() -> Vec<Value> {
    let s = |props: Value, required: Value| {
        json!({"type": "object", "properties": props, "required": required, "additionalProperties": false})
    };
    let read = |name: &str, desc: &str, schema: Value| {
        json!({"name": name, "description": desc, "inputSchema": schema,
               "annotations": {"readOnlyHint": true}})
    };
    // Every announcing write says the same thing about WHEN, so an agent never
    // reads a returned id as a done deed.
    let write = |name: &str, desc: &str, schema: Value| {
        let desc = format!("{desc} {ANNOUNCES}");
        json!({"name": name, "description": desc, "inputSchema": schema,
               "annotations": {"readOnlyHint": false}})
    };
    let now_write = |name: &str, desc: &str, schema: Value| {
        json!({"name": name, "description": desc, "inputSchema": schema,
               "annotations": {"readOnlyHint": false}})
    };
    let what_props = |count_default: i64, count_desc: &str| {
        json!({
            "what": {"type": "string", "maxLength": MAX_STR,
                     "description": "the words to select on - a mood, an artist, a genre. \
                                     Required for kind=query and kind=genre; must be OMITTED \
                                     for kind=radio and kind=similar_current."},
            "kind": {"type": "string", "enum": ["query", "genre", "radio", "similar_current"],
                     "default": "query",
                     "description": "query = free text over the library; genre = a genre tag; \
                                     radio = keep the current seed going; similar_current = more \
                                     like what is playing"},
            "count": {"type": "integer", "minimum": 1, "maximum": 10, "default": count_default,
                      "description": count_desc},
        })
    };
    vec![
        read(
            "dj_now",
            "What is playing right now, plus whether there is an agent action you could still \
             retract. Look here before answering any question about the music.",
            s(json!({}), json!([])),
        ),
        read(
            "dj_queue",
            "The queue. Each row carries a `qid` - the STABLE queue id. Every tool that names a \
             row takes that qid and never a position: the daemon trims played rows off the front \
             and tops the queue up on its own, so a position read now is a different song later. \
             Never guess a qid; read it here first.",
            s(
                json!({
                    "offset": {"type": "integer", "minimum": 0, "default": 0},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 50, "default": 20},
                }),
                json!([]),
            ),
        ),
        read(
            "dj_search",
            "Search the library. Returns matching songs; it does NOT queue anything. Use \
             dj_enqueue to actually add music - it selects server-side and is usually better \
             than picking rows by hand.",
            s(
                json!({
                    "query": {"type": "string", "maxLength": MAX_STR},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 20, "default": 10},
                }),
                json!(["query"]),
            ),
        ),
        read(
            "dj_heard",
            "The listening ledger, as the daemon renders it: what was heard recently and what \
             was marked. Lines of prose, newest session first.",
            s(
                json!({"limit": {"type": "integer", "minimum": 1, "maximum": 50, "default": 20}}),
                json!([]),
            ),
        ),
        read(
            "dj_offline",
            "What plays offline: the albums the daemon's offline mirror holds, with how many \
             songs of each are on disk. Read from the disk, so it answers even with the server \
             unreachable. Pass an album's uri to dj_enqueue or dj_play_now to play it.",
            s(json!({}), json!([])),
        ),
        read(
            "dj_arcs",
            "His listening arcs: the recent listening sessions (newest first) with the shape \
             each traced - time of day, the mood or genre movements, the energy trajectory - \
             and the arcs he SAVED under a name. Lines are the daemon's own words; quote them. \
             Pass a saved arc's `name` to dj_play_arc to replay it.",
            s(json!({}), json!([])),
        ),
        read(
            "dj_journal",
            "The undo ring: the last actions the daemon executed, newest first, each with the \
             daemon's OWN description of what it did and whether it can still be retracted.",
            s(json!({}), json!([])),
        ),
        read(
            "dj_why",
            "Why the daemon did something: the newest journal entry (or the one with this id) \
             with its WITNESSED reason - what set it in motion, the human's words and the \
             translator that read them when there were any, and the evidence the action \
             consulted (seed, held need, time band). Quote it rather than paraphrase it: an \
             absent part is absent because the daemon did not witness it. When ask_claimed is \
             true the ask is a client's claim the daemon did NOT witness; say so.",
            s(json!({"id": {"type": "integer", "minimum": 1}}), json!([])),
        ),
        read(
            "dj_announcements",
            "Where announcements stand: with an `id` (from a write tool's result), that one; \
             without, every live countdown plus the ones that settled in the last 10 minutes. \
             `state` is announced (still counting down), acted, partial, stale (nothing was \
             done), refused (nothing was done) or cancelled; `result` and `steps` say what \
             the act did. Read this before telling the human something happened.",
            s(json!({"id": {"type": "string", "maxLength": MAX_STR}}), json!([])),
        ),
        write(
            "dj_enqueue",
            "Add music to the end of the queue without interrupting what is playing. The \
             default way to put music on.",
            s(what_props(3, "how many tracks to add"), json!([])),
        ),
        write(
            "dj_play_now",
            "Add music AND start playing it immediately, interrupting the current track. Use \
             dj_enqueue unless the human asked for something right now.",
            s(what_props(1, "how many tracks to add"), json!([])),
        ),
        write(
            "dj_play_arc",
            "Replay one of his SAVED arcs by its exact name from dj_arcs: its tracks, in the \
             order he heard them, minus the ones he skipped, starting now. Journaled like any \
             other write, so dj_undo takes it back.",
            s(json!({"name": {"type": "string", "maxLength": MAX_STR}}), json!(["name"])),
        ),
        write(
            "dj_jump",
            "Jump to a row already in the queue and play it. The qid comes from dj_queue.",
            s(json!({"qid": {"type": "integer", "minimum": 0}}), json!(["qid"])),
        ),
        write(
            "dj_volume",
            "Glide the volume to a level over some seconds. A fade, not a jump - 0 seconds is \
             allowed but abrupt.",
            s(
                json!({
                    "to": {"type": "integer", "minimum": 0, "maximum": 100},
                    "over_seconds": {"type": "integer", "minimum": 0, "maximum": 300, "default": 8},
                }),
                json!(["to"]),
            ),
        ),
        now_write(
            "dj_transport",
            "Pause, stop, or resume playback. Resume picks up where a pause left off and acts \
             AT ONCE (it destroys nothing). Pause and stop are ANNOUNCED: the result is an \
             announcement (id, say, at, in_secs) and the daemon acts after the countdown \
             unless someone cancels it (dj_cancel); there is no way to skip the wait.",
            s(
                json!({"do": {"type": "string", "enum": ["pause", "stop", "resume"]}}),
                json!(["do"]),
            ),
        ),
        now_write(
            "dj_undo",
            "Retract the newest still-undoable action, but ONLY if this session caused it. Call \
             this the moment what came back disagrees with what was asked - and say so. Acts AT \
             ONCE (a correction that waits is a second surprise). To stop something that has \
             not happened yet, use dj_cancel instead.",
            s(json!({}), json!([])),
        ),
        write(
            "dj_remove",
            "Remove one row from the queue by its qid, from dj_queue. One row per call.",
            s(json!({"qid": {"type": "integer", "minimum": 0}}), json!(["qid"])),
        ),
        write(
            "dj_clear",
            "Empty the queue: `all` wipes it, `after_current` keeps what is playing and drops \
             the rest. Destructive - be sure this is what was asked.",
            s(
                json!({"scope": {"type": "string", "enum": ["all", "after_current"]}}),
                json!(["scope"]),
            ),
        ),
        now_write(
            "dj_cancel",
            "Say no to an announcement before it acts: pass its `id` (from a write tool's \
             result or dj_announcements). Acts at once. Anyone may cancel anything still \
             counting down, including the human's own; cancel only what you were asked to, \
             or what you announced by mistake. Once the act has started the answer is \
             `too_late` and nothing changes (use dj_undo then).",
            s(json!({"id": {"type": "string", "maxLength": MAX_STR}}), json!(["id"])),
        ),
    ]
}

/// The sentence every announcing write tool's description ends with.
const ANNOUNCES: &str = "ANNOUNCED, not done at once: the result is an announcement (id, say, \
     at, in_secs) and the daemon acts after the countdown unless someone cancels it \
     (dj_cancel). There is no way to skip the wait. dj_announcements with the id reads \
     how it ended.";

// ── dispatch ────────────────────────────────────────────────────────────────────

/// Run one `tools/call`. Returns the RESULT object (with `isError`), never a
/// JSON-RPC error - see [`crate::rpc`] for why that distinction is load-bearing.
///
/// `origin` is the full `mcp:sess-xxxxxxxx` string; it is written into every plan
/// and is what `dj_undo` matches the journal against.
pub fn call(dj: &mut Dj, origin: &str, name: &str, args: &Value) -> Value {
    // A missing / null `arguments` is an empty object, which still has to pass
    // `deny_unknown_fields` - so a tool with required fields still fails loudly.
    let args = match args {
        Value::Null => json!({}),
        v => v.clone(),
    };
    match run(dj, origin, name, args) {
        Ok(v) => tool_text(v.to_string(), false),
        Err(msg) => tool_text(msg, true),
    }
}

fn run(dj: &mut Dj, origin: &str, name: &str, args: Value) -> Result<Value, String> {
    match name {
        "dj_now" => {
            decode::<NoArgs>(args)?;
            now(dj)
        }
        "dj_queue" => {
            let a = decode::<QueueArgs>(args)?;
            let offset = bounded("offset", a.offset, 0, i64::MAX)? as usize;
            let limit = bounded("limit", a.limit, 1, 50)? as usize;
            queue(dj, offset, limit)
        }
        "dj_search" => {
            let a = decode::<SearchArgs>(args)?;
            let q = text("query", &a.query)?;
            let limit = bounded("limit", a.limit, 1, 20)? as usize;
            search(dj, &q, limit)
        }
        "dj_heard" => {
            let a = decode::<HeardArgs>(args)?;
            let limit = bounded("limit", a.limit, 1, 50)?;
            heard(dj, limit)
        }
        "dj_journal" => {
            decode::<NoArgs>(args)?;
            journal(dj)
        }
        "dj_why" => {
            let a = decode::<WhyArgs>(args)?;
            why(dj, a.id)
        }
        "dj_offline" => {
            decode::<NoArgs>(args)?;
            offline(dj)
        }
        "dj_announcements" => {
            let a = decode::<MaybeIdArgs>(args)?;
            let id = a.id.map(|i| announcement_id(&i)).transpose()?;
            announcements(dj, id.as_deref())
        }
        "dj_cancel" => {
            let a = decode::<IdArgs>(args)?;
            let id = announcement_id(&a.id)?;
            cancel(dj, &id)
        }
        "dj_enqueue" => {
            let a = decode::<AddArgs>(args)?;
            add(dj, origin, "enqueue", a, 3)
        }
        "dj_play_now" => {
            let a = decode::<AddArgs>(args)?;
            add(dj, origin, "playnow", a, 1)
        }
        "dj_arcs" => {
            decode::<NoArgs>(args)?;
            arcs(dj)
        }
        "dj_play_arc" => {
            let a = decode::<ArcArgs>(args)?;
            let name = text("name", &a.name)?;
            // The daemon resolves the name to the arc's tracks at execute time and
            // takes at most this many; an arc is bounded to the same ceiling.
            write_plan(dj, origin, &format!("playnow arc {} {ARC_MAX_TRACKS}", value("name", &name)?))
        }
        "dj_jump" => {
            let a = decode::<QidArgs>(args)?;
            let qid = bounded("qid", a.qid, 0, i64::MAX)?;
            write_plan(dj, origin, &format!("play id {qid}"))
        }
        "dj_volume" => {
            let a = decode::<VolumeArgs>(args)?;
            let to = bounded("to", a.to, 0, 100)?;
            let over = bounded("over_seconds", a.over_seconds, 0, 300)?;
            write_plan(dj, origin, &format!("fade to {to} {over}"))
        }
        "dj_transport" => {
            let a = decode::<TransportArgs>(args)?;
            match a.act {
                Transport::Pause => write_plan(dj, origin, "pause"),
                Transport::Stop => write_plan(dj, origin, "stop"),
                Transport::Resume => resume(dj),
            }
        }
        "dj_undo" => {
            decode::<NoArgs>(args)?;
            undo(dj, origin)
        }
        "dj_remove" => {
            let a = decode::<QidArgs>(args)?;
            let qid = bounded("qid", a.qid, 0, i64::MAX)?;
            write_plan(dj, origin, &format!("remove id {qid}"))
        }
        "dj_clear" => {
            let a = decode::<ClearArgs>(args)?;
            let scope = match a.scope {
                Scope::All => "all",
                Scope::AfterCurrent => "after",
            };
            write_plan(dj, origin, &format!("clear {scope}"))
        }
        other => Err(format!("no such tool: {other}")),
    }
}

/// Deserialize the arguments, turning serde's message into the model's whole
/// explanation. `deny_unknown_fields` is what makes an invented key land here.
fn decode<T: serde::de::DeserializeOwned>(args: Value) -> Result<T, String> {
    serde_json::from_value(args).map_err(|e| format!("bad arguments: {e}"))
}

/// Enforce a numeric bound HERE, because the advertised `minimum`/`maximum` is only
/// advice: harn hands the model's arguments over without checking them.
fn bounded(label: &str, v: i64, lo: i64, hi: i64) -> Result<i64, String> {
    if v < lo || v > hi {
        if hi == i64::MAX {
            return Err(format!("{label} must be at least {lo} (got {v})"));
        }
        return Err(format!("{label} must be {lo}..={hi} (got {v})"));
    }
    Ok(v)
}

/// Rule 2: no control character reaches the wire, and no oversized paste either.
/// `dsl_value` would refuse the control char anyway; this runs first so the model
/// reads WHY instead of a transport-shaped error.
fn text(label: &str, s: &str) -> Result<String, String> {
    if s.chars().any(char::is_control) {
        return Err(format!(
            "{label} contains a control character (a newline, tab or similar). \
             Values are single-line text; nothing was sent."
        ));
    }
    if s.chars().count() > MAX_STR {
        return Err(format!("{label} is longer than {MAX_STR} characters"));
    }
    Ok(s.to_string())
}

/// Rule 3: the ONE way a caller-supplied value becomes a DSL token.
fn value(label: &str, s: &str) -> Result<String, String> {
    let s = text(label, s)?;
    hypodj_dsl::dsl_value(&s)
        .ok_or_else(|| format!("{label} cannot be expressed as a plan value; nothing was sent"))
}

// ── reads ───────────────────────────────────────────────────────────────────────

fn now(dj: &mut Dj) -> Result<Value, String> {
    let status = dj.read("status").map_err(|e| e.message())?;
    let current = dj.read("currentsong").map_err(|e| e.message())?;
    // A journal read is cheap (an in-memory ring) and it is what turns "I did
    // something wrong" into an action the model can actually take.
    let undo_available = dj
        .read("journal")
        .map(|p| parse_journal(&p).iter().any(|e| e.undoable))
        .unwrap_or(false);
    let buffering = hypodj_client::model::now_playing(&status, &current).buffering;
    Ok(json!({
        "state": find(&status, "state"),
        // `state` stays "play" while a stream is short of bytes; this says no sound is
        // coming out of it. The percentage is null until the refill can be measured.
        "buffering": buffering.is_some(),
        "buffering_pct": buffering.and_then(|b| b.pct),
        "artist": find(&current, "Artist"),
        "title": find(&current, "Title"),
        "album": find(&current, "Album"),
        "qid": find(&status, "songid").and_then(|v| v.parse::<u64>().ok()),
        // hypodj's `status` carries no `elapsed` pair (it is not emitted at all), so
        // this is null rather than a fabricated number. Stated, not silently omitted.
        "elapsed": Value::Null,
        "duration": find(&status, "duration").and_then(|v| v.parse::<f64>().ok()),
        "volume": find(&status, "volume").and_then(|v| v.parse::<i64>().ok()),
        "queue_len": queue_len(&status),
        "undo_available": undo_available,
        // Why a row was skipped or did not play, in the daemon's words; null when nothing
        // has failed.
        "error": find(&status, "error"),
    }))
}

fn queue(dj: &mut Dj, offset: usize, limit: usize) -> Result<Value, String> {
    let pairs = dj.read("playlistinfo").map_err(|e| e.message())?;
    let rows = blocks(&pairs, "file");
    let total = rows.len();
    let items: Vec<Value> = rows
        .iter()
        .skip(offset)
        .take(limit)
        .enumerate()
        .map(|(i, b)| {
            json!({
                "pos": find(b, "Pos").and_then(|v| v.parse::<usize>().ok()).unwrap_or(offset + i),
                "qid": find(b, "Id").and_then(|v| v.parse::<u64>().ok()),
                "artist": find(b, "Artist"),
                "title": find(b, "Title"),
                "album": find(b, "Album"),
                "secs": find(b, "Time").and_then(|v| v.parse::<u64>().ok()),
            })
        })
        .collect();
    Ok(json!({"total": total, "items": items}))
}

fn search(dj: &mut Dj, query: &str, limit: usize) -> Result<Value, String> {
    let line = format!("search any {}", value("query", query)?);
    let pairs = dj.read(&line).map_err(|e| e.message())?;
    let hits: Vec<Value> = blocks(&pairs, "file")
        .iter()
        .take(limit)
        .map(|b| {
            json!({
                "artist": find(b, "Artist"),
                "title": find(b, "Title"),
                "album": find(b, "Album"),
            })
        })
        .collect();
    Ok(json!({"hits": hits}))
}

fn heard(dj: &mut Dj, limit: i64) -> Result<Value, String> {
    let pairs = dj.read(&format!("heard limit {limit}")).map_err(|e| e.message())?;
    // The daemon renders the ledger itself, as prose lines under a `heard` key -
    // there is no structured play list on the wire, so this passes the daemon's own
    // words through rather than inventing fields it would have to guess at.
    let lines: Vec<&str> = pairs
        .iter()
        .filter(|(k, _)| k == "heard")
        .map(|(_, v)| v.as_str())
        .collect();
    Ok(json!({"lines": lines}))
}

/// The ceiling a replay asks for: the daemon's `plan::MAX_ENQUEUE`, which a saved arc
/// is bounded to on save (this crate cannot name it: it never links hypodj-core).
const ARC_MAX_TRACKS: u32 = 100;

/// `arc` and `arc saved` are plain reads: the listing touches no `Action` and writes
/// nothing. The forget and save verbs are deliberately NOT on this surface: they
/// rewrite his local arcs file outside the journal, so an agent could not retract
/// them (the retractability invariant), and naming an arc is his act, not an agent's.
fn arcs(dj: &mut Dj) -> Result<Value, String> {
    let recent = dj.read("arc").map_err(|e| e.message())?;
    let saved = dj.read("arc saved").map_err(|e| e.message())?;
    Ok(json!({"sessions": parse_arc_rows(&recent, "ArcSession"), "saved": parse_arc_rows(&saved, "ArcName")}))
}

/// Rows of `<handle>: x` then `arc: <line>`. A line with no handle before it (the
/// daemon's "nothing yet" sentence) becomes `note`.
fn parse_arc_rows(pairs: &[(String, String)], handle: &str) -> Value {
    let mut rows = Vec::new();
    let mut note = None;
    let mut pending: Option<&str> = None;
    for (k, v) in pairs {
        if k == handle {
            pending = Some(v);
        } else if k == "arc" {
            match pending.take() {
                Some(h) if handle == "ArcSession" => {
                    rows.push(json!({"n": h.parse::<u64>().ok(), "line": v}))
                }
                Some(h) => rows.push(json!({"name": h, "line": v})),
                None => note = Some(v.clone()),
            }
        }
    }
    json!({"rows": rows, "note": note})
}

/// `store albums` is a plain read on the wire (no plan, no `Action`), so this tool
/// sits beside `dj_heard` outside the retractable layer with nothing to retract.
fn offline(dj: &mut Dj) -> Result<Value, String> {
    let pairs = dj.read("store albums").map_err(|e| e.message())?;
    Ok(parse_offline(&pairs))
}

/// The daemon's `store albums` rows: a headline (`OfflineSummary`) then, per album,
/// `OfflineAlbum` (worded) followed by its uri (`-` for none), bare name and song
/// count. A record starts at each `OfflineAlbum`.
fn parse_offline(pairs: &[(String, String)]) -> Value {
    let summary = pairs.iter().find(|(k, _)| k == "OfflineSummary").map(|(_, v)| v.clone());
    let mut albums: Vec<serde_json::Map<String, Value>> = Vec::new();
    for (k, v) in pairs {
        let field = match k.as_str() {
            "OfflineAlbum" => {
                let mut m = serde_json::Map::new();
                m.insert("line".into(), json!(v));
                m.insert("uri".into(), Value::Null);
                albums.push(m);
                continue;
            }
            "OfflineAlbumUri" if v != "-" => ("uri", json!(v)),
            "OfflineAlbumName" => ("name", json!(v)),
            "OfflineAlbumSongs" => ("songs", json!(v.parse::<u64>().unwrap_or(0))),
            _ => continue,
        };
        if let Some(a) = albums.last_mut() {
            a.insert(field.0.into(), field.1);
        }
    }
    json!({"summary": summary, "albums": albums})
}

fn journal(dj: &mut Dj) -> Result<Value, String> {
    let pairs = dj.read("journal").map_err(|e| e.message())?;
    let entries: Vec<Value> = parse_journal(&pairs)
        .into_iter()
        .map(|e| {
            json!({"id": e.id, "age_s": e.age_s, "origin": e.origin,
                   "act": e.act, "did": e.did, "why": e.why, "ask": e.ask, "via": e.via,
                   "ask_claimed": e.ask_claimed, "undoable": e.undoable})
        })
        .collect();
    Ok(json!({"entries": entries}))
}

/// One entry's witnessed reason, structured. Read-only: `why` mutates nothing.
fn why(dj: &mut Dj, id: Option<u64>) -> Result<Value, String> {
    let line = match id {
        Some(n) => format!("why {n}"),
        None => "why".to_string(),
    };
    let pairs = dj.read(&line).map_err(|e| e.message())?;
    let e = parse_journal(&pairs)
        .into_iter()
        .next()
        .ok_or_else(|| "the daemon answered with no journal entry".to_string())?;
    Ok(json!({"id": e.id, "age_s": e.age_s, "origin": e.origin, "act": e.act, "did": e.did,
              "why": e.why, "cause": e.cause, "ask": e.ask, "via": e.via,
              // A CLIENT's claim (a client-side translator's word), not words the
              // daemon received: an agent must not read `ask` as witnessed then.
              "ask_claimed": e.ask_claimed,
              "evidence": e.evidence, "undoable": e.undoable}))
}

// ── writes ──────────────────────────────────────────────────────────────────────

fn add(dj: &mut Dj, origin: &str, verb: &str, a: AddArgs, default_count: i64) -> Result<Value, String> {
    let count = bounded("count", a.count.unwrap_or(default_count), 1, 10)?;
    // `what` is required for the two selectors that take a value and FORBIDDEN for
    // the two that do not. Forbidden rather than ignored: a model that passes
    // `{"kind":"radio","what":"jazz"}` believes it asked for jazz radio, and
    // silently dropping the word would make the read-back the only place the truth
    // appears - after the fact.
    let tail = match a.kind {
        Kind::Query | Kind::Genre => {
            let what = a.what.as_deref().ok_or_else(|| {
                "what is required for kind=query and kind=genre".to_string()
            })?;
            let sel = if a.kind == Kind::Query { "query" } else { "genre" };
            format!("{verb} {sel} {} {count}", value("what", what)?)
        }
        Kind::Radio | Kind::SimilarCurrent => {
            if a.what.is_some() {
                return Err(
                    "what must be omitted for kind=radio and kind=similar_current \
                     (they take their seed from what is playing)"
                        .to_string(),
                );
            }
            let sel = if matches!(a.kind, Kind::Radio) { "radio" } else { "similar_current" };
            format!("{verb} {sel} {count}")
        }
    };
    write_plan(dj, origin, &tail)
}

/// Rule 4: every write announces. The reply is the announcement record, read
/// through the one parser every surface uses (`hypodj_client::announce`); nothing
/// has happened yet, so there is no `did` to report.
fn write_plan(dj: &mut Dj, origin: &str, action: &str) -> Result<Value, String> {
    let line = format!("plan announce trigger immediate action {action} origin {origin}");
    let pairs = match dj.write(&line) {
        Ok(p) => p,
        Err(e) if e.is_unknown() => {
            return Ok(json!({"ok": false, "outcome": "unknown", "hint": e.message()}))
        }
        Err(e) => return Err(e.message()),
    };
    let Some(a) = announce::from_pairs(&pairs).into_iter().next() else {
        return Err("hypodj answered without an announcement; nothing was announced".into());
    };
    let note = format!(
        "nothing has happened yet: hypodj acts in {} s unless someone cancels it \
         (dj_cancel with id {}); dj_announcements with that id reads how it ended",
        a.in_secs, a.id
    );
    let mut v = record(&a);
    v["ok"] = json!(true);
    v["note"] = json!(note);
    Ok(v)
}

/// The announcement record as JSON: the same keys as djc's `hypodj.announce.v1`
/// records, so an agent on MCP and an agent on djc read one contract.
fn record(a: &Announcement) -> Value {
    json!({
        "id": a.id,
        "state": a.state,
        "kind": a.kind,
        "say": a.say,
        "will": a.will,
        "at": a.at,
        "in_secs": a.in_secs,
        "origin": a.origin,
        "via": a.via,
        "by": a.by,
        "result": a.result,
        "reason": a.reason,
        "steps": a.steps.iter().map(|(state, text)| json!({"state": state, "text": text})).collect::<Vec<_>>(),
        "line": a.state_line(),
    })
}

/// An id the daemon could hold, checked here so a malformed one is a sentence and
/// never a wire line.
fn announcement_id(id: &str) -> Result<String, String> {
    let id = text("id", id)?;
    if announce::is_id(&id) {
        Ok(id)
    } else {
        Err(format!("id must look like nl-<hex> (from a write tool's result), got {id:?}; nothing was sent"))
    }
}

fn announcements(dj: &mut Dj, id: Option<&str>) -> Result<Value, String> {
    let line = match id {
        Some(id) => format!("nl status {id}"),
        None => "nl status".to_string(),
    };
    let pairs = dj.read(&line).map_err(|e| e.message())?;
    Ok(json!({"announcements": announce::from_pairs(&pairs).iter().map(record).collect::<Vec<_>>()}))
}

/// Say no. The daemon answers with where the announcement stands: `cancelled` when
/// this no won, otherwise the state that did (too late once it started acting).
fn cancel(dj: &mut Dj, id: &str) -> Result<Value, String> {
    let pairs = match dj.write(&format!("nl cancel {id}")) {
        Ok(p) => p,
        Err(e) if e.is_unknown() => {
            return Ok(json!({"ok": false, "outcome": "unknown", "hint": e.message()}))
        }
        Err(e) => return Err(e.message()),
    };
    let Some(a) = announce::from_pairs(&pairs).into_iter().next() else {
        return Err("hypodj answered the cancel without a record".into());
    };
    let mut v = record(&a);
    v["ok"] = json!(true);
    v["cancelled"] = json!(a.state == "cancelled");
    v["too_late"] = json!(a.too_late());
    Ok(v)
}

/// The single wire verb this server emits. See the module note.
fn resume(dj: &mut Dj) -> Result<Value, String> {
    match dj.write("pause 0") {
        Ok(_) => {}
        Err(e) if e.is_unknown() => {
            return Ok(json!({"ok": false, "outcome": "unknown", "hint": e.message()}))
        }
        Err(e) => return Err(e.message()),
    }
    Ok(json!({
        "ok": true,
        "did": "resumed",
        "jid": Value::Null,
        // Truthfully false: resume is not a plan Action, so nothing journaled it.
        // Its inverse is dj_transport {"do":"pause"}.
        "undoable": false,
        "queue_len": queue_len_now(dj),
    }))
}

/// Retract this session's newest action - and refuse to retract anyone else's.
///
/// The check is on the TOP undoable entry rather than on "the newest of mine",
/// because the ring is a stack: retracting a buried entry would mean discarding
/// everything above it, including a human's own action.
fn undo(dj: &mut Dj, origin: &str) -> Result<Value, String> {
    let entries = dj.read("journal").map(|p| parse_journal(&p)).map_err(|e| e.message())?;
    let top = entries
        .iter()
        .find(|e| e.undoable)
        .ok_or_else(|| "there is nothing left to undo".to_string())?;
    if top.origin != origin {
        return Err(format!(
            "the newest undoable action is not this session's - it was {}'s ({}). \
             dj_undo only retracts what you did; tell the human what you see instead.",
            top.origin, top.did
        ));
    }
    let id = top.id;
    match dj.write(&format!("undo {id}")) {
        Ok(_) => {}
        Err(e) if e.is_unknown() => {
            return Ok(json!({"ok": false, "outcome": "unknown", "hint": e.message()}))
        }
        Err(e) => return Err(e.message()),
    }
    // The daemon journals the retraction itself, so its own sentence for what came
    // back is read out of the ring rather than composed here.
    let did = dj
        .read("journal")
        .map(|p| parse_journal(&p))
        .ok()
        .and_then(|e| e.into_iter().next())
        .map(|e| e.did)
        .unwrap_or_else(|| format!("undone: {}", top.did));
    Ok(json!({
        "ok": true,
        "did": did,
        "jid": id,
        // An undo is journaled but not itself undoable - a redo is not promised.
        "undoable": false,
        "queue_len": queue_len_now(dj),
    }))
}

fn queue_len(status: &[(String, String)]) -> Option<u64> {
    find(status, "playlistlength").and_then(|v| v.parse().ok())
}

fn queue_len_now(dj: &mut Dj) -> Option<u64> {
    dj.read("status").ok().and_then(|s| queue_len(&s))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_err<T: serde::de::DeserializeOwned>(v: Value) -> String {
        decode::<T>(v).err().expect("should have been rejected")
    }

    // RULE 1. An invented key must FAIL the call, on every args struct - including
    // the ones whose schema is `{}`, which are otherwise the easiest to slip a key
    // past. This is the truncation-spoof carrier and the ApprovalPolicy poison
    // vector, and harn does not check it for us.
    #[test]
    fn every_args_struct_refuses_an_unknown_key() {
        assert!(decode_err::<NoArgs>(json!({"path": "/"})).contains("unknown field `path`"));
        assert!(decode_err::<QueueArgs>(json!({"limit": 5, "path": "/"})).contains("path"));
        assert!(decode_err::<SearchArgs>(json!({"query": "a", "command": "rm"})).contains("command"));
        assert!(decode_err::<HeardArgs>(json!({"x": 1})).contains("unknown field"));
        assert!(decode_err::<AddArgs>(json!({"what": "a", "path": "/"})).contains("path"));
        assert!(decode_err::<QidArgs>(json!({"qid": 3, "pos": 1})).contains("pos"));
        assert!(decode_err::<VolumeArgs>(json!({"to": 40, "db": -8})).contains("db"));
        assert!(decode_err::<TransportArgs>(json!({"do": "pause", "force": true})).contains("force"));
        assert!(decode_err::<ClearArgs>(json!({"scope": "all", "path": "/"})).contains("path"));
    }

    // The same rule through the FULL dispatch, with a Dj that has no daemon behind
    // it: the rejection happens before any connect is attempted, so a bad key can
    // never be the thing that opens a socket.
    #[test]
    fn dispatch_rejects_an_unknown_key_before_touching_the_wire() {
        // Port 0 cannot be connected to, so a call that reached the wire would say
        // "not reachable" instead of naming the field.
        let mut dj = Dj::new("127.0.0.1".into(), 0);
        let out = call(&mut dj, "mcp:sess-00000000", "dj_clear", &json!({"path": "/", "scope": "all"}));
        assert_eq!(out["isError"], json!(true));
        let text = out["content"][0]["text"].as_str().unwrap_or("");
        assert!(text.contains("unknown field `path`"), "{text}");
        assert!(!text.contains("not reachable"), "nothing was sent: {text}");
    }

    // RULE 2. A control character in ANY string argument is refused with a sentence,
    // before the wire. The classic payload is a newline that would frame a second
    // command line onto the socket.
    #[test]
    fn a_control_character_is_refused_and_nothing_is_sent() {
        let mut dj = Dj::new("127.0.0.1".into(), 0);
        for (tool, args) in [
            ("dj_enqueue", json!({"what": "a\nsetvol 100"})),
            ("dj_play_now", json!({"what": "a\rclear"})),
            ("dj_search", json!({"query": "tab\there"})),
        ] {
            let out = call(&mut dj, "mcp:sess-00000000", tool, &args);
            assert_eq!(out["isError"], json!(true), "{tool}");
            let text = out["content"][0]["text"].as_str().unwrap_or("");
            assert!(text.contains("control character"), "{tool}: {text}");
            assert!(text.contains("nothing was sent"), "{tool}: {text}");
        }
        // And the low-level guard agrees, so the rule holds even if a future caller
        // forgets the pre-check.
        assert!(hypodj_dsl::dsl_value("a\nsetvol 100").is_none());
    }

    // RULE 3. A multi-word value survives as ONE token. Unquoted, the daemon's
    // selector parser would take `good` and act on the wrong rows.
    #[test]
    fn a_multi_word_value_is_quoted_into_one_token() {
        let v = value("what", "good vibes").unwrap();
        assert_eq!(v, "\"good vibes\"");
        let line = format!("plan announce trigger immediate action enqueue query {v} 3 origin mcp:sess-1");
        let toks = hypodj_dsl::tokenize(&line);
        assert_eq!(
            toks,
            ["plan", "announce", "trigger", "immediate", "action", "enqueue", "query", "good vibes",
             "3", "origin", "mcp:sess-1"]
                .map(String::from)
                .to_vec()
        );
        // A quote and a backslash survive too, still as one token.
        let v = value("what", r#"say "hi" \ now"#).unwrap();
        assert_eq!(hypodj_dsl::tokenize(&v), vec![r#"say "hi" \ now"#.to_string()]);
    }

    // RULE 4. Every emitted plan line is `trigger immediate` and ends with the
    // origin - the last two tokens, because the daemon's stripper reads the FIRST
    // `origin` token as the marker and truncates the action there.
    #[test]
    fn every_write_is_immediate_and_ends_with_the_origin() {
        let origin = "mcp:sess-deadbeef";
        for tail in [
            "enqueue query \"good vibes\" 3",
            "playnow radio 1",
            "playnow arc \"Warm Room\" 100",
            "play id 88",
            "fade to 40 8",
            "pause",
            "stop",
            "remove id 12",
            "clear all",
            "clear after",
        ] {
            let line = format!("plan announce trigger immediate action {tail} origin {origin}");
            let toks = hypodj_dsl::tokenize(&line);
            assert_eq!(toks[1], "announce");
            assert_eq!(toks[2], "trigger");
            assert_eq!(toks[3], "immediate");
            assert_eq!(toks[toks.len() - 2], "origin");
            assert_eq!(toks[toks.len() - 1], origin);
            // The origin is a bare word, so it can never need quoting and can never
            // be split into two tokens.
            assert_eq!(hypodj_dsl::dsl_value(origin).as_deref(), Some(origin));
        }
    }

    #[test]
    fn bounds_are_enforced_here_because_the_schema_is_only_advice() {
        assert!(bounded("count", 11, 1, 10).unwrap_err().contains("1..=10"));
        assert!(bounded("count", 0, 1, 10).unwrap_err().contains("1..=10"));
        assert_eq!(bounded("to", 100, 0, 100).unwrap(), 100);
        assert!(bounded("to", 101, 0, 100).unwrap_err().contains("0..=100"));
        assert!(bounded("qid", -1, 0, i64::MAX).unwrap_err().contains("at least 0"));
        assert!(text("query", &"x".repeat(81)).unwrap_err().contains("longer than 80"));
        assert!(text("query", &"x".repeat(80)).is_ok());
    }

    #[test]
    fn a_selector_that_takes_no_value_refuses_one_instead_of_dropping_it() {
        let mut dj = Dj::new("127.0.0.1".into(), 0);
        let out = call(&mut dj, "mcp:sess-1", "dj_enqueue", &json!({"kind": "radio", "what": "jazz"}));
        assert_eq!(out["isError"], json!(true));
        assert!(out["content"][0]["text"].as_str().unwrap_or("").contains("must be omitted"));
        // And the two that DO take one refuse to proceed without it.
        let out = call(&mut dj, "mcp:sess-1", "dj_enqueue", &json!({"kind": "genre"}));
        assert!(out["content"][0]["text"].as_str().unwrap_or("").contains("what is required"));
    }

    #[test]
    fn the_catalog_is_nineteen_tools_with_honest_read_only_hints() {
        let c = catalog();
        assert_eq!(c.len(), 19);
        let hint = |n: &str| {
            c.iter()
                .find(|t| t["name"] == json!(n))
                .unwrap_or_else(|| panic!("{n} missing"))["annotations"]["readOnlyHint"]
                .clone()
        };
        for r in [
            "dj_now", "dj_queue", "dj_search", "dj_heard", "dj_arcs", "dj_journal", "dj_why", "dj_offline",
            "dj_announcements",
        ] {
            assert_eq!(hint(r), json!(true), "{r} issues no write verb");
        }
        for w in [
            "dj_enqueue", "dj_play_now", "dj_play_arc", "dj_jump", "dj_volume", "dj_transport", "dj_undo",
            "dj_remove", "dj_clear", "dj_cancel",
        ] {
            assert_eq!(hint(w), json!(false), "{w} mutates");
        }
        // Every announcing write says it waits; the two that act at once say so,
        // and nothing offers a go.
        let desc = |n: &str| c.iter().find(|t| t["name"] == json!(n)).unwrap()["description"].as_str().unwrap().to_string();
        for w in ["dj_enqueue", "dj_play_now", "dj_play_arc", "dj_jump", "dj_volume", "dj_remove", "dj_clear"] {
            assert!(desc(w).contains("ANNOUNCED") && desc(w).contains("dj_cancel"), "{w}");
        }
        for w in ["dj_undo", "dj_cancel"] {
            assert!(desc(w).contains("at once") || desc(w).contains("AT ONCE"), "{w}");
            assert!(!desc(w).contains("ANNOUNCED, not done"), "{w}");
        }
        assert!(desc("dj_transport").contains("Resume") && desc("dj_transport").contains("ANNOUNCED"));
        assert!(!c.iter().any(|t| t["name"].as_str().unwrap().contains("go")), "no go tool for MCP");
        // Every schema closes itself, even though that is advice harn does not
        // enforce - the enforcement is `deny_unknown_fields`, tested above.
        for t in &c {
            assert_eq!(t["inputSchema"]["additionalProperties"], json!(false), "{}", t["name"]);
            assert_eq!(t["inputSchema"]["type"], json!("object"));
            assert!(t["description"].as_str().is_some_and(|d| !d.is_empty()));
        }
    }

    /// THE AGENT-SURFACE INVARIANT (acquire doc 3.3): no tool is named for, or
    /// emits a wire line of, `acquire` or `station`, and the only `nl` lines are
    /// `nl cancel` and `nl status` (saying no and reading, open to anyone). So an
    /// agent can neither ask in plain words, nor cut a countdown short (`go`,
    /// `confirm`), nor write a station. The needles are built at run time so this
    /// test's own text does not match itself.
    #[test]
    fn no_tool_reaches_acquire_station_or_nl() {
        for t in catalog() {
            let name = t["name"].as_str().unwrap_or_default().to_ascii_lowercase();
            for w in ["acquire", "station", "nl"] {
                assert!(!name.split('_').any(|p| p == w), "tool {name} names {w}");
            }
        }
        let crate_src = [
            ("tools.rs", include_str!("tools.rs")),
            ("wire.rs", include_str!("wire.rs")),
            ("rpc.rs", include_str!("rpc.rs")),
            ("main.rs", include_str!("main.rs")),
        ];
        for (file, src) in crate_src {
            let body = src.split("mod tests {").next().unwrap_or(src);
            for verb in ["acquire", "station", "stations"] {
                for q in ['"', '\'', '`'] {
                    let needle = format!("{q}{verb} ");
                    assert!(!body.contains(&needle), "{file} emits a `{verb}` wire line");
                }
            }
            let nl = ["n", "l "].concat();
            for q in ['"', '\'', '`'] {
                for (i, _) in body.match_indices(&format!("{q}{nl}")) {
                    let rest = &body[i + 1 + nl.len()..];
                    assert!(
                        rest.starts_with("cancel ") || rest.starts_with("status"),
                        "{file} emits an nl wire line other than cancel or status: {}",
                        &rest[..rest.len().min(30)]
                    );
                }
            }
        }
    }

    /// THE AGENT-SURFACE INVARIANT for remove-from-library (`hypodj_core::trash`):
    /// no tool is named for it, and no source line emits a `restore` wire line or
    /// a top-level `remove`. The one `remove` this crate speaks is the plan DSL's
    /// QUEUE removal (`remove id <qid>`), and it only ever travels inside
    /// `plan announce`. Needles built at run time so this text does not match itself.
    #[test]
    fn no_tool_reaches_remove_from_library_or_restore() {
        for t in catalog() {
            let name = t["name"].as_str().unwrap_or_default().to_ascii_lowercase();
            for w in ["restore", "trash", "library", "delete", "file"] {
                assert!(!name.split('_').any(|p| p == w), "tool {name} names {w}");
            }
        }
        let crate_src = [
            ("tools.rs", include_str!("tools.rs")),
            ("wire.rs", include_str!("wire.rs")),
            ("rpc.rs", include_str!("rpc.rs")),
            ("main.rs", include_str!("main.rs")),
        ];
        let restore = ["re", "store"].concat();
        let remove = ["re", "move "].concat();
        let plan_remove = format!("{remove}id {{qid}}");
        for (file, src) in crate_src {
            let body = src.split("mod tests {").next().unwrap_or(src);
            for q in ['"', '\'', '`'] {
                assert!(!body.contains(&format!("{q}{restore}")), "{file} emits a restore wire line");
                for (i, _) in body.match_indices(&format!("{q}{remove}")) {
                    let rest = &body[i + 1..];
                    assert!(rest.starts_with(&plan_remove), "{file} emits a top-level remove: {}", &rest[..rest.len().min(40)]);
                }
            }
        }
        // And that one queue removal goes through the plan path.
        let tools = include_str!("tools.rs");
        assert!(tools.contains(&format!("write_plan(dj, origin, &format!(\"{plan_remove}\"))")));
    }

    #[test]
    fn arc_rows_keep_their_handles_and_the_empty_sentence_is_a_note() {
        let p = |v: &[(&str, &str)]| v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>();
        let saved = parse_arc_rows(&p(&[("ArcName", "Warm Room"), ("arc", "Warm Room: 9 kept of 10 | ...")]), "ArcName");
        assert_eq!(saved["rows"][0]["name"], json!("Warm Room"));
        assert_eq!(saved["note"], Value::Null);
        let recent = parse_arc_rows(&p(&[("arc", "no listening sessions recorded yet")]), "ArcSession");
        assert_eq!(recent["rows"], json!([]));
        assert!(recent["note"].as_str().unwrap().starts_with("no listening"));
        let recent = parse_arc_rows(&p(&[("ArcSession", "1"), ("arc", "[1] evening ...")]), "ArcSession");
        assert_eq!(recent["rows"][0]["n"], json!(1));
    }

    #[test]
    fn offline_rows_keep_each_albums_uri_and_count() {
        let p = |k: &str, v: &str| (k.to_string(), v.to_string());
        let v = parse_offline(&[
            p("OfflineSummary", "2 albums play offline (4 songs)"),
            p("OfflineAlbum", "Held Harbour - 3 songs"),
            p("OfflineAlbumUri", "album/a1"),
            p("OfflineAlbumName", "Held Harbour"),
            p("OfflineAlbumSongs", "3"),
            p("OfflineAlbum", "Loose - 1 song"),
            p("OfflineAlbumUri", "-"),
            p("OfflineAlbumName", "Loose"),
            p("OfflineAlbumSongs", "1"),
        ]);
        assert_eq!(v["summary"], json!("2 albums play offline (4 songs)"));
        assert_eq!(v["albums"][0]["uri"], json!("album/a1"));
        assert_eq!(v["albums"][0]["songs"], json!(3));
        assert_eq!(v["albums"][1]["uri"], Value::Null, "`-` is no uri, not a uri named -");
        assert_eq!(v["albums"][1]["name"], json!("Loose"));
    }

    #[test]
    fn an_announcement_reply_becomes_the_tools_result() {
        let p = |k: &str, v: &str| (k.to_string(), v.to_string());
        let a = announce::from_pairs(&[
            p("nl_id", "nl-0c5531bd491ac2b5"),
            p("nl_state", "announced"),
            p("nl_kind", "queue"),
            p("nl_say", "clear the whole queue"),
            p("nl_will", "clear the whole queue"),
            p("nl_at", "2026-12-15T21:04:13Z"),
            p("nl_in_secs", "5"),
            p("nl_origin", "mcp:sess-1"),
        ])
        .remove(0);
        let v = record(&a);
        for k in ["id", "state", "kind", "say", "will", "at", "in_secs", "origin", "via", "by", "result", "reason", "steps"] {
            assert!(v.get(k).is_some(), "{k} always present");
        }
        assert_eq!(v["in_secs"], json!(5));
        assert_eq!(v["by"], Value::Null);
    }

    #[test]
    fn a_cancel_id_is_checked_before_the_wire() {
        let mut dj = Dj::new("127.0.0.1".into(), 0);
        for bad in ["all", "nl-", "nl-xyz", "3"] {
            let out = call(&mut dj, "mcp:sess-1", "dj_cancel", &json!({"id": bad}));
            assert_eq!(out["isError"], json!(true));
            let text = out["content"][0]["text"].as_str().unwrap_or("");
            assert!(text.contains("nothing was sent"), "{bad}: {text}");
        }
        let out = call(&mut dj, "mcp:sess-1", "dj_cancel", &json!({}));
        assert!(out["content"][0]["text"].as_str().unwrap_or("").contains("missing field `id`"));
        // A well-formed id reaches the wire (down here).
        let out = call(&mut dj, "mcp:sess-1", "dj_cancel", &json!({"id": "nl-0c5531bd491ac2b5"}));
        assert!(out["content"][0]["text"].as_str().unwrap_or("").contains("not reachable"));
    }

    #[test]
    fn an_unknown_tool_name_is_an_error_result_not_a_panic() {
        let mut dj = Dj::new("127.0.0.1".into(), 0);
        let out = call(&mut dj, "mcp:sess-1", "dj_rm_rf", &json!({}));
        assert_eq!(out["isError"], json!(true));
        assert!(out["content"][0]["text"].as_str().unwrap_or("").contains("no such tool"));
    }

    #[test]
    fn a_missing_arguments_object_is_an_empty_one_and_still_has_to_pass() {
        let mut dj = Dj::new("127.0.0.1".into(), 0);
        // dj_now takes nothing, so null arguments are fine and it reaches the wire
        // (which is down here - that IS the evidence it got past decoding).
        let out = call(&mut dj, "mcp:sess-1", "dj_now", &Value::Null);
        assert_eq!(out["isError"], json!(true));
        assert!(out["content"][0]["text"].as_str().unwrap_or("").contains("not reachable"));
        // dj_clear requires a scope, so null arguments must NOT become a wipe.
        let out = call(&mut dj, "mcp:sess-1", "dj_clear", &Value::Null);
        let text = out["content"][0]["text"].as_str().unwrap_or("");
        assert!(text.contains("missing field `scope`"), "{text}");
        assert!(!text.contains("not reachable"), "nothing was sent: {text}");
    }
}
