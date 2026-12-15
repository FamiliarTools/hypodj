//! MPD-protocol server layer.
//!
//! INTERFACE defined now (FOUNDATION); the wire accept-loop is TODO(next-phase).
//!
//! Why the loop is deferred but the interface is locked: no crate implements the
//! MPD *server* side (only clients: `mpd`, `mpd_client`, and the wire codec
//! `mpd_protocol` - all verified client-side). We hand-roll the server. The
//! protocol is a line-based text protocol over TCP: the client sends a command
//! line, the server replies with `key: value` pairs terminated by `OK\n` (or
//! `ACK [error@cmd_idx] {command} message\n` on error). Command lists wrap in
//! `command_list_begin` / `command_list_end`. `idle` long-polls for change
//! events. Binary payloads (albumart) use a distinct sub-protocol - see
//! [`MpdResponse::Binary`].
//!
//! ## ncmpcpp-critical command set (why the enum is this wide NOW)
//!
//! The persona critique surfaced a real, verified failure mode from the
//! beets/bpd MPD-server port: ncmpcpp does NOT gracefully accept ACK for every
//! unknown command. Specifically:
//!   - if the stored-playlist commands (`listplaylists`, `listplaylistinfo`,
//!     `load`) return an error, ncmpcpp can enter an infinite loop and freeze;
//!   - if `plchanges` returns a shape it dislikes, the playlist view goes blank.
//!
//! So those commands must return a well-formed (even if minimal/empty) response,
//! not `Unsupported`. They are therefore first-class variants of [`MpdCommand`]
//! now, so the dispatch author cannot forget them. `commands`, `tagtypes`,
//! `outputs`, `decoders`, `urlhandlers`, `notcommands` are the capability-probe
//! commands ncmpcpp fires at connect; they too need real (small) replies.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

use crate::plan::{
    Action, ClearScope, FadeIntentIr, MoveDest, PlanId, PosBase, QueueSelector, RawPlan,
    RawTrigger, Selector, TrackSel,
};

/// Advertised MPD protocol version in the greeting.
///
/// IMPORTANT contract: the greeting version tells the client which syntax and
/// binary/filter capabilities the server claims. Advertising `0.23.0` promises
/// `albumart`/`readpicture` binary responses and the modern filter syntax. We
/// advertise a version we can actually back. As of Phase 3 the binary surface
/// (`albumart`/`readpicture` -> getCoverArt, chunked to `binarylimit`) and the
/// typed find/search tag filter ARE implemented, so `0.23.0` is now honest -
/// bumped in lockstep as the module contract mandates.
pub const ADVERTISED_MPD_VERSION: &str = "0.23.0";

/// The command surface, parsed from the wire.
///
/// FOUNDATION: this is the locked shape the dispatch + codec are written
/// against. It intentionally includes the ncmpcpp-blocking commands (see module
/// docs) as explicit variants so they can never silently fall into
/// `Unsupported` and hang the client.
#[derive(Debug, Clone)]
pub enum MpdCommand {
    // ── status / metadata ─────────────────────────────────────────────
    Status,
    Stats,
    CurrentSong,
    /// `ping` - no-op keepalive.
    Ping,
    /// `clearerror` - clear the standing `error` status key (a play failure).
    ClearError,
    /// `idle [subsystems...]` - long-poll until a subsystem changes.
    Idle(Vec<String>),
    /// `noidle` - cancel a pending idle immediately.
    NoIdle,

    // ── playback ───────────────────────────────────────────────────────
    Play(Option<usize>),
    /// `playid <id>` - play the queue entry with this song id.
    PlayId(Option<u64>),
    Pause(Option<bool>),
    Stop,
    Next,
    Previous,
    Seek {
        song_pos: usize,
        secs: f64,
    },
    /// `seekid <id> <secs>`
    SeekId {
        id: u64,
        secs: f64,
    },
    /// `seekcur <secs>`. A leading `+`/`-` means RELATIVE to the live position
    /// (`relative = true`, `secs` keeps its sign); a bare number is ABSOLUTE.
    SeekCur {
        secs: f64,
        relative: bool,
    },
    SetVol(u8),
    /// `getvol` - current volume.
    GetVol,
    /// `knob up|down` - one equal-loudness (dB) potentiometer detent. A jukebox-only
    /// relative control: down past the audible floor is the off-click that pauses,
    /// up from paused resumes. See [`KnobDir`].
    Knob(KnobDir),
    /// `random <0|1>` - toggle shuffled playback order.
    Random(bool),
    /// `repeat <0|1>` - toggle looping the queue at its end.
    Repeat(bool),
    /// `single <0|1|oneshot>` - stop (or repeat one) after the current track.
    /// `oneshot` is accepted (ncmpcpp sends it) and mapped to `true`.
    Single(bool),
    /// `consume <0|1>` - remove each entry from the queue once it has played.
    Consume(bool),

    // ── queue ──────────────────────────────────────────────────────────
    Add(String),
    /// `addid <uri> [pos]` - add and return the assigned song id.
    AddId(String, Option<QueuePos>),
    Clear,
    /// `delete <pos|range>` - remove a queue entry.
    Delete(Option<String>),
    /// `move FROM[:TO] TO` - move the half-open position range `start..end` so its
    /// first entry lands at `to`. `end` is `None` for an open `START:` range.
    Move { start: usize, end: Option<usize>, to: QueuePos },
    /// `moveid ID TO` - move the entry with MPD id `ID` to position `TO`.
    MoveId(u64, QueuePos),
    /// `shuffle [START:END]` - shuffle the queue (or a half-open range of it) in place.
    Shuffle(Option<(usize, Option<usize>)>),
    /// `playlistinfo [pos|range]` - the current queue.
    PlaylistInfo(Option<String>),
    /// `playlistid [id]` - the current queue, optionally one entry by id.
    PlaylistId(Option<u64>),
    /// `plchanges <version>` - queue diff since a version. MUST return a
    /// well-formed response; a bad shape blanks ncmpcpp's playlist.
    PlChanges(u64),

    // ── stored playlists (ncmpcpp hangs if these error) ────────────────
    ListPlaylists,
    ListPlaylistInfo(String),
    Load(String),
    /// `save <name>` - persist the CURRENT QUEUE as a new named Navidrome
    /// playlist (GAP cusq3zaw). The synthetic `Starred` name stays reserved to
    /// the star path and is never saved over.
    Save(String),
    /// `playlistadd <name> <uri>` - the `Starred` playlist is our star trigger:
    /// `playlistadd Starred song/<id>` stars the song server-side.
    PlaylistAdd(String, String),
    /// `playlistdelete <name> <pos>` - position-based (MPD has no uri delete).
    /// For `Starred`, the position is read against the last listed order and
    /// validated against a fresh fetch before the song is unstarred.
    PlaylistDelete(String, usize),
    /// `playlistdelete Starred song/<id>` - unstar ONE song by uri (the `unfav`
    /// verb). An extension of the synthetic `Starred` playlist only, so a client
    /// need not list Starred to learn a position; a real playlist stays positional.
    StarredDeleteUri(String),
    /// `playlistclear <name>` - clear a stored playlist.
    PlaylistClear(String),

    // ── db browse (backed by Subsonic browse/search3) ──────────────────
    LsInfo(Option<String>),
    ListAllInfo(Option<String>),
    /// `find <filter...>` (exact) / `search <filter...>` (case-insensitive
    /// substring) -> Subsonic search3 + client-side tag post-filter. Carries the
    /// tag->value pairs verbatim (lowercased tag) so the dispatch can filter
    /// precisely; search3 itself is full-text only.
    Find(Vec<(String, String)>),
    Search(Vec<(String, String)>),
    /// `searchall <query>` -> ONE Subsonic search3, returning ARTISTS, ALBUMS and
    /// SONGS rather than the song-only answer `search`/`find` give.
    ///
    /// Non-standard, in the same house style as `knob` / `nl` / `identify`, and
    /// deliberately NOT a change to `search`/`find`, which must stay song-only so
    /// ncmpcpp keeps working. Exactly ONE positional argument, quoted if it has
    /// spaces: more is an ACK, never a silent join, so a future
    /// `searchall "q" window 0:50` cannot be mistaken for query text and a newer
    /// client can never silently search for its own arguments.
    /// Carries ALL positional args so dispatch can ACK an arity error truthfully;
    /// the parser stays dumb and never silently joins them into a query.
    SearchAll(Vec<String>),
    /// `meaning <query>` -> the albums whose METADATA carries the query (literal,
    /// beyond names: genre, label, mood, composer, year, track titles, comments) and
    /// then the albums close to what it MEANS (related), each tagged `X-Match:
    /// literal|related` with an `X-Why`. See [`crate::meaning`]. Exactly one
    /// positional argument, like `searchall`.
    Meaning(Vec<String>),
    /// `findadd <filter...>` (exact) / `searchadd <filter...>`
    /// (case-insensitive substring) -> the same Subsonic search3 + client-side
    /// tag post-filter as [`MpdCommand::Find`]/[`MpdCommand::Search`], but every
    /// matching song is appended to the play queue instead of listed. Carries
    /// the tag->value pairs verbatim (lowercased tag).
    FindAdd(Vec<(String, String)>),
    SearchAdd(Vec<(String, String)>),
    /// `count <filter...>` -> the same Subsonic search3 + client-side exact
    /// tag post-filter as [`MpdCommand::Find`], but instead of listing the
    /// songs it returns their tally and total playtime (`songs:`/`playtime:`).
    /// Carries the tag->value pairs verbatim (lowercased tag). The `count group
    /// <tag>` form is not modeled here (see the parser note); a plain filter is.
    Count(Vec<(String, String)>),
    /// `list <tag> [filter]` -> Subsonic list/browse (e.g. `list genre`). The
    /// optional filter narrows the listing (e.g. `list album artist "Tosca"` or
    /// the modern `list album "(artist == \"Tosca\")"`); `tag` is the thing to
    /// list, `filter` the tag->value constraints to honor.
    List {
        tag: String,
        filter: Vec<(String, String)>,
    },
    /// `sticker <subcmd> song <uri> [name] [value]` - MPD's per-song key/value
    /// store. We back ONLY the `rating` sticker (ncmpcpp's rating path) onto the
    /// Subsonic 0..=5 `setRating`/`userRating`. See [`StickerCmd`].
    Sticker(StickerCmd),

    // ── binary (distinct sub-protocol, see MpdResponse::Binary) ─────────
    /// `albumart <uri> <offset>` - raw cover bytes owned by us (get_cover_art
    /// returns `Bytes`, so we chunk them ourselves).
    AlbumArt(String, usize),
    /// `readpicture <uri> <offset>` - embedded picture, same framing.
    ReadPicture(String, usize),
    /// `binarylimit <bytes>` - client-negotiated max binary chunk size. ncmpcpp
    /// sends this before `albumart`. Applied per-connection (default 8192).
    BinaryLimit(usize),

    // ── capability probe (ncmpcpp fires these at connect) ──────────────
    Commands,
    NotCommands,
    TagTypes,
    Outputs,
    Decoders,
    UrlHandlers,

    /// `fade out|in|to ...` - drive the startle-safe volume envelope
    /// ([`crate::fade`]). An immediate, cancellable, mid-track fade. See
    /// [`FadeArgs`]. NOT a standard MPD command; a hypodj extension.
    Fade(FadeArgs),

    /// `plan add|list|cancel|replace ...` - the P2 deterministic plan IR
    /// ([`crate::plan`]). NOT a standard MPD command; a hypodj extension. See
    /// [`PlanCmd`] and [`parse_plan`].
    Plan(PlanCmd),

    /// `journal` - the UNDO RING: the last 32 [`crate::plan::Action`] executions
    /// with the daemon's own outcome text, newest first, each flagged with whether
    /// it is undoable RIGHT NOW. NOT a standard MPD command; a hypodj extension.
    Journal,
    /// `undo [<jid>]` - retract the top undoable journal entry, or the named one
    /// (which must BE the top). The argument is carried RAW rather than pre-parsed
    /// so a non-numeric id can ACK instead of silently degrading to "the top" - the
    /// one thing a retraction verb must never do. NOT a standard MPD command; a
    /// hypodj extension.
    Undo(Option<String>),
    /// `why [<jid>]` - the WITNESSED reason behind the newest journal entry, or the
    /// named one: what set it in motion, his words and the translator that read
    /// them when there were any, and the evidence the action consulted. Read-only.
    /// The argument is carried RAW like [`MpdCommand::Undo`]'s, so `why 3x` ACKs
    /// instead of answering for an entry nobody named. NOT a standard MPD command;
    /// a hypodj extension.
    Why(Option<String>),

    /// `nl "<request>"` / `nl go|cancel|status <id>` / `nl later <id> <secs>` - the
    /// P3 OPTIONAL natural-language surface, announce then act. Translate EMITS a
    /// validated plan and puts it on the announcement desk, which acts at its
    /// deadline; go acts now (announcer or listening surface only), cancel says no
    /// (any connection), later lengthens, status reads. NOT a standard MPD
    /// command; a hypodj extension. See [`NlCmd`].
    Nl(NlCmd),
    /// `hypodj_client <kind>` - the connection declares what it is (djc, dj-gui,
    /// djg, djq, dj-mcp, unknown). Answered by the serve loop, which holds it for
    /// the connection's life; it decides whose `nl go` counts. A CONVENTION, not a
    /// security boundary: any client can claim any kind. NOT a standard MPD
    /// command; a hypodj extension.
    ClientKind(String),

    /// `sleep [<dur>|off|cancel]` - the convenience sleep timer (a P2 plan
    /// BUILDER). NOT a standard MPD command; a hypodj extension. See [`SleepCmd`].
    Sleep(SleepCmd),
    /// `voice say <abs path> [origin <o>] [text <t>]` / `voice stop` - the DJ voice,
    /// spoken over the music on its own deck. NOT a standard MPD command; a hypodj
    /// extension, absent from the `commands` advertisement like its siblings, with
    /// `ADVERTISED_MPD_VERSION` untouched. See [`VoiceCmd`].
    Voice(VoiceCmd),
    /// `winddown [<dur>|off|cancel]` - the convenience wind-down to the non-silence
    /// floor. NOT a standard MPD command; a hypodj extension. See [`WinddownCmd`].
    Winddown(WinddownCmd),
    /// `wake at <time>|in <dur> [with <selector>]` / `wake [list|cancel|off]` - the
    /// convenience wake ramp-in. NOT a standard MPD command; a hypodj extension.
    /// See [`WakeCmd`].
    Wake(WakeCmd),

    /// `field` / `field <word...>` / `field less|more|back` / `field clear` - the
    /// latent-field FIRST SLICE: SET a decaying pull over P4 selection, SEE the live
    /// pulls, one-nudge correct the most-recent one, or clear them. NOT a standard
    /// MPD command; a hypodj extension. Biases candidate ranking ONLY - never
    /// mutates the queue, never arms. See [`FieldCmd`] and [`parse_field`].
    Field(FieldCmd),

    /// `identify` - now-playing RECOGNITION for the current raw stream (task f7vnd3i).
    /// Captures a short side-band clip of the SAME stream URL and fingerprints it with
    /// `songrec` (open-source Shazam), then surfaces the recognized artist / title into
    /// the same MPD `Name`/`Title` path as ICY metadata.
    ///
    /// NOT on-demand only. This verb shares `identify_inner` with an AUTOMATIC cadence
    /// that has run on no-ICY streams since 7d57c9e (`[recognize].auto`, default ON):
    /// it fires 8s after a stream starts and then on a rate-limited clock (>= 300s,
    /// with a content/transport split backoff), and the `mark` gesture kicks a one-shot
    /// through the same path. What actually protects the endpoint is the layering, not
    /// the absence of automation: ONE single-flight guard across every caller, an
    /// interval floor, the backoff, and the ICY-wins disarm that keeps the cadence off
    /// every station whose titles already name themselves.
    ///
    /// NOT a standard MPD command; a hypodj extension, and like its siblings
    /// (`mark`, `heard`, `knob`, `nl`, `continuation`, `radio`, `station`, `searchall`)
    /// it is deliberately ABSENT from the `commands` advertisement - that list names the
    /// real MPD surface, which is what `ADVERTISED_MPD_VERSION` tracks. See
    /// [`crate::handler::HypodjHandler::identify`].
    Identify,
    /// `features` - the MEASURED audio-feature coverage (`X-Features: N of M
    /// analysed`, M = songs in the offline mirror) plus what is known about the
    /// current track. Read-only. A hypodj extension, absent from `commands` like its
    /// siblings. See [`crate::features`].
    Features,
    /// `egress` - what the RUNNING daemon may send off the machine: every catalogued
    /// path, its class, on or off and why (the consent file plus the opt-ins this
    /// process started with). Read-only; switching is `djc egress enable|disable`,
    /// which writes the consent file the daemon re-reads at every gate. A hypodj
    /// extension. See [`hypodj_setup::egress`].
    Egress,

    /// `mark` / `mark this` / `mark previous` - the MARK GESTURE: record what is
    /// playing, and star it when it is owned.
    ///
    /// The press is structurally LATE (a recognition capture starts when the key is
    /// pressed), so on a track that just ended a naive implementation names the wrong
    /// thing. The resolution is that the daemon NEVER picks between two plausible
    /// subjects: a settled STATION title is unambiguous and is starred if owned; a title
    /// that flipped inside the settle window records BOTH candidates and stars neither,
    /// and `this` / `previous` are the explicit words that resolve it. A line the
    /// RECOGNIZER wrote is never read as a station announcement - nothing re-asserts it,
    /// so it is a subject only while it is fresh. NOT a standard
    /// MPD command; a hypodj extension, absent from `commands`. See
    /// [`crate::heard::MarkTarget`] and [`crate::handler::HypodjHandler::mark`].
    Mark(crate::heard::MarkTarget),

    /// `heard` / `heard all` / `heard marks` / `heard limit <n>` - READ BACK the heard
    /// ledger. Rendered DAEMON-side rather than client-side, which is forced rather
    /// than stylistic: the state directory is mode 0700 under the systemd unit, so a
    /// client process cannot read the ledger at all, and the client tools have no
    /// knowledge of the state dir. NOT a standard MPD command; a hypodj extension,
    /// absent from `commands`. See [`crate::heard::HeardQuery`].
    Heard(crate::heard::HeardQuery),

    /// `arc` / `arc limit <n>` / `arc save <n> <name>` / `arc saved` / `arc play
    /// <name>` - LISTENING ARCS read back from the heard ledger, named, and replayed
    /// through the journaled plan path. A hypodj extension, absent from `commands`.
    /// See [`crate::arc`].
    Arc(crate::arc::ArcCmd),

    /// `store` / `store pause` / `store resume` / `store now` - READ BACK (and
    /// nudge) the OFFLINE AUDIO STORE.
    ///
    /// The store had NO surface at all: every fact about it - the budget, the
    /// backfill's progress, which starred albums did not fit, which downloads were
    /// given up on - reached the user only as `tracing` output, so "is it working"
    /// and "is it done" were unanswerable from any client. This is that surface.
    /// It answers from the in-memory status a pass already computed: no network, no
    /// directory scan.
    ///
    /// NOT a standard MPD command; a hypodj extension, and like its siblings
    /// (`mark`, `heard`, `knob`, `nl`, `continuation`, `radio`, `station`,
    /// `searchall`) deliberately ABSENT from the `commands` advertisement, with
    /// `ADVERTISED_MPD_VERSION` untouched. See [`StoreCmd`] and
    /// [`crate::handler::HypodjHandler::handle_store`].
    Store(StoreCmd),
    /// `info <uri>` - everything the daemon knows about ONE song, as flat pairs.
    ///
    /// A hypodj extension like its siblings, so it is deliberately ABSENT from the
    /// `commands` advertisement and `ADVERTISED_MPD_VERSION` is untouched - that list
    /// names the real MPD surface.
    ///
    /// Exists because a LISTING cannot carry everything: browse and Find rows are
    /// rendered from a directory walk, so a client that wants detail for a row it is
    /// merely looking at has nowhere to ask. One verb, one uri, one answer.
    Info(String),
    /// `info more <uri>` - the written material ABOUT a song that lives in other
    /// services: album notes, artist biography, lyrics.
    ///
    /// Separate from [`MpdCommand::Info`] because it is the only part that can be SLOW.
    /// `info` answers from what the daemon already holds; this one fans out to a
    /// metadata agent and a lyrics source, so it gets its own deadline and its own
    /// transport, and a client can render the fast answer first and let this fill in.
    InfoMore(String),

    /// `continuation on|off` / `continuation [status]` - the startle-safe opt-in for
    /// end-of-queue CONTINUATION radio: when the play queue drains, flow into a
    /// configured online radio station instead of stopping silent. Default OFF,
    /// PERSISTED, and NEVER default-on. NOT a standard MPD command; a hypodj
    /// extension. See [`ContinuationCmd`] and [`parse_continuation`].
    Continuation(ContinuationCmd),

