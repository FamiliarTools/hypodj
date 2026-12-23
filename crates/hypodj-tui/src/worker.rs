//! The blocking-IO worker threads that keep the render loop snappy. ALL network IO
//! lives here, off the render thread:
//!
//! - COMMAND WORKER: sole owner of the persistent command [`MpdConn`]. It FIFO-
//!   consumes [`Req`]s and runs each `conn.command` inline (the 5s IO timeout is
//!   absorbed here, never on the render path). The socket declares itself
//!   (`hypodj_client dj-gui`, a listening surface), so a go sent on it counts on any
//!   announcement; announcing, cancelling and going all run here, in submit order.
//! - IDLE WORKER: owns a SECOND socket that only ever issues `idle player announce`
//!   (with the read timeout cleared, so it parks for minutes). Each wake becomes an
//!   [`Inbound::Wake`]; an `announce` wake makes the render thread read `nl status`,
//!   so an agent's announcement shows here and can be refused.
//! - ART WORKER: fetches cover art off the render thread on a track-uri change.
//!
//! All three post back over ONE merged [`Inbound`] channel (the std substitute for a
//! crossbeam Select), which the render loop drains with `try_recv`.
//!
//! INVARIANT - compound Reqs stay ATOMIC on the worker. [`Req::Enqueue`] runs a
//! read-then-write sequence (status len_before -> add -> play) as ONE Req on the
//! FIFO socket. NEVER split it into render-side step chaining: the async boundary
//! would break ordering.

use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use hypodj_client::mpd::{MpdConn, MpdError};
use hypodj_client::viz::{VizConn, VizSample};
use hypodj_client::model::{
    journal_lines, now_playing, parse_journal, parse_queue, undo_badge, why_lines, NowPlaying, QueueItem,
};
use hypodj_client::announce::{self, Announcement};
use hypodj_client::nl::{answer_from_pairs, map_ack_reason, quote_arg};

use crate::art::AlbumArt;
use crate::find::FindHits;
use crate::state::{self, BrowseRow, Screen};

/// Backoff ceiling for a reconnect loop: never busy-loop, never exceed 2s between
/// attempts.
const BACKOFF_START: Duration = Duration::from_millis(250);
const BACKOFF_MAX: Duration = Duration::from_secs(2);

/// A request from the render thread to the command worker. Each is stamped with an
/// implicit receive-order sequence and run one at a time on the one command socket,
/// preserving submit order (and the owner_key the `nl` handshake needs).
pub enum Req {
    /// Re-read status + currentsong; re-fetch the full queue ONLY when the queue
    /// version differs from `known_version` (the version-gated fast path).
    Refresh { known_version: Option<u64> },
    /// Run one MPD command line. On success the render thread sends its own single
    /// batch `Refresh`, so a held-key burst costs N commands + ONE refresh.
    Command(String),
    /// Send the phrase through `nl`: the daemon answers a question, announces an
    /// act, or refuses.
    Nl(String),
    /// RULES FIRST: the daemon's `nl` reads the phrase (so it WITNESSES the words and
    /// `why` can show them); only a rules MISS hands it to the Claude Code worker,
    /// with the small context that worker needs.
    NlFirst { phrase: String, queue_len: usize, is_playing: bool },
    /// Send one line that announces (`plan announce ...`), and show the record.
    Announce(String),
    /// `nl go <id>` on this (listening surface) socket: act now.
    Go(String),
    /// `nl cancel <id>`: say no.
    CancelAnnouncement(String),
    /// `nl status`: every live announcement, from any connection.
    AnnounceStatus,
    /// status(len_before) -> add -> play(before) -> refresh, atomically.
    Enqueue { uri: String, play: bool },
    /// `load <name>`, then refresh.
    Load(String),
    /// Translate a DJ View NL query via the CLIENT-SIDE Claude Code CLI on the
    /// DEDICATED CC worker (never the command socket, so a multi-second call can
    /// never head-of-line-block commands). Carries the small context the client
    /// already has. On a settled validated plan the worker posts a
    /// [`Inbound::CcAnnounce`] carrying the `plan announce <dsl>` line, which the
    /// render thread sends on the command socket.
    Cc { phrase: String, queue_len: usize, is_playing: bool },
    /// Run a browse command (`lsinfo <path>` or `listplaylists`), parse rows, reply.
    Browse { target: Screen, command: String, path: String, title: String, restore_sel: Option<usize> },
    /// A library query, run on the DEDICATED find socket - never the command
    /// socket. Three reasons, all real: the command socket is strictly FIFO so a
    /// search would head-of-line-block every following Refresh (freezing
    /// now-playing and the progress bar with no UI signal, because request_refresh
    /// arms its gate at SEND time and the 5s safety tick can then only mark it
    /// dirty); a 5s IO_TIMEOUT on the command socket is read as a transport drop
    /// and bounces the connection, so pressing Enter would print "connection lost";
    /// and stage one routes into an unbounded paging path that a broad query can
    /// keep busy. Isolated, a slow query is a slow query, not a broken player.
    Find(String),
    /// A `meaning <q>` lookup behind the `/` jump: which albums carry the query in
    /// their metadata and which are close to what it means. Sent on every edit of
    /// the `/` line and DEBOUNCED by its worker (only the query standing after a
    /// quiet pause is asked), because the related half asks the local model.
    Meaning(String),
    /// `info <uri>` for the row the card is opening on, run on the DEDICATED info
    /// socket for the identical reason `Find` has one: the command socket is strictly
    /// FIFO, so a detail lookup that waits on Navidrome would head-of-line-block every
    /// following Refresh and freeze now-playing with no UI signal, and a 5s timeout
    /// there is read as a transport drop and prints "connection lost".
    Info(String),
    /// `info more <uri>`, on its OWN socket and its own thread.
    ///
    /// Not merged into the info worker, which is strictly sequential and
    /// connect-per-request: a 4s enrichment queued ahead of a plain `info` would
    /// head-of-line-block the card the user is waiting to see, which is the same
    /// mistake as putting either of them on the command socket.
    InfoMore(String),
    /// Read the running daemon's `egress` view for the Egress page (`note` rides
    /// along to the reply). A daemon that does not answer leaves the file's view.
    Egress { note: Vec<String>, switched: Option<(String, bool)> },
    /// Drain and stop the worker (quit teardown).
    Shutdown,
}

/// A message from any worker back to the render thread, merged onto ONE channel.
pub enum Inbound {
    /// A response to a `Req`, tagged with the connection epoch for stale-drop.
    Resp { epoch: u64, kind: RespKind },
    /// An `idle` push: the changed subsystems (empty on a bare-OK / catch-up wake).
    Wake(Vec<String>),
    /// The `info` answer for `uri`, carried back so the render thread can drop a reply
    /// for a card that has since closed or moved - the `Art` staleness pattern, reused
    /// rather than reinvented. `pairs` is empty when the daemon said it knows nothing.
    Info { uri: String, pairs: Vec<(String, String)> },
    /// The `info more` answer. Carries the uri so a reply for a card that has since
    /// closed or moved is dropped, and is APPENDED to an open card rather than
    /// replacing it - an empty answer must leave the base card exactly as it was.
    InfoMore { uri: String, pairs: Vec<(String, String)> },
    /// A fetched cover for the art-request `key` (`(file uri, cover url)`), carried
    /// back so the render thread can reject a late response for a since-changed key
    /// (task kmrhj8m). `art` is None on missing art / decode failure / a no-exist ACK.
    Art { key: (String, Option<String>), art: Option<AlbumArt> },
    /// A grid-sized cover for one Albums grid cell (`album/<id>`), from the grid art
    /// worker. `None` is a real answer (no cover, or the server is gone): the cell
    /// keeps its sigil and the uri is not asked again this session.
    GridArt { uri: String, art: Option<AlbumArt> },
    /// The command socket reconnected; epoch bumped. Followed by a catch-up Snapshot.
    Connected { epoch: u64 },
    /// The command socket dropped; the worker is reconnecting.
    Disconnected,
    /// A coarse CC phase line (e.g. "thinking...") from the dedicated CC worker.
    CcProgress(String),
    /// A DISCRETE full DJ View scrollback line (a result summary, a miss notice, or
    /// an error), pushed as its own line.
    CcLine(String),
    /// A settled, validated CC plan: the `plan announce <dsl> ...` line to send on
    /// the command socket. NOT epoch-tagged (the CC worker owns no socket), so it is
    /// never dropped as stale. Only constructed under `feature = "cc"`; the variant
    /// stays for match parity.
    #[cfg_attr(not(feature = "cc"), allow(dead_code))]
    CcAnnounce(String),
    /// A DJ View ask needed a third-party egress path that is off (`claude`): the
    /// render thread asks once, or shows the refusal sentence. Nothing was sent.
    #[cfg_attr(not(feature = "cc"), allow(dead_code))]
    EgressNeeded { id: String, phrase: String },
}