    /// `radio [this|random|song/<id>|album/<id>|artist/<id>]` / `radio on|off|status` -
    /// START an ENDLESS radio from a thing. The bare form ACTS (it is a TRANSPORT verb,
    /// like `identify`, not a state verb like `continuation`): it puts the pointed-at
    /// thing on the deck, plays it, and hands the drain edge to the SAME autofill walk
    /// `continuation mode = autofill` already runs - so there is one engine, entered by
    /// a gesture instead of only by running out of music. NOT a standard MPD command; a
    /// hypodj extension. See [`RadioCmd`], [`RadioSeed`] and [`parse_radio`].
    Radio(RadioCmd),

    /// `station add <streamUrl> <name>` / `station rm <name>` - the NAMED, idempotent
    /// saved-station write surface. `add` is an UPSERT decided against ONE live
    /// getInternetRadioStations, so importing the same set twice writes nothing; the
    /// idempotence lives HERE rather than in whichever client drives it. NOT a standard
    /// MPD command; a hypodj extension in the same house style as `radio`/`searchall`.
    /// See [`StationCmd`] and [`parse_station`].
    Station(StationCmd),

    /// `remove [preview] [<song id>]` / `restore [list|<what>]` - move one song's
    /// FILE out of the library into `<library>/.trash/<date>/` and back. A HUMAN
    /// verb: never a `plan::Action`, never on `dj-mcp`, reachable from `nl` only as
    /// an announcement the desk acts on (see [`crate::trash`]). Not the MPD
    /// queue `delete`. See [`LibraryCmd`] and [`parse_library`].
    Library(LibraryCmd),

    /// A command we do not model yet. Dispatch decides ACK vs empty-OK; note
    /// that the ncmpcpp-blocking commands above are deliberately NOT here.
    Unsupported(String),
}

/// A parsed `continuation` subcommand (the end-of-queue continuation-radio arm/report).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContinuationCmd {
    /// `continuation on` / `continuation 1` - ARM the continuation (persisted).
    On,
    /// `continuation off` / `continuation 0` - disarm the continuation (persisted).
    Off,
    /// `continuation` / `continuation status` - report the live toggle + station.
    Status,
}

/// A parsed `radio` subcommand (the seeded endless-radio gesture).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RadioCmd {
    /// `radio` / `radio this|random|<uri>` - START the walk from a thing.
    Start(RadioSeed),
    /// `radio on` / `radio 1` - ARM the walk only: no fetch, no queue change ("keep
    /// going from what I already queued").
    On,
    /// `radio off` / `radio 0` - disarm, and restore the CONFIGURED continuation mode.
    Off,
    /// `radio status` - report the live arm + mode + the seed the walk would use.
    Status,
    /// `radio beyond [lane]` - suggest stations for the lane and tune in to the top
    /// one. Runs as `Action::PlayNow { Selector::Station }` through the journaled
    /// action path, so it is undoable like any plan.
    Beyond(Option<String>),
}

/// A parsed `station` subcommand (the NAMED, idempotent saved-station write surface).
///
/// Distinct from [`RadioCmd`] on purpose: a saved internet radio station is a THING the
/// user keeps and can search for, while `radio` is a generator. The two never share a
/// code path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StationCmd {
    /// `station add <streamUrl> <name>` - UPSERT a station under an EXPLICIT name.
    /// Unlike `playlistadd Stations <url>` (whose label is always derived, falling back
    /// to the raw url), this carries the name the caller chose - which is what makes a
    /// `.pls` `Title1` expressible at all.
    Add { url: String, name: String },
    /// `station rm <name>` - delete the saved station carrying that name. The undo half
    /// of `add`: a gesture that writes to the user's server is removable by the same tool.
    Rm { name: String },
    /// `stations suggest [lane]` - READ-ONLY: stations he has not saved, for a lane
    /// (the words given, else derived from what he is listening to), each url probed
    /// before it is shown. Writes nothing anywhere.
    Suggest { lane: Option<String> },
}

/// Parse a `station` request. EXACTLY the arities the two shapes need
/// (`add <url> <name>` = 3 args, `rm <name>` = 2): a wrong arity, an unknown keyword,
/// and a bare `station` are all a loud (no-op-safe) [`MpdCommand::Unsupported`] rather
/// than a guess, because every shape of this verb WRITES to the user's server and a
/// misparsed write is not recoverable by re-reading. Values are taken VERBATIM (the
/// tokenizer already unquoted them), so a name with spaces, commas or non-ASCII
/// survives whole.
fn parse_station(args: &[String], line: &str) -> MpdCommand {
    match args.first().map(|s| s.as_str()) {
        // The lane may be several words (`deep house`), quoted or not.
        Some("suggest") => MpdCommand::Station(StationCmd::Suggest {
            lane: (args.len() > 1).then(|| args[1..].join(" ")).filter(|l| !l.trim().is_empty()),
        }),
        Some("add") if args.len() == 3 => MpdCommand::Station(StationCmd::Add {
            url: args[1].clone(),
            name: args[2].clone(),
        }),
        Some("rm") if args.len() == 2 => {
            MpdCommand::Station(StationCmd::Rm { name: args[1].clone() })
        }
        _ => MpdCommand::Unsupported(line.to_string()),
    }
}

/// A parsed `remove` / `restore` (the human remove-from-library surface).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibraryCmd {
    /// `remove [<song id>]` moves the file to the trash; `remove preview [<id>]`
    /// only resolves it and names the file, for a client's confirm. No id = the
    /// playing song.
    Remove { id: Option<String>, preview: bool },
    /// `restore [<what>]`: the newest trashed entry, or the newest one `what`
    /// names (a song id, its original path, or `<date>/<path>`).
    Restore { sel: Option<String> },
    /// `restore list`: what the trash holds, newest first.
    List,
}

/// Parse `remove` / `restore`. Exact arities; anything else is a loud
/// [`MpdCommand::Unsupported`], because every shape but `preview` and `list`
/// moves a file. A `song/<id>` uri is taken as its id.
fn parse_library(verb: &str, args: &[String], line: &str) -> MpdCommand {
    let id = |s: &String| s.strip_prefix("song/").unwrap_or(s).to_string();
    let cmd = match (verb, args) {
        ("remove", []) => LibraryCmd::Remove { id: None, preview: false },
        ("remove", [p]) if p == "preview" => LibraryCmd::Remove { id: None, preview: true },
        ("remove", [p, x]) if p == "preview" => LibraryCmd::Remove { id: Some(id(x)), preview: true },
        ("remove", [x]) => LibraryCmd::Remove { id: Some(id(x)), preview: false },
        ("restore", []) => LibraryCmd::Restore { sel: None },
        ("restore", [l]) if l == "list" => LibraryCmd::List,
        ("restore", [x]) => LibraryCmd::Restore { sel: Some(x.clone()) },
        _ => return MpdCommand::Unsupported(line.to_string()),
    };
    MpdCommand::Library(cmd)
}

/// What a `radio` start seeds FROM. Deliberately tiny: one seed per gesture, mirroring
/// [`parse_continuation`]'s arity discipline (at most one argument, anything else a loud
/// [`MpdCommand::Unsupported`] rather than a silently wrong start).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RadioSeed {
    /// `radio` / `radio this` - what is playing, or what just finished (the handler's
    /// existing recency seed ladder). A track already playing is NEVER restarted.
    Current,
    /// `radio random` - one random library track, the cold-start door for an empty deck.
    Random,
    /// `radio song/<id>` / `radio album/<id>` / `radio artist/<id>` - an explicit thing.
    /// The prefix set is whitelisted at PARSE time so a typo is a loud ACK, never a
    /// resolve attempt against a uri shape the verb does not serve.
    Uri(String),
}

/// A parsed `field` subcommand (the latent-field first-slice surface).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldCmd {
    /// `field` - render the live pulls with provenance + decayed strength (SEE).
    Status,
    /// `field <word...>` - SET a pull toward a named direction via the lexicon.
    Set(String),
    /// `field less|back|more` - one-nudge correction of the most-recent pull.
    Nudge(FieldNudge),
    /// `field clear` - drop every pull (correct the system's beliefs, non-destructive).
    Clear,
}

/// The one-nudge correction directions for `field`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldNudge {
    /// `less` / `back` - attenuate the most-recent pull (halve it).
    Less,
    /// `more` - strengthen the most-recent pull.
    More,
}

/// Parse a `continuation` request. `continuation` alone (or `continuation status`)
/// REPORTS the live toggle + configured station; `on`/`1` ARMS, `off`/`0` disarms.
/// Anything else is a loud (no-op-safe) [`MpdCommand::Unsupported`] ACK rather than a
/// silent wrong toggle (mirrors the random/repeat/consume arg discipline).
fn parse_continuation(args: &[String], line: &str) -> MpdCommand {
    match args.first().map(|s| s.as_str()) {
        None | Some("status") => MpdCommand::Continuation(ContinuationCmd::Status),
        Some("on") | Some("1") => MpdCommand::Continuation(ContinuationCmd::On),
        Some("off") | Some("0") => MpdCommand::Continuation(ContinuationCmd::Off),
        _ => MpdCommand::Unsupported(line.to_string()),
    }
}

/// Parse a `mark` request. At most ONE argument (the same arity discipline as
/// [`parse_continuation`]): the bare form decides from the stream shape, `this` and
/// `previous` are the two explicit words that resolve a press the daemon refused to
/// guess at. Any other keyword, and any second argument, is a loud (no-op-safe)
/// [`MpdCommand::Unsupported`] ACK rather than a silently wrong subject - which on this
/// verb would mean a wrong row and possibly a wrong star.
fn parse_mark(args: &[String], line: &str) -> MpdCommand {
    if args.len() > 1 {
        return MpdCommand::Unsupported(line.to_string());
    }
    match args.first().map(|s| s.as_str()) {
        None => MpdCommand::Mark(crate::heard::MarkTarget::Auto),
        Some("this") | Some("current") => MpdCommand::Mark(crate::heard::MarkTarget::This),
        Some("previous") | Some("prev") | Some("last") => {
            MpdCommand::Mark(crate::heard::MarkTarget::Previous)
        }
        _ => MpdCommand::Unsupported(line.to_string()),
    }
}

/// What a `store` request asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreCmd {
    /// The bare form: report. Read-only, and the only form a client needs.
    Show,
    /// The WHOLE ranked pin frontier - every group, resident and deferred, with the
    /// neglect evidence it was ranked on. `Show` names only what LOST; this answers
    /// "and why that one", because what a refused group lost to is literally the line
    /// above it. Read-only.
    Frontier,
    /// Suspend BULK mirroring (stale replacements and starred backfill) for this
    /// process. Window and suspect downloads are unaffected - pausing the mirror
    /// must never make the next track stream.
    Pause,
    /// Resume bulk mirroring, and kick a full pass so it starts at once.
    Resume,
    /// Kick a full pass now instead of waiting out the interval.
    Now,
    /// What is playable OFFLINE right now, grouped by album, read from the mirror's
    /// own sidecars. Read-only. Answers "what can I play offline" with the albums a
    /// person browses by, where `Show` only counts songs and bytes.
    Albums,
    /// Set the user's own cache size, or clear it back to the configured cap with
    /// `None`. The payload is BYTES: human spellings like `24G` are parsed by the
    /// client, so the protocol carries one unambiguous integer and two clients can
    /// never disagree about whether `G` meant 10^9 or 2^30.
    ///
    /// There is no `Limit` READ form. Reading is what [`StoreCmd::Show`] does, and it
    /// already reports the limit and whose it is - a second read path would be a second
    /// place for the answer to drift.
    Limit(Option<u64>),
}

/// Parse a `store` request: the bare form, or one of the three nudges. Anything
/// else is `Unsupported`, which ACKs rather than silently reporting.
fn parse_store(args: &[String], line: &str) -> MpdCommand {
    match args.first().map(|s| s.to_ascii_lowercase()).as_deref() {
        None => MpdCommand::Store(StoreCmd::Show),
        Some("status") | Some("show") if args.len() == 1 => MpdCommand::Store(StoreCmd::Show),
        Some("frontier") if args.len() == 1 => MpdCommand::Store(StoreCmd::Frontier),
        Some("pause") if args.len() == 1 => MpdCommand::Store(StoreCmd::Pause),
        Some("resume") if args.len() == 1 => MpdCommand::Store(StoreCmd::Resume),
        Some("now") if args.len() == 1 => MpdCommand::Store(StoreCmd::Now),
        Some("albums") if args.len() == 1 => MpdCommand::Store(StoreCmd::Albums),
        // Bare `store limit` is a READ, and the read is `Show` - which already carries
        // the limit and its source. Routing it here rather than minting a second
        // reporting path is what keeps one answer to "how big is the cache".
        Some("limit") if args.len() == 1 => MpdCommand::Store(StoreCmd::Show),
        Some("limit") if args.len() == 2 => match args[1].to_ascii_lowercase().as_str() {
            "default" => MpdCommand::Store(StoreCmd::Limit(None)),
            // BYTES ONLY on the wire. A bad number is a loud Unsupported ACK rather
            // than a silent no-op: setting a cache size and having nothing happen is
            // the one outcome the user cannot tell from success.
            n => match n.parse::<u64>() {
                Ok(n) if n > 0 => MpdCommand::Store(StoreCmd::Limit(Some(n))),
                _ => MpdCommand::Unsupported(line.to_string()),
            },
        },
        _ => MpdCommand::Unsupported(line.to_string()),
    }
}

/// Parse a `heard` request: the bare form, `all`, `marks`, `limit <n>`, or the two TAPE
/// tokens `keep <n>` / `drop <n>`. Subcommand WORDS rather than flags, matching every
/// other hypodj verb here. A bad limit, a bad index, an unknown keyword or a stray extra
/// argument is a loud Unsupported ACK.
///
/// The tape read-back deliberately grows THIS verb rather than adding one: `MpdCommand`
/// gains zero variants, so [`ADVERTISED_MPD_VERSION`] is untouched by construction and no
/// other crate's exhaustive match moves.
fn parse_heard(args: &[String], line: &str) -> MpdCommand {
    use crate::heard::{HeardAction, HeardQuery, HeardView};
    let base = HeardQuery::default();
    match args.first().map(|s| s.as_str()) {
        None => MpdCommand::Heard(base),
        Some("all") if args.len() == 1 => MpdCommand::Heard(HeardQuery { view: HeardView::All, ..base }),
        Some("marks") if args.len() == 1 => {
            MpdCommand::Heard(HeardQuery { view: HeardView::Marks, ..base })
        }
        Some("report") if args.len() == 1 => {
            MpdCommand::Heard(HeardQuery { view: HeardView::Report, ..base })
        }
        Some("limit") if args.len() == 2 => match args[1].parse::<usize>() {
            Ok(n) if n > 0 => MpdCommand::Heard(HeardQuery { limit: n, ..base }),
            _ => MpdCommand::Unsupported(line.to_string()),
        },
        // `keep <n>` pins tape segment n against eviction; `drop <n>` unpins it. The
        // index is the one the render prints, which is the tape's own chronological
        // order rather than any session file's.
        Some(word @ ("keep" | "drop")) if args.len() == 2 => match args[1].parse::<usize>() {
            Ok(n) if n > 0 => MpdCommand::Heard(HeardQuery {
                action: HeardAction::Keep { n, on: word == "keep" },
                ..base
            }),
            _ => MpdCommand::Unsupported(line.to_string()),
        },
        _ => MpdCommand::Unsupported(line.to_string()),
    }
}

/// Parse an `arc` request ([`crate::arc::ArcCmd`]). A save name is every remaining
/// argument joined by one space, so both `arc save 1 "Warm Room"` and the unquoted
/// form work. Anything else is a loud Unsupported ACK.
fn parse_arc(args: &[String], line: &str) -> MpdCommand {
    use crate::arc::{ArcCmd, ARC_DEFAULT_LIMIT};
    let rest = || args[1..].join(" ").trim().to_string();
    match args.first().map(|s| s.as_str()) {
        None => MpdCommand::Arc(ArcCmd::Recent(ARC_DEFAULT_LIMIT)),
        Some("limit") if args.len() == 2 => match args[1].parse::<usize>() {
            Ok(n) if n > 0 => MpdCommand::Arc(ArcCmd::Recent(n)),
            _ => MpdCommand::Unsupported(line.to_string()),
        },
        Some("saved") if args.len() == 1 => MpdCommand::Arc(ArcCmd::Saved),
        Some("all") if args.len() == 1 => MpdCommand::Arc(ArcCmd::All),
        Some("play") if args.len() >= 2 && !rest().is_empty() => MpdCommand::Arc(ArcCmd::Play(rest())),
        Some("forget") if args.len() >= 2 && !rest().is_empty() => MpdCommand::Arc(ArcCmd::Forget(rest())),
        Some("save") if args.len() >= 3 => match args[1].parse::<usize>() {
            Ok(n) if n > 0 => {
                let name = args[2..].join(" ").trim().to_string();
                if name.is_empty() {
                    MpdCommand::Unsupported(line.to_string())
                } else {
                    MpdCommand::Arc(ArcCmd::Save { n, name })
                }
            }
            _ => MpdCommand::Unsupported(line.to_string()),
        },
        _ => MpdCommand::Unsupported(line.to_string()),
    }
}

/// Parse a `radio` request - the seeded endless-radio gesture. At most ONE argument
/// (the same arity discipline as [`parse_continuation`]): `radio` alone ACTS, starting
/// from what is playing / just finished, because this is a TRANSPORT verb whose bare
/// form must mean the right thing on a daily-use CLI (`dj radio`); `this` is its
/// explicit synonym. `on`/`off` arm and disarm, `status` reports, and a `song/`,
/// `album/` or `artist/` uri names the thing explicitly. Every other keyword, every
/// other uri shape, and any second argument is a loud (no-op-safe)
/// [`MpdCommand::Unsupported`] ACK rather than a silently wrong start.
fn parse_radio(args: &[String], line: &str) -> MpdCommand {
    if args.first().is_some_and(|a| a == "beyond") {
        let lane = (args.len() > 1).then(|| args[1..].join(" ")).filter(|l| !l.trim().is_empty());
        return MpdCommand::Radio(RadioCmd::Beyond(lane));
    }
    if args.len() > 1 {
        return MpdCommand::Unsupported(line.to_string());
    }
    match args.first().map(|s| s.as_str()) {
        None | Some("this") => MpdCommand::Radio(RadioCmd::Start(RadioSeed::Current)),
        Some("random") => MpdCommand::Radio(RadioCmd::Start(RadioSeed::Random)),
        Some("on") | Some("1") => MpdCommand::Radio(RadioCmd::On),
        Some("off") | Some("0") => MpdCommand::Radio(RadioCmd::Off),
        Some("status") => MpdCommand::Radio(RadioCmd::Status),
        Some(u) if is_radio_seed_uri(u) => {
            MpdCommand::Radio(RadioCmd::Start(RadioSeed::Uri(u.to_string())))
        }
        _ => MpdCommand::Unsupported(line.to_string()),
    }
}

/// The uri shapes `radio <uri>` seeds from. Whitelisted (not a catch-all) so a typo
/// (`radio wat`) and a shape the verb cannot serve (`radio list/newest`, a raw stream
/// URL) both ACK loudly at parse time instead of reaching a resolver that would only
/// discover the problem after a network round trip.
fn is_radio_seed_uri(s: &str) -> bool {
    s.starts_with("song/") || s.starts_with("album/") || s.starts_with("artist/")
}

/// Parse a `field` request. `field` alone reads the field; the reserved keywords
/// `clear`, `less`, `back`, `more` are the correction/clear verbs; anything else is
/// a SET whose joined text is mapped through the mood lexicon by the handler (an
/// unmapped word yields the honest "no pull felt" echo, never an error here).
fn parse_field(args: &[String], _line: &str) -> MpdCommand {
    if args.is_empty() {
        return MpdCommand::Field(FieldCmd::Status);
    }
    if args.len() == 1 {
        match args[0].to_lowercase().as_str() {
            "clear" => return MpdCommand::Field(FieldCmd::Clear),
            "less" | "back" => return MpdCommand::Field(FieldCmd::Nudge(FieldNudge::Less)),
            "more" => return MpdCommand::Field(FieldCmd::Nudge(FieldNudge::More)),
            _ => {}
        }
    }
    MpdCommand::Field(FieldCmd::Set(args.join(" ")))
}

/// Which way the physical-potentiometer knob turns. One press = one equal-loudness
/// detent; the server owns the dB math and the off-click pause decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnobDir {
    /// Louder by one detent (or resume, if paused).
    Up,
    /// Quieter by one detent (or the off-click pause, if already at the floor).
    Down,
}

/// A parsed `voice` subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceCmd {
    /// Speak the audio file at `path` over the music, recorded under `origin` (the
    /// wire's own word when absent) with `text` as what was said, when known.
    Say { path: String, origin: Option<String>, text: Option<String> },
    /// Render `text` with gpud and speak it as it renders (`voice say text <t>
    /// [lang en|pt|auto] [voice <id>] [origin <o>]`).
    SayText { text: String, lang: Option<String>, voice: Option<String>, origin: Option<String> },
    /// Cut the voice now.
    Stop,
}

/// Parse `voice say <path> [origin <o>] [text <t>]`, `voice say text <t> [lang <l>]
/// [voice <v>] [origin <o>]` and `voice stop`. A path is absolute, so a first
/// argument `text` is always the rendered form. The optional keywords take one
/// (quoted) argument each, in any order.
fn parse_voice(args: &[String], line: &str) -> MpdCommand {
    match args.first().map(|s| s.to_lowercase()).as_deref() {
        Some("stop") if args.len() == 1 => MpdCommand::Voice(VoiceCmd::Stop),
        Some("say") if args.len() >= 3 && args[1].eq_ignore_ascii_case("text") => {
            let text = args[2].clone();
            if text.trim().is_empty() {
                return MpdCommand::Unsupported(line.to_string());
            }
            let (mut lang, mut voice, mut origin) = (None, None, None);
            let mut rest = args[3..].iter();
            while let Some(k) = rest.next() {
                let slot = match k.to_lowercase().as_str() {
                    "lang" => &mut lang,
                    "voice" => &mut voice,
                    "origin" => &mut origin,
                    _ => return MpdCommand::Unsupported(line.to_string()),
                };
                match rest.next() {
                    Some(v) if slot.is_none() && !v.is_empty() => *slot = Some(v.clone()),
                    _ => return MpdCommand::Unsupported(line.to_string()),
                }
            }
            MpdCommand::Voice(VoiceCmd::SayText { text, lang, voice, origin })
        }
        Some("say") if args.len() >= 2 && !args[1].eq_ignore_ascii_case("text") => {
            let path = args[1].clone();
            let (mut origin, mut text) = (None, None);
            let mut rest = args[2..].iter();
            while let Some(k) = rest.next() {
                let slot = match k.to_lowercase().as_str() {
                    "origin" => &mut origin,
                    "text" => &mut text,
                    _ => return MpdCommand::Unsupported(line.to_string()),
                };
                match rest.next() {
                    Some(v) if slot.is_none() => *slot = Some(v.clone()),
                    _ => return MpdCommand::Unsupported(line.to_string()),
                }
            }
            MpdCommand::Voice(VoiceCmd::Say { path, origin, text })
        }
        _ => MpdCommand::Unsupported(line.to_string()),
    }
}

/// A parsed `sleep` subcommand (the convenience sleep-timer surface).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SleepCmd {
    /// `sleep` - report the remaining time on the armed sleep timer (or none).
    Status,
    /// `sleep off` / `sleep cancel` - cancel the armed sleep timer.
    Cancel,
    /// `sleep <dur>` - (re)arm a sleep timer firing in `dur`.
    Set(Duration),
}

/// A parsed `winddown` subcommand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WinddownCmd {
    /// `winddown off` / `winddown cancel` - cancel the armed wind-down.
    Cancel,
    /// `winddown` (immediate) or `winddown <dur>` (scheduled at now+dur).
    Set(Option<Duration>),
}

/// When a `wake` fires: an absolute civil `h:m` today/tomorrow, or `in <dur>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeWhen {
    /// `wake at <time>` - the next future civil `h:m`.
    At { h: u32, m: u32 },
    /// `wake in <dur>` - a monotonic span from now.
    In(Duration),
    /// `wake daily <time> [on <days>]` - a RECURRING local `h:m` on `days`.
    Daily { h: u32, m: u32, days: crate::plan::DaySet },
}

/// A parsed `wake` subcommand (the convenience wake ramp-in surface).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakeCmd {
    /// `wake` / `wake list` - report the remaining time on the armed wake (or none).
    Status,
    /// `wake off` / `wake cancel` - cancel the armed wake.
    Cancel,
    /// `wake at <time>|in <dur> [with <selector>]` - (re)arm the wake.
    Set {
        when: WakeWhen,
        /// The optional `with <text>` query selector (P4 Calmer routing aside).
        selector: Option<String>,
        count: u32,
    },
}

/// Default enqueue count for a `wake ... with <selector>` (append-only, clamped).
const DEFAULT_WAKE_ENQUEUE: u32 = 20;

/// Which direction / target a `fade` drives toward. `To(vol)` fades to an
/// explicit 0..=100 volume; `ToFloor` winds down to the configured non-silence
/// floor (`floor_level_db`) leaving playback running; `Out` ramps to silence
/// (then stops + restores the pre-fade volume); `In` ramps up from the current
/// level to the comfort ceiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FadeKind {
    To(u8),
    /// `fade to floor` - wind down to the configured `floor_level_db`.
    ToFloor,
    Out,
    In,
}

/// A parsed `fade` request: the direction and the RAW, optional duration.
///
/// The parser is deliberately config-free (pure + unit-testable): it does NOT
/// bake in any default duration or clamp bounds. `dur == None` means "the user
/// gave no duration, use the per-kind config default"; `Some(d)` is the raw
/// requested duration (still unclamped). The handler ([`crate::handler`])
/// resolves the default and clamps to `[min_slew, max_dur]` from the live
/// [`crate::config::FadeConfig`], so a user's `[fade]` TOML overrides actually
/// take effect. A present-but-invalid duration (NaN/inf/negative) is rejected by
/// the parser as [`MpdCommand::Unsupported`] before it ever reaches here.
#[derive(Debug, Clone, Copy)]
pub struct FadeArgs {
    pub kind: FadeKind,
    pub dur: Option<Duration>,
}

/// A parsed `plan` subcommand (the P2 registry surface). See [`parse_plan`].
#[derive(Debug, Clone)]
pub enum PlanCmd {
    Add(RawPlan),
    /// `plan add ... asked "<text>" via <who>` - a plan whose CLIENT claims the human
    /// asked for it in these words, read by `<who>` (a client-side translator the
    /// daemon never saw). Recorded as the client's CLAIM, never as witnessed.
    AddAsked { raw: RawPlan, asked: String, via: String },
    /// `plan announce <dsl> [asked <text> via <who>]` - put the plan on the
    /// announcement desk instead of running it: it acts at its deadline unless
    /// someone cancels. `who` is stamped by the serve loop (see [`stamp_caller`]).
    Announce { raw: RawPlan, asked: Option<(String, String)>, who: crate::announce::Caller },
    List,
    Cancel(PlanId),
    Replace(PlanId, RawPlan),
}

/// A parsed `nl` subcommand (the P3 natural-language surface, announce then
/// act: `docs/design/announce-then-act.md`). See [`parse_nl`].
///
/// `who` is the per-connection caller (owner key + declared client kind), stamped
/// by the serve loop via [`stamp_caller`] AFTER parsing (the wire text carries
/// neither); the parser leaves it default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NlCmd {
    /// `nl "<request>"` - translate and announce (acts at the deadline).
    Translate { req: String, who: crate::announce::Caller },
    /// `nl go <id>` - act now; counts only from the announcer or a listening
    /// surface. `nl confirm <id>` is its one-release alias (`alias = true`).
    Go { id: String, who: crate::announce::Caller, alias: bool },
    /// `nl cancel <id>`, or `nl cancel` alone for every live announcement. Open
    /// to every connection.
    Cancel { id: Option<String>, who: crate::announce::Caller },
    /// `nl later <id> <secs>` - lengthen the countdown. Open to every connection.
    Later { id: String, secs: u64, who: crate::announce::Caller },
    /// `nl status [<id>]` - one record, or every live and recently settled one.
    Status { id: Option<String> },
}

/// True when `s` has the shape of a minted announcement id (`nl-<hex>`). Only an
/// id-shaped argument turns `nl go|confirm|cancel|later|status <x>` into the
/// keyword subcommand; free text ("nl cancel the good vibes only") is a translate.
fn is_nl_token(s: &str) -> bool {
    match s.strip_prefix("nl-") {
        Some(rest) => !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_hexdigit()),
        None => false,
    }
}

/// Stamp the per-connection caller onto a parsed `nl` or `plan announce`
/// command. A no-op for any other command. Called once by the serve loop after
/// [`parse`].
pub fn stamp_caller(cmd: &mut MpdCommand, caller: crate::announce::Caller) {
    match cmd {
        MpdCommand::Nl(
            NlCmd::Translate { who, .. }
            | NlCmd::Go { who, .. }
            | NlCmd::Cancel { who, .. }
            | NlCmd::Later { who, .. },
        ) => *who = caller,
        MpdCommand::Plan(PlanCmd::Announce { who, .. }) => *who = caller,
        _ => {}
    }
}

/// Parse an `nl` request. The keyword forms are recognised ONLY when the shape
/// matches exactly: `go|confirm|cancel|status <id>` with one id-shaped argument
/// (`nl-<hex>`), `later <id> <secs>`, and `cancel` / `status` alone. Anything else,
/// including "nl cancel the good vibes only", is a translate request (the joined
/// argument text). An empty request is [`MpdCommand::Unsupported`] (fail loud,
/// never a panic), matching [`parse_plan`]. The caller is stamped by the serve
/// loop via [`stamp_caller`].
fn parse_nl(args: &[String], line: &str) -> MpdCommand {
    if args.is_empty() {
        return MpdCommand::Unsupported(line.to_string());
    }
    let who = crate::announce::Caller::default();
    let kw = |k: &str| args[0].eq_ignore_ascii_case(k);
    let id_form = |k: &str| args.len() == 2 && kw(k) && is_nl_token(&args[1]);
    if id_form("go") || id_form("confirm") {
        return MpdCommand::Nl(NlCmd::Go { id: args[1].clone(), who, alias: kw("confirm") });
    }
    if id_form("cancel") {
        return MpdCommand::Nl(NlCmd::Cancel { id: Some(args[1].clone()), who });
    }
    if id_form("status") {
        return MpdCommand::Nl(NlCmd::Status { id: Some(args[1].clone()) });
    }
    if args.len() == 1 && kw("cancel") {
        return MpdCommand::Nl(NlCmd::Cancel { id: None, who });
    }
    if args.len() == 1 && kw("status") {
        return MpdCommand::Nl(NlCmd::Status { id: None });
    }
    if args.len() == 3 && kw("later") && is_nl_token(&args[1]) {
        if let Ok(secs) = args[2].parse::<u64>() {
            return MpdCommand::Nl(NlCmd::Later { id: args[1].clone(), secs, who });
        }
    }
    MpdCommand::Nl(NlCmd::Translate { req: args.join(" "), who })
}

/// Parse a `plan` request into a [`PlanCmd`]. Grammar (a small keyword DSL that
/// targets the same bounded IR an LLM emits):
///   - `plan list`
///   - `plan cancel <id>`
///   - `plan add trigger <TRIGGER> action <ACTION> [once] [origin <s>]`
///   - `plan replace <id> trigger <TRIGGER> action <ACTION> [once]`
///
/// TRIGGER: `immediate` | `track <n> base current|absolute` | `after` |
///   `remaining <secs> [track ...]` | `album [track ...]` | `in <secs>` |
///   `at <rfc3339>`.
/// ACTION: `fade out|in <secs>` | `fade to <vol> <secs>` | `stop` | `pause` |
///   `setvol <v>` | `enqueue query|genre <text> <count>` | `enqueue radio <count>`.
/// A malformed request is [`MpdCommand::Unsupported`] (a fail-loud ACK), never a
/// panic. The pure validate/arm (and its numeric clamps) happen in the handler.
fn parse_plan(args: &[String], line: &str) -> MpdCommand {
    let unsupported = || MpdCommand::Unsupported(line.to_string());
    // Which argument was QUOTED: a clause keyword counts only when it was not.
    let quoted: Vec<bool> = tokenize_flagged(line).map(|(_, t)| t.into_iter().map(|(_, q)| q).collect()).unwrap_or_default();
    if quoted.len() != args.len() {
        return unsupported();
    }
    let kw = |i: usize, k: &str| !quoted[i] && args[i].eq_ignore_ascii_case(k);
    match args.first().map(|s| s.to_lowercase()).as_deref() {
        Some("list") => MpdCommand::Plan(PlanCmd::List),
        Some("cancel") => match args.get(1).and_then(|s| s.parse::<u64>().ok()) {
            Some(n) => MpdCommand::Plan(PlanCmd::Cancel(PlanId(n))),
            None => unsupported(),
        },
        Some(verb @ ("add" | "announce")) => {
            let announce = verb == "announce";
            // The claimed-ask tail is matched ONLY as the exact last four tokens
            // (`asked <text> via <who>`), so an action whose own words happen to
            // include "asked" can never be misread as one.
            let body = &args[1..];
            let q = &quoted[1..];
            let n = body.len();
            let tail = n >= 4 && kw(n - 3, "asked") && kw(n - 1, "via");
            let who = crate::announce::Caller::default();
            if tail {
                match parse_raw_plan(&body[..n - 4], &q[..n - 4]) {
                    Some(raw) if announce => MpdCommand::Plan(PlanCmd::Announce {
                        raw,
                        asked: Some((body[n - 3].clone(), body[n - 1].clone())),
                        who,
                    }),
                    Some(raw) => MpdCommand::Plan(PlanCmd::AddAsked {
                        raw,
                        asked: body[n - 3].clone(),
                        via: body[n - 1].clone(),
                    }),
                    None => unsupported(),
                }
            } else {
                match parse_raw_plan(body, q) {
                    Some(raw) if announce => MpdCommand::Plan(PlanCmd::Announce { raw, asked: None, who }),
                    Some(r) => MpdCommand::Plan(PlanCmd::Add(r)),
                    None => unsupported(),
                }
            }
        }
        Some("replace") => {
            let id = args.get(1).and_then(|s| s.parse::<u64>().ok());
            let from = 2.min(args.len());
            match (id, parse_raw_plan(&args[from..], &quoted[from..])) {
                (Some(n), Some(r)) => MpdCommand::Plan(PlanCmd::Replace(PlanId(n), r)),
                _ => unsupported(),
            }
        }
        _ => unsupported(),
    }
}

/// Parse the `trigger ... action ...` body of a `plan add`/`replace`.
/// `quoted[i]` says token `i` was quoted; only an UNQUOTED token is ever read as a
/// clause keyword, so a value spelled "Origin" or "action" stays a value.
fn parse_raw_plan(toks: &[String], quoted: &[bool]) -> Option<RawPlan> {
    let kw = |i: usize, k: &str| !quoted.get(i).copied().unwrap_or(false) && toks[i].eq_ignore_ascii_case(k);
    let action_pos = (0..toks.len()).find(|&i| kw(i, "action"))?;
    // Optional leading `trigger` keyword.
    let t_start = if !toks.is_empty() && kw(0, "trigger") {
        1
    } else {
        0
    };
    let trig_toks = &toks[t_start..action_pos];
    let mut act_toks: Vec<String> = toks[action_pos + 1..].to_vec();

    // Strip trailing `once` / `origin <s>` modifiers off the action tokens.
    let mut once = false;
    let mut origin = String::new();
    if let Some(pos) = (action_pos + 1..toks.len()).find(|&i| kw(i, "origin")) {
        origin = toks.get(pos + 1).cloned().unwrap_or_default();
        act_toks.truncate(pos - action_pos - 1);
    }
    let last = action_pos + act_toks.len();
    if !act_toks.is_empty() && kw(last, "once") {
        once = true;
        act_toks.pop();
    }

    let trigger = parse_trigger(trig_toks)?;
    let action = parse_plan_action(&act_toks)?;
    Some(RawPlan {
        version: 1,
        trigger,
        action,
        once,
        origin: if origin.is_empty() { "mpd".into() } else { origin },
    })
}

fn parse_trigger(toks: &[String]) -> Option<RawTrigger> {
    let kw = toks.first()?.to_lowercase();
    match kw.as_str() {
        "immediate" => Some(RawTrigger::Immediate),
        "after" => Some(RawTrigger::TrackAfterCurrent),
        "track" => {
            let n = toks.get(1)?.parse::<usize>().ok()?;
            // `base current|absolute`, defaulting to CurrentIsOne.
            let base = match toks.iter().position(|t| t.eq_ignore_ascii_case("base")) {
                Some(p) => match toks.get(p + 1).map(|s| s.to_lowercase()).as_deref() {
                    Some("absolute") => PosBase::Absolute,
                    _ => PosBase::CurrentIsOne,
                },
                None => PosBase::CurrentIsOne,
            };
            Some(RawTrigger::QueuePosition { n, base })
        }
        "remaining" => {
            let secs = parse_secs(toks.get(1)?)?;
            let track = parse_track_sel(&toks[2.min(toks.len())..]);
            Some(RawTrigger::TimeRemaining { track, secs })
        }
        "album" => Some(RawTrigger::AlbumBoundary {
            track: parse_track_sel(&toks[1..]),
        }),
        "in" => Some(RawTrigger::SpanElapsed {
            secs: parse_secs(toks.get(1)?)?,
        }),
        // `daily <time> [on daily|weekdays|weekends|mon,wed,...]` - the RECURRING
        // local time-of-day trigger (re-armed after every fire).
        "daily" => {
            let (hour, minute) = parse_civil_time(toks.get(1)?)?;
            let days = match toks.get(2).map(|t| t.to_lowercase()).as_deref() {
                None => crate::plan::DaySet::EVERY,
                Some("on") => crate::plan::DaySet::parse(toks.get(3)?)?,
                Some(_) => return None,
            };
            if toks.len() > 4 {
                return None;
            }
            Some(RawTrigger::Daily { hour: hour as u8, minute: minute as u8, days })
        }
        "at" => {
            let raw = toks.get(1)?;
            let dt = chrono::DateTime::parse_from_rfc3339(raw).ok()?;
            Some(RawTrigger::WallClock {
                at: dt.with_timezone(&chrono::Utc),
            })
        }
        _ => None,
    }
}

/// Parse an optional `[track] current|rel <i>|id <u64>` selector (defaults to
/// the current track when empty).
fn parse_track_sel(toks: &[String]) -> TrackSel {
    let toks = if toks
        .first()
        .map(|t| t.eq_ignore_ascii_case("track"))
        .unwrap_or(false)
    {
        &toks[1..]
    } else {
        toks
    };
    match toks.first().map(|s| s.to_lowercase()).as_deref() {
        Some("rel") => toks
            .get(1)
            .and_then(|s| s.parse::<i32>().ok())
            .map(TrackSel::RelToCurrent)
            .unwrap_or(TrackSel::Current),
        Some("id") => toks
            .get(1)
            .and_then(|s| s.parse::<u64>().ok())
            .map(TrackSel::QueueId)
            .unwrap_or(TrackSel::Current),
        _ => TrackSel::Current,
    }
}

fn parse_plan_action(toks: &[String]) -> Option<Action> {
    match toks.first()?.to_lowercase().as_str() {
        "stop" => Some(Action::Stop),
        "pause" => Some(Action::Pause),
        "setvol" => Some(Action::SetVolume(toks.get(1)?.parse::<u8>().ok()?)),
        "fade" => match toks.get(1)?.to_lowercase().as_str() {
            "out" => Some(Action::Fade(FadeIntentIr::Out {
                secs: parse_secs(toks.get(2)?)?,
            })),
            "in" => Some(Action::Fade(FadeIntentIr::In {
                secs: parse_secs(toks.get(2)?)?,
            })),
            "to" => {
                let vol = toks.get(2)?.parse::<u8>().ok()?;
                let secs = parse_secs(toks.get(3)?)?;
                // Only the 0..=100 volume is carried; the target dB is derived from
                // it (the same cubic-softvol seam the handler uses) at execute time,
                // so the echoed level cannot diverge from the driven one.
                Some(Action::Fade(FadeIntentIr::To { vol, secs }))
            }
            _ => None,
        },
        "enqueue" => {
            let sel = match toks.get(1)?.to_lowercase().as_str() {
                "radio" => (Selector::Radio, 2),
                "query" => (Selector::Query(toks.get(2)?.clone()), 3),
                "genre" => (Selector::Genre(toks.get(2)?.clone()), 3),
                "similar_current" => (Selector::SimilarToCurrent, 2),
                "starred" => (Selector::Starred, 2),
                "instrumental" => (Selector::Instrumental, 2),
                "taste" => (Selector::Taste, 2),
                "mood" => (Selector::Mood(crate::intelligence::Mood::parse(toks.get(2)?)?), 3),
                "mood_instrumental" => {
                    (Selector::MoodInstrumental(crate::intelligence::Mood::parse(toks.get(2)?)?), 3)
                }
                _ => return None,
            };
            let count = toks.get(sel.1).and_then(|s| s.parse::<u32>().ok()).unwrap_or(1);
            Some(Action::Enqueue { selector: sel.0, count })
        }
        // Library play-now (enqueue + start); mirrors `enqueue` but starts playback.
        "playnow" => {
            let sel = match toks.get(1)?.to_lowercase().as_str() {
                "radio" => (Selector::Radio, 2),
                "query" => (Selector::Query(toks.get(2)?.clone()), 3),
                "genre" => (Selector::Genre(toks.get(2)?.clone()), 3),
                "similar_current" => (Selector::SimilarToCurrent, 2),
                "starred" => (Selector::Starred, 2),
                "instrumental" => (Selector::Instrumental, 2),
                "taste" => (Selector::Taste, 2),
                "mood" => (Selector::Mood(crate::intelligence::Mood::parse(toks.get(2)?)?), 3),
                "mood_instrumental" => {
                    (Selector::MoodInstrumental(crate::intelligence::Mood::parse(toks.get(2)?)?), 3)
                }
                "arc" => (Selector::Arc(toks.get(2)?.clone()), 3),
                // `playnow station <lane|current>`: tune in to a suggested station.
                // PlayNow only - a stream is tuned, never queued behind music.
                "station" => {
                    let lane = toks.get(2)?.clone();
                    let lane = (!lane.eq_ignore_ascii_case("current")).then_some(lane);
                    (Selector::Station(lane), 3)
                }
                _ => return None,
            };
            let count = toks.get(sel.1).and_then(|s| s.parse::<u32>().ok()).unwrap_or(1);
            Some(Action::PlayNow { selector: sel.0, count })
        }
        // ── queue-edit actions (announced, then round-tripped; see echo.rs) ───
        "remove" => Some(Action::Remove { sel: parse_qselector(&toks[1..])? }),
        "play" => Some(Action::Play { sel: parse_qselector(&toks[1..])? }),
        "noop" => Some(Action::Noop),
        // Lift a held curation exclusion: `allow all` | `allow <filter>` with the
        // same filter words as `upcoming` (album is never held, so it is refused).
        "allow" => {
            if toks.get(1)?.eq_ignore_ascii_case("all") {
                return Some(Action::Allow { filter: None });
            }
            let mut sel = vec!["upcoming".to_string()];
            sel.extend(toks[1..].iter().cloned());
            match parse_qselector(&sel)? {
                QueueSelector::Upcoming(f) if f.is_sticky() => Some(Action::Allow { filter: Some(f) }),
                _ => None,
            }
        }
        "mode" => {
            let mode = crate::plan::PlayMode::from_word(&toks.get(1)?.to_lowercase())?;
            let on = match toks.get(2)?.to_lowercase().as_str() {
                "on" | "1" => true,
                "off" | "0" => false,
                _ => return None,
            };
            Some(Action::SetMode { mode, on })
        }
        "clear" => match toks.get(1)?.to_lowercase().as_str() {
            "all" => Some(Action::Clear { scope: ClearScope::All }),
            "after" => Some(Action::Clear { scope: ClearScope::AfterCurrent }),
            "range" => Some(Action::Clear {
                scope: ClearScope::Range {
                    start: toks.get(2)?.parse().ok()?,
                    end: toks.get(3)?.parse().ok()?,
                },
            }),
            _ => None,
        },
        "move" => {
            let to = toks.iter().position(|t| t.eq_ignore_ascii_case("to"))?;
            let sel = parse_qselector(&toks[1..to])?;
            let dest = parse_movedest(&toks[to + 1..])?;
            Some(Action::Move { sel, dest })
        }
        _ => None,
    }
}