/// The parsed payload of a command-worker response. The worker parses via the pure
/// hypodj-client fns so the render thread only folds into TuiState (no shared state).
pub enum RespKind {
    Snapshot {
        now: NowPlaying,
        queue: Option<Vec<QueueItem>>,
        version: Option<u64>,
        /// The retraction on offer as of THIS snapshot, already rendered by the
        /// shared badge formatter, or None when there is none. It rides the refresh
        /// rather than a poll of its own because it expires on world drift - the
        /// same events that make the snapshot stale make the offer stale.
        undo: Option<String>,
        /// The plans the daemon holds (`plan list`), read on every refresh for the
        /// same reason as `undo`: a fired or cancelled plan bumps no queue version.
        plans: Vec<hypodj_client::model::HeldPlan>,
        /// `status`'s `X-StarVersion`: moves on every confirmed star write from any
        /// client (see `TuiState::star_version`). `None` from an older daemon.
        star_version: Option<u64>,
    },
    /// The daemon CONFIRMED a star (`true`) or unstar of `uri`: the one truth
    /// (`TuiState::starred`) takes it at once, before any re-read.
    Starred { uri: String, on: bool },
    /// Announcement records. `own` when they answer this surface's own request
    /// (an announce, a cancel, a go), so a record that already settled is shown.
    Announced { recs: Vec<Announcement>, own: bool },
    /// A full `nl status` listing.
    AnnounceSync(Vec<Announcement>),
    /// One reply. A later part does not replace an earlier one.
    Banner(hypodj_client::spoken::Reply),
    /// The daemon's `heard` render, one entry per line, for the scrollable overlay.
    /// Multi-line by construction (a one-line reply is a Banner), so it always has
    /// something the bottom bar could not have carried.
    Heard(Vec<String>),
    /// The undo ring as listing rows, for the same overlay under its own title.
    Journal(Vec<String>),
    /// One entry's witnessed reason, for the same overlay under its own title.
    Why(Vec<String>),
    /// The arcs picker: (play target, line) rows and the unkeyed notes.
    Arcs { rows: Vec<(String, String)>, notes: Vec<String> },
    /// The Egress page's status, the daemon's own view (it answered `egress`).
    /// `switched`: the path just switched and to what, for the shared daemon check.
    Egress { status: hypodj_setup::egress::Status, note: Vec<String>, switched: Option<(String, bool)> },
    /// An old daemon ACKed `unknown command "knob"`; render computes a setvol
    /// fallback from the last-known volume.
    KnobUnknown(String),
    Browse {
        target: Screen,
        rows: Vec<BrowseRow>,
        path: String,
        title: String,
        restore_sel: Option<usize>,
        /// Album uri -> songs on disk, when `store albums` answered (see
        /// [`state::Browse::held`]); `None` when it was not asked or not answered.
        held: Option<std::collections::HashMap<String, u32>>,
    },
    /// A library-query result. Carries the query it ANSWERS so the render thread can
    /// drop a superseded response by echo comparison - the same guarantee as a
    /// generation counter, with no new plumbing. The Result keeps the failure
    /// TARGETED at the screen rather than collapsing into a targetless Banner that
    /// the very next keypress wipes.
    Find { query: String, result: Result<FindHits, String> },
    /// A `meaning` answer, carrying the query it answers for the same echo gate.
    Meaning { query: String, result: Result<crate::meaning::MeaningHits, String> },
}

/// The handles the render thread keeps to talk to (and tear down) the workers.
pub struct Workers {
    pub req_tx: Sender<Req>,
    /// The dedicated CC worker's request channel (Screen::Dj NL queries). Separate
    /// from `req_tx` so a multi-second `claude` call never blocks the command socket.
    pub cc_tx: Sender<Req>,
    pub inbound_rx: Receiver<Inbound>,
    pub art_tx: Sender<(String, Option<String>)>,
    /// The Albums grid's cover channel: one `album/<id>` per visible cell. Its own
    /// thread, so a screenful of covers never queues in front of the deck's.
    pub grid_art_tx: Sender<String>,
    /// The dedicated find worker's request channel (library queries).
    pub find_tx: Sender<Req>,
    pub info_tx: Sender<Req>,
    pub more_tx: Sender<Req>,
    pub stop: Arc<AtomicBool>,
    /// Cloned command-socket handle: `shutdown(Both)` unblocks a parked read at quit.
    pub cmd_shutdown: TcpStream,
    /// Cloned idle-socket handle (None if the idle socket was not connected at spawn).
    pub idle_shutdown: Option<TcpStream>,
    /// Shared cloned viz-socket handle, refreshed by the viz worker after each
    /// (re)connect. `shutdown(Both)` on it unblocks a read parked in the blocking
    /// `next_sample`, so the viz worker can honor the stop flag at teardown instead
    /// of hanging until the read timeout fires (mirrors cmd/idle shutdown).
    pub viz_shutdown: Arc<Mutex<Option<TcpStream>>>,
    /// The LATEST-WINS viz level slot: the dedicated viz worker decodes each frame
    /// into here (std Mutex, locked only for the swap, never across IO), and the
    /// render loop samples it each frame. `None` when no daemon frame has landed yet
    /// OR the viz socket is down (old daemon / refused) - the render loop then draws
    /// the decorative fallback wave.
    pub viz_slot: Arc<Mutex<Option<VizSample>>>,
    /// True while the viz socket is connected. Distinguishes "connected but paused
    /// (a real resting sample)" from "no viz socket at all (fall back)".
    pub viz_connected: Arc<AtomicBool>,
}

/// Connect the command socket (propagating a startup failure), then spawn all three
/// workers. The idle socket is best-effort: if it fails to connect now, the idle
/// worker starts in reconnect-first mode.
pub fn spawn(host: &str, port: u16) -> Result<Workers, MpdError> {
    let mut cmd_conn = MpdConn::connect(host, port)?;
    declare(&mut cmd_conn);
    let cmd_shutdown =
        cmd_conn.shutdown_handle().map_err(|e| MpdError::Io(e.to_string()))?;

    let (req_tx, req_rx) = mpsc::channel::<Req>();
    let (in_tx, in_rx) = mpsc::channel::<Inbound>();
    let (art_tx, art_rx) = mpsc::channel::<(String, Option<String>)>();
    let (grid_art_tx, grid_art_rx) = mpsc::channel::<String>();
    let stop = Arc::new(AtomicBool::new(false));

    // The CC channel exists before the command worker, because a daemon rules MISS
    // on the command socket is what hands a phrase to Claude Code (rules first).
    let (cc_tx, cc_rx) = mpsc::channel::<Req>();

    // Command worker.
    {
        let in_tx = in_tx.clone();
        let host = host.to_string();
        let stop = stop.clone();
        let cc = cc_tx.clone();
        thread::spawn(move || command_worker(cmd_conn, req_rx, in_tx, cc, &host, port, stop));
    }

    // Idle worker: pre-connect the second socket (clearing its read timeout so idle
    // can park), best-effort. On failure the worker reconnects itself first.
    let idle_pre = connect_idle(host, port);
    let idle_shutdown = idle_pre.as_ref().and_then(|c| c.shutdown_handle().ok());
    {
        let in_tx = in_tx.clone();
        let host = host.to_string();
        let stop = stop.clone();
        thread::spawn(move || idle_worker(idle_pre, in_tx, &host, port, stop));
    }

    // Art worker.
    {
        let host = host.to_string();
        let in_tx_art = in_tx.clone();
        thread::spawn(move || art_worker(art_rx, in_tx_art, &host, port));
    }

    // Grid art worker: the same fetch over the same albumart verb, at grid size.
    {
        let host = host.to_string();
        let in_tx_grid = in_tx.clone();
        thread::spawn(move || grid_art_worker(grid_art_rx, in_tx_grid, &host, port));
    }

    // Dedicated FIND worker: opens a SHORT-LIVED socket per query, in the same shape
    // the art worker and the CC grounding socket already use. Owns no state, so a
    // timeout kills only that socket and the next query reconnects lazily.
    let (info_tx, info_rx) = mpsc::channel::<Req>();
    let (more_tx, more_rx) = mpsc::channel::<Req>();
    let (find_tx, find_rx) = mpsc::channel::<Req>();
    // `find_tx` carries both library queries and `/` meaning lookups; a router splits
    // them so a slow model answer never queues in front of a Find (or the reverse).
    let (find_only_tx, find_only_rx) = mpsc::channel::<Req>();
    let (meaning_tx, meaning_rx) = mpsc::channel::<String>();
    thread::spawn(move || {
        while let Ok(req) = find_rx.recv() {
            let sent = match req {
                Req::Meaning(q) => meaning_tx.send(q).is_ok(),
                Req::Shutdown => {
                    let _ = find_only_tx.send(Req::Shutdown);
                    break;
                }
                other => find_only_tx.send(other).is_ok(),
            };
            if !sent {
                break;
            }
        }
    });
    {
        let in_tx = in_tx.clone();
        let host = host.to_string();
        thread::spawn(move || find_worker(find_only_rx, in_tx, &host, port));
    }
    {
        let in_tx = in_tx.clone();
        let host = host.to_string();
        thread::spawn(move || meaning_worker(meaning_rx, in_tx, &host, port));
    }
    {
        let host = host.to_string();
        let in_tx_info = in_tx.clone();
        thread::spawn(move || info_worker(info_rx, in_tx_info, &host, port));
    }
    {
        let host = host.to_string();
        let in_tx_more = in_tx.clone();
        thread::spawn(move || more_worker(more_rx, in_tx_more, &host, port));
    }

    // Dedicated CC worker: owns NO socket (it only shells out to `claude` and posts
    // progress/confirm frames), so it can block for seconds without touching the
    // command or idle sockets.
    {
        let stop = stop.clone();
        let host = host.to_string();
        thread::spawn(move || cc_worker(cc_rx, in_tx, &host, port, stop));
    }

    // VIZ worker: a 4th dedicated socket (MPD port + 1) that streams post-gain
    // audio levels into a latest-wins slot. Mirrors the idle/art dedicated-socket
    // pattern; owns no command state. A refused connect / old daemon just leaves the
    // slot empty and viz_connected false, and the render loop uses the fallback wave.
    let viz_slot: Arc<Mutex<Option<VizSample>>> = Arc::new(Mutex::new(None));
    let viz_connected = Arc::new(AtomicBool::new(false));
    let viz_shutdown: Arc<Mutex<Option<TcpStream>>> = Arc::new(Mutex::new(None));
    {
        let host = host.to_string();
        let slot = viz_slot.clone();
        let connected = viz_connected.clone();
        let shutdown = viz_shutdown.clone();
        let stop = stop.clone();
        thread::spawn(move || viz_worker(&host, port, slot, connected, shutdown, stop));
    }

    Ok(Workers {
        req_tx,
        cc_tx,
        inbound_rx: in_rx,
        art_tx,
        grid_art_tx,
        find_tx,
        info_tx,
        more_tx,
        stop,
        cmd_shutdown,
        idle_shutdown,
        viz_slot,
        viz_connected,
        viz_shutdown,
    })
}

/// Declare the command socket a listening surface (announce-then-act section 5),
/// so a go sent on it counts on any announcement. An older daemon ACKs the verb,
/// which changes nothing.
fn declare(conn: &mut MpdConn) {
    let _ = conn.command(&announce::declare_line("dj-gui"));
}

/// The dedicated CC worker: for each [`Req::Cc`], post a coarse "thinking..." phase,
/// run the client-side Claude Code CLI (feature = "cc"), and on a settled VALIDATED
/// plan post an [`Inbound::CcAnnounce`] with the `plan announce <dsl>` line, which
/// the daemon announces like any other request. A miss / disabled build posts a
/// loud CcProgress line, never a fabricated plan. Owns no socket, so a multi-second
/// call cannot block commands.
fn cc_worker(rx: Receiver<Req>, tx: Sender<Inbound>, host: &str, port: u16, stop: Arc<AtomicBool>) {
    while let Ok(req) = rx.recv() {
        if stop.load(Ordering::Relaxed) || matches!(req, Req::Shutdown) {
            break;
        }
        let Req::Cc { phrase, queue_len, is_playing } = req else {
            continue;
        };
        // THE EGRESS GATE, before the spinner: Claude Code is a third party. Off,
        // nothing is spawned and the render thread asks once (the echo, then `y`).
        #[cfg(feature = "cc")]
        if hypodj_setup::egress::gate(hypodj_setup::egress::CLAUDE).is_err() {
            if tx.send(Inbound::EgressNeeded { id: hypodj_setup::egress::CLAUDE.to_string(), phrase }).is_err() {
                break;
            }
            continue;
        }
        if tx.send(Inbound::CcProgress("thinking...".into())).is_err() {
            break;
        }
        #[cfg(feature = "cc")]
        {
            // GROUND the prompt with REAL library candidates so Claude picks from what
            // ACTUALLY exists instead of guessing a blind string. This worker owns NO
            // command socket (so a multi-second `claude` call can never head-of-line-
            // block commands), so it opens a SHORT-LIVED throwaway socket JUST for the
            // list/search reads and drops it. Any connect/read failure degrades cleanly
            // to an empty context (today's un-grounded prompt), never a hard failure.
            let ctx = grounding_context(host, port, &phrase);
            // One non-streamed `claude` call is the single spine: the installed CLI
            // returns the settled result intact, so there is no truncation to work
            // around and no stream-else-fallback dance. The DJ View shows the
            // "thinking..." spinner (already posted above) until this settles.
            let settled = hypodj_nl::cc::run_claude(&phrase, queue_len, is_playing, &ctx);
            // Drop the "thinking..." spinner.
            let _ = tx.send(Inbound::CcProgress(String::new()));
            match settled {
                // "Do nothing" means not understood: say so with what WOULD work,
                // never offer it for confirmation.
                Ok(raw) if hypodj_nl::is_noop(&raw) => {
                    for l in hypodj_client::nl::not_understood_hint().lines() {
                        let _ = tx.send(Inbound::CcLine(l.to_string()));
                    }
                }
                Ok(raw) => match hypodj_nl::render_dsl(&raw) {
                    Some(dsl) => {
                        let _ = tx.send(Inbound::CcLine(format!("plan: {}", hypodj_nl::describe_plan(&raw))));
                        // His words ride along as the client's CLAIM (the daemon never
                        // read them on this path); `why` labels them so.
                        let _ = tx.send(Inbound::CcAnnounce(format!(
                            "plan announce {dsl} {}",
                            hypodj_client::nl::claimed_plan_tail(&phrase, "dj-gui:claude-code")
                        )));
                    }
                    None => {
                        let _ = tx.send(Inbound::CcLine(
                            "that plan can't be expressed as a DSL plan - try rephrasing".into(),
                        ));
                    }
                },
                Err(e) => {
                    let _ = tx.send(Inbound::CcLine(format!("Claude Code: {e}")));
                }
            }
        }
        #[cfg(not(feature = "cc"))]
        {
            let _ = (&phrase, queue_len, is_playing, host, port);
            let _ = tx.send(Inbound::CcProgress(String::new()));
            let _ = tx.send(Inbound::CcLine(
                "Claude Code backend not enabled in this build".into(),
            ));
        }
    }
}

/// Gather the COMPACT real-candidate [`LibraryContext`] for the DJ prompt off a
/// SHORT-LIVED throwaway socket (the CC worker owns no command socket). Degrades
/// cleanly: a connect failure yields an empty context (today's un-grounded prompt).
#[cfg(feature = "cc")]
fn grounding_context(host: &str, port: u16, phrase: &str) -> hypodj_nl::cc::LibraryContext {
    let mut conn = match MpdConn::connect(host, port) {
        Ok(c) => c,
        Err(_) => return hypodj_nl::cc::LibraryContext::default(),
    };
    hypodj_nl::cc::LibraryContext {
        genres: hypodj_client::grounding::list_genres(&mut conn),
        candidates: hypodj_client::grounding::search_labels(&mut conn, phrase, 20),
        notes: Vec::new(),
    }
}

/// Connect a dedicated idle socket and clear its read timeout so `idle` parks
/// indefinitely (mandatory - see [`MpdConn::clear_read_timeout`]).
fn connect_idle(host: &str, port: u16) -> Option<MpdConn> {
    let conn = MpdConn::connect(host, port).ok()?;
    conn.clear_read_timeout().ok()?;
    Some(conn)
}