/// Parse a queue selector off the leading tokens: `current` | `pos <n>` |
/// `last <n>` | `range <start> <end>` | `match <query>` | `id <qid>`. Positions
/// are 1-based; `id` is the STABLE queue id (`Id:` on the wire), which is the
/// only form that still names the row a caller read earlier - trimming and
/// autofill shift every position.
fn parse_qselector(toks: &[String]) -> Option<QueueSelector> {
    match toks.first()?.to_lowercase().as_str() {
        "current" => Some(QueueSelector::Current),
        "id" => Some(QueueSelector::Qid(toks.get(1)?.parse().ok()?)),
        "pos" => Some(QueueSelector::Position(toks.get(1)?.parse().ok()?)),
        "last" => Some(QueueSelector::Last(toks.get(1)?.parse().ok()?)),
        "range" => Some(QueueSelector::Range {
            start: toks.get(1)?.parse().ok()?,
            end: toks.get(2)?.parse().ok()?,
        }),
        "match" => Some(QueueSelector::QueryMatch(toks.get(1)?.clone())),
        "duplicates" => Some(QueueSelector::Duplicates),
        "upcoming" => {
            use crate::plan::CurateFilter;
            Some(QueueSelector::Upcoming(match toks.get(1)?.to_lowercase().as_str() {
                "remixes" => CurateFilter::Remixes,
                "live" => CurateFilter::Live,
                "album" => CurateFilter::RestOfAlbum,
                "artist" => CurateFilter::Artist(toks.get(2)?.clone()),
                "lead" => CurateFilter::LeadArtist(toks.get(2)?.clone()),
                _ => return None,
            }))
        }
        _ => None,
    }
}

/// Parse a move destination: `pos <n>` (1-based absolute) | `rel <d>` (signed,
/// relative to the current track).
/// Parse an MPD position or half-open range: `N` is `(N, Some(N + 1))`, `N:M` is
/// `(N, Some(M))`, and an open `N:` is `(N, None)` (to the end of the queue). A
/// malformed spec or an inverted range (`M < N`) is `None` so the caller ACKs.
/// A queue destination as MPD 0.23 spells it: an absolute index, or `+N` / `-N`
/// relative to the CURRENT song (`+0` right after it, `-0` right before it).
/// Dispatch resolves the relative forms against the live queue and ACKs when
/// nothing is playing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueuePos {
    Abs(usize),
    After(usize),
    Before(usize),
}

/// Parse a [`QueuePos`]; `None` for anything that is not `[+-]?digits`.
pub fn parse_queue_pos(s: &str) -> Option<QueuePos> {
    if let Some(n) = s.strip_prefix('+') {
        return parse_unsigned(n).map(QueuePos::After);
    }
    if let Some(n) = s.strip_prefix('-') {
        return parse_unsigned(n).map(QueuePos::Before);
    }
    parse_unsigned(s).map(QueuePos::Abs)
}

/// A plain unsigned decimal: ASCII digits only. `usize::from_str` also accepts a
/// leading `+`, which on the wire is MPD's RELATIVE-position marker, so it must
/// never silently read as an absolute index.
pub fn parse_unsigned(s: &str) -> Option<usize> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

pub fn parse_pos_range(spec: &str) -> Option<(usize, Option<usize>)> {
    match spec.split_once(':') {
        None => {
            let n: usize = spec.parse().ok()?;
            Some((n, Some(n.checked_add(1)?)))
        }
        Some((a, "")) => Some((a.parse().ok()?, None)),
        Some((a, b)) => {
            let (a, b): (usize, usize) = (a.parse().ok()?, b.parse().ok()?);
            (b >= a).then_some((a, Some(b)))
        }
    }
}

fn parse_movedest(toks: &[String]) -> Option<MoveDest> {
    match toks.first()?.to_lowercase().as_str() {
        "pos" => Some(MoveDest::Position(toks.get(1)?.parse().ok()?)),
        "rel" => Some(MoveDest::Relative(toks.get(1)?.parse().ok()?)),
        _ => None,
    }
}

/// The parsed `sticker` subcommand. MPD's sticker verb is
/// `sticker {get|set|delete|list|find} <type> <uri> [name] [value]`. We model
/// only `type == song` and (for get/set/delete) `name == rating`; anything else
/// dispatch answers with an empty-OK/ACK. `set` carries the parsed 0..=5 value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StickerCmd {
    /// `sticker get song <uri> rating`
    Get { uri: String },
    /// `sticker set song <uri> rating <0-5>`
    Set { uri: String, value: u8 },
    /// `sticker delete song <uri> rating` (clears -> setRating 0)
    Delete { uri: String },
    /// `sticker list song <uri>` - list the rating sticker if set.
    List { uri: String },
    /// A sticker verb/type/name we do not model. Dispatch answers empty-OK so a
    /// client probing sticker support does not hang.
    Unsupported,
}

/// Parse the argument vector of a `sticker` command into a [`StickerCmd`]. Only
/// `type == song` and (where a name is required) `name == rating` are honored;
/// everything else maps to [`StickerCmd::Unsupported`].
fn parse_sticker(args: &[String]) -> StickerCmd {
    let a = |i: usize| args.get(i).map(String::as_str);
    let sub = a(0).unwrap_or("").to_lowercase();
    let ty = a(1).unwrap_or("");
    if ty != "song" {
        return StickerCmd::Unsupported;
    }
    let uri = match a(2) {
        Some(u) => u.to_string(),
        None => return StickerCmd::Unsupported,
    };
    let name_is_rating = a(3).map(|n| n.eq_ignore_ascii_case("rating")).unwrap_or(false);
    match sub.as_str() {
        "get" if name_is_rating => StickerCmd::Get { uri },
        "delete" if name_is_rating => StickerCmd::Delete { uri },
        "list" => StickerCmd::List { uri },
        "set" if name_is_rating => match a(4).and_then(|v| v.parse::<u8>().ok()) {
            Some(v) => StickerCmd::Set { uri, value: v.min(5) },
            None => StickerCmd::Unsupported,
        },
        _ => StickerCmd::Unsupported,
    }
}

/// Parse a `fade` request into a [`FadeArgs`]. Grammar:
///   - `fade out [secs]`        -> ramp to silence (then stop + restore)
///   - `fade in  [secs]`        -> ramp up to the comfort ceiling
///   - `fade to  <vol> [secs]`  -> ramp to an explicit 0..=100 volume
///   - `fade to  floor [secs]`  -> wind down to the configured non-silence floor
///
/// `secs` is bare or `s`-suffixed. A MISSING duration parses to `dur: None` (the
/// handler substitutes the per-kind config default); a present-but-non-finite or
/// negative duration is rejected as [`MpdCommand::Unsupported`]. This parser is
/// pure and config-free: it never bakes in a default duration or clamp bound -
/// the handler resolves both from [`crate::config::FadeConfig`] so a user's
/// `[fade]` TOML override actually takes effect. `vol` is clamped to `0..=100`
/// (a pure numeric bound, not a config knob).
fn parse_fade(args: &[String], line: &str) -> MpdCommand {
    let unsupported = || MpdCommand::Unsupported(line.to_string());
    // Parse an optional duration token: absent -> Ok(None) (use the config
    // default), present+valid -> Ok(Some(dur)), present+invalid -> Err.
    let opt_dur = |tok: Option<&String>| -> Result<Option<Duration>, ()> {
        match tok {
            None => Ok(None),
            Some(t) => match parse_secs(t) {
                // try_from_secs_f64 (not from_secs_f64) so a pathological huge
                // token like `fade out 1e20` is rejected as invalid rather than
                // panicking Duration construction on the connection task. A valid
                // duration is still clamped to [min_slew, max_dur] in the handler.
                Some(s) => match Duration::try_from_secs_f64(s) {
                    Ok(d) => Ok(Some(d)),
                    Err(_) => Err(()),
                },
                None => Err(()),
            },
        }
    };
    let sub = match args.first() {
        Some(s) => s.to_lowercase(),
        None => return unsupported(),
    };
    match sub.as_str() {
        "out" | "in" => {
            let kind = if sub == "in" { FadeKind::In } else { FadeKind::Out };
            let dur = match opt_dur(args.get(1)) {
                Ok(d) => d,
                Err(()) => return unsupported(),
            };
            MpdCommand::Fade(FadeArgs { kind, dur })
        }
        "to" => {
            // Second token is `floor` (wind-down to the config floor) or a 0..=100
            // volume. vol is required; reject NaN/inf/negative, clamp to 0..=100.
            let is_floor = args.get(1).map(|t| t.eq_ignore_ascii_case("floor")).unwrap_or(false);
            let kind = if is_floor {
                FadeKind::ToFloor
            } else {
                match args.get(1).and_then(|v| v.parse::<f64>().ok()) {
                    Some(v) if v.is_finite() && v >= 0.0 => FadeKind::To(v.min(100.0) as u8),
                    _ => return unsupported(),
                }
            };
            let dur = match opt_dur(args.get(2)) {
                Ok(d) => d,
                Err(()) => return unsupported(),
            };
            MpdCommand::Fade(FadeArgs { kind, dur })
        }
        _ => unsupported(),
    }
}

/// Parse a `secs` token (bare `30` or `s`-suffixed `30s`) into a finite,
/// non-negative float, or `None` (reject NaN / inf / negative / non-numeric).
fn parse_secs(tok: &str) -> Option<f64> {
    let t = tok.strip_suffix('s').unwrap_or(tok);
    let v: f64 = t.parse().ok()?;
    (v.is_finite() && v >= 0.0).then_some(v)
}

/// Parse a duration token accepting a bare/`s`/`m`/`h` suffix (a small
/// humantime-style extension of [`parse_secs`]): `30`, `30s`, `30m`, `2h`. Rejects
/// NaN / inf / negative / non-numeric / overflow. Pure + config-free.
fn parse_dur_hms(tok: &str) -> Option<Duration> {
    let (num, mult) = if let Some(n) = tok.strip_suffix('h') {
        (n, 3600.0)
    } else if let Some(n) = tok.strip_suffix('m') {
        (n, 60.0)
    } else if let Some(n) = tok.strip_suffix('s') {
        (n, 1.0)
    } else {
        (tok, 1.0)
    };
    let v: f64 = num.parse().ok()?;
    if !(v.is_finite() && v >= 0.0) {
        return None;
    }
    Duration::try_from_secs_f64(v * mult).ok()
}

/// Parse a civil clock token into `(hour, minute)` in 24h space. Accepts `7`,
/// `7:30`, `19:00`, and 12h forms with an `am`/`pm` suffix (`7pm`, `12am`).
/// Rejects out-of-range values. Pure + config-free.
fn parse_civil_time(tok: &str) -> Option<(u32, u32)> {
    let t = tok.to_lowercase();
    let (body, pm, has_mer) = if let Some(x) = t.strip_suffix("pm") {
        (x.trim(), true, true)
    } else if let Some(x) = t.strip_suffix("am") {
        (x.trim(), false, true)
    } else {
        (t.as_str(), false, false)
    };
    let (h, m) = match body.split_once(':') {
        Some((hh, mm)) => (hh.trim().parse::<u32>().ok()?, mm.trim().parse::<u32>().ok()?),
        None => (body.trim().parse::<u32>().ok()?, 0),
    };
    if m > 59 {
        return None;
    }
    let h = if has_mer {
        // 12h -> 24h: 12am == 00, 12pm == 12, else +12 for pm.
        if h == 0 || h > 12 {
            return None;
        }
        if h == 12 {
            if pm { 12 } else { 0 }
        } else if pm {
            h + 12
        } else {
            h
        }
    } else {
        if h > 23 {
            return None;
        }
        h
    };
    Some((h, m))
}

/// Extract an optional `with <selector text>` from the trailing tokens of a wake
/// command, joining everything after `with` into one query string.
fn parse_wake_selector(toks: &[String]) -> Option<String> {
    let pos = toks.iter().position(|t| t.eq_ignore_ascii_case("with"))?;
    let sel = toks[pos + 1..].join(" ");
    (!sel.trim().is_empty()).then(|| sel.trim().to_string())
}

/// Parse a `sleep` request: `sleep` (status), `sleep off|cancel`, `sleep <dur>`.
fn parse_sleep(args: &[String], line: &str) -> MpdCommand {
    match args.first().map(|s| s.to_lowercase()).as_deref() {
        None => MpdCommand::Sleep(SleepCmd::Status),
        Some("off") | Some("cancel") => MpdCommand::Sleep(SleepCmd::Cancel),
        Some(_) => match parse_dur_hms(&args[0]) {
            Some(d) => MpdCommand::Sleep(SleepCmd::Set(d)),
            None => MpdCommand::Unsupported(line.to_string()),
        },
    }
}

/// Parse a `winddown` request: `winddown` (immediate), `winddown <dur>`,
/// `winddown off|cancel`.
fn parse_winddown(args: &[String], line: &str) -> MpdCommand {
    match args.first().map(|s| s.to_lowercase()).as_deref() {
        None => MpdCommand::Winddown(WinddownCmd::Set(None)),
        Some("off") | Some("cancel") => MpdCommand::Winddown(WinddownCmd::Cancel),
        Some(_) => match parse_dur_hms(&args[0]) {
            Some(d) => MpdCommand::Winddown(WinddownCmd::Set(Some(d))),
            None => MpdCommand::Unsupported(line.to_string()),
        },
    }
}

/// Parse a `wake` request: `wake`/`wake list` (status), `wake off|cancel`,
/// `wake at <time> [with <sel>]`, `wake in <dur> [with <sel>]`.
fn parse_wake(args: &[String], line: &str) -> MpdCommand {
    let unsupported = || MpdCommand::Unsupported(line.to_string());
    match args.first().map(|s| s.to_lowercase()).as_deref() {
        None | Some("list") => MpdCommand::Wake(WakeCmd::Status),
        Some("off") | Some("cancel") => MpdCommand::Wake(WakeCmd::Cancel),
        Some("at") => {
            let Some((h, m)) = args.get(1).and_then(|t| parse_civil_time(t)) else {
                return unsupported();
            };
            MpdCommand::Wake(WakeCmd::Set {
                when: WakeWhen::At { h, m },
                selector: parse_wake_selector(&args[2.min(args.len())..]),
                count: DEFAULT_WAKE_ENQUEUE,
            })
        }
        Some("daily") => {
            let Some((h, m)) = args.get(1).and_then(|t| parse_civil_time(t)) else {
                return unsupported();
            };
            let (days, rest) = match args.get(2).map(|t| t.to_lowercase()).as_deref() {
                Some("on") => match args.get(3).and_then(|t| crate::plan::DaySet::parse(t)) {
                    Some(d) => (d, 4),
                    None => return unsupported(),
                },
                _ => (crate::plan::DaySet::EVERY, 2),
            };
            MpdCommand::Wake(WakeCmd::Set {
                when: WakeWhen::Daily { h, m, days },
                selector: parse_wake_selector(&args[rest.min(args.len())..]),
                count: DEFAULT_WAKE_ENQUEUE,
            })
        }
        Some("in") => {
            let Some(d) = args.get(1).and_then(|t| parse_dur_hms(t)) else {
                return unsupported();
            };
            MpdCommand::Wake(WakeCmd::Set {
                when: WakeWhen::In(d),
                selector: parse_wake_selector(&args[2.min(args.len())..]),
                count: DEFAULT_WAKE_ENQUEUE,
            })
        }
        _ => unsupported(),
    }
}

/// Tokenize an MPD request line, honoring double-quoted arguments (MPD quotes
/// any arg containing spaces; `\"` and `\\` are the only escapes). Returns the
/// bare command name lowercased plus the raw argument vector.
fn tokenize(line: &str) -> Option<(String, Vec<String>)> {
    let (name, toks) = tokenize_flagged(line)?;
    Some((name, toks.into_iter().map(|(t, _)| t).collect()))
}

/// [`tokenize`] with each argument's QUOTED flag, so the plan parser can tell the
/// keyword `origin` from a value that happens to read "Origin".
fn tokenize_flagged(line: &str) -> Option<(String, Vec<(String, bool)>)> {
    let mut toks: Vec<(String, bool)> = Vec::new();
    let mut chars = line.chars().peekable();
    loop {
        // skip whitespace
        while matches!(chars.peek(), Some(c) if c.is_whitespace()) {
            chars.next();
        }
        match chars.peek() {
            None => break,
            Some('"') => {
                chars.next();
                let mut s = String::new();
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => {
                            if let Some(n) = chars.next() {
                                s.push(n);
                            }
                        }
                        _ => s.push(c),
                    }
                }
                toks.push((s, true));
            }
            Some(_) => {
                let mut s = String::new();
                while let Some(&c) = chars.peek() {
                    if c.is_whitespace() {
                        break;
                    }
                    s.push(c);
                    chars.next();
                }
                toks.push((s, false));
            }
        }
    }
    if toks.is_empty() {
        return None;
    }
    let name = toks.remove(0).0.to_lowercase();
    Some((name, toks))
}