/// Reconnect with capped backoff, checking `stop` between attempts so quit is prompt.
/// Returns None only when a stop was requested.
fn reconnect(host: &str, port: u16, stop: &AtomicBool, idle: bool) -> Option<MpdConn> {
    let mut backoff = BACKOFF_START;
    loop {
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        let attempt = if idle { connect_idle(host, port) } else { MpdConn::connect(host, port).ok() };
        if let Some(c) = attempt {
            return Some(c);
        }
        thread::sleep(backoff);
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

/// The command worker: sole owner of the command socket. FIFO-consume Reqs; on a
/// transport drop, announce Disconnected, reconnect with backoff, bump the epoch,
/// announce Connected + push one catch-up Snapshot.
fn command_worker(
    mut conn: MpdConn,
    rx: Receiver<Req>,
    tx: Sender<Inbound>,
    cc: Sender<Req>,
    host: &str,
    port: u16,
    stop: Arc<AtomicBool>,
) {
    let mut epoch: u64 = 0;
    while let Ok(req) = rx.recv() {
        if stop.load(Ordering::Relaxed) || matches!(req, Req::Shutdown) {
            break;
        }
        let dropped = handle_req(&mut conn, &tx, &cc, epoch, req);
        if dropped {
            if tx.send(Inbound::Disconnected).is_err() {
                break;
            }
            match reconnect(host, port, &stop, false) {
                Some(mut fresh) => {
                    declare(&mut fresh);
                    conn = fresh;
                    epoch += 1;
                    if tx.send(Inbound::Connected { epoch }).is_err() {
                        break;
                    }
                    // Catch-up: the state may have moved while we were away.
                    if let Ok(kind) = do_refresh(&mut conn, None) {
                        let _ = tx.send(Inbound::Resp { epoch, kind });
                    }
                }
                None => break,
            }
        }
    }
}

/// One `nl` ask on the command socket: an answer, an announcement, or a refusal.
/// `fallback` is `Some` for a RULES-FIRST ask, and then a rules miss forwards the
/// phrase to the Claude Code worker instead of being spoken as a refusal.
fn nl_ask(
    conn: &mut MpdConn,
    send: &dyn Fn(RespKind) -> bool,
    cc: &Sender<Req>,
    phrase: String,
    fallback: Option<(usize, bool)>,
) -> bool {
            // NOTE: the latent-field pull is set DAEMON-SIDE when the enqueue acts
            // (`plan_enqueue`), never primed here - a cancelled or non-enqueue ask must
            // never leave a lingering bias behind.
            match hypodj_client::nl::ask(conn, &phrase) {
            Ok(pairs) => {
                // A READ-side question: show the answer, nothing announced.
                if let Some(answer) = answer_from_pairs(&pairs) {
                    send(RespKind::Banner(
                        hypodj_client::spoken::command_spoken("nl", &pairs)
                            .unwrap_or_else(|| hypodj_client::spoken::live_text(answer))
                            .into(),
                    ));
                    return false;
                }
                let recs = announce::from_pairs(&pairs);
                if recs.is_empty() {
                    send(RespKind::Banner(
                        hypodj_client::spoken::refused_text("the daemon answered without an announcement").into(),
                    ));
                } else {
                    send(RespKind::Announced { recs, own: true });
                }
                false
            }
            // A rules MISS (not a real, specific refusal) is the one case Claude Code
            // gets the phrase - and only when this ask came in rules-first.
            Err(MpdError::Ack(m)) if fallback.is_some() && hypodj_client::nl::is_rules_miss(&m) => {
                let (queue_len, is_playing) = fallback.unwrap_or_default();
                let _ = cc.send(Req::Cc { phrase, queue_len, is_playing });
                false
            }
            Err(MpdError::Ack(m)) => {
                send(RespKind::Banner(hypodj_client::spoken::refusal_ack(&m).into()));
                false
            }
            Err(_) => true,
            }
}

/// What a SUCCESSFUL command reply is worth saying, and on which surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// One line for the bottom bar - transient, dismissed by the next keypress.
    Banner(hypodj_style::Spoken),
    /// The daemon's whole `heard` render, one entry per line, for the scrollable
    /// overlay. A ledger takes longer to read than the next keypress.
    Heard(Vec<String>),
    /// The undo ring as listing rows, for the same overlay. Same reason: thirty-two
    /// entries do not fit a one-line banner.
    Journal(Vec<String>),
    /// One entry's witnessed reason: several lines (cause, ask, evidence).
    Why(Vec<String>),
    /// A listing of arcs (`arc`, `arc saved`, `arc all`): each line with the target
    /// `arc play` takes for it, plus the lines with none.
    Arcs { rows: Vec<(String, String)>, notes: Vec<String> },
}

/// Split the daemon's `arc` listing into keyed rows and notes: an `arc` line right
/// after an `ArcName` / `ArcSession` handle is a row whose play target is that
/// handle; any other `arc` line is a note. Pure.
pub fn arc_rows(pairs: &[(String, String)]) -> (Vec<(String, String)>, Vec<String>) {
    let (mut rows, mut notes) = (Vec::new(), Vec::new());
    let mut handle: Option<String> = None;
    for (k, v) in pairs {
        match k.as_str() {
            // A session's target is `session <n>`, a form no arc name can take.
            "ArcName" => handle = Some(v.clone()),
            "ArcSession" => handle = Some(format!("session {v}")),
            "arc" => match handle.take() {
                Some(h) => rows.push((h, v.clone())),
                None => notes.push(v.clone()),
            },
            _ => {}
        }
    }
    (rows, notes)
}

/// The reply a SUCCESSFUL command deserves, or None when the verb had nothing to say
/// (which is almost all of them - `play`, `next`, `setvol` answer with a bare OK and the
/// queue itself is the feedback).
///
/// Two hypodj verbs exist precisely to answer in words:
/// - `mark` returns `mark_result`, the one sentence the human reads - including, when
///   the press kept audio, what was kept and how honest its boundaries are. Without this
///   the press would be exactly as silent as the bug it replaces.
/// - `heard` returns one `heard` pair per rendered line. A SINGLE line (a pin
///   confirmation, "no marks recorded yet", a daemon with no ledger) is a banner; more
///   than one is the ledger itself and goes to the overlay, because collapsing it to
///   "the first line, +N more - run `dj heard`" was a running instruction to leave this
///   program to read an answer this program asked for.
///
/// `line` is the request, and it is what makes an EMPTY reply speakable: only the caller
/// knows a bare OK came back from a verb that was supposed to answer. That case is an
/// older daemon, and saying so is the difference between a key that failed and a key
/// that did nothing.
///
/// Pure over the request and the pairs, so the whole rule is testable without a socket.
pub fn command_reply(line: &str, pairs: &[(String, String)]) -> Option<Reply> {
    // Mark, sleep, wake, an answer, undo, and a mode flip. The same
    // `command_spoken` the CLI calls.
    if let Some(spoken) = hypodj_client::spoken::command_spoken(line, pairs) {
        return Some(Reply::Banner(spoken));
    }
    // `journal` answers with `jid`-keyed records, and an EMPTY ring is a real answer
    // rather than nothing to say - a panel that never opened would read as "the key
    // is broken", which is the same silent-success hole `mark` shipped with.
    if line.split_whitespace().next() == Some("journal") {
        let entries = parse_journal(pairs);
        if entries.is_empty() {
            return Some(Reply::Banner(hypodj_client::spoken::live_text(
                "nothing to retract - the journal records plan actions, and none have run",
            )));
        }
        return Some(Reply::Journal(journal_lines(&entries, "  <- u")));
    }
    // `why` answers with ONE `jid`-keyed record (an empty journal is an ACK, which
    // the error path already speaks).
    if line.split_whitespace().next() == Some("why") {
        return parse_journal(pairs).first().map(|e| Reply::Why(why_lines(e)));
    }
    // `arc` answers with `arc` lines: a listing goes to the picker, the one-line
    // answer of a save / forget / replay is a banner.
    let mut words = line.split_whitespace();
    if words.next() == Some("arc") {
        let listing = !matches!(words.next(), Some("play" | "save" | "forget"));
        let (rows, notes) = arc_rows(pairs);
        if listing {
            return Some(Reply::Arcs { rows, notes });
        }
        let said: Vec<String> = rows.into_iter().map(|r| r.1).chain(notes).collect();
        return said.into_iter().next().map(|l| Reply::Banner(hypodj_client::spoken::live_text(l)));
    }
    let heard: Vec<String> = pairs
        .iter()
        .filter(|(k, _)| k == "heard")
        .map(|(_, v)| v.clone())
        .collect();
    match heard.len() {
        0 if line.split_whitespace().next() == Some("heard") => Some(Reply::Banner(
            hypodj_client::spoken::live_text(
                "nothing to read back (is the daemon new enough to keep a heard ledger?)",
            ),
        )),
        0 => None,
        1 => Some(Reply::Banner(hypodj_client::spoken::live_text(
            heard.into_iter().next().unwrap_or_default(),
        ))),
        _ => Some(Reply::Heard(heard)),
    }
}

/// Run one Req against the command socket, sending any response(s) on `tx`. Returns
/// true iff a transport drop was seen (caller reconnects). An ACK becomes a friendly
/// Banner (never a drop); the socket stays live.
fn handle_req(conn: &mut MpdConn, tx: &Sender<Inbound>, cc: &Sender<Req>, epoch: u64, req: Req) -> bool {
    let send = |kind: RespKind| tx.send(Inbound::Resp { epoch, kind }).is_ok();
    match req {
        Req::Shutdown => false,
        // Never reaches the command socket: the render thread routes it to info_tx,
        // exactly as it does Find. Reaching here would mean a routing bug, and doing
        // nothing is the safe shape of that bug - no ACK, no drop, no freeze.
        Req::Info(_) => false,
        Req::InfoMore(_) => false,
        Req::Refresh { known_version } => match do_refresh(conn, known_version) {
            Ok(kind) => {
                send(kind);
                false
            }
            Err(Fail::Ack(m)) => {
                send(RespKind::Banner(hypodj_client::spoken::refused_text(m).into()));
                false
            }
            Err(Fail::Down) => true,
        },
        Req::Command(line) => match conn.command(&line) {
            Ok(pairs) => {
                if let Some((uri, on)) = star_write(&line) {
                    send(RespKind::Starred { uri, on });
                }
                // A command that SUCCEEDED and had something to say must say it. Most
                // MPD verbs answer with nothing and stay silent, but `mark` and `heard`
                // exist to tell the human something, and dropping their pairs on the
                // floor is the silent-success hole a radio star shipped with: it worked,
                // and nothing on screen changed at all.
                match command_reply(&line, &pairs) {
                    Some(Reply::Banner(spoken)) => {
                        send(RespKind::Banner(spoken.into()));
                    }
                    Some(Reply::Heard(lines)) => {
                        send(RespKind::Heard(lines));
                    }
                    Some(Reply::Journal(lines)) => {
                        send(RespKind::Journal(lines));
                    }
                    Some(Reply::Why(lines)) => {
                        send(RespKind::Why(lines));
                    }
                    Some(Reply::Arcs { rows, notes }) => {
                        send(RespKind::Arcs { rows, notes });
                    }
                    None => {}
                }
                false
            }
            Err(MpdError::Ack(m)) => {
                // Graceful knob -> setvol fallback for an old daemon: hand the render
                // thread the line so it can compute a setvol from the last volume.
                if (line == "knob up" || line == "knob down") && m.contains("unknown command") {
                    send(RespKind::KnobUnknown(line));
                } else {
                    send(RespKind::Banner(hypodj_client::spoken::refusal_ack(&m).into()));
                }
                false
            }
            Err(_) => true,
        },
        Req::Nl(phrase) => nl_ask(conn, &send, cc, phrase, None),
        Req::NlFirst { phrase, queue_len, is_playing } => {
            nl_ask(conn, &send, cc, phrase, Some((queue_len, is_playing)))
        }
        Req::Announce(line) => announce_req(conn, &send, &line),
        Req::Go(id) => announce_req(conn, &send, &format!("nl go {id}")),
        Req::CancelAnnouncement(id) => announce_req(conn, &send, &format!("nl cancel {id}")),
        Req::AnnounceStatus => match conn.command("nl status") {
            Ok(pairs) => {
                send(RespKind::AnnounceSync(announce::from_pairs(&pairs)));
                false
            }
            // An older daemon with no desk: nothing to show.
            Err(MpdError::Ack(_)) => false,
            Err(_) => true,
        },
        Req::Egress { note, switched } => {
            // Only the daemon's own view is sent: the render thread already shows the
            // file's, and an old daemon (no `egress` verb) or an ACK leaves it be.
            if let Ok(pairs) = conn.command("egress") {
                if let Some(status) = hypodj_setup::egress::Status::from_pairs(&pairs) {
                    send(RespKind::Egress { status, note, switched });
                }
            }
            false
        }
        Req::Enqueue { uri, play } => {
            let len_before = if play {
                match cmd(conn, "status") {
                    Ok(status) => Some(
                        status
                            .iter()
                            .find(|(k, _)| k == "playlistlength")
                            .and_then(|(_, v)| v.parse::<usize>().ok())
                            .unwrap_or(0),
                    ),
                    Err(Fail::Ack(m)) => {
                        send(RespKind::Banner(hypodj_client::spoken::refused_text(m).into()));
                        return false;
                    }
                    Err(Fail::Down) => return true,
                }
            } else {
                None
            };
            match cmd(conn, &format!("add {}", quote_arg(&uri))) {
                Ok(_) => {}
                Err(Fail::Ack(m)) => {
                    send(RespKind::Banner(hypodj_client::spoken::refused_text(m).into()));
                    return false;
                }
                Err(Fail::Down) => return true,
            }
            if let Some(before) = len_before {
                let _ = conn.command(&format!("play {before}"));
            }
            refresh_after(conn, tx, epoch)
        }
        // CC requests are routed to the dedicated CC worker, never here; a stray one
        // on the command socket is a no-op (the socket must not fork a subprocess).
        Req::Cc { .. } => false,
        // Never reaches the command socket: the render thread routes it to find_tx.
        Req::Find(_) => false,
        Req::Meaning(_) => false,
        Req::Load(name) => match conn.command(&format!("load {}", quote_arg(&name))) {
            Ok(_) => refresh_after(conn, tx, epoch),
            Err(MpdError::Ack(m)) => {
                send(RespKind::Banner(hypodj_client::spoken::refusal_ack(&m).into()));
                false
            }
            Err(_) => true,
        },
        // THE ALBUMS ROOT knows what is on disk as well as what the server lists, so
        // every row can say "on disk" / "stream only", and a server that cannot be
        // reached still leaves the held albums browsable and playable instead of an
        // empty pane that reads "you have no albums".
        //
        // THE ON-DISK ROWS COME FIRST. `store albums` reads local sidecars and answers
        // at once; the server listing can hang for the daemon's whole listing budget
        // when the server is blocked (a dead VPN, a captive portal). So unless the
        // daemon already says the server is online, the held albums are shown BEFORE
        // the listing is asked, and the pane is never "loading" for longer than one
        // local round trip. The listing then replaces them (or confirms them).
        Req::Browse { target, command, path, title, restore_sel } if path == "albums/all" => {
            let held = match conn.command("store albums") {
                Ok(p) => Some(held_albums(&p)),
                Err(MpdError::Ack(_)) => None,
                Err(_) => return true,
            };
            let held_map: Option<std::collections::HashMap<String, u32>> = held.as_ref().map(|h| {
                h.iter().filter_map(|a| Some((a.uri.clone()?, a.songs))).collect()
            });
            let server = match conn.command("status") {
                Ok(p) => p.iter().find(|(k, _)| k == "X-Server").map(|(_, v)| v.clone()),
                Err(MpdError::Ack(_)) => None,
                Err(_) => return true,
            };
            let on_disk = held.as_deref().unwrap_or_default();
            if server.as_deref() != Some("online") && !on_disk.is_empty() {
                let lead = if server.as_deref() == Some("unknown") || server.is_none() {
                    "asking the server"
                } else {
                    "server unreachable"
                };
                send(RespKind::Browse {
                    target,
                    rows: held_rows(on_disk),
                    path: path.clone(),
                    title: format!("{title} - {lead}, showing {} on disk", albums_word(on_disk.len())),
                    restore_sel,
                    held: held_map.clone(),
                });
            }
            let listed = conn.command(&command);
            match listed {
                Ok(pairs) => {
                    let rows = state::parse_browse(&pairs);
                    send(RespKind::Browse { target, rows, path, title, restore_sel, held: held_map });
                    false
                }
                Err(MpdError::Ack(m)) => {
                    let reason = hypodj_client::nl::map_ack_reason(&m);
                    let on_disk = held.unwrap_or_default();
                    let title = if on_disk.is_empty() {
                        format!("{title} - could not list: {reason}")
                    } else {
                        format!("{title} - server unreachable, showing {} on disk", albums_word(on_disk.len()))
                    };
                    let rows = held_rows(&on_disk);
                    send(RespKind::Browse { target, rows, path, title, restore_sel, held: held_map });
                    false
                }
                Err(_) => true,
            }
        }
        Req::Browse { target, command, path, title, restore_sel } => match conn.command(&command) {
            Ok(pairs) => {
                let rows = state::parse_browse(&pairs);
                let title = state::listing_title(&path, title, &pairs);
                send(RespKind::Browse { target, rows, path, title, restore_sel, held: None });
                false
            }
            Err(MpdError::Ack(m)) => {
                send(RespKind::Banner(hypodj_client::spoken::refusal_ack(&m).into()));
                false
            }
            Err(_) => true,
        },
    }
}

/// One line that answers with announcement records (`plan announce`, `nl go`,
/// `nl cancel`). A refusal is said on the bar; a refused go still re-reads where the
/// announcement stands, since its countdown continues.
fn announce_req(conn: &mut MpdConn, send: &dyn Fn(RespKind) -> bool, line: &str) -> bool {
    match conn.command(line) {
        Ok(pairs) => {
            send(RespKind::Announced { recs: announce::from_pairs(&pairs), own: true });
            false
        }
        Err(MpdError::Ack(m)) => {
            send(RespKind::Banner(hypodj_client::spoken::refusal_ack(&m).into()));
            match conn.command("nl status") {
                Ok(pairs) => {
                    send(RespKind::AnnounceSync(announce::from_pairs(&pairs)));
                    false
                }
                Err(MpdError::Ack(_)) => false,
                Err(_) => true,
            }
        }
        Err(_) => true,
    }
}

/// "1 album" / "N albums".
fn albums_word(n: usize) -> String {
    if n == 1 { "1 album".to_string() } else { format!("{n} albums") }
}

/// The held albums as browse rows (an album with no uri cannot be opened, so it is
/// not a row).
fn held_rows(on_disk: &[HeldAlbum]) -> Vec<BrowseRow> {
    on_disk
        .iter()
        .filter_map(|a| {
            Some(BrowseRow {
                label: a.name.clone(),
                uri: a.uri.clone()?,
                is_dir: true,
                song_count: Some(a.songs),
                artist: None,
                album_uri: None,
                artist_uri: None, on_disk: None, starred: false,
            })
        })
        .collect()
}

/// One held album from `store albums`: its bare name, browse uri and how many of
/// its songs are on disk. Rows with no album id (`-`) carry no uri.
struct HeldAlbum {
    name: String,
    uri: Option<String>,
    songs: u32,
}

/// Zip the `store albums` record pairs into rows. Each record starts at
/// `OfflineAlbum`; the name falls back to the worded line from an older daemon.
fn held_albums(pairs: &[(String, String)]) -> Vec<HeldAlbum> {
    let mut out: Vec<HeldAlbum> = Vec::new();
    for (k, v) in pairs {
        match k.as_str() {
            "OfflineAlbum" => out.push(HeldAlbum { name: v.clone(), uri: None, songs: 0 }),
            "OfflineAlbumUri" if v != "-" => {
                if let Some(l) = out.last_mut() {
                    l.uri = Some(v.clone());
                }
            }
            "OfflineAlbumName" => {
                if let Some(l) = out.last_mut() {
                    l.name = v.clone();
                }
            }
            "OfflineAlbumSongs" => {
                if let Some(l) = out.last_mut() {
                    l.songs = v.parse().unwrap_or(0);
                }
            }
            _ => {}
        }
    }
    out
}

/// A command outcome collapsed to the two render-visible cases.
enum Fail {
    Ack(String),
    Down,
}

/// Run one command, mapping an ACK to a friendly Banner string and any transport
/// error to a drop.
fn cmd(conn: &mut MpdConn, line: &str) -> Result<Vec<(String, String)>, Fail> {
    match conn.command(line) {
        Ok(p) => Ok(p),
        Err(MpdError::Ack(m)) => Err(Fail::Ack(map_ack_reason(&m))),
        Err(_) => Err(Fail::Down),
    }
}

/// Refresh and send the resulting Snapshot after a mutation. Returns true on a drop.
fn refresh_after(conn: &mut MpdConn, tx: &Sender<Inbound>, epoch: u64) -> bool {
    match do_refresh(conn, None) {
        Ok(kind) => {
            let _ = tx.send(Inbound::Resp { epoch, kind });
            false
        }
        Err(Fail::Ack(m)) => {
            let _ = tx.send(Inbound::Resp { epoch, kind: RespKind::Banner(hypodj_client::spoken::refused_text(m).into()) });
            false
        }
        Err(Fail::Down) => true,
    }
}

/// The version-gated refresh, run on the worker so status-read-then-decide stays
/// atomic: read status + currentsong, and re-fetch the full queue ONLY when the
/// queue version differs from `known_version`.
fn do_refresh(conn: &mut MpdConn, known_version: Option<u64>) -> Result<RespKind, Fail> {
    let status = cmd(conn, "status")?;
    let current = cmd(conn, "currentsong")?;
    let now = now_playing(&status, &current);
    let version = status
        .iter()
        .find(|(k, _)| k == "playlist")
        .and_then(|(_, v)| v.parse::<u64>().ok());
    // Read on the version-gated fast path TOO: the offer expires on a volume change
    // or a transport move, neither of which bumps the playlist version, so gating the
    // badge on the queue version would leave a dead offer on screen.
    let undo = undo_offer(conn)?;
    let plans = held_plans(conn)?;
    let star_version = status
        .iter()
        .find(|(k, _)| k == "X-StarVersion")
        .and_then(|(_, v)| v.parse::<u64>().ok());
    if version.is_some() && version == known_version {
        return Ok(RespKind::Snapshot { now, queue: None, version, undo, plans, star_version });
    }
    let queue = cmd(conn, "playlistinfo")?;
    Ok(RespKind::Snapshot { now, queue: Some(parse_queue(&queue)), version, undo, plans, star_version })
}

/// The star write a command line IS, as `(uri, starred)`: `playlistadd Starred <uri>`
/// or `playlistdelete Starred <uri>`, the one wire form every star path in this
/// surface sends (the menu, `s`, `C-s` on a library song, typed fav/unfav). The uri
/// may arrive quoted (`route::unfavorite_line`).
pub(crate) fn star_write(line: &str) -> Option<(String, bool)> {
    let mut it = line.splitn(3, ' ');
    let on = match it.next()? {
        "playlistadd" => true,
        "playlistdelete" => false,
        _ => return None,
    };
    if it.next()? != "Starred" {
        return None;
    }
    let raw = it.next()?.trim();
    let uri = raw.strip_prefix('"').and_then(|r| r.strip_suffix('"')).unwrap_or(raw);
    (!uri.is_empty()).then(|| (uri.to_string(), on))
}

/// The footer's retraction offer, or None. An ACK is swallowed on purpose - an older
/// daemon has no `journal` verb, and a missing badge must never cost the now-playing
/// frame - but a TRANSPORT error still propagates, because a half-read frame leaves
/// the socket desynchronised and the worker must reconnect rather than read on.
fn undo_offer(conn: &mut MpdConn) -> Result<Option<String>, Fail> {
    match conn.command("journal") {
        Ok(pairs) => Ok(undo_badge(&parse_journal(&pairs), 'u')),
        Err(MpdError::Ack(_)) => Ok(None),
        Err(_) => Err(Fail::Down),
    }
}

/// The held plans, or none. An ACK is swallowed like `undo_offer`'s (an older daemon,
/// a refused verb): a missing held line must never cost the now-playing frame.
fn held_plans(conn: &mut MpdConn) -> Result<Vec<hypodj_client::model::HeldPlan>, Fail> {
    match conn.command("plan list") {
        Ok(pairs) => Ok(hypodj_client::model::parse_plan_list(&pairs)),
        Err(MpdError::Ack(_)) => Ok(Vec::new()),
        Err(_) => Err(Fail::Down),
    }
}

/// The idle worker: park in `idle` on the dedicated socket, pushing a Wake on every
/// change. On a transport error, back off + reconnect (never a busy-loop, never a
/// panic), and emit ONE synthetic Wake so the render thread does a catch-up refresh.
fn idle_worker(pre: Option<MpdConn>, tx: Sender<Inbound>, host: &str, port: u16, stop: Arc<AtomicBool>) {
    let mut conn = match pre {
        Some(c) => c,
        None => match reconnect(host, port, &stop, true) {
            Some(c) => c,
            None => return,
        },
    };
    // Backoff for the accept-then-close case: a socket-activated daemon restart can
    // accept the TCP connection (so `reconnect` succeeds instantly) and then drop it,
    // making `idle_once` fail immediately. Without a delay the worker would busy-loop
    // and flood the unbounded Wake channel. We back off whenever a park dies almost
    // instantly and reset once a park lives long enough to be a real connection.
    let mut backoff = BACKOFF_START;
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let parked_at = Instant::now();
        match conn.idle_on(&["player", announce::IDLE_SUBSYSTEM]) {
            Ok(changed) => {
                backoff = BACKOFF_START;
                if tx.send(Inbound::Wake(changed)).is_err() {
                    break;
                }
            }
            Err(_) => {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                // A park that barely lived is an accept-then-close flap; sleep (with
                // exponential backoff) before reconnecting so we never spin. A park
                // that lived a while is a genuine transient drop - reconnect promptly.
                if parked_at.elapsed() < BACKOFF_MAX {
                    thread::sleep(backoff);
                    backoff = (backoff * 2).min(BACKOFF_MAX);
                } else {
                    backoff = BACKOFF_START;
                }
                match reconnect(host, port, &stop, true) {
                    Some(fresh) => {
                        conn = fresh;
                        // Catch-up: coalesces into the command worker's Connected
                        // refresh, avoiding a double refetch flash.
                        if tx.send(Inbound::Wake(Vec::new())).is_err() {
                            break;
                        }
                    }
                    None => break,
                }
            }
        }
    }
}