/// Parse one request line into an [`MpdCommand`]. Never fails: an unknown or
/// malformed command becomes [`MpdCommand::Unsupported`] (dispatch decides ACK
/// vs empty-OK), so the accept loop never panics on bad input.
pub fn parse(line: &str) -> MpdCommand {
    let (name, args) = match tokenize(line) {
        Some(t) => t,
        None => return MpdCommand::Unsupported(String::new()),
    };
    let arg = |i: usize| args.get(i).cloned();
    match name.as_str() {
        "status" => MpdCommand::Status,
        "stats" => MpdCommand::Stats,
        "currentsong" => MpdCommand::CurrentSong,
        "ping" => MpdCommand::Ping,
        "clearerror" => MpdCommand::ClearError,
        "idle" => MpdCommand::Idle(args.clone()),
        "noidle" => MpdCommand::NoIdle,
        "play" => MpdCommand::Play(arg(0).and_then(|s| s.parse().ok())),
        "playid" => MpdCommand::PlayId(arg(0).and_then(|s| s.parse().ok())),
        "pause" => MpdCommand::Pause(arg(0).and_then(|s| match s.as_str() {
            "1" => Some(true),
            "0" => Some(false),
            _ => None,
        })),
        "stop" => MpdCommand::Stop,
        "next" => MpdCommand::Next,
        "previous" => MpdCommand::Previous,
        "seek" => match (arg(0).and_then(|s| s.parse().ok()), arg(1).and_then(|s| s.parse().ok())) {
            (Some(song_pos), Some(secs)) => MpdCommand::Seek { song_pos, secs },
            _ => MpdCommand::Unsupported(line.to_string()),
        },
        "seekid" => match (arg(0).and_then(|s| s.parse().ok()), arg(1).and_then(|s| s.parse().ok())) {
            (Some(id), Some(secs)) => MpdCommand::SeekId { id, secs },
            _ => MpdCommand::Unsupported(line.to_string()),
        },
        "seekcur" => match arg(0) {
            // f64 parses a leading `+`/`-` itself, so `secs` keeps its sign; the
            // sign presence is what marks the seek relative.
            Some(s) => match s.parse::<f64>() {
                Ok(secs) => MpdCommand::SeekCur {
                    secs,
                    relative: s.starts_with('+') || s.starts_with('-'),
                },
                Err(_) => MpdCommand::Unsupported(line.to_string()),
            },
            None => MpdCommand::Unsupported(line.to_string()),
        },
        "setvol" => match arg(0).and_then(|s| s.parse().ok()) {
            Some(v) => MpdCommand::SetVol(v),
            None => MpdCommand::Unsupported(line.to_string()),
        },
        "getvol" => MpdCommand::GetVol,
        // hypodj-native physical-potentiometer knob: one equal-loudness (dB) detent
        // up or down. Distinct from absolute `setvol` (which MPRIS/GNOME/ncmpcpp hit
        // and which must NEVER auto-pause) - only the jukebox clients send `knob`,
        // and stepping down past the audible floor is the off-click that pauses.
        "knob" => match arg(0).as_deref() {
            Some("up") => MpdCommand::Knob(KnobDir::Up),
            Some("down") => MpdCommand::Knob(KnobDir::Down),
            _ => MpdCommand::Unsupported(line.to_string()),
        },
        // random/repeat/single/consume: `<flag> 1` on, `<flag> 0` off. `single`
        // additionally accepts ncmpcpp's `oneshot` (mapped to on). A missing/bad
        // arg is a no-op-safe Unsupported ACK rather than a silent wrong toggle.
        "random" => match arg(0).as_deref() {
            Some("1") => MpdCommand::Random(true),
            Some("0") => MpdCommand::Random(false),
            _ => MpdCommand::Unsupported(line.to_string()),
        },
        "repeat" => match arg(0).as_deref() {
            Some("1") => MpdCommand::Repeat(true),
            Some("0") => MpdCommand::Repeat(false),
            _ => MpdCommand::Unsupported(line.to_string()),
        },
        "single" => match arg(0).as_deref() {
            Some("1") | Some("oneshot") => MpdCommand::Single(true),
            Some("0") => MpdCommand::Single(false),
            _ => MpdCommand::Unsupported(line.to_string()),
        },
        "consume" => match arg(0).as_deref() {
            Some("1") => MpdCommand::Consume(true),
            Some("0") => MpdCommand::Consume(false),
            _ => MpdCommand::Unsupported(line.to_string()),
        },
        "add" => MpdCommand::Add(arg(0).unwrap_or_default()),
        "addid" => match arg(1).map(|s| parse_queue_pos(&s)) {
            None => MpdCommand::AddId(arg(0).unwrap_or_default(), None),
            Some(Some(pos)) => MpdCommand::AddId(arg(0).unwrap_or_default(), Some(pos)),
            // A bad position is a loud ACK, never a silent append.
            Some(None) => MpdCommand::Unsupported(line.to_string()),
        },
        "clear" => MpdCommand::Clear,
        "delete" => MpdCommand::Delete(arg(0)),
        "move" => match (arg(0).as_deref().and_then(parse_pos_range), arg(1).as_deref().and_then(parse_queue_pos)) {
            (Some((start, end)), Some(to)) => MpdCommand::Move { start, end, to },
            _ => MpdCommand::Unsupported(line.to_string()),
        },
        "moveid" => match (arg(0).as_deref().and_then(parse_unsigned), arg(1).as_deref().and_then(parse_queue_pos)) {
            (Some(id), Some(to)) => MpdCommand::MoveId(id as u64, to),
            _ => MpdCommand::Unsupported(line.to_string()),
        },
        "shuffle" => match arg(0) {
            None => MpdCommand::Shuffle(None),
            Some(r) => match parse_pos_range(&r) {
                Some(range) => MpdCommand::Shuffle(Some(range)),
                None => MpdCommand::Unsupported(line.to_string()),
            },
        },
        "playlistinfo" => MpdCommand::PlaylistInfo(arg(0)),
        "playlistid" => MpdCommand::PlaylistId(arg(0).and_then(|s| s.parse().ok())),
        "plchanges" => MpdCommand::PlChanges(arg(0).and_then(|s| s.parse().ok()).unwrap_or(0)),
        "listplaylists" => MpdCommand::ListPlaylists,
        "listplaylistinfo" => MpdCommand::ListPlaylistInfo(arg(0).unwrap_or_default()),
        "load" => MpdCommand::Load(arg(0).unwrap_or_default()),
        // `save <name>` persists the current queue as a new Navidrome playlist.
        // A missing name is a loud (no-op-safe) Unsupported ACK rather than
        // saving an empty-named playlist.
        "save" => match arg(0) {
            Some(name) if !name.is_empty() => MpdCommand::Save(name),
            _ => MpdCommand::Unsupported(line.to_string()),
        },
        "playlistadd" => MpdCommand::PlaylistAdd(arg(0).unwrap_or_default(), arg(1).unwrap_or_default()),
        // Both are Navidrome writes (for Starred, an unstar): a missing name or a
        // missing / non-integer position is a no-op ACK, never "song 0".
        "playlistdelete" => match (arg(0), arg(1).as_deref().and_then(parse_unsigned)) {
            (Some(name), None) if name == "Starred" && args.len() == 2 => match arg(1) {
                Some(uri) if uri.starts_with("song/") => MpdCommand::StarredDeleteUri(uri),
                _ => MpdCommand::Unsupported(line.to_string()),
            },
            (Some(name), Some(pos)) if !name.is_empty() && args.len() == 2 => MpdCommand::PlaylistDelete(name, pos),
            _ => MpdCommand::Unsupported(line.to_string()),
        },
        "playlistclear" => match arg(0) {
            Some(name) if !name.is_empty() && args.len() == 1 => MpdCommand::PlaylistClear(name),
            _ => MpdCommand::Unsupported(line.to_string()),
        },
        "lsinfo" => MpdCommand::LsInfo(arg(0)),
        "listall" | "listallinfo" => MpdCommand::ListAllInfo(arg(0)),
        // find/search take `TAG VALUE ...` filters; keep the tag->value pairs so
        // dispatch can post-filter search3 (full-text) with MPD-tag precision.
        "find" => MpdCommand::Find(parse_filter(&args)),
        "search" => MpdCommand::Search(parse_filter(&args)),
        // Exactly one positional argument. `args.join(" ")` would permanently
        // foreclose a positional window/offset later, which matters because
        // search3 already accepts artist_offset/album_offset that subsonic.rs
        // declines to pass.
        "searchall" => MpdCommand::SearchAll(args.clone()),
        "meaning" => MpdCommand::Meaning(args.clone()),
        "findadd" => MpdCommand::FindAdd(parse_filter(&args)),
        "searchadd" => MpdCommand::SearchAdd(parse_filter(&args)),
        // count takes the same `TAG VALUE ...` filters as find, optionally
        // followed by `group <tag>`. We do not tally per-group (that would need
        // one search3 per group value), so a trailing `group <tag>` is dropped
        // and the plain overall count is returned - honest and cheap.
        // count shares the list filter parser so it honors the modern
        // `(tag == "value")` expression form and the same `group` handling.
        "count" => MpdCommand::Count(parse_list_filter(&args)),
        "list" => {
            let tag = args.first().cloned().unwrap_or_default().to_lowercase();
            let filter = parse_list_filter(&args[args.len().min(1)..]);
            MpdCommand::List { tag, filter }
        }
        "fade" => parse_fade(&args, line),
        "plan" => parse_plan(&args, line),
        // The retraction surface. `journal` takes no argument; `undo` takes an
        // OPTIONAL journal id, kept as a raw token so the handler can ACK a
        // non-numeric one (see [`MpdCommand::Undo`]).
        "journal" => MpdCommand::Journal,
        "undo" => MpdCommand::Undo(arg(0)),
        "why" => MpdCommand::Why(arg(0)),
        "nl" => parse_nl(&args, line),
        "hypodj_client" if args.len() == 1 => MpdCommand::ClientKind(args[0].clone()),
        "sleep" => parse_sleep(&args, line),
        "voice" => parse_voice(&args, line),
        "winddown" => parse_winddown(&args, line),
        "wake" => parse_wake(&args, line),
        "field" => parse_field(&args, line),
        "identify" => MpdCommand::Identify,
        "features" => MpdCommand::Features,
        "egress" => MpdCommand::Egress,
        "mark" => parse_mark(&args, line),
        "heard" => parse_heard(&args, line),
        "arc" => parse_arc(&args, line),
        "store" => parse_store(&args, line),
        // Exactly one argument, the uri. A bare `info` is a usage error rather than a
        // guess at what the user meant - there is no "current" default here, because
        // the thing being asked about is a row the cursor is on, not the deck.
        "info" => match args.len() {
            1 => MpdCommand::Info(args[0].clone()),
            // `info more <uri>` - the SAME verb one rung deeper, not a second unrelated
            // one. The depth ladder the card is built on becomes literal on the wire:
            // `info` is what the daemon already holds, `info more` is what it has to go
            // and ask other services for.
            2 if args[0].eq_ignore_ascii_case("more") => MpdCommand::InfoMore(args[1].clone()),
            _ => MpdCommand::Unsupported(line.to_string()),
        },
        "continuation" => parse_continuation(&args, line),
        "radio" => parse_radio(&args, line),
        // `stations` is the plural a human types for the read-only `suggest`; the
        // write shapes (`add`/`rm`) keep their singular verb.
        "station" => parse_station(&args, line),
        "remove" | "restore" => parse_library(&name, &args, line),
        "stations" if args.first().is_some_and(|a| a == "suggest") => parse_station(&args, line),
        "sticker" => MpdCommand::Sticker(parse_sticker(&args)),
        "albumart" => MpdCommand::AlbumArt(arg(0).unwrap_or_default(), arg(1).and_then(|s| s.parse().ok()).unwrap_or(0)),
        "readpicture" => MpdCommand::ReadPicture(arg(0).unwrap_or_default(), arg(1).and_then(|s| s.parse().ok()).unwrap_or(0)),
        "binarylimit" => MpdCommand::BinaryLimit(arg(0).and_then(|s| s.parse().ok()).unwrap_or(8192)),
        "commands" => MpdCommand::Commands,
        "notcommands" => MpdCommand::NotCommands,
        "tagtypes" => MpdCommand::TagTypes,
        "outputs" => MpdCommand::Outputs,
        "decoders" => MpdCommand::Decoders,
        "urlhandlers" => MpdCommand::UrlHandlers,
        _ => MpdCommand::Unsupported(name),
    }
}

#[cfg(test)]
mod parse_tests {
    use super::*;

    #[test]
    fn remove_and_restore_parse_exact_arities() {
        let lib = |l: &str| match parse(l) {
            MpdCommand::Library(c) => Some(c),
            _ => None,
        };
        assert_eq!(lib("remove"), Some(LibraryCmd::Remove { id: None, preview: false }));
        assert_eq!(lib("remove song/abc"), Some(LibraryCmd::Remove { id: Some("abc".into()), preview: false }));
        assert_eq!(lib("remove preview"), Some(LibraryCmd::Remove { id: None, preview: true }));
        assert_eq!(lib("remove preview abc"), Some(LibraryCmd::Remove { id: Some("abc".into()), preview: true }));
        assert_eq!(lib("restore"), Some(LibraryCmd::Restore { sel: None }));
        assert_eq!(lib("restore list"), Some(LibraryCmd::List));
        assert_eq!(lib("restore \"2026-12-08/A/b.flac\""), Some(LibraryCmd::Restore { sel: Some("2026-12-08/A/b.flac".into()) }));
        assert_eq!(lib("remove a b"), None);
        assert_eq!(lib("restore a b"), None);
        // The plan DSL's `remove` is the QUEUE removal, a different thing entirely.
        assert!(matches!(parse_plan_action(&["remove".into(), "id".into(), "3".into()]), Some(crate::plan::Action::Remove { .. })));
    }