/// The viz worker: own a dedicated socket at `port + 1`, decode each level frame
/// into the latest-wins slot, and keep `connected` in step. Connect-or-fallback: a
/// refused connect (an old daemon with no viz socket) backs off and retries, leaving
/// the slot empty so the render loop draws the decorative wave. NEVER panics, never
/// blocks the render thread (it runs on its own thread and only ever touches the
/// std-Mutex slot for the brief swap).
fn viz_worker(
    host: &str,
    mpd_port: u16,
    slot: Arc<Mutex<Option<VizSample>>>,
    connected: Arc<AtomicBool>,
    shutdown: Arc<Mutex<Option<TcpStream>>>,
    stop: Arc<AtomicBool>,
) {
    let viz_port = mpd_port.saturating_add(1);
    let mut backoff = BACKOFF_START;
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        match VizConn::connect(host, viz_port) {
            Ok(mut conn) => {
                backoff = BACKOFF_START;
                connected.store(true, Ordering::Relaxed);
                // Publish a cloned socket handle so teardown can shutdown(Both) it
                // and unblock a read parked in next_sample. Refreshed on every
                // reconnect; cleared when the connection drops below.
                if let Ok(mut g) = shutdown.lock() {
                    *g = conn.shutdown_handle().ok();
                }
                // A stop that raced the connect: honor it before parking on a read.
                if stop.load(Ordering::Relaxed) {
                    connected.store(false, Ordering::Relaxed);
                    return;
                }
                loop {
                    if stop.load(Ordering::Relaxed) {
                        connected.store(false, Ordering::Relaxed);
                        return;
                    }
                    match conn.next_sample() {
                        Ok(Some(sample)) => {
                            // Latest-wins: overwrite; lock only for the swap.
                            if let Ok(mut g) = slot.lock() {
                                *g = Some(sample);
                            }
                        }
                        // A line that did not decode: skip, keep reading.
                        Ok(None) => {}
                        // Socket closed / errored: drop to reconnect.
                        Err(_) => break,
                    }
                }
                // Disconnected: mark down and clear the stale level so the render
                // loop falls back rather than freezing on the last frame. Drop the
                // stale shutdown handle too (its socket is gone).
                connected.store(false, Ordering::Relaxed);
                if let Ok(mut g) = slot.lock() {
                    *g = None;
                }
                if let Ok(mut g) = shutdown.lock() {
                    *g = None;
                }
            }
            Err(_) => {
                // No viz socket (old daemon / refused): back off and retry, staying
                // in fallback the whole time.
                connected.store(false, Ordering::Relaxed);
            }
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }
        thread::sleep(backoff);
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

/// The art worker: fetch a cover per art-KEY change (the last blocking IO off the
/// render thread). The render thread already decided what wants art (via `art_want`),
/// so the worker unconditionally loads over the MPD albumart binary protocol using
/// the key's `file:` value - a library `song/<id>` resolves its Subsonic cover and a
/// raw stream with a recognized cover resolves the daemon-fetched remote bytes; a
/// coverless stream never reaches here (task kmrhj8m). A no-exist ACK degrades to
/// `None` inside `AlbumArt::load`. The key rides back so a late response for a
/// since-changed key is rejected by the render thread's adoption gate.
/// The find worker: one short-lived socket per query, so a slow or timed-out search
/// can never touch playback, the queue, or the command socket's ordering.
fn find_worker(rx: Receiver<Req>, tx: Sender<Inbound>, host: &str, port: u16) {
    while let Ok(req) = rx.recv() {
        let query = match req {
            Req::Find(q) => q,
            Req::Shutdown => break,
            _ => continue,
        };
        let result = run_find(host, port, &query);
        // epoch u64::MAX: the connection epoch gates responses from the COMMAND
        // socket across ITS reconnects, and the find socket has no relationship to
        // that lifecycle - a command-socket reconnect must not silently swallow
        // every future search result. Find's staleness gate is the query echo,
        // checked where the response is folded.
        let kind = RespKind::Find { query, result };
        if tx.send(Inbound::Resp { epoch: u64::MAX, kind }).is_err() {
            break;
        }
    }
}

/// How long the `/` line must stand still before its meaning is asked. Typing
/// "interstellar" asks once, not twelve times; a pause shorter than this is a
/// keystroke gap, not a question.
const MEANING_QUIET: Duration = Duration::from_millis(450);
/// The meaning reply can wait on the local model (a cold load is seconds), so its
/// read waits this long instead of the 5 s command timeout.
const MEANING_WAIT: Duration = Duration::from_secs(40);

/// The meaning worker: debounce to the latest query, then one short-lived socket per
/// ask. Never the command socket, for the same reasons as `find_worker`.
fn meaning_worker(rx: Receiver<String>, tx: Sender<Inbound>, host: &str, port: u16) {
    while let Ok(mut query) = rx.recv() {
        // Absorb the rest of the burst: only the query that stood still is asked.
        loop {
            match rx.recv_timeout(MEANING_QUIET) {
                Ok(q) => query = q,
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
        let result = MpdConn::connect(host, port)
            .map_err(|_| "could not reach the daemon".to_string())
            .and_then(|mut c| match c.command_waiting(&format!("meaning {}", quote_arg(&query)), MEANING_WAIT) {
                Ok(pairs) => Ok(crate::meaning::parse(&pairs)),
                Err(MpdError::Ack(m)) => Err(map_ack_reason(&m)),
                Err(_) => Err("meaning timed out".to_string()),
            });
        if tx.send(Inbound::Resp { epoch: u64::MAX, kind: RespKind::Meaning { query, result } }).is_err() {
            break;
        }
    }
}

/// One query round trip. Stage one asks `search any "<q>"`, which the CURRENTLY
/// DEPLOYED daemon already answers - no rebuild, no switch, no degraded mode to
/// explain. The artist rows arrive in stage two behind a `searchall` verb.
fn run_find(host: &str, port: u16, query: &str) -> Result<FindHits, String> {
    let mut conn = MpdConn::connect(host, port)
        .map_err(|_| "search unavailable - could not reach the daemon".to_string())?;
    // `searchall` (not `search any`): it returns ARTISTS and ALBUMS as well as
    // songs, and albums that match on their TITLE rather than only through a
    // matching song. There is deliberately no fallback to `search any` for an older
    // daemon: client and daemon come from the same flake input and the same
    // nixos-rebuild switch, so a client that has this cannot run against a daemon
    // that does not - which removes the entire degraded-mode branch, the
    // unknown-command retry, and the "quietly less than it claims" failure mode.
    match conn.command(&format!("searchall {}", quote_arg(query))) {
        Ok(pairs) => Ok(crate::find::parse_searchall_hits(&pairs)),
        Err(MpdError::Ack(m)) => Err(map_ack_reason(&m)),
        // A read timeout here is a SLOW QUERY, not a dropped player: say so, and say
        // what to do about it, instead of bouncing a connection the user still has.
        Err(_) => Err("search timed out - try a narrower query".to_string()),
    }
}

/// One `info` round trip per request, on its own connection.
///
/// Deliberately the simplest worker in the file: no paging, no retry, no state. A
/// failure answers with empty pairs rather than an error string, because the card's
/// honest rendering of "nothing known" and of "could not ask" is the same - and the
/// daemon already distinguishes them in the pairs when it can.
fn info_worker(rx: Receiver<Req>, tx: Sender<Inbound>, host: &str, port: u16) {
    while let Ok(req) = rx.recv() {
        let Req::Info(uri) = req else { continue };
        let pairs = MpdConn::connect(host, port)
            .and_then(|mut c| c.command(&format!("info {}", quote_arg(&uri))))
            .unwrap_or_default();
        if tx.send(Inbound::Info { uri, pairs }).is_err() {
            break;
        }
    }
}

/// One `info more` round trip per request, on its own connection.
///
/// Identical in shape to `info_worker` and deliberately a separate thread rather than a
/// shared queue: this is the slow one, and the whole reason it exists apart from the
/// base card is that it must not delay anything.
fn more_worker(rx: Receiver<Req>, tx: Sender<Inbound>, host: &str, port: u16) {
    while let Ok(req) = rx.recv() {
        let Req::InfoMore(uri) = req else { continue };
        let pairs = MpdConn::connect(host, port)
            .and_then(|mut c| c.command(&format!("info more {}", quote_arg(&uri))))
            .unwrap_or_default();
        if tx.send(Inbound::InfoMore { uri, pairs }).is_err() {
            break;
        }
    }
}

fn art_worker(rx: Receiver<(String, Option<String>)>, tx: Sender<Inbound>, host: &str, port: u16) {
    while let Ok(key) = rx.recv() {
        let art = AlbumArt::load(host, port, &key.0);
        if tx.send(Inbound::Art { key, art }).is_err() {
            break;
        }
    }
}

/// The grid's cover worker: [`art_worker`]'s shape at [`crate::art::GRID_THUMB`] px, so a
/// screen of albums costs a few hundred KB of thumbnails rather than a few MB.
///
/// It also recognises the SERVER'S PLACEHOLDER. Navidrome answers getCoverArt for an
/// album with no art with its own stock image (a blue vinyl), so "no cover" arrives as a
/// perfectly good picture, and a grid of identical vinyls says nothing. The rule: bytes
/// served for two DIFFERENT albums are not either album's cover. Both cells then fall
/// back to their sigil, which is distinct per album. The cost, named: two albums that
/// genuinely share one cover file lose it in the grid (the deck still draws it).
fn grid_art_worker(rx: Receiver<String>, tx: Sender<Inbound>, host: &str, port: u16) {
    let mut first_by_hash: std::collections::HashMap<u64, String> = Default::default();
    let mut shared: std::collections::HashSet<u64> = Default::default();
    while let Ok(uri) = rx.recv() {
        let bytes = hypodj_client::art::fetch_albumart(host, port, &uri);
        let hash = bytes.as_deref().map(crate::sigil::seed_of_bytes);
        let art = match hash {
            Some(h) if shared.contains(&h) => None,
            Some(h) => match first_by_hash.get(&h) {
                Some(first) if first != &uri => {
                    shared.insert(h);
                    let first = first.clone();
                    if tx.send(Inbound::GridArt { uri: first, art: None }).is_err() {
                        break;
                    }
                    None
                }
                _ => {
                    first_by_hash.insert(h, uri.clone());
                    bytes.as_deref().and_then(|b| AlbumArt::from_bytes(b, crate::art::GRID_THUMB))
                }
            },
            None => None,
        };
        if tx.send(Inbound::GridArt { uri, art }).is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn a_mark_reply_becomes_a_banner_so_success_is_never_silent() {
        use super::{command_reply, Reply};
        // THE silent-success hole: starring a radio track's library match succeeded and
        // nothing on screen changed at all. `mark_result` IS the sentence the human
        // reads, so it must reach the bottom bar.
        assert_eq!(
            command_reply(
                "mark",
                &pairs(&[
                    ("mark_result", "starred your copy: Takuya Nakamura - Cosmos"),
                    ("mark_kind", "track"),
                    ("mark_starred", "1"),
                ])
            ),
            Some(Reply::Banner(hypodj_client::spoken::live_text(
                "starred your copy: Takuya Nakamura - Cosmos",
            )))
        );
        // The ambiguous reply - the one that stars NOTHING - must be just as visible,
        // because it is the one asking the human for the two explicit words.
        let ambiguous = "marked, but which one: \"A - One\" started 6s ago, or \"B - Two\" \
                         which just ended - say `mark this` or `mark previous`";
        assert_eq!(
            command_reply("mark", &pairs(&[("mark_result", ambiguous), ("mark_ambiguous", "1")])),
            Some(Reply::Banner(hypodj_client::spoken::live_text(ambiguous.to_string())))
        );
    }

    #[test]
    fn a_mark_that_kept_audio_carries_the_tape_clause_verbatim_to_the_bar() {
        use super::{command_reply, Reply};
        // The press now keeps the AUDIO of what it marked, and the daemon appends what
        // it kept and how honest the boundaries are to the same sentence. The client
        // interprets none of it - `mark_tape`/`mark_tape_secs`/`mark_cut` ride along as
        // machine pairs and are deliberately NOT re-rendered here, because two places
        // phrasing the same outcome is how they come to disagree.
        let kept = "noted: NTS 2 at 23:17 - kept 5m of audio (window); `dj heard` has it";
        assert_eq!(
            command_reply(
                "mark",
                &pairs(&[
                    ("mark_result", kept),
                    ("mark_tape", "20260805-2317-nts-2-w312s"),
                    ("mark_tape_secs", "312"),
                    ("mark_cut", "window"),
                ])
            ),
            Some(Reply::Banner(hypodj_client::spoken::live_text(kept.to_string())))
        );
        // And the refusal, which is the case this whole gesture must never swallow: the
        // press could not keep audio and SAYS why.
        let refused = "noted: NTS 2 at 23:17 - no audio kept (only 3s is buffered so far)";
        assert_eq!(
            command_reply("mark", &pairs(&[("mark_result", refused)])),
            Some(Reply::Banner(hypodj_client::spoken::live_text(refused.to_string())))
        );
    }

    #[test]
    fn a_multi_line_heard_reply_goes_to_the_overlay_whole() {
        use super::{command_reply, Reply};
        // It used to show the first line plus "(+2 more - run `dj heard`)": a standing
        // instruction to leave this program to read an answer this program had already
        // been given. The tape lives in those later lines - which segment, how long, how
        // it was cut - so they are exactly the ones that were being dropped.
        let coverage = "sampled 9 times over 4h12m on NTS 2 - 1 named, 6 no-match";
        let taped = "23:17  * NTS 2  [tape 2: 5m, window]";
        assert_eq!(
            command_reply(
                "heard marks",
                &pairs(&[
                    ("heard", coverage),
                    ("heard", taped),
                    ("heard", "21:02  * Sun Ra - Space Is The Place  [tape swept]"),
                ])
            ),
            Some(Reply::Heard(vec![
                coverage.to_string(),
                taped.to_string(),
                "21:02  * Sun Ra - Space Is The Place  [tape swept]".to_string(),
            ]))
        );
        // ONE line is a whole answer on its own (a pin confirmation, an empty ledger, a
        // daemon with no tape) and belongs on the bar - opening a modal for it would
        // make the human dismiss a box to get back to a sentence.
        assert_eq!(
            command_reply("heard keep 2", &pairs(&[("heard", "kept: 20260805-2317-nts-2-w312s will not be evicted")])),
            Some(Reply::Banner(hypodj_client::spoken::live_text(
                "kept: 20260805-2317-nts-2-w312s will not be evicted",
            )))
        );
        assert_eq!(
            command_reply("heard marks", &pairs(&[("heard", "no marks recorded yet")])),
            Some(Reply::Banner(hypodj_client::spoken::live_text("no marks recorded yet")))
        );
    }

    #[test]
    fn a_heard_that_answers_nothing_says_so_instead_of_going_silent() {
        use super::{command_reply, Reply};
        // An OLD daemon has no `heard` verb behind an OK, so the reply is bare. A key
        // that asked a question and then showed nothing at all is the defect this whole
        // surface exists to end - and only the REQUEST can tell that case apart from an
        // ordinary silent verb.
        assert_eq!(
            command_reply("heard marks", &[]),
            Some(Reply::Banner(hypodj_client::spoken::live_text(
                "nothing to read back (is the daemon new enough to keep a heard ledger?)",
            )))
        );
        assert!(matches!(command_reply("heard keep 2", &[]), Some(Reply::Banner(_))));
    }

    use super::{nl_ask, MpdConn, Req, RespKind};

    /// A loopback daemon that greets like MPD and answers ONE `nl` line with `reply`,
    /// returning the line it received.
    fn nl_daemon(reply: &'static str) -> (u16, std::thread::JoinHandle<String>) {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let h = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept");
            sock.write_all(b"OK MPD 0.24.0\n").expect("greet");
            let mut rx = BufReader::new(sock.try_clone().expect("clone"));
            let mut line = String::new();
            rx.read_line(&mut line).expect("read");
            sock.write_all(reply.as_bytes()).expect("reply");
            line
        });
        (port, h)
    }

    // RULES FIRST: a phrase the daemon's rules translate is announced off the
    // daemon's own record and NEVER reaches Claude Code.
    #[test]
    fn a_rules_handled_ask_never_reaches_claude_code() {
        let (port, srv) = nl_daemon(
            "nl_id: nl-0a1b\nnl_state: announced\nnl_kind: queue\nnl_say: play 5 calmer tracks now\nnl_in_secs: 5\nOK\n",
        );
        let mut conn = MpdConn::connect("127.0.0.1", port).expect("connect");
        let (cc_tx, cc_rx) = std::sync::mpsc::channel::<Req>();
        let sent = std::cell::RefCell::new(Vec::new());
        let send = |k: RespKind| {
            sent.borrow_mut().push(k);
            true
        };
        let dropped = nl_ask(&mut conn, &send, &cc_tx, "play something calmer".into(), Some((3, true)));
        assert!(!dropped);
        assert!(srv.join().unwrap().starts_with("nl \"play something calmer\""), "the daemon read the words");
        assert!(cc_rx.try_recv().is_err(), "Claude Code was never asked");
        let sent = sent.into_inner();
        match sent.first() {
            Some(RespKind::Announced { recs, own: true }) => {
                assert_eq!(recs[0].id, "nl-0a1b");
                assert!(recs[0].is_live());
            }
            _ => panic!("the announcement reaches the board"),
        }
    }

    // A rules MISS hands the phrase (with its context) to Claude Code; a specific
    // refusal does not.
    #[test]
    fn a_rules_miss_reaches_claude_code_and_a_refusal_does_not() {
        let (port, srv) = nl_daemon("ACK [5@0] {nl} not understood\n");
        let mut conn = MpdConn::connect("127.0.0.1", port).expect("connect");
        let (cc_tx, cc_rx) = std::sync::mpsc::channel::<Req>();
        let send = |_k: RespKind| true;
        nl_ask(&mut conn, &send, &cc_tx, "put on that thing from the film".into(), Some((2, false)));
        srv.join().unwrap();
        match cc_rx.try_recv() {
            Ok(Req::Cc { phrase, queue_len, is_playing }) => {
                assert_eq!(phrase, "put on that thing from the film");
                assert_eq!((queue_len, is_playing), (2, false));
            }
            _ => panic!("the miss must reach Claude Code"),
        }

        let (port, srv) = nl_daemon("ACK [5@0] {nl} nothing to act on: nothing playing to match\n");
        let mut conn = MpdConn::connect("127.0.0.1", port).expect("connect");
        nl_ask(&mut conn, &send, &cc_tx, "something calmer".into(), Some((0, false)));
        srv.join().unwrap();
        assert!(cc_rx.try_recv().is_err(), "a real refusal is the daemon's answer, not a miss");

        // And a plain (non rules-first) ask never falls back, even on a miss.
        let (port, srv) = nl_daemon("ACK [5@0] {nl} not understood\n");
        let mut conn = MpdConn::connect("127.0.0.1", port).expect("connect");
        nl_ask(&mut conn, &send, &cc_tx, "zzz".into(), None);
        srv.join().unwrap();
        assert!(cc_rx.try_recv().is_err());
    }

    #[test]
    fn a_why_reply_opens_the_reason_panel_with_the_ask_and_evidence() {
        use super::{command_reply, Reply};
        let rec = pairs(&[
            ("jid", "5"),
            ("jdid", "added 3 tracks"),
            ("jcause", "you asked"),
            ("jask", "something calmer"),
            ("jvia", "the rules translator"),
            ("jevidence", "seed: \"Angel\" by Massive Attack"),
            ("jundoable", "1"),
        ]);
        match command_reply("why", &rec) {
            Some(Reply::Why(lines)) => {
                let all = lines.join("\n");
                assert!(all.contains("\"something calmer\" (read by the rules translator)"), "{all}");
                assert!(all.contains("Massive Attack"), "{all}");
            }
            other => panic!("expected the why panel, got {other:?}"),
        }
    }

    #[test]
    fn a_journal_reply_reaches_the_panel_and_an_empty_ring_is_still_an_answer() {
        use super::{command_reply, Reply};
        let ring = pairs(&[
            ("jid", "12"),
            ("jage", "4"),
            ("jorigin", "mcp:sess-3f2a19bc"),
            ("jact", "clear"),
            ("jdid", "cleared 7"),
            ("jundoable", "1"),
        ]);
        match command_reply("journal", &ring) {
            Some(Reply::Journal(lines)) => {
                assert_eq!(lines.len(), 1);
                // The daemon's own sentence, and the key that would retract it.
                assert!(lines[0].contains("cleared 7"), "{lines:?}");
                assert!(lines[0].contains("agent sess-3f2a19bc"), "{lines:?}");
                assert!(lines[0].contains("<- u"), "{lines:?}");
            }
            other => panic!("expected the journal panel, got {other:?}"),
        }
        // An EMPTY ring is a real answer. A key that opened nothing would read as
        // broken - the same silent-success hole `mark` shipped with.
        match command_reply("journal", &[]) {
            Some(Reply::Banner(b)) => assert!(b.text().contains("nothing to retract"), "{b:?}"),
            other => panic!("an empty ring must still say something, got {other:?}"),
        }
    }

    #[test]
    fn an_arc_listing_is_a_picker_and_a_replay_is_a_banner() {
        use super::{command_reply, Reply};
        let all = pairs(&[
            ("ArcName", "Warm Room"),
            ("arc", "Warm Room: 9 kept of 10"),
            ("ArcSession", "1"),
            ("arc", "[1] evening"),
        ]);
        match command_reply("arc all", &all) {
            Some(Reply::Arcs { rows, notes }) => {
                assert_eq!(rows, vec![("Warm Room".into(), "Warm Room: 9 kept of 10".into()), ("session 1".into(), "[1] evening".into())]);
                assert!(notes.is_empty());
            }
            other => panic!("{other:?}"),
        }
        match command_reply("arc", &pairs(&[("arc", "no listening sessions recorded yet")])) {
            Some(Reply::Arcs { rows, notes }) => assert!(rows.is_empty() && notes.len() == 1),
            other => panic!("{other:?}"),
        }
        match command_reply("arc play \"Warm Room\"", &pairs(&[("arc", "replaying \"Warm Room\": played 9")])) {
            Some(Reply::Banner(b)) => assert!(b.text().contains("played 9"), "{b:?}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_successful_undo_says_what_it_put_back() {
        use super::{command_reply, Reply};
        // The queue can look identical to a human who was not watching the moment it
        // changed, so `u` succeeding in silence is indistinguishable from `u` doing
        // nothing. The sentence is the daemon's `jdid`, verbatim.
        let done = pairs(&[("jid", "12"), ("jdid", "cleared 7")]);
        assert_eq!(
            command_reply("undo", &done),
            Some(Reply::Banner(hypodj_client::spoken::command_spoken("undo", &done).unwrap()))
        );
        // A REFUSAL is an ACK and never reaches here - it is mapped to a banner on
        // the error path - so this rule cannot dress a refusal up as a success.
        assert_eq!(command_reply("undo", &[]), None);
        // And the rule keys off the VERB, not off the pair: every `journal` row
        // carries a `jdid` too, and that reply belongs in the panel.
        let ring = pairs(&[("jid", "1"), ("jdid", "cleared 7"), ("jundoable", "1")]);
        assert!(matches!(command_reply("journal", &ring), Some(Reply::Journal(_))));
    }

    #[test]
    fn an_ordinary_verb_stays_silent() {
        use super::command_reply;
        // `play`, `next`, `setvol` answer with a bare OK and the queue is the feedback -
        // banners there would be noise, so the rule keys off the pairs, not the verb.
        assert_eq!(command_reply("play", &[]), None);
        assert_eq!(command_reply("setvol 42", &pairs(&[("volume", "42"), ("state", "play")])), None);
        // And a verb whose NAME merely starts with the same letters is not `heard`.
        assert_eq!(command_reply("heardsomething", &[]), None);
    }

    #[test]
    fn sleep_and_wake_status_answer_on_the_banner() {
        use super::{command_reply, Reply};
        let sleep = pairs(&[("sleep_remaining", "720")]);
        assert_eq!(
            command_reply("sleep", &sleep),
            Some(Reply::Banner(hypodj_client::spoken::command_spoken("sleep", &sleep).unwrap()))
        );
        let wake = pairs(&[("wake", "none")]);
        assert_eq!(
            command_reply("wake", &wake),
            Some(Reply::Banner(hypodj_client::spoken::command_spoken("wake", &wake).unwrap()))
        );
        for name in ["wind down at album end", "wind down in 5m", "winding down"] {
            let shape = hypodj_client::spoken::reply_shapes()
                .into_iter()
                .find(|s| s.name == name)
                .expect(name);
            match command_reply("winddown", &shape.pairs) {
                Some(Reply::Banner(s)) => {
                    assert_eq!(s.state, shape.state, "{name}");
                    assert_eq!(s.text(), shape.lines.join("\n"), "{name}");
                }
                other => panic!("{name}: {other:?}"),
            }
        }
        // The words appear only once the daemon has accepted the flip.
        assert_eq!(
            command_reply("random 1", &[]).map(|r| match r {
                Reply::Banner(s) => s.text(),
                other => panic!("{other:?}"),
            }),
            Some("random on".into())
        );
    }
}