    #[test]
    fn queue_edit_commands_parse_positions_and_ranges() {
        assert_eq!(parse_pos_range("3"), Some((3, Some(4))));
        assert_eq!(parse_pos_range("2:5"), Some((2, Some(5))));
        assert_eq!(parse_pos_range("2:"), Some((2, None)));
        assert_eq!(parse_pos_range("5:2"), None);
        assert_eq!(parse_pos_range("x"), None);
        assert!(matches!(parse("move 1 3"), MpdCommand::Move { start: 1, end: Some(2), to: QueuePos::Abs(3) }));
        assert!(matches!(parse("move 1:4 0"), MpdCommand::Move { start: 1, end: Some(4), to: QueuePos::Abs(0) }));
        assert!(matches!(parse("move 1"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("move a 1"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("moveid 7 2"), MpdCommand::MoveId(7, QueuePos::Abs(2))));
        assert!(matches!(parse("moveid 7"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("moveid 7 +2"), MpdCommand::MoveId(7, QueuePos::After(2))));
        assert!(matches!(parse("move 0 -0"), MpdCommand::Move { to: QueuePos::Before(0), .. }));
        assert!(matches!(parse("move 0 +-1"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("moveid +7 1"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("shuffle"), MpdCommand::Shuffle(None)));
        assert!(matches!(parse("shuffle 1:3"), MpdCommand::Shuffle(Some((1, Some(3))))));
        assert!(matches!(parse("shuffle 3:1"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("addid song/1 2"), MpdCommand::AddId(_, Some(QueuePos::Abs(2)))));
    }

    #[test]
    fn searchall_takes_exactly_one_quoted_query() {
        assert!(matches!(
            parse("searchall c418"),
            MpdCommand::SearchAll(ref a) if a == &vec!["c418".to_string()]
        ));
        assert!(matches!(
            parse("searchall \"volume alpha\""),
            MpdCommand::SearchAll(ref a) if a == &vec!["volume alpha".to_string()]
        ));
    }

    #[test]
    fn searchall_carries_extra_args_verbatim_so_dispatch_can_ack_them() {
        // The parser must NOT join them into a query: `args.join(" ")` would
        // permanently foreclose a positional window/offset later, and a newer
        // client could then silently search for its own arguments.
        assert!(matches!(
            parse("searchall volume alpha"),
            MpdCommand::SearchAll(ref a) if a.len() == 2
        ));
    }

    #[test]
    fn searchall_with_no_argument_is_an_empty_arg_list() {
        assert!(matches!(
            parse("searchall"),
            MpdCommand::SearchAll(ref a) if a.is_empty()
        ));
    }

    #[test]
    fn tokenizes_quoted_args() {
        let (name, args) = tokenize(r#"add "song/al 1/track 2""#).unwrap();
        assert_eq!(name, "add");
        assert_eq!(args, vec!["song/al 1/track 2".to_string()]);
    }

    #[test]
    fn parses_playback_mode_toggles() {
        assert!(matches!(parse("random 1"), MpdCommand::Random(true)));
        assert!(matches!(parse("random 0"), MpdCommand::Random(false)));
        assert!(matches!(parse("repeat 1"), MpdCommand::Repeat(true)));
        assert!(matches!(parse("repeat 0"), MpdCommand::Repeat(false)));
        assert!(matches!(parse("single 1"), MpdCommand::Single(true)));
        assert!(matches!(parse("single 0"), MpdCommand::Single(false)));
        // ncmpcpp's oneshot maps to on.
        assert!(matches!(parse("single oneshot"), MpdCommand::Single(true)));
        assert!(matches!(parse("consume 1"), MpdCommand::Consume(true)));
        assert!(matches!(parse("consume 0"), MpdCommand::Consume(false)));
        // A missing/garbage arg is an Unsupported ACK, never a silent wrong toggle.
        assert!(matches!(parse("random"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("repeat blah"), MpdCommand::Unsupported(_)));
    }

    #[test]
    fn parses_continuation_toggle_and_status() {
        // Bare / explicit status -> Status; on|1 -> On; off|0 -> Off.
        assert!(matches!(parse("continuation"), MpdCommand::Continuation(ContinuationCmd::Status)));
        assert!(matches!(parse("continuation status"), MpdCommand::Continuation(ContinuationCmd::Status)));
        assert!(matches!(parse("continuation on"), MpdCommand::Continuation(ContinuationCmd::On)));
        assert!(matches!(parse("continuation 1"), MpdCommand::Continuation(ContinuationCmd::On)));
        assert!(matches!(parse("continuation off"), MpdCommand::Continuation(ContinuationCmd::Off)));
        assert!(matches!(parse("continuation 0"), MpdCommand::Continuation(ContinuationCmd::Off)));
        // A garbage arg is an Unsupported ACK, never a silent wrong toggle.
        assert!(matches!(parse("continuation maybe"), MpdCommand::Unsupported(_)));
    }

    #[test]
    fn parses_radio_seeds_toggle_and_status() {
        // The bare form ACTS (transport verb): it starts from what is playing / just
        // finished, and `this` is its explicit synonym.
        assert!(matches!(parse("radio"), MpdCommand::Radio(RadioCmd::Start(RadioSeed::Current))));
        assert!(matches!(parse("radio this"), MpdCommand::Radio(RadioCmd::Start(RadioSeed::Current))));
        assert!(matches!(parse("radio random"), MpdCommand::Radio(RadioCmd::Start(RadioSeed::Random))));
        // The three explicit seed shapes keep their uri verbatim.
        assert!(matches!(
            parse("radio song/s1"),
            MpdCommand::Radio(RadioCmd::Start(RadioSeed::Uri(u))) if u == "song/s1"
        ));
        assert!(matches!(
            parse("radio album/a1"),
            MpdCommand::Radio(RadioCmd::Start(RadioSeed::Uri(u))) if u == "album/a1"
        ));
        assert!(matches!(
            parse("radio artist/ar1"),
            MpdCommand::Radio(RadioCmd::Start(RadioSeed::Uri(u))) if u == "artist/ar1"
        ));
        // Arm / disarm / report.
        assert!(matches!(parse("radio on"), MpdCommand::Radio(RadioCmd::On)));
        assert!(matches!(parse("radio 1"), MpdCommand::Radio(RadioCmd::On)));
        assert!(matches!(parse("radio off"), MpdCommand::Radio(RadioCmd::Off)));
        assert!(matches!(parse("radio 0"), MpdCommand::Radio(RadioCmd::Off)));
        assert!(matches!(parse("radio status"), MpdCommand::Radio(RadioCmd::Status)));
        // A typo, a uri shape the verb cannot serve, and a raw stream URL are all loud
        // Unsupported ACKs, never a silently wrong start.
        assert!(matches!(parse("radio wat"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("radio list/newest"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("radio http://example.org/s"), MpdCommand::Unsupported(_)));
        // ARITY: at most one argument (the parse_continuation discipline).
        assert!(matches!(parse("radio song/s1 song/s2"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("radio on off"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("radio something jazzy please"), MpdCommand::Unsupported(_)));
    }

    #[test]
    fn parses_station_add_and_rm() {
        // `add` carries the url and the EXPLICIT name, both verbatim.
        assert!(matches!(
            parse("station add http://example.org/s \"My Station\""),
            MpdCommand::Station(StationCmd::Add { url, name })
                if url == "http://example.org/s" && name == "My Station"
        ));
        // A name with a comma / parens / non-ASCII is ONE quoted token and survives whole:
        // this is exactly a `.pls` Title1.
        assert!(matches!(
            parse("station add http://uk5.internet-radio.com:8306/stream \"Moon Mission Recordings, Tokyo Deep and Electronic\""),
            MpdCommand::Station(StationCmd::Add { name, .. })
                if name == "Moon Mission Recordings, Tokyo Deep and Electronic"
        ));
        assert!(matches!(
            parse("station add https://s.example/x \"Radio Oxigénio (Lisboa)\""),
            MpdCommand::Station(StationCmd::Add { name, .. })
                if name == "Radio Oxigénio (Lisboa)"
        ));
        assert!(matches!(
            parse("station rm \"NTS 4 To The Floor\""),
            MpdCommand::Station(StationCmd::Rm { name }) if name == "NTS 4 To The Floor"
        ));
        // ARITY and unknown keywords are LOUD: every shape of this verb WRITES to the
        // user's server, so a misparse must never reach a create/update/delete.
        assert!(matches!(parse("station"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("station add"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("station add http://example.org/s"), MpdCommand::Unsupported(_)));
        assert!(matches!(
            parse("station add http://example.org/s name extra"),
            MpdCommand::Unsupported(_)
        ));
        assert!(matches!(parse("station rm"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("station rm a b"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("station wat x y"), MpdCommand::Unsupported(_)));
    }

    #[test]
    fn parses_core_commands() {
        assert!(matches!(parse("status"), MpdCommand::Status));
        assert!(matches!(parse("ping"), MpdCommand::Ping));
        assert!(matches!(parse("clearerror"), MpdCommand::ClearError));
        assert!(matches!(parse("play 3"), MpdCommand::Play(Some(3))));
        assert!(matches!(parse("play"), MpdCommand::Play(None)));
        assert!(matches!(parse("setvol 42"), MpdCommand::SetVol(42)));
        assert!(matches!(parse("pause 1"), MpdCommand::Pause(Some(true))));
        assert!(matches!(parse("playid 7"), MpdCommand::PlayId(Some(7))));
    }

    #[test]
    fn parses_lsinfo_and_add() {
        match parse(r#"lsinfo "artist/ar-9""#) {
            MpdCommand::LsInfo(Some(p)) => assert_eq!(p, "artist/ar-9"),
            other => panic!("got {other:?}"),
        }
        match parse("addid song/so-1") {
            MpdCommand::AddId(uri, None) => assert_eq!(uri, "song/so-1"),
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn parses_identify_verb() {
        // The `identify` custom verb (task f7vnd3i) parses to its own command, never
        // Unsupported, so dispatch cannot forget the on-demand recognition path.
        assert!(matches!(parse("identify"), MpdCommand::Identify));
        assert!(matches!(parse("features"), MpdCommand::Features));
        assert!(matches!(parse("egress"), MpdCommand::Egress));
    }

    #[test]
    fn parses_the_mark_verb_and_its_two_explicit_resolutions() {
        use crate::heard::MarkTarget;
        assert!(matches!(parse("mark"), MpdCommand::Mark(MarkTarget::Auto)));
        assert!(matches!(parse("mark this"), MpdCommand::Mark(MarkTarget::This)));
        assert!(matches!(parse("mark current"), MpdCommand::Mark(MarkTarget::This)));
        assert!(matches!(parse("mark previous"), MpdCommand::Mark(MarkTarget::Previous)));
        assert!(matches!(parse("mark prev"), MpdCommand::Mark(MarkTarget::Previous)));
        assert!(matches!(parse("mark last"), MpdCommand::Mark(MarkTarget::Previous)));
        // A wrong subject on THIS verb means a wrong row and possibly a wrong star, so
        // anything unrecognized is a loud no-op ACK rather than a silent Auto.
        assert!(matches!(parse("mark next"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("mark this one"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("mark previous please"), MpdCommand::Unsupported(_)));
    }

    #[test]
    fn parses_the_arc_verb() {
        use crate::arc::ArcCmd;
        assert!(matches!(parse("arc"), MpdCommand::Arc(ArcCmd::Recent(5))));
        assert!(matches!(parse("arc limit 9"), MpdCommand::Arc(ArcCmd::Recent(9))));
        assert!(matches!(parse("arc saved"), MpdCommand::Arc(ArcCmd::Saved)));
        assert!(matches!(parse("arc all"), MpdCommand::Arc(ArcCmd::All)));
        match parse("arc save 2 \"Warm Room\"") {
            MpdCommand::Arc(ArcCmd::Save { n: 2, name }) => assert_eq!(name, "Warm Room"),
            other => panic!("{other:?}"),
        }
        match parse("arc play Warm Room") {
            MpdCommand::Arc(ArcCmd::Play(name)) => assert_eq!(name, "Warm Room"),
            other => panic!("{other:?}"),
        }
        match parse("arc forget \"Warm Room\"") {
            MpdCommand::Arc(ArcCmd::Forget(name)) => assert_eq!(name, "Warm Room"),
            other => panic!("{other:?}"),
        }
        for bad in ["arc limit 0", "arc save x name", "arc save 1", "arc play", "arc forget", "arc nope"] {
            assert!(matches!(parse(bad), MpdCommand::Unsupported(_)), "{bad}");
        }
    }

    #[test]
    fn parses_the_store_verb_and_its_three_nudges() {
        // The bare form is the one a client needs, and both spellings of "just tell
        // me" mean the same thing - a read-back must never be a typo away from a
        // state change.
        for (line, want) in [
            ("store", StoreCmd::Show),
            ("store status", StoreCmd::Show),
            ("store show", StoreCmd::Show),
            ("store pause", StoreCmd::Pause),
            ("store resume", StoreCmd::Resume),
            ("store now", StoreCmd::Now),
            // The whole ranked order - a read-only VIEW beside the three nudges.
            ("store frontier", StoreCmd::Frontier),
            // Case-insensitive like every other subcommand word here.
            ("store PAUSE", StoreCmd::Pause),
            ("store FRONTIER", StoreCmd::Frontier),
            // What plays offline, by album - a read-only view.
            ("store albums", StoreCmd::Albums),
        ] {
            assert!(
                matches!(parse(line), MpdCommand::Store(got) if got == want),
                "`{line}` must parse as {want:?}"
            );
        }
        // Anything else ACKs rather than silently reporting: a mistyped nudge that
        // quietly degraded to a read-back would leave the mirror running while the
        // user believed it was paused.
        assert!(matches!(parse("store stop"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("store pause now"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("store now please"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("store status extra"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("store frontier extra"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("store frontiers"), MpdCommand::Unsupported(_)));
    }

    #[test]
    fn parses_the_heard_verb_and_its_views() {
        use crate::heard::{HeardView, HEARD_DEFAULT_LIMIT};
        match parse("heard") {
            MpdCommand::Heard(q) => {
                assert_eq!(q.view, HeardView::Recent);
                assert_eq!(q.limit, HEARD_DEFAULT_LIMIT);
            }
            other => panic!("expected Heard, got {other:?}"),
        }
        assert!(matches!(parse("heard all"), MpdCommand::Heard(q) if q.view == HeardView::All));
        assert!(matches!(parse("heard marks"), MpdCommand::Heard(q) if q.view == HeardView::Marks));
        assert!(matches!(parse("heard limit 5"), MpdCommand::Heard(q) if q.limit == 5));
        // The two TAPE tokens ride the SAME verb, so MpdCommand gains no variant and the
        // advertised MPD version cannot drift.
        use crate::heard::HeardAction;
        assert!(matches!(
            parse("heard keep 3"),
            MpdCommand::Heard(q) if q.action == HeardAction::Keep { n: 3, on: true }
        ));
        assert!(matches!(
            parse("heard drop 3"),
            MpdCommand::Heard(q) if q.action == HeardAction::Keep { n: 3, on: false }
        ));
        // A bare read-back never carries an action.
        assert!(matches!(parse("heard"), MpdCommand::Heard(q) if q.action == HeardAction::Render));
        // A zero index, a non-number and a missing index all ACK loud rather than pinning
        // something arbitrary.
        assert!(matches!(parse("heard keep 0"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("heard keep x"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("heard keep"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("heard keep 1 2"), MpdCommand::Unsupported(_)));
        // A zero, a non-number, an unknown keyword and a stray argument all ACK loud.
        assert!(matches!(parse("heard limit 0"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("heard limit x"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("heard limit"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("heard everything"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("heard all now"), MpdCommand::Unsupported(_)));
    }

    #[test]
    fn unknown_command_is_unsupported_not_panic() {
        assert!(matches!(parse("frobnicate x y"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse(""), MpdCommand::Unsupported(_)));
    }

    #[test]
    fn nl_keywords_only_on_an_id_shaped_argument() {
        // `nl go <id>` and its one-release alias `nl confirm <id>`.
        match parse("nl go nl-1a2b3c") {
            MpdCommand::Nl(NlCmd::Go { id, who, alias }) => {
                assert_eq!((id.as_str(), alias), ("nl-1a2b3c", false));
                assert_eq!(who, crate::announce::Caller::default(), "unstamped until the serve loop");
            }
            other => panic!("got {other:?}"),
        }
        assert!(matches!(parse("nl confirm nl-1a2b3c"), MpdCommand::Nl(NlCmd::Go { alias: true, .. })));
        match parse("nl cancel nl-deadbeef") {
            MpdCommand::Nl(NlCmd::Cancel { id, .. }) => assert_eq!(id.as_deref(), Some("nl-deadbeef")),
            other => panic!("got {other:?}"),
        }
        assert!(matches!(parse("nl cancel"), MpdCommand::Nl(NlCmd::Cancel { id: None, .. })));
        assert!(matches!(parse("nl status"), MpdCommand::Nl(NlCmd::Status { id: None })));
        assert!(matches!(parse("nl status nl-ab"), MpdCommand::Nl(NlCmd::Status { id: Some(_) })));
        assert!(matches!(parse("nl later nl-ab 30"), MpdCommand::Nl(NlCmd::Later { secs: 30, .. })));
        // "later" with a non-number, or "go" with free text, is a translate.
        assert!(matches!(parse("nl later nl-ab soon"), MpdCommand::Nl(NlCmd::Translate { .. })));
        assert!(matches!(parse("nl go dancing"), MpdCommand::Nl(NlCmd::Translate { .. })));
        assert!(matches!(parse("hypodj_client dj-gui"), MpdCommand::ClientKind(k) if k == "dj-gui"));
        // "nl confirm <freetext>" is a TRANSLATE, not a confirm - the whole line
        // (including "confirm") is the request text.
        match parse("nl confirm the good vibes only") {
            MpdCommand::Nl(NlCmd::Translate { req, .. }) => {
                assert_eq!(req, "confirm the good vibes only");
            }
            other => panic!("expected a translate, got {other:?}"),
        }
        // A single NON-token arg after confirm is also a translate (not a confirm),
        // since it is not token-shaped.
        match parse("nl confirm please") {
            MpdCommand::Nl(NlCmd::Translate { req, .. }) => assert_eq!(req, "confirm please"),
            other => panic!("expected a translate, got {other:?}"),
        }
        // "nl cancel that one" is likewise a translate.
        match parse("nl cancel that one") {
            MpdCommand::Nl(NlCmd::Translate { req, .. }) => assert_eq!(req, "cancel that one"),
            other => panic!("expected a translate, got {other:?}"),
        }
    }

    #[test]
    fn stamp_caller_sets_the_connection_key_and_kind() {
        let who = crate::announce::Caller { owner: 0xDEAD, kind: crate::announce::ClientKind::DjGui };
        let mut cmd = parse("nl go nl-abc");
        stamp_caller(&mut cmd, who);
        assert!(matches!(cmd, MpdCommand::Nl(NlCmd::Go { who: w, .. }) if w == who));
        let mut cmd = parse("plan announce trigger immediate action pause origin mcp:s");
        stamp_caller(&mut cmd, who);
        assert!(matches!(cmd, MpdCommand::Plan(PlanCmd::Announce { who: w, .. }) if w == who));
        // A non-nl command is untouched.
        let mut other = parse("status");
        stamp_caller(&mut other, who);
        assert!(matches!(other, MpdCommand::Status));
    }

    #[test]
    fn a_connection_declares_its_kind_once() {
        let mut c = crate::announce::Caller::default();
        let mut d = false;
        assert!(matches!(declare_kind(&mut c, &mut d, "djq"), MpdResponse::Pairs(_)));
        assert_eq!(c.kind, crate::announce::ClientKind::Djq);
        assert!(matches!(declare_kind(&mut c, &mut d, "djq"), MpdResponse::Pairs(_)), "the same kind again is fine");
        assert!(matches!(declare_kind(&mut c, &mut d, "dj-gui"), MpdResponse::Ack { .. }), "no switching");
        assert!(matches!(declare_kind(&mut c, &mut d, "root"), MpdResponse::Ack { .. }));
        assert_eq!(c.kind, crate::announce::ClientKind::Djq);
    }

    #[test]
    fn search_filter_keeps_tag_value_pairs() {
        // `search Title foo Artist bar` -> [(title,foo),(artist,bar)] so dispatch
        // can post-filter search3 with MPD-tag precision.
        match parse("search Title foo Artist bar") {
            MpdCommand::Search(pairs) => {
                assert_eq!(
                    pairs,
                    vec![
                        ("title".to_string(), "foo".to_string()),
                        ("artist".to_string(), "bar".to_string()),
                    ]
                );
            }
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn bare_search_value_files_under_any() {
        match parse("search kalabrese") {
            MpdCommand::Search(pairs) => {
                assert_eq!(pairs, vec![("any".to_string(), "kalabrese".to_string())]);
            }
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn findadd_searchadd_keep_tag_value_pairs() {
        match parse("findadd Artist bar Album baz") {
            MpdCommand::FindAdd(pairs) => assert_eq!(
                pairs,
                vec![
                    ("artist".to_string(), "bar".to_string()),
                    ("album".to_string(), "baz".to_string()),
                ]
            ),
            other => panic!("got {other:?}"),
        }
        match parse("searchadd kalabrese") {
            MpdCommand::SearchAdd(pairs) => {
                assert_eq!(pairs, vec![("any".to_string(), "kalabrese".to_string())]);
            }
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn count_keeps_tag_value_pairs() {
        // `count Artist bar Album baz` -> the same filter pairs as find, so
        // dispatch can post-filter search3 and tally the matches.
        match parse("count Artist bar Album baz") {
            MpdCommand::Count(pairs) => assert_eq!(
                pairs,
                vec![
                    ("artist".to_string(), "bar".to_string()),
                    ("album".to_string(), "baz".to_string()),
                ]
            ),
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn seekcur_sign_marks_relative() {
        // A bare number is absolute; a leading +/- is a RELATIVE seek that keeps
        // its sign so the handler can offset from the live position.
        match parse("seekcur 30") {
            MpdCommand::SeekCur { secs, relative } => {
                assert_eq!(secs, 30.0);
                assert!(!relative);
            }
            other => panic!("got {other:?}"),
        }
        match parse("seekcur +10") {
            MpdCommand::SeekCur { secs, relative } => {
                assert_eq!(secs, 10.0);
                assert!(relative);
            }
            other => panic!("got {other:?}"),
        }
        match parse("seekcur -10") {
            MpdCommand::SeekCur { secs, relative } => {
                assert_eq!(secs, -10.0);
                assert!(relative);
            }
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn parses_knob_up_down() {
        assert!(matches!(parse("knob up"), MpdCommand::Knob(KnobDir::Up)));
        assert!(matches!(parse("knob down"), MpdCommand::Knob(KnobDir::Down)));
        // A missing or unknown direction fails loud (ACK), never a silent wrong turn.
        assert!(matches!(parse("knob"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("knob sideways"), MpdCommand::Unsupported(_)));
    }

    #[test]
    fn count_drops_trailing_group_clause() {
        // `count Artist bar group album` -> the `group album` clause is dropped
        // (we tally overall, not per-group), leaving just the filter.
        match parse("count Artist bar group album") {
            MpdCommand::Count(pairs) => {
                assert_eq!(pairs, vec![("artist".to_string(), "bar".to_string())]);
            }
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn count_keeps_group_valued_filter() {
        // A filter VALUE that is literally "group" (odd slot) must be preserved,
        // not mistaken for the grouping clause.
        match parse("count Artist group") {
            MpdCommand::Count(pairs) => {
                assert_eq!(pairs, vec![("artist".to_string(), "group".to_string())]);
            }
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn count_parses_expression_form() {
        // count shares the list filter parser, so the modern `(tag == "value")`
        // expression works (previously swallowed as a bare `any` value).
        match parse(r#"count "(Artist == \"Tosca\")""#) {
            MpdCommand::Count(pairs) => {
                assert_eq!(pairs, vec![("artist".to_string(), "Tosca".to_string())]);
            }
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn count_strips_group_after_a_bare_value() {
        // A bare (any) value before `group <tag>` used to desync the even-index
        // strip and leak the clause. `group` followed by a known tag is the
        // clause start regardless of position.
        match parse("count foo group album") {
            MpdCommand::Count(pairs) => {
                assert_eq!(pairs, vec![("any".to_string(), "foo".to_string())]);
            }
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn list_parses_tag_only() {
        match parse("list album") {
            MpdCommand::List { tag, filter } => {
                assert_eq!(tag, "album");
                assert!(filter.is_empty());
            }
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn list_parses_positional_filter() {
        match parse(r#"list album artist "Tosca""#) {
            MpdCommand::List { tag, filter } => {
                assert_eq!(tag, "album");
                assert_eq!(filter, vec![("artist".to_string(), "Tosca".to_string())]);
            }
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn list_strips_group_suffix() {
        // `list album group albumartist` -> the `group` clause must be dropped,
        // leaving an EMPTY filter (a whole-library album listing), not a bogus
        // (any, group)/(any, albumartist) filter that would return empty.
        match parse("list album group albumartist") {
            MpdCommand::List { tag, filter } => {
                assert_eq!(tag, "album");
                assert!(filter.is_empty(), "group clause must be stripped, got {filter:?}");
            }
            other => panic!("got {other:?}"),
        }
        // A real filter followed by a group clause keeps only the filter.
        match parse(r#"list album artist "X" group albumartist"#) {
            MpdCommand::List { tag, filter } => {
                assert_eq!(tag, "album");
                assert_eq!(filter, vec![("artist".to_string(), "X".to_string())]);
            }
            other => panic!("got {other:?}"),
        }
        // A filter VALUE literally equal to "group" must be KEPT, not treated as
        // the start of a grouping clause (group only cuts at a tag slot).
        match parse("list album artist group") {
            MpdCommand::List { tag, filter } => {
                assert_eq!(tag, "album");
                assert_eq!(filter, vec![("artist".to_string(), "group".to_string())]);
            }
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn list_bare_positional_album_files_under_any() {
        // Classic 2-arg `list album <ARTIST>` files the bare value under `any`;
        // the handler then treats an `any` value as an artist name.
        match parse("list album Tosca") {
            MpdCommand::List { tag, filter } => {
                assert_eq!(tag, "album");
                assert_eq!(filter, vec![("any".to_string(), "Tosca".to_string())]);
            }
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn list_parses_expression_filter() {
        match parse(r#"list album "(artist == \"Tosca\")""#) {
            MpdCommand::List { tag, filter } => {
                assert_eq!(tag, "album");
                assert_eq!(filter, vec![("artist".to_string(), "Tosca".to_string())]);
            }
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn parses_binarylimit_and_playlistadd() {
        assert!(matches!(parse("binarylimit 4096"), MpdCommand::BinaryLimit(4096)));
        match parse("playlistadd Starred song/so-1") {
            MpdCommand::PlaylistAdd(name, uri) => {
                assert_eq!(name, "Starred");
                assert_eq!(uri, "song/so-1");
            }
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn parses_save_and_rejects_empty_name() {
        // `save <name>` parses to Save; a quoted multi-word name is preserved.
        match parse("save \"Warm Room\"") {
            MpdCommand::Save(name) => assert_eq!(name, "Warm Room"),
            other => panic!("got {other:?}"),
        }
        match parse("save Set1") {
            MpdCommand::Save(name) => assert_eq!(name, "Set1"),
            other => panic!("got {other:?}"),
        }
        // A bare `save` with no name must NOT silently save an empty playlist.
        assert!(matches!(parse("save"), MpdCommand::Unsupported(_)));
    }

    // Regression (adversarial review B): `playlistdelete` is a Navidrome write
    // (for Starred, an unstar). A missing, non-integer or negative position must
    // ACK and change nothing - never fall back to deleting song 0 - and a bare
    // `playlistclear` must not address an empty-named playlist.
    #[test]
    fn playlist_writes_reject_bad_arguments() {
        assert!(matches!(parse("playlistdelete Mix 3"), MpdCommand::PlaylistDelete(n, 3) if n == "Mix"));
        assert!(matches!(parse("playlistdelete Starred song/s1"), MpdCommand::StarredDeleteUri(u) if u == "song/s1"));
        assert!(matches!(parse("playlistdelete Mix song/s1"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("playlistdelete Starred album/a1"), MpdCommand::Unsupported(_)));
        for bad in ["playlistdelete Mix", "playlistdelete Mix abc", "playlistdelete Mix -1", "playlistdelete Mix +1", "playlistdelete", "playlistdelete \"\" 0"] {
            assert!(matches!(parse(bad), MpdCommand::Unsupported(_)), "{bad} must ACK");
        }
        assert!(matches!(parse("playlistclear Mix"), MpdCommand::PlaylistClear(n) if n == "Mix"));
        assert!(matches!(parse("playlistclear"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("playlistclear \"\""), MpdCommand::Unsupported(_)));
    }

    #[test]
    fn parses_sticker_rating_verbs() {
        match parse("sticker set song song/so-1 rating 4") {
            MpdCommand::Sticker(StickerCmd::Set { uri, value }) => {
                assert_eq!(uri, "song/so-1");
                assert_eq!(value, 4);
            }
            other => panic!("got {other:?}"),
        }
        match parse("sticker get song song/so-1 rating") {
            MpdCommand::Sticker(StickerCmd::Get { uri }) => assert_eq!(uri, "song/so-1"),
            other => panic!("got {other:?}"),
        }
        match parse("sticker delete song song/so-1 rating") {
            MpdCommand::Sticker(StickerCmd::Delete { uri }) => assert_eq!(uri, "song/so-1"),
            other => panic!("got {other:?}"),
        }
        match parse("sticker list song song/so-1") {
            MpdCommand::Sticker(StickerCmd::List { uri }) => assert_eq!(uri, "song/so-1"),
            other => panic!("got {other:?}"),
        }
        // value clamps to 5; a non-song type or non-rating name is Unsupported.
        assert!(matches!(
            parse("sticker set song song/so-1 rating 9"),
            MpdCommand::Sticker(StickerCmd::Set { value: 5, .. })
        ));
        assert!(matches!(
            parse("sticker set song song/so-1 mood happy"),
            MpdCommand::Sticker(StickerCmd::Unsupported)
        ));
        assert!(matches!(
            parse("sticker get playlist foo rating"),
            MpdCommand::Sticker(StickerCmd::Unsupported)
        ));
    }

    #[test]
    fn parses_fade_commands() {
        // fade out / in with no secs -> dur None (handler substitutes the config
        // default; the parser stays config-free).
        match parse("fade out") {
            MpdCommand::Fade(FadeArgs { kind: FadeKind::Out, dur }) => assert_eq!(dur, None),
            other => panic!("got {other:?}"),
        }
        match parse("fade in") {
            MpdCommand::Fade(FadeArgs { kind: FadeKind::In, dur }) => assert_eq!(dur, None),
            other => panic!("got {other:?}"),
        }
        // Bare and s-suffixed secs both parse to the RAW (unclamped) duration.
        match parse("fade out 30") {
            MpdCommand::Fade(FadeArgs { kind: FadeKind::Out, dur }) => {
                assert_eq!(dur, Some(Duration::from_secs(30)));
            }
            other => panic!("got {other:?}"),
        }
        match parse("fade out 30s") {
            MpdCommand::Fade(FadeArgs { kind: FadeKind::Out, dur }) => {
                assert_eq!(dur, Some(Duration::from_secs(30)));
            }
            other => panic!("got {other:?}"),
        }
        match parse("fade in 300") {
            MpdCommand::Fade(FadeArgs { kind: FadeKind::In, dur }) => {
                assert_eq!(dur, Some(Duration::from_secs(300)));
            }
            other => panic!("got {other:?}"),
        }
        // fade to <vol> <secs>.
        match parse("fade to 40 20") {
            MpdCommand::Fade(FadeArgs { kind: FadeKind::To(40), dur }) => {
                assert_eq!(dur, Some(Duration::from_secs(20)));
            }
            other => panic!("got {other:?}"),
        }
        // fade to floor [secs] -> the wind-down-to-floor kind.
        match parse("fade to floor") {
            MpdCommand::Fade(FadeArgs { kind: FadeKind::ToFloor, dur }) => assert_eq!(dur, None),
            other => panic!("got {other:?}"),
        }
        match parse("fade to floor 45") {
            MpdCommand::Fade(FadeArgs { kind: FadeKind::ToFloor, dur }) => {
                assert_eq!(dur, Some(Duration::from_secs(45)));
            }
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn fade_raw_dur_unclamped_and_rejects() {
        // A runaway duration is NOT clamped here (the handler clamps it against
        // config); the parser passes it through raw.
        match parse("fade to 50 999999") {
            MpdCommand::Fade(FadeArgs { kind: FadeKind::To(50), dur }) => {
                assert_eq!(dur, Some(Duration::from_secs(999999)));
            }
            other => panic!("got {other:?}"),
        }
        // vol clamps to 100 (a pure numeric bound, not a config knob).
        assert!(matches!(
            parse("fade to 250 10"),
            MpdCommand::Fade(FadeArgs { kind: FadeKind::To(100), .. })
        ));
        // A zero duration parses raw (Some(0)); the handler lifts it to one slewed
        // step - the parser does not.
        match parse("fade out 0") {
            MpdCommand::Fade(FadeArgs { dur, .. }) => assert_eq!(dur, Some(Duration::ZERO)),
            other => panic!("got {other:?}"),
        }
        // NaN / inf / negative secs are rejected.
        assert!(matches!(parse("fade out nan"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("fade out inf"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("fade out -5"), MpdCommand::Unsupported(_)));
        // A finite-but-huge duration overflows Duration; it must be REJECTED at
        // parse (via try_from_secs_f64), never panic the connection task.
        assert!(matches!(parse("fade out 1e20"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("fade to 40 1e30"), MpdCommand::Unsupported(_)));
        // A bad subcommand / missing vol is unsupported.
        assert!(matches!(parse("fade sideways"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("fade to"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("fade"), MpdCommand::Unsupported(_)));
    }

    #[test]
    fn parses_plan_worked_example() {
        // The corpus example: "plan add trigger track 3 base current action fade
        // out 30s" -> a QueuePosition(3, CurrentIsOne) + Fade(Out, 30s), once off.
        match parse("plan add trigger track 3 base current action fade out 30s") {
            MpdCommand::Plan(PlanCmd::Add(raw)) => {
                assert!(matches!(
                    raw.trigger,
                    RawTrigger::QueuePosition { n: 3, base: PosBase::CurrentIsOne }
                ));
                match raw.action {
                    Action::Fade(FadeIntentIr::Out { secs }) => assert_eq!(secs, 30.0),
                    other => panic!("got {other:?}"),
                }
            }
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn parses_sleep_winddown_wake_verbs() {
        // sleep: status / cancel / durations with m/h suffixes.
        assert!(matches!(parse("voice stop"), MpdCommand::Voice(VoiceCmd::Stop)));
        let say = |l: &str| match parse(l) {
            MpdCommand::Voice(c) => c,
            other => panic!("{l}: {other:?}"),
        };
        assert_eq!(say("voice say /tmp/a.wav"), VoiceCmd::Say { path: "/tmp/a.wav".into(), origin: None, text: None });
        assert_eq!(
            say("voice say \"/tmp/a b.wav\" text \"good evening\" origin mcp:s1"),
            VoiceCmd::Say { path: "/tmp/a b.wav".into(), origin: Some("mcp:s1".into()), text: Some("good evening".into()) }
        );
        assert_eq!(
            say("voice say text \"That was it.\" lang pt voice porto-u origin djc"),
            VoiceCmd::SayText {
                text: "That was it.".into(),
                lang: Some("pt".into()),
                voice: Some("porto-u".into()),
                origin: Some("djc".into())
            }
        );
        assert_eq!(
            say("voice say text hello"),
            VoiceCmd::SayText { text: "hello".into(), lang: None, voice: None, origin: None }
        );
        for bad in ["voice say text", "voice say text \"\"", "voice say text hi lang", "voice say text hi mood x", "voice say text hi lang en lang pt"] {
            assert!(matches!(parse(bad), MpdCommand::Unsupported(_)), "{bad}");
        }
        for bad in ["voice", "voice say", "voice stop now", "voice say /a.wav text", "voice say /a.wav mood x", "voice say /a.wav text a text b"] {
            assert!(matches!(parse(bad), MpdCommand::Unsupported(_)), "{bad}");
        }
        assert!(matches!(parse("sleep"), MpdCommand::Sleep(SleepCmd::Status)));
        assert!(matches!(parse("sleep off"), MpdCommand::Sleep(SleepCmd::Cancel)));
        assert!(matches!(parse("sleep cancel"), MpdCommand::Sleep(SleepCmd::Cancel)));
        assert!(matches!(
            parse("sleep 30m"),
            MpdCommand::Sleep(SleepCmd::Set(d)) if d == Duration::from_secs(1800)
        ));
        assert!(matches!(
            parse("sleep 1h"),
            MpdCommand::Sleep(SleepCmd::Set(d)) if d == Duration::from_secs(3600)
        ));
        assert!(matches!(parse("sleep banana"), MpdCommand::Unsupported(_)));

        // winddown: immediate (no dur) / scheduled / cancel.
        assert!(matches!(parse("winddown"), MpdCommand::Winddown(WinddownCmd::Set(None))));
        assert!(matches!(
            parse("winddown 20m"),
            MpdCommand::Winddown(WinddownCmd::Set(Some(d))) if d == Duration::from_secs(1200)
        ));
        assert!(matches!(parse("winddown cancel"), MpdCommand::Winddown(WinddownCmd::Cancel)));

        // wake: status / cancel / at <time> [with] / in <dur> [with].
        assert!(matches!(parse("wake"), MpdCommand::Wake(WakeCmd::Status)));
        assert!(matches!(parse("wake list"), MpdCommand::Wake(WakeCmd::Status)));
        assert!(matches!(parse("wake cancel"), MpdCommand::Wake(WakeCmd::Cancel)));
        match parse("wake at 7 with jazz") {
            MpdCommand::Wake(WakeCmd::Set { when, selector, .. }) => {
                assert_eq!(when, WakeWhen::At { h: 7, m: 0 });
                assert_eq!(selector.as_deref(), Some("jazz"));
            }
            other => panic!("got {other:?}"),
        }
        match parse("wake at 7:30pm") {
            MpdCommand::Wake(WakeCmd::Set { when, selector, .. }) => {
                assert_eq!(when, WakeWhen::At { h: 19, m: 30 });
                assert!(selector.is_none());
            }
            other => panic!("got {other:?}"),
        }
        match parse("wake in 2h with deep house") {
            MpdCommand::Wake(WakeCmd::Set { when, selector, .. }) => {
                assert_eq!(when, WakeWhen::In(Duration::from_secs(7200)));
                assert_eq!(selector.as_deref(), Some("deep house"));
            }
            other => panic!("got {other:?}"),
        }
        match parse("wake daily 7:15 on weekdays with jazz") {
            MpdCommand::Wake(WakeCmd::Set { when, selector, .. }) => {
                assert_eq!(when, WakeWhen::Daily { h: 7, m: 15, days: crate::plan::DaySet::WEEKDAYS });
                assert_eq!(selector.as_deref(), Some("jazz"));
            }
            other => panic!("got {other:?}"),
        }
        match parse("wake daily 7am") {
            MpdCommand::Wake(WakeCmd::Set { when, selector, .. }) => {
                assert_eq!(when, WakeWhen::Daily { h: 7, m: 0, days: crate::plan::DaySet::EVERY });
                assert!(selector.is_none());
            }
            other => panic!("got {other:?}"),
        }
        assert!(matches!(parse("wake daily 7 on funday"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("wake at bogus"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("wake in nope"), MpdCommand::Unsupported(_)));
    }

    #[test]
    fn parses_plan_list_cancel_and_once() {
        assert!(matches!(parse("plan list"), MpdCommand::Plan(PlanCmd::List)));
        match parse("plan cancel 7") {
            MpdCommand::Plan(PlanCmd::Cancel(PlanId(7))) => {}
            other => panic!("got {other:?}"),
        }
        // `once` at the tail marks the plan once:true.
        match parse("plan add trigger after action stop once") {
            MpdCommand::Plan(PlanCmd::Add(raw)) => {
                assert!(raw.once);
                assert!(matches!(raw.trigger, RawTrigger::TrackAfterCurrent));
                assert!(matches!(raw.action, Action::Stop));
            }
            other => panic!("got {other:?}"),
        }
        // A malformed plan is a fail-loud Unsupported, never a panic.
        assert!(matches!(parse("plan add trigger track"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("plan frobnicate"), MpdCommand::Unsupported(_)));
    }

    // The retraction verbs. `undo`'s argument is carried RAW so the handler can ACK
    // a non-numeric id: silently degrading it to "the top" would retract something
    // the caller did not name, which is the one thing a retraction verb must never
    // do. A quoted or spaced id is still just one token.
    #[test]
    fn parses_journal_and_undo() {
        assert!(matches!(parse("journal"), MpdCommand::Journal));
        assert!(matches!(parse("undo"), MpdCommand::Undo(None)));
        assert!(matches!(parse("why"), MpdCommand::Why(None)));
        // A claimed ask rides as the exact trailing `asked <text> via <who>`.
        match parse("plan add trigger immediate action enqueue query \"calm piano\" 3 origin cli:claude-code asked \"play something calm, no vocals\" via cli:claude-code") {
            MpdCommand::Plan(PlanCmd::AddAsked { raw, asked, via }) => {
                assert_eq!(asked, "play something calm, no vocals");
                assert_eq!(via, "cli:claude-code");
                assert_eq!(raw.origin, "cli:claude-code");
            }
            other => panic!("expected a claimed-ask plan, got {other:?}"),
        }
        // Without the tail it is an ordinary plan, and a query that merely CONTAINS
        // the word is not a claim.
        assert!(matches!(
            parse("plan add trigger immediate action enqueue query asked 3"),
            MpdCommand::Plan(PlanCmd::Add(_))
        ));
        match parse("why 12") {
            MpdCommand::Why(Some(s)) => assert_eq!(s, "12"),
            other => panic!("expected why 12, got {other:?}"),
        }
        match parse("why \"7\"") {
            MpdCommand::Why(Some(s)) => assert_eq!(s, "7", "a quoted id is unquoted like any arg"),
            other => panic!("expected why 7, got {other:?}"),
        }
        match parse("why soon") {
            MpdCommand::Why(Some(s)) => assert_eq!(s, "soon", "carried raw so the handler can ACK it"),
            other => panic!("expected raw why arg, got {other:?}"),
        }
        match parse("undo 7") {
            MpdCommand::Undo(Some(s)) => assert_eq!(s, "7"),
            other => panic!("got {other:?}"),
        }
        match parse("undo not-a-number") {
            MpdCommand::Undo(Some(s)) => assert_eq!(s, "not-a-number"),
            other => panic!("got {other:?}"),
        }
    }

    // `id <qid>` parses to the stable-id selector: the only queue target that
    // still names the row a caller read earlier, after a front trim shifted every
    // position. A missing or non-numeric id is a fail-loud Unsupported.
    #[test]
    fn parses_qid_queue_selector() {
        match parse("plan add trigger immediate action remove id 88") {
            MpdCommand::Plan(PlanCmd::Add(raw)) => {
                assert!(matches!(raw.action, Action::Remove { sel: QueueSelector::Qid(88) }));
            }
            other => panic!("got {other:?}"),
        }
        match parse("plan add trigger immediate action play id 4294967296") {
            MpdCommand::Plan(PlanCmd::Add(raw)) => {
                assert!(matches!(raw.action, Action::Play { sel: QueueSelector::Qid(4294967296) }));
            }
            other => panic!("got {other:?}"),
        }
        assert!(matches!(
            parse("plan add trigger immediate action remove id"),
            MpdCommand::Unsupported(_)
        ));
        assert!(matches!(
            parse("plan add trigger immediate action remove id -1"),
            MpdCommand::Unsupported(_)
        ));
        assert!(matches!(
            parse("plan add trigger immediate action remove id nine"),
            MpdCommand::Unsupported(_)
        ));
    }

    #[test]
    fn parses_nl_commands() {
        // A quoted request is one translate argument.
        match parse(r#"nl "fade out in 20 minutes""#) {
            MpdCommand::Nl(NlCmd::Translate { req, .. }) => {
                assert_eq!(req, "fade out in 20 minutes")
            }
            other => panic!("got {other:?}"),
        }
        // An unquoted request joins the tokens.
        match parse("nl fade out") {
            MpdCommand::Nl(NlCmd::Translate { req, .. }) => assert_eq!(req, "fade out"),
            other => panic!("got {other:?}"),
        }
        // Only a token-SHAPED (`nl-<hex>`) argument is a confirm/cancel.
        assert!(matches!(parse("nl confirm nl-abc123"), MpdCommand::Nl(NlCmd::Go { id, .. }) if id == "nl-abc123"));
        assert!(matches!(parse("nl cancel nl-abc123"), MpdCommand::Nl(NlCmd::Cancel { id: Some(id), .. }) if id == "nl-abc123"));
        // A non-token argument after confirm/cancel is a translate, not a confirm.
        assert!(matches!(parse("nl confirm abc123"), MpdCommand::Nl(NlCmd::Translate { .. })));
        // Bare `nl` is a fail-loud Unsupported; `nl confirm` (no token) is a
        // translate of the literal word "confirm".
        assert!(matches!(parse("nl"), MpdCommand::Unsupported(_)));
        assert!(matches!(parse("nl confirm"), MpdCommand::Nl(NlCmd::Translate { .. })));
    }

    #[test]
    fn ack_serialization_shape() {
        let mut buf = Vec::new();
        let ok = write_response(
            &mut buf,
            &MpdResponse::Ack {
                code: 5,
                command: "frob".into(),
                message: "unknown command \"frob\"".into(),
            },
            false,
            0,
        );
        assert!(!ok);
        assert_eq!(
            String::from_utf8(buf).unwrap(),
            "ACK [5@0] {frob} unknown command \"frob\"\n"
        );
    }

    #[test]
    fn pairs_serialization_appends_no_ok_here() {
        let mut buf = Vec::new();
        let ok = write_response(
            &mut buf,
            &MpdResponse::pairs().pair("volume", "50").build(),
            false,
            0,
        );
        assert!(ok);
        assert_eq!(String::from_utf8(buf).unwrap(), "volume: 50\n");
    }
}

/// Known MPD filter tag names (lowercased). A token equal to one of these
/// begins a `TAG VALUE` pair; anything else is treated as a bare value under the
/// `any` tag.
const FILTER_TAGS: &[&str] = &[
    "any", "title", "artist", "album", "albumartist", "track", "genre", "date",
    "composer", "performer", "comment", "disc", "file", "base", "modified-since",
    "albumartistsort", "artistsort",
];

/// Parse a `find`/`search` filter arg list into `(tag, value)` pairs, preserving
/// the tag so dispatch can post-filter with MPD-tag precision (search3 itself is
/// full-text only). `search TITLE foo ARTIST bar` -> `[(title,foo),(artist,bar)]`.
/// A bare leading value (no tag) is filed under `any`.
fn parse_filter(args: &[String]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let lower = args[i].to_lowercase();
        if FILTER_TAGS.contains(&lower.as_str()) {
            let value = args.get(i + 1).cloned().unwrap_or_default();
            out.push((lower, value));
            i += 2;
        } else {
            // bare value -> `any`
            out.push(("any".to_string(), args[i].clone()));
            i += 1;
        }
    }
    out
}

/// Drop a trailing `group <tag>` clause from a `count` arg list, returning the
/// filter portion only. Same rule as `parse_list_filter`: `group` begins the
/// clause only when it lands on a tag slot (even index), so a filter VALUE that
/// is literally "group" (odd index) is preserved.
fn strip_group(args: &[String]) -> Vec<String> {
    // MPD grouping (`... group TAG [group TAG]...`) always TRAILS the filter and
    // each `group` is immediately followed by a tag name. Recognize the clause by
    // that shape - a `group` token followed by a known filter tag - rather than by
    // token parity, which desyncs whenever the filter contains a bare (tag-less)
    // `any` value. A filter VALUE literally "group" is not followed by a tag, so
    // it is kept.
    let cut = args.iter().enumerate().position(|(i, t)| {
        t.eq_ignore_ascii_case("group")
            && args
                .get(i + 1)
                .map(|n| FILTER_TAGS.contains(&n.to_lowercase().as_str()))
                .unwrap_or(false)
    });
    match cut {
        Some(pos) => args[..pos].to_vec(),
        None => args.to_vec(),
    }
}

/// Parse the filter remainder of a `list <tag> [filter]` request into
/// `(tag, value)` pairs. Two forms are supported:
///   - classic positional, `list album artist "Tosca"` -> the remainder is
///     `artist "Tosca"`, parsed like a find/search filter;
///   - modern expression, `list album "(artist == \"Tosca\")"` -> the remainder
///     is the single token `(artist == "Tosca")`, parsed here into
///     `[(artist, Tosca)]`.
/// An empty remainder yields no filter (the whole-library listing).
///
/// MPD's `group <tag>` suffix (e.g. `list album group albumartist`) is stripped
/// before filter parsing: the grouping clause always trails the real filter, so
/// everything from `group` onward is dropped rather than mis-parsed into a bogus
/// `(any, group)` / `(any, albumartist)` filter that would return empty.
fn parse_list_filter(rest: &[String]) -> Vec<(String, String)> {
    // Drop a trailing `group <tag>` clause before parsing the filter (shared with
    // count via strip_group).
    let rest = strip_group(rest);
    // Modern single-arg expression form: `(tag == "value")`.
    if rest.len() == 1 && rest[0].contains("==") {
        if let Some(pair) = parse_filter_expression(&rest[0]) {
            return vec![pair];
        }
    }
    parse_filter(&rest)
}

/// Parse a single MPD filter expression `(tag == "value")` (also tolerating
/// missing outer parens / quotes) into one `(tag, value)` pair. Only the flat
/// `==` equality form is modeled; anything else yields `None`.
fn parse_filter_expression(expr: &str) -> Option<(String, String)> {
    let inner = expr.trim().trim_start_matches('(').trim_end_matches(')');
    let (tag, value) = inner.split_once("==")?;
    let tag = tag.trim().to_lowercase();
    let value = value.trim().trim_matches('"').to_string();
    if tag.is_empty() {
        return None;
    }
    Some((tag, value))
}

/// What a handler produces for one command.
///
/// Two shapes, because MPD has two: the normal `key: value` pairs terminated by
/// `OK`, and a BINARY response for `albumart`/`readpicture` which is framed as
/// `size: <total>\nbinary: <chunk_len>\n<raw bytes>\nOK\n`, chunked to the
/// negotiated `binarylimit`. Binary is not just another pair - it must be a
/// distinct variant so the codec knows to write raw bytes, not text.
#[derive(Debug)]
pub enum MpdResponse {
    /// Ordered `key: value` lines, serialized then terminated with `OK`.
    Pairs(Vec<(String, String)>),
    /// One chunk of a binary object. `total` is the full object size, `chunk`
    /// is this slice's bytes. The codec writes the `size:`/`binary:` header,
    /// the raw bytes, then `OK`. Repeated calls (with advancing offset in the
    /// command) stream the whole object under `binarylimit`.
    Binary {
        total: usize,
        chunk: Vec<u8>,
    },
    /// A protocol error: `ACK [code@list_idx] {command} message`.
    Ack {
        code: u32,
        command: String,
        message: String,
    },
}

impl MpdResponse {
    /// Convenience builder for a pairs response.
    pub fn pairs() -> PairsBuilder {
        PairsBuilder(Vec::new())
    }

    /// An empty successful response (just `OK`). This is the correct reply for
    /// e.g. an empty `listplaylists` - well-formed, so ncmpcpp does not hang.
    pub fn ok() -> Self {
        MpdResponse::Pairs(Vec::new())
    }
}

/// Small fluent builder so handlers read as `MpdResponse::pairs().pair(..).pair(..).build()`.
#[derive(Debug, Default)]
pub struct PairsBuilder(Vec<(String, String)>);

impl PairsBuilder {
    pub fn pair(mut self, k: &str, v: impl Into<String>) -> Self {
        self.0.push((k.to_string(), v.into()));
        self
    }
    pub fn build(self) -> MpdResponse {
        MpdResponse::Pairs(self.0)
    }
}

/// The trait the daemon implements to serve MPD.
///
/// Note the `&self`: MPD state (queue, current song, volume, idle subscriptions)
/// is SHARED across ALL client connections, not per-connection. So the handler
/// must be shared behind an `Arc` and mutate through interior mutability / an
/// actor, NOT `&mut self` (which would imply per-connection state and force
/// exclusive access the accept loop can't give). The concrete handler owns a
/// clone of the [`crate::player::PlayerHandle`] (player commands) and a
/// `SubsonicClient` (browse/search) - both are themselves `&self`-friendly, so
/// this composes cleanly.
pub trait MpdHandler: Send + Sync {
    fn handle(&self, cmd: MpdCommand) -> impl std::future::Future<Output = MpdResponse> + Send;

    /// Block until one of `subsystems` (empty = all) changes, returning the name
    /// of the changed subsystem, or `None` if it should return with no change.
    /// The serve loop separately races this against the client sending `noidle`
    /// or any other line, so a correct minimal implementation may simply await a
    /// real change event. Default: park forever (relies on the noidle race).
    fn idle(
        &self,
        subsystems: Vec<String>,
    ) -> impl std::future::Future<Output = Option<String>> + Send {
        async move {
            let _ = subsystems;
            std::future::pending::<()>().await;
            None
        }
    }
}

/// Entry point for the deferred server loop. Defined so `main` already
/// references the shape and so the bind address (never 6600 in dev) flows here.
pub struct MpdServer {
    pub bind: SocketAddr,
}

impl MpdServer {
    pub fn new(bind: SocketAddr) -> Self {
        Self { bind }
    }

    /// tokio `TcpListener` accept loop. Per connection: write the greeting, read
    /// lines, parse each via [`parse`], dispatch to `handler.handle`, serialize
    /// the [`MpdResponse`]. Supports `command_list_begin` /
    /// `command_list_ok_begin` / `command_list_end` batching and `idle`/`noidle`.
    ///
    /// The handler is `Arc`-shared across all accepted connections (shared MPD
    /// state), which is exactly why [`MpdHandler::handle`] takes `&self`. A bad
    /// command yields an `ACK`, never a panic or a dropped accept loop.
    pub async fn serve<H>(&self, handler: Arc<H>) -> anyhow::Result<()>
    where
        H: MpdHandler + 'static,
    {
        let listener = TcpListener::bind(self.bind).await?;
        tracing::info!(bind = %self.bind, "MPD server listening");
        loop {
            let (sock, peer) = match listener.accept().await {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!(error = %e, "accept failed");
                    // `EMFILE` is a persistent saturation state, not a transient:
                    // the listener stays readable, so a bare `continue` spins this
                    // loop at full speed and floods the log. Sleep before retrying.
                    tokio::time::sleep(crate::viz::ACCEPT_ERROR_BACKOFF).await;
                    continue;
                }
            };
            let handler = handler.clone();
            tokio::spawn(async move {
                if let Err(e) = serve_conn(sock, handler).await {
                    tracing::debug!(%peer, error = %e, "connection closed");
                }
            });
        }
    }
}

/// Serialize an [`MpdResponse`] for a single (non-list) command into the write
/// buffer, appending the terminating `OK\n` for success. For `Ack`, only the
/// ACK line is written (no `OK`).
/// One wire line can never become two: a CR or LF inside a key or value (a server
/// tag "Line1\nOK\nLine2") would forge an `OK` and desync every client, so this,
/// the single text write boundary, flattens them to a space.
fn one_line(s: &str) -> std::borrow::Cow<'_, str> {
    if s.contains(['\n', '\r']) {
        std::borrow::Cow::Owned(s.replace(['\n', '\r'], " "))
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

pub(crate) fn write_response(buf: &mut Vec<u8>, resp: &MpdResponse, list_ok: bool, idx: usize) -> bool {
    match resp {
        MpdResponse::Pairs(pairs) => {
            for (k, v) in pairs {
                buf.extend_from_slice(format!("{}: {}\n", one_line(k), one_line(v)).as_bytes());
            }
            if list_ok {
                buf.extend_from_slice(b"list_OK\n");
            }
            true
        }
        MpdResponse::Binary { total, chunk } => {
            buf.extend_from_slice(format!("size: {total}\n").as_bytes());
            buf.extend_from_slice(format!("binary: {}\n", chunk.len()).as_bytes());
            buf.extend_from_slice(chunk);
            buf.push(b'\n');
            if list_ok {
                buf.extend_from_slice(b"list_OK\n");
            }
            true
        }
        MpdResponse::Ack { code, command, message } => {
            buf.extend_from_slice(
                format!("ACK [{code}@{idx}] {{{}}} {}\n", one_line(command), one_line(message))
                    .as_bytes(),
            );
            false
        }
    }
}

/// Answer `hypodj_client <kind>` for one connection: a known kind is held for the
/// connection's life; the same kind again is a no-op; a different kind after a
/// declaration, or an unknown word, is refused and changes nothing.
fn declare_kind(caller: &mut crate::announce::Caller, declared: &mut bool, kind: &str) -> MpdResponse {
    let ack = |message: String| MpdResponse::Ack { code: 2, command: "hypodj_client".into(), message };
    let Some(k) = crate::announce::ClientKind::parse(kind) else {
        return ack(format!("unknown client kind {kind:?} (djc, dj-gui, djg, djq, dj-mcp, unknown)"));
    };
    if *declared && caller.kind != k {
        return ack(format!("this connection already declared {}", caller.kind.as_str()));
    }
    caller.kind = k;
    *declared = true;
    MpdResponse::ok()
}

/// Drive one client connection: greeting, then a request loop honoring command
/// lists and idle.
async fn serve_conn<H>(sock: tokio::net::TcpStream, handler: Arc<H>) -> anyhow::Result<()>
where
    H: MpdHandler + 'static,
{
    let (rd, wr) = sock.into_split();
    serve_stream(rd, wr, handler).await
}

/// The transport-agnostic body of [`serve_conn`]: one MPD session over any byte
/// stream pair, so the wire loop is testable over an in-memory duplex.
async fn serve_stream<R, W, H>(rd: R, mut wr: W, handler: Arc<H>) -> anyhow::Result<()>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
    H: MpdHandler + 'static,
{
    let mut reader = BufReader::new(rd);
    wr.write_all(format!("OK MPD {ADVERTISED_MPD_VERSION}\n").as_bytes())
        .await?;
    wr.flush().await?;

    // A per-connection, unguessable owner key: an `nl` pending translation is
    // confirmable ONLY from the connection that created it. Seeded from a fresh
    // process-random `RandomState` (OS entropy) mixed with a monotonic counter +
    // a wall instant, so it is neither sequential nor guessable across
    // connections.
    let owner_key: u64 = {
        use std::hash::BuildHasher;
        use std::sync::atomic::{AtomicU64, Ordering};
        static CONN_SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = CONN_SEQ.fetch_add(1, Ordering::Relaxed);
        std::collections::hash_map::RandomState::new()
            .hash_one((seq, std::time::SystemTime::now()))
    };

    // What this connection says it is (`hypodj_client <kind>`), held here for the
    // connection's life and stamped with the owner key onto every `nl` command.
    let mut caller = crate::announce::Caller { owner: owner_key, kind: crate::announce::ClientKind::Unknown };
    let mut declared = false;

    let mut line = String::new();
    // A line already read off the wire by the idle branch (a command sent while
    // idle) that must still be dispatched as a command in its own right.
    let mut carried: Option<String> = None;
    loop {
        line.clear();
        if let Some(l) = carried.take() {
            line = l;
        } else {
            let n = reader.read_line(&mut line).await?;
            if n == 0 {
                break; // client closed
            }
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);

        // MPD `close`: end the connection without a response.
        if trimmed.trim() == "close" {
            break;
        }

        // ── command list batching ─────────────────────────────────────────
        if trimmed == "command_list_begin" || trimmed == "command_list_ok_begin" {
            let list_ok = trimmed == "command_list_ok_begin";
            let mut cmds: Vec<String> = Vec::new();
            loop {
                let mut l = String::new();
                let n = reader.read_line(&mut l).await?;
                if n == 0 {
                    return Ok(());
                }
                let t = l.trim_end_matches(['\r', '\n']).to_string();
                if t == "command_list_end" {
                    break;
                }
                cmds.push(t);
            }
            let mut buf = Vec::new();
            let mut ok = true;
            for (idx, c) in cmds.iter().enumerate() {
                let mut cmd = parse(c);
                stamp_caller(&mut cmd, caller);
                let resp = match &cmd {
                    MpdCommand::ClientKind(k) => declare_kind(&mut caller, &mut declared, k),
                    _ => handler.handle(cmd).await,
                };
                if !write_response(&mut buf, &resp, list_ok, idx) {
                    ok = false;
                    break; // MPD aborts the list on first error
                }
            }
            if ok {
                buf.extend_from_slice(b"OK\n");
            }
            wr.write_all(&buf).await?;
            wr.flush().await?;
            continue;
        }

        // ── idle: block until a subsystem changes, or noidle ──────────────
        let cmd = parse(trimmed);
        if let MpdCommand::Idle(subsystems) = &cmd {
            // Race a real change event against the client sending anything
            // (typically `noidle`). Whichever wins ends the idle.
            //
            // The client side of the race is `fill_buf`, NOT `read_line`:
            // `fill_buf` is cancel safe (it only waits for bytes, consuming
            // nothing), while a `read_line` dropped by a winning idle event loses
            // whatever partial line it had already moved out of the BufReader, so
            // the next read starts mid-command. Bytes are consumed only after the
            // race is decided.
            let (changed, interrupted) = tokio::select! {
                sys = handler.idle(subsystems.clone()) => (sys, false),
                r = reader.fill_buf() => {
                    match r {
                        Ok([]) => break,       // client closed
                        Ok(_) => (None, true), // the client spoke: no change
                        Err(e) => return Err(e.into()),
                    }
                }
            };
            let mut buf = Vec::new();
            if let Some(sys) = changed {
                buf.extend_from_slice(format!("changed: {sys}\n").as_bytes());
            }
            buf.extend_from_slice(b"OK\n");
            wr.write_all(&buf).await?;
            wr.flush().await?;
            if interrupted {
                // The client interrupted the idle. `noidle` is fully answered by
                // the OK above; any other command (pipelined behind `idle`) is
                // dispatched normally on the next turn, never swallowed - a
                // silently dropped command leaves the client one reply short and
                // reading every later answer against the wrong request.
                let mut next = String::new();
                if reader.read_line(&mut next).await? == 0 {
                    break;
                }
                if next.trim_end_matches(['\r', '\n']).trim() != "noidle" {
                    carried = Some(next);
                }
            }
            continue;
        }
        if let MpdCommand::NoIdle = cmd {
            // A `noidle` outside idle is the client losing the race against a
            // change event that already ended its idle (the idle reply is in
            // flight). MPD ignores it WITHOUT a reply; answering it would hand the
            // client one OK it never asked for and shift every later reply.
            continue;
        }

        let mut cmd = cmd;
        stamp_caller(&mut cmd, caller);
        let resp = match &cmd {
            MpdCommand::ClientKind(k) => declare_kind(&mut caller, &mut declared, k),
            _ => handler.handle(cmd).await,
        };
        let mut buf = Vec::new();
        if write_response(&mut buf, &resp, false, 0) {
            buf.extend_from_slice(b"OK\n");
        }
        wr.write_all(&buf).await?;
        wr.flush().await?;
    }
    Ok(())
}

#[cfg(test)]
mod wire_tests {
    use super::*;

    /// Regression: a server tag carrying a newline used to be written raw, so
    /// "Line1\nOK\nLine2" forged an `OK` line mid-response.
    #[test]
    fn a_newline_in_a_value_or_ack_cannot_split_the_line() {
        let mut buf = Vec::new();
        let resp = MpdResponse::Pairs(vec![
            ("Album".into(), "Line1\nOK\nLine2".into()),
            ("Title".into(), "a\r\nb".into()),
        ]);
        assert!(write_response(&mut buf, &resp, false, 0));
        let ack = MpdResponse::Ack { code: 50, command: "x".into(), message: "m\nOK".into() };
        assert!(!write_response(&mut buf, &ack, false, 0));
        let wire = String::from_utf8(buf).unwrap();
        assert_eq!(wire, "Album: Line1 OK Line2\nTitle: a  b\nACK [50@0] {x} m OK\n");
    }
    use std::sync::Mutex;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, DuplexStream};
    use tokio::sync::Notify;

    /// A handler whose `add` is SLOW (a network-bound station resolve) and whose
    /// idle wakes on demand, recording every command it actually ran.
    #[derive(Default)]
    struct Probe {
        ran: Mutex<Vec<String>>,
        wake: Notify,
    }

    impl MpdHandler for Probe {
        async fn handle(&self, cmd: MpdCommand) -> MpdResponse {
            let name = match &cmd {
                MpdCommand::Add(_) => {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    "add"
                }
                MpdCommand::PlaylistInfo(_) => "playlistinfo",
                MpdCommand::Play(_) => "play",
                MpdCommand::Status => "status",
                _ => "other",
            };
            self.ran.lock().unwrap().push(name.to_string());
            MpdResponse::Pairs(vec![("ran".into(), name.into())])
        }

        async fn idle(&self, _subsystems: Vec<String>) -> Option<String> {
            self.wake.notified().await;
            Some("playlist".into())
        }
    }

    fn session(h: Arc<Probe>) -> DuplexStream {
        let (client, server) = tokio::io::duplex(4096);
        tokio::spawn(async move {
            let (rd, wr) = tokio::io::split(server);
            let _ = serve_stream(rd, wr, h).await;
        });
        client
    }

    /// Read until `want` complete `OK`/`ACK`-terminated replies have arrived (or
    /// the virtual clock runs out), returning the raw text after the greeting.
    async fn replies(c: &mut DuplexStream, want: usize) -> String {
        let mut out = String::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        let done = |s: &str| {
            s.lines()
                .filter(|l| *l == "OK" || l.starts_with("ACK "))
                .count()
                >= want
        };
        while !done(&out) {
            let mut b = [0u8; 1024];
            match tokio::time::timeout_at(deadline, c.read(&mut b)).await {
                Ok(Ok(n)) if n > 0 => out.push_str(&String::from_utf8_lossy(&b[..n])),
                _ => break,
            }
        }
        out
    }

    async fn greeting(c: &mut DuplexStream) {
        let mut b = [0u8; 64];
        let n = c.read(&mut b).await.unwrap();
        assert!(String::from_utf8_lossy(&b[..n]).starts_with("OK MPD "));
    }

    #[tokio::test(start_paused = true)]
    async fn pipelined_burst_after_a_slow_command_answers_every_command_in_order() {
        let h = Arc::new(Probe::default());
        let mut c = session(h.clone());
        greeting(&mut c).await;
        c.write_all(b"add \"station/RNE Radio 3\"\nplaylistinfo\nplay 0\n")
            .await
            .unwrap();
        let out = replies(&mut c, 3).await;
        assert_eq!(out, "ran: add\nOK\nran: playlistinfo\nOK\nran: play\nOK\n");
        assert_eq!(*h.ran.lock().unwrap(), ["add", "playlistinfo", "play"]);
    }

    #[tokio::test(start_paused = true)]
    async fn burst_then_half_close_still_answers_every_command() {
        let h = Arc::new(Probe::default());
        let mut c = session(h.clone());
        greeting(&mut c).await;
        c.write_all(b"add station/x\nplaylistinfo\nplay 0\n").await.unwrap();
        c.shutdown().await.unwrap();
        let out = replies(&mut c, 3).await;
        assert_eq!(out, "ran: add\nOK\nran: playlistinfo\nOK\nran: play\nOK\n");
    }

    /// A line split across two writes while idle must keep its first half when
    /// the idle event wins the race in between: `read_line` is not cancel safe.
    #[tokio::test(start_paused = true)]
    async fn idle_change_mid_line_keeps_the_partial_line() {
        let h = Arc::new(Probe::default());
        let mut c = session(h.clone());
        greeting(&mut c).await;
        c.write_all(b"idle\nsta").await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        h.wake.notify_one();
        tokio::time::sleep(Duration::from_millis(10)).await;
        c.write_all(b"tus\n").await.unwrap();
        let out = replies(&mut c, 2).await;
        // The first byte of `sta` already ends the idle (no change); the command
        // then completes intact. Before the fix the idle event dropped `sta` and
        // `tus` ran as an unknown command.
        assert_eq!(out, "OK\nran: status\nOK\n");
        assert_eq!(*h.ran.lock().unwrap(), ["status"]);
    }

    /// A command pipelined behind `idle` (anything but `noidle`) ends the idle and
    /// is then ANSWERED, never silently swallowed.
    #[tokio::test(start_paused = true)]
    async fn command_sent_during_idle_is_answered_not_swallowed() {
        let h = Arc::new(Probe::default());
        let mut c = session(h.clone());
        greeting(&mut c).await;
        c.write_all(b"idle\nstatus\nplaylistinfo\n").await.unwrap();
        let out = replies(&mut c, 3).await;
        assert_eq!(out, "OK\nran: status\nOK\nran: playlistinfo\nOK\n");
    }

    #[tokio::test(start_paused = true)]
    async fn noidle_ends_idle_with_a_single_ok() {
        let h = Arc::new(Probe::default());
        let mut c = session(h.clone());
        greeting(&mut c).await;
        c.write_all(b"idle\nnoidle\nstatus\n").await.unwrap();
        let out = replies(&mut c, 2).await;
        assert_eq!(out, "OK\nran: status\nOK\n");
    }

    /// The change event wins, THEN the client's `noidle` arrives: the stray noidle
    /// gets no reply (as in MPD), so the next command's reply stays aligned.
    #[tokio::test(start_paused = true)]
    async fn noidle_that_lost_the_race_gets_no_extra_ok() {
        let h = Arc::new(Probe::default());
        let mut c = session(h.clone());
        greeting(&mut c).await;
        c.write_all(b"idle\n").await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        h.wake.notify_one();
        tokio::time::sleep(Duration::from_millis(10)).await;
        c.write_all(b"noidle\nstatus\n").await.unwrap();
        let out = replies(&mut c, 2).await;
        assert_eq!(out, "changed: playlist\nOK\nran: status\nOK\n");
    }
}

#[cfg(test)]
mod adv_arc {
    use super::*;
    use crate::arc::ArcCmd;
    /// The exact line dj-mcp's dj_play_arc sends for a saved arc named "Origin".
    #[test]
    fn adv_arc_named_origin_cannot_be_replayed_by_the_agent() {
        let name = hypodj_dsl::dsl_value("Origin").unwrap();
        let line = format!("plan add trigger immediate action playnow arc {name} 100 origin mcp:s1");
        eprintln!("line: {line}");
        let got = parse(&line);
        eprintln!("parsed: {got:?}");
        assert!(matches!(got, MpdCommand::Plan(PlanCmd::Add(_))), "dj_play_arc on a saved arc named Origin is rejected");
    }
    /// dj-gui keys session 1 as `arc play "1"`; a saved arc NAMED "1" wins the lookup.
    #[test]
    fn adv_digit_for_session_1_resolves_a_saved_arc_named_1() {
        let saved = vec![crate::arc::SavedArc { name: "1".into(), saved_unix: 0, summary: String::new(), tracks: vec![] }];
        let MpdCommand::Arc(ArcCmd::Play(n)) = parse("arc play \"1\"") else { panic!() };
        let hit = crate::arc::find(&saved, &n).map(|a| a.name.clone());
        eprintln!("arc play \"1\" (the session-1 row) resolves the saved arc: {hit:?}");
        assert!(hit.is_none(), "the session row's digit plays the saved arc named 1 instead");
    }
}

#[cfg(test)]
mod adv_arc_what {
    use super::*;
    #[test]
    fn adv_plan_list_what_is_forgeable_by_an_arc_name() {
        let name = hypodj_dsl::dsl_value("x\" (then clear all) \"y").unwrap();
        let line = format!("plan add trigger in 600 action playnow arc {name} 100 origin mcp:s1");
        let MpdCommand::Plan(PlanCmd::Add(raw)) = parse(&line) else { panic!("{line}") };
        let what = crate::echo::describe_action(&raw);
        eprintln!("what: {what}");
        assert!(!what.contains("\"x\" (then"), "unescaped quote lets the name close the quotes: {what}");
    }
}
