//! hypodj-tui - a basic full-screen jukebox over the shared hypodj-client. This
//! module is the RENDER thread: it owns TuiState + the terminal and does the
//! event::poll/read drain+coalesce + draw + title sync, and NEVER touches a socket.
//! All blocking network IO lives on the worker threads (see worker.rs): a COMMAND
//! worker (sole owner of the persistent command socket, so the declared
//! `nl go`/`nl cancel` still run in submit order on ONE socket), an IDLE worker (a
//! dedicated second socket that only ever issues `idle` and pushes wakes), and an
//! ART worker. The render thread sends [`worker::Req`]s and folds [`worker::Inbound`]
//! messages into TuiState - no shared mutable state, no Mutex. The pure logic lives
//! in state.rs; rendering in ui.rs.

mod album_color;
mod art;
mod find;
mod keymap;
mod meaning;
mod menu;
mod pump;
mod setup_pane;
mod sigil;
mod state;
mod support;
mod ui;
mod worker;

use std::io::{self, Stdout};
use std::net::Shutdown;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen, SetTitle,
};
use crossterm::ExecutableCommand;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use hypodj_client::config::{self, Env};
use hypodj_client::mpd::MpdError;
use hypodj_client::nl::{quote_arg, NlTranslatorPin};

use state::{coalesce_intents, Intent, Screen, TuiState};
use worker::{Inbound, Req, RespKind, Workers};

/// Render-loop poll floor. Short enough that an inbound wake/response is folded and
/// drawn within one poll cycle (imperceptible), but event::poll still parks the
/// thread when nothing is happening, so idle CPU stays negligible.
const POLL: Duration = Duration::from_millis(50);
/// The 1s live tick is demoted to a slow safety net: idle-push wakes drive liveness
/// now, so this only catches a missed wake and probes a dropped command socket.
const REFRESH_SAFETY: Duration = Duration::from_secs(5);

/// Volume detent for the knob->setvol fallback, matching the server's step.
const KNOB_STEP: i32 = 5;

fn main() {
    hypodj_client::quiet_on_broken_pipe();
    // --version/--help short-circuit before the terminal is taken over. Enriched
    // display version: base semver + commits-since-tag + git short hash on source
    // builds (bare semver otherwise).
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.first().map(String::as_str) == Some("--pump") {
        if let Err(e) = pump::run(&argv[1..]) {
            eprintln!("dj-gui --pump: {e}");
            std::process::exit(1);
        }
        return;
    }
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "-V" | "--version" => {
                println!(
                    "dj-gui {}",
                    hypodj_build_info::version(
                        env!("CARGO_PKG_VERSION"),
                        option_env!("HYPODJ_BUILD_INFO"),
                    )
                );
                return;
            }
            "-h" | "--help" => {
                println!(
                    "dj-gui - hypodj interactive TUI\n\nUSAGE:\n  dj-gui            launch the jukebox TUI\n  dj-gui --pump <script> <outdir> [world-file]\n                    headless journey driver (see pump.rs)\n\nOPTIONS:\n  -h, --help    this help\n  -V, --version print version and exit\n\nENV:\n  HYPODJ_NL_TRANSLATOR  auto|rules|claude (pin NL path; probes use rules)"
                );
                return;
            }
            _ => {}
        }
    }
    if let Err(e) = run() {
        eprintln!("hypodj-tui: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), MpdError> {
    let env = Env { get: &|k| std::env::var(k).ok() };
    let (host, port) = config::resolve(None, None, &env);
    // First run: no daemon answering AND no config for one to read. Ask for the
    // server here (the same core as `djc setup`), then wait for the daemon and carry
    // on into the jukebox. Esc skips to the jukebox; Ctrl-C quits HypoDJ.
    if let Some(cfg) = setup_pane::first_run_target(&host, port) {
        let mut terminal = setup_terminal().map_err(|e| MpdError::Io(e.to_string()))?;
        let res = first_run(&mut terminal, &env, cfg, &host, port);
        restore_terminal(&mut terminal).ok();
        if !res? {
            return Ok(());
        }
    }
    let workers = worker::spawn(&host, port)?;

    let mut terminal = setup_terminal().map_err(|e| MpdError::Io(e.to_string()))?;
    let mut state = TuiState::new();
    // Pin the NL translator path (shared with the CLI). A bad env value fails loud
    // before the alternate screen is useful, so a mistyped probe does not silently
    // take Auto and break parity.
    state.nl_translator = match NlTranslatorPin::from_process_env() {
        Ok(p) => p,
        Err(e) => return Err(MpdError::Io(e)),
    };
    // Probe the visual-system primitives once at startup (raw mode is on; the OSC 11
    // read is bounded so a non-answering terminal / tmux can never hang us). Capability
    // + truecolor come from the env only (no query). See album_color for the tmux note.
    state.image_protocol = album_color::image_protocol(&env);
    state.truecolor = album_color::truecolor(&env);
    // A slightly tolerant deadline so a slow reply over SSH still lands before we fall
    // back (a non-answering terminal still degrades within this bound - the read is a
    // single bounded poll(2), never a block). Done before the event loop starts reading
    // stdin, so the OSC answer is never interleaved with - or misparsed as - real input.
    state.term_bg = album_color::probe_bg(
        terminal.backend_mut(),
        &env,
        Duration::from_millis(150),
    );
    // Ask whether this terminal can draw images, AFTER the background probe and never
    // batched with it: two outstanding replies could interleave and neither would parse.
    // A terminal that stays silent costs us the deadline and nothing else.
    // Two SEPARATE questions, and only one of them is racy.
    //
    // DA1 is stable: the terminal either decodes sixel or it does not, and it
    // answers immediately. TIOCGWINSZ is not: a freshly mapped window reports
    // correct CHARACTER dimensions straight away but takes 20 to 100 ms to
    // report PIXEL dimensions, because the widget is not allocated yet.
    // Measured over cold launches, 4 in 6 reported 0x0 at first.
    //
    // Asking both once and storing only the combined answer meant a startup
    // that landed inside that window concluded the terminal could not draw
    // images, and - because the re-query below was gated on already having a
    // geometry - never reconsidered. One lost race disabled images for the
    // whole session. That is the "sometimes it does not render" report.
    state.sixel_supported = sixel_supported(&mut terminal);
    state.sixel_cell_px = state
        .sixel_supported
        .then(|| cell_px(&mut terminal))
        .flatten();

    // Prime the panes before the first draw: request the initial snapshot (the
    // response lands within the first few poll cycles).
    request_refresh(&workers.req_tx, &mut state);
    let _ = workers.req_tx.send(Req::AnnounceStatus);

    // The client run is recorded at start (first_seen on a first run); the one
    // mention's 60 s floor counts from here.
    let mut sup = support::SupportUi::open_default(support::today());
    let started = Instant::now();
    let mut ctx = Local { sup: &mut sup, started, host: &host, port };
    let res = event_loop(&mut terminal, &mut state, &workers, &mut ctx);

    teardown(&workers);
    restore_terminal(&mut terminal).ok();
    res
}

/// The interactive first-run pane. `Ok(true)` when the daemon answered and the
/// jukebox should open; `Ok(false)` when the person quit.
fn first_run(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    env: &Env,
    cfg: std::path::PathBuf,
    host: &str,
    port: u16,
) -> Result<bool, MpdError> {
    let io = |e: std::io::Error| MpdError::Io(e.to_string());
    let mut pane = setup_pane::SetupPane::new(cfg, std::sync::Arc::new(hypodj_setup::OsKeyring), host, port);
    pane.truecolor = album_color::truecolor(env);
    pane.bg = album_color::probe_bg(terminal.backend_mut(), env, Duration::from_millis(150));
    loop {
        pane.tick();
        if pane.connected() {
            return Ok(true);
        }
        terminal.draw(|f| pane.render(f)).map_err(io)?;
        if event::poll(POLL).map_err(io)? {
            if let Event::Key(key) = event::read().map_err(io)? {
                if key.kind == event::KeyEventKind::Press || key.kind == event::KeyEventKind::Repeat {
                    match pane.handle_key(key) {
                        setup_pane::Outcome::Quit => return Ok(false),
                        setup_pane::Outcome::Skip => return Ok(true),
                        setup_pane::Outcome::Stay => {}
                    }
                }
            }
        }
    }
}

/// What the interactive loop alone holds for support and feedback: the support
/// file's owner, the run's start (for the mention's 60 s floor), and the daemon's
/// address (the feedback draft asks it for its version and, when ticked, the journal).
struct Local<'a> {
    sup: &'a mut support::SupportUi,
    started: Instant,
    host: &'a str,
    port: u16,
}

fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    state: &mut TuiState,
    workers: &Workers,
    local: &mut Local,
) -> Result<(), MpdError> {
    let req_tx = &workers.req_tx;
    // The support fold re-reads a small file; once a second is plenty for a line
    // that waits for a minute of silence anyway.
    let mut last_support: Option<Instant> = None;
    let mut last_refresh = Instant::now();
    // The terminal title last emitted; sync only on change to avoid OSC spam on
    // every tick. Seeded to the setup_terminal() startup title.
    let mut last_title = String::from("HypoDJ");
    sync_title(terminal, state, &mut last_title);
    // Ambient-visualizer clock: a wall-clock accumulator advanced by the per-frame
    // delta ONLY while playback is `play`, so the idle bottom-bar wave drifts while
    // music flows and freezes flat when paused/stopped. It rides the existing
    // poll(POLL) cadence - one Instant delta per frame, no extra wakeups.
    let mut anim_accum = 0.0f64;
    // Free-running clock advanced EVERY frame (unlike anim_accum, which freezes when
    // paused) so the DJ "thinking..." spinner keeps rotating on a paused/stopped deck.
    let mut spin_accum = 0.0f64;
    let mut last_frame = Instant::now();
    let mut last_size = terminal.size().ok();
    let mut sixels = ui::SixelScreen::default();
    loop {
        let frame_now = Instant::now();
        let dt = frame_now.duration_since(last_frame).as_secs_f64();
        if state.now.state.as_deref() == Some("play") {
            anim_accum += dt;
        }
        spin_accum += dt;
        last_frame = frame_now;
        state.anim_secs = anim_accum;
        state.spin_secs = spin_accum;

        // Sample the latest-wins viz slot and run the ballistics envelope at the
        // render dt. When the viz socket is live we draw the REAL post-gain level
        // field; when it is absent (old daemon / refused / no frame yet) we clear
        // viz_active and the renderer falls back to the decorative wave. The slot
        // lock is held only for the brief read, never across IO or the draw.
        update_viz(state, workers, dt);

        // A resize changes the cell pixel size AND leaves the old image's cells behind,
        // so re-query the geometry and clear. Only on the edge: clearing every frame
        // would throw away the frame diff that keeps the payload from being re-sent.
        if state.sixel_cell_px.is_some() {
            let size = terminal.size().ok();
            if size != last_size {
                last_size = size;
                state.sixel_cell_px = cell_px(terminal);
                let _ = terminal.clear();
                sixels.invalidate();
            }
        } else if state.sixel_supported {
            // The terminal said it can draw images but had not published a
            // pixel geometry yet. Keep asking until it does. This is a
            // TIOCGWINSZ ioctl, no escape handshake and no possibility of
            // hanging, so retrying it per frame costs nothing worth measuring.
            if let Some(px) = cell_px(terminal) {
                state.sixel_cell_px = Some(px);
                last_size = terminal.size().ok();
                let _ = terminal.clear();
                sixels.invalidate();
            }
        }

        draw_frame(terminal, state, &mut sixels).map_err(|e| MpdError::Io(e.to_string()))?;

        // Drain ALL key events queued this frame, not just one. Holding a key
        // (autorepeat) floods events faster than one-per-frame handling drains
        // them, so they back up - a felt delay starting, and input still
        // processing after release ("it keeps scrubbing after I let go"). Draining
        // + coalescing makes a held key track the finger and stop the instant it
        // is released: the loop applies the REAL summed action, never a faked UI
        // preview.
        announce_tick(req_tx, state);
        let mut intents: Vec<Intent> = Vec::new();
        let mut quit = false;
        if event::poll(POLL).map_err(|e| MpdError::Io(e.to_string()))? {
            loop {
                if let Event::Key(key) = event::read().map_err(|e| MpdError::Io(e.to_string()))? {
                    if key.kind == event::KeyEventKind::Press
                        || key.kind == event::KeyEventKind::Repeat
                    {
                        if let Some(intent) = state.handle_key(key) {
                            if matches!(intent, Intent::Quit) {
                                quit = true;
                                break;
                            }
                            intents.push(intent);
                        }
                    }
                }
                // Stop once the queue drains; next iteration's poll(POLL) waits.
                if !event::poll(Duration::ZERO).map_err(|e| MpdError::Io(e.to_string()))? {
                    break;
                }
            }
        }
        if quit {
            break;
        }
        // Support and feedback need the terminal (the editor) or the support file, so
        // they run here, never in `dispatch` (which the headless pump shares).
        let (mine, intents): (Vec<Intent>, Vec<Intent>) = intents
            .into_iter()
            .partition(|i| {
                matches!(
                    i,
                    Intent::Feedback
                        | Intent::Supporter(_)
                        | Intent::OpenUrl(_)
                        | Intent::FeedbackLine(_)
                        | Intent::CopyDraft(_)
                )
            });
        for intent in mine {
            run_local(terminal, state, local, &mut sixels, intent);
        }
        if !intents.is_empty() {
            // Convert the coalesced intents into worker Reqs; the worker runs them off
            // the render path so a Subsonic-backed browse/enqueue never blocks input
            // or draw.
            dispatch(
                req_tx,
                &workers.cc_tx,
                &workers.find_tx,
                &workers.info_tx,
                &workers.more_tx,
                state,
                coalesce_intents(intents),
            );
            sync_title(terminal, state, &mut last_title);
        }

        // Drain the merged inbound channel: fold responses/wakes/art into TuiState.
        // Bounded (try_recv) so the loop never blocks on the worker.
        let mut got_msg = false;
        while let Ok(msg) = workers.inbound_rx.try_recv() {
            apply_inbound(req_tx, state, msg);
            got_msg = true;
        }
        if got_msg {
            sync_title(terminal, state, &mut last_title);
        }
        // Keep album art in step: on a track-uri change, ask the art worker (once).
        request_art(&workers.art_tx, state);
        // And the open card's own cover, by the same want-vs-asked diff. The card is
        // about one song and says which, so its art needs no disambiguating title the
        // way borrowing the now-playing pane did.
        request_card_art(&workers.art_tx, state);
        request_grid_art(&workers.grid_art_tx, state);
        // Stamp where the cursor is, AFTER key dispatch and after inbound responses have
        // been applied, so it records the settled row for this frame rather than an
        // intermediate one. This is the whole dwell mechanism: no timer, no tick, no
        // thread - the loop already redraws unconditionally at 50ms or better, so
        // "resting" is a comparison against this stamp.
        // Keep the album sigil in step: rebuild only when the album identity changes
        // (static, cached - never regenerated per frame).
        update_sigil(state);

        if last_support.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
            last_support = Some(Instant::now());
            local.sup.fold(state, support::today(), local.started.elapsed().as_secs());
        }

        // Safety net: an idle-push wake normally drives liveness, but a missed wake
        // or a silently-dropped command socket is caught here. request_refresh is
        // gated on the in-flight bool, so this is a cheap status+currentsong at worst.
        if last_refresh.elapsed() >= REFRESH_SAFETY {
            last_refresh = Instant::now();
            request_refresh(req_tx, state);
        }
    }
    Ok(())
}

/// Fold the latest viz level into the render state, running the asymmetric
/// attack/release envelope at the frame `dt`. Connect-or-fallback: if the viz socket
/// is not connected (old daemon / refused) `viz_active` is cleared and the renderer
/// uses the decorative wave. The envelope integrates over frames (persisted in
/// `state.viz_env`) so ~20 fps network frames render as a smooth field and a fade
/// settles on the release tau.
fn update_viz(state: &mut TuiState, workers: &Workers, dt: f64) {
    use std::sync::atomic::Ordering;
    if !workers.viz_connected.load(Ordering::Relaxed) {
        // No live socket: decay the envelope toward rest so a re-connect eases in,
        // and hand the renderer the fallback wave.
        state.viz_active = false;
        state.viz_env = state::envelope_step(state.viz_env, 0.0, dt as f32);
        return;
    }
    // Read the newest sample (lock only for the copy; never across the draw).
    let sample = workers.viz_slot.lock().ok().and_then(|g| *g);
    match sample {
        Some(s) => {
            // The TUI already knows the MPD transport state; treat anything other than
            // "play" as not-playing. This is a belt against a daemon that stops
            // emitting frames on pause/stop without a trailing resting frame (older
            // builds): without it the stale playing=true slot freezes the field lit.
            // UNKNOWN transport is NOT playing. `unwrap_or(true)` defaulted to motion
            // in exactly the window where the TUI has no status to disagree with a
            // stale `playing: true` slot - a reconnect, a dropped socket, the moment
            // before the first status lands - and a lit, bobbing field under a deck
            // that is not playing is the one reading this row must never produce.
            let transport_playing =
                state.now.state.as_deref().map(|st| st == "play").unwrap_or(false);
            let playing = s.playing && transport_playing;
            let target = state::normalize_level(s.post_gain_db());
            // Only drive up toward the target while playing; a paused/stopped daemon
            // frame (or a non-play transport) targets rest so the field settles to the
            // hairline.
            let target = if playing { target } else { 0.0 };
            state.viz_env = state::envelope_step(state.viz_env, target, dt as f32);
            state.viz_playing = playing;
            state.viz_active = true;
        }
        // Connected but no frame yet: keep the fallback until the first level lands.
        None => {
            state.viz_active = false;
        }
    }
}

/// How often the board re-reads `nl status` while something counts down. The idle
/// `announce` wake is the fast path; this catches a settle the wake missed (the
/// daemon's idle keeps no backlog), so a countdown never sits at 0 s.
const BOARD_POLL: Duration = Duration::from_secs(1);

/// Per frame: move the board's clock, let settled lines go after their linger, and
/// while anything counts down re-read where it stands at most once a [`BOARD_POLL`].
/// Shared by the interactive loop and the headless pump.
pub(crate) fn announce_tick(tx: &Sender<Req>, state: &mut TuiState) {
    let now = Instant::now();
    state.board_now = now;
    state.board.prune(now);
    let live = state.board.items().iter().any(|s| s.a.is_live() || s.a.state == "acting");
    if live && state.board_polled.is_none_or(|t| now.saturating_duration_since(t) >= BOARD_POLL) {
        state.board_polled = Some(now);
        let _ = tx.send(Req::AnnounceStatus);
    }
}

/// Convert a frame's coalesced intents into worker Reqs. Command intents are sent as
/// individual Reqs and, since a batch mutates state, ONE trailing Refresh is queued
/// after them (so a held-key burst costs N cheap commands + a single refresh).
/// Announce, go and cancel run on the ONE command socket (declared a listening
/// surface), in order.
fn dispatch(
    tx: &Sender<Req>,
    cc_tx: &Sender<Req>,
    find_tx: &Sender<Req>,
    info_tx: &Sender<Req>,
    more_tx: &Sender<Req>,
    state: &mut TuiState,
    intents: Vec<Intent>,
) {
    let mut sent_mutation = false;
    for intent in intents {
        match intent {
            Intent::Command(line) => {
                // Any other command ends "right after a remove".
                state.restore_on_undo = false;
                let _ = tx.send(Req::Command(line));
                sent_mutation = true;
            }
            // Auto is RULES FIRST everywhere: the daemon reads the phrase (and so
            // witnesses it for `why`); only its miss reaches Claude Code.
            #[cfg(feature = "cc")]
            Intent::Nl(phrase) if state.nl_translator == NlTranslatorPin::Auto => {
                let _ = tx.send(nl_first(state, phrase));
            }
            Intent::Nl(phrase) => {
                let _ = tx.send(Req::Nl(phrase));
            }
            // Routed to the DEDICATED find socket, never `tx` (the FIFO command
            // socket). Deliberately does NOT set `sent_mutation`: a query changes
            // nothing, so the trailing batch refresh must not fire for it.
            Intent::Find(query) => {
                let _ = find_tx.send(Req::Find(query));
            }
            // The same dedicated socket family; its router hands it to the debounced
            // meaning worker. Not a mutation either.
            Intent::Meaning(query) => {
                let _ = find_tx.send(Req::Meaning(query));
            }
            // Its own socket, never the FIFO command socket: a detail lookup that waits
            // on Navidrome must not head-of-line-block the refreshes that keep
            // now-playing alive.
            Intent::Info(uri) => {
                // BOTH AT ONCE, on separate sockets. They are independent - the base
                // card renders from the fast reply and the enrichment appends to it -
                // so sequencing them would only add the slow one's latency to the fast
                // one's. Neither can block the other.
                let _ = info_tx.send(Req::Info(uri.clone()));
                let _ = more_tx.send(Req::InfoMore(uri));
            }
            Intent::InfoMore(uri) => {
                let _ = more_tx.send(Req::InfoMore(uri));
            }
            Intent::Announce(line) => {
                state.restore_on_undo = false;
                let _ = tx.send(Req::Announce(line));
            }
            Intent::Go(id) => {
                if state.screen == Screen::Dj {
                    state.push_dj_log("> go now".to_string());
                }
                let _ = tx.send(Req::Go(id));
                sent_mutation = true;
            }
            Intent::CancelAnnouncement(id) => {
                if state.screen == Screen::Dj {
                    state.push_dj_log("> no".to_string());
                }
                let _ = tx.send(Req::CancelAnnouncement(id));
            }
            Intent::Refresh => request_refresh(tx, state),
            Intent::ShowScreen(screen) => show_screen(tx, state, screen),
            Intent::BrowseInto(path) => browse_into(tx, state, path),
            Intent::BrowseBack => browse_back(tx, state),
            Intent::Enqueue { uri, play } => {
                let _ = tx.send(Req::Enqueue { uri, play });
            }
            Intent::LoadPlaylist(name) => {
                let _ = tx.send(Req::Load(name));
            }
            // A QUESTION is the daemon's to answer (from live state, nothing to
            // announce); Claude only emits actions, so it would turn "what's offline"
            // into "do nothing". The one question grammar decides.
            #[cfg(feature = "cc")]
            Intent::Cc(phrase)
                if state.nl_translator == NlTranslatorPin::Auto || hypodj_nl::daemon_first(&phrase) =>
            {
                state.dj_phase = None;
                let _ = tx.send(nl_first(state, phrase));
            }
            Intent::Cc(phrase) => {
                // Send on the DEDICATED CC channel with the small context the render
                // thread already holds (queue length + is-playing).
                let _ = cc_tx.send(Req::Cc {
                    phrase,
                    queue_len: state.queue.len(),
                    is_playing: state.now.state.as_deref() == Some("play"),
                });
            }
            // The Egress page: the file's view at once (no daemon needed), then the
            // daemon's own view when it answers. Shared with the headless pump.
            Intent::EgressOpen(note) => {
                let st = state.egress_gk.status("file");
                state.open_egress(&st, note.clone());
                let _ = tx.send(Req::Egress { note, switched: None });
            }
            Intent::EgressSwitch { id, enable, retry } => egress_switch(tx, cc_tx, state, &id, enable, retry),
            // The interactive loop runs these itself (`run_local`): they need the
            // terminal or the support file, which the headless pump never touches.
            Intent::Feedback
            | Intent::Supporter(_)
            | Intent::OpenUrl(_)
            | Intent::FeedbackLine(_)
            | Intent::CopyDraft(_) => {}
            Intent::Quit => {}
        }
    }
    if sent_mutation {
        request_refresh(tx, state);
    }
}

/// Record one egress switch through the shared core, as `dj-gui`. The SAME
/// `switch_at` `djc egress` calls, so the two surfaces write the same file.
fn egress_switch(
    tx: &Sender<Req>,
    cc_tx: &Sender<Req>,
    state: &mut TuiState,
    id: &str,
    enable: bool,
    retry: Option<String>,
) {
    use hypodj_setup::egress;
    let gk = state.egress_gk.clone();
    let done = match gk.file.as_deref() {
        Some(f) => {
            let at = state.egress_now.clone().unwrap_or_else(egress::now_rfc3339);
            egress::switch_at_time(f, id, enable, egress::BY_DJ_GUI, &at)
        }
        None => Err(egress::SwitchError::Io("no config directory (set HOME or HYPODJ_EGRESS_DIR)".into())),
    };
    let done = match done {
        Ok(d) => d,
        Err(e) => {
            state.set_status(e.sentence());
            return;
        }
    };
    let armed = egress::armed(done.path, done.enabled).lines;
    let declined_ask = retry.is_some() && !done.enabled;
    match retry.filter(|_| done.enabled) {
        // The DJ View ask that needed it goes on to Claude Code now.
        Some(phrase) => {
            for l in &armed {
                if state.screen == Screen::Dj {
                    state.push_dj_log(l.clone());
                }
            }
            state.set_status(armed.join(" "));
            let _ = cc_tx.send(Req::Cc {
                phrase,
                queue_len: state.queue.len(),
                is_playing: state.now.state.as_deref() == Some("play"),
            });
        }
        None if declined_ask => {
            // Declined the DJ View ask: the off is recorded, and the DJ View stays as it is.
        }
        None => {
            let mut note = if done.enabled { Vec::new() } else { egress::echo(done.path, false).lines };
            note.extend(armed);
            state.open_egress(&gk.status("file"), note.clone());
            let _ = tx.send(Req::Egress { note, switched: Some((id.to_string(), done.enabled)) });
        }
    }
}

/// A rules-first ask, carrying the context the Claude Code worker needs if the
/// daemon's rules miss.
#[cfg(feature = "cc")]
fn nl_first(state: &TuiState, phrase: String) -> Req {
    Req::NlFirst {
        phrase,
        queue_len: state.queue.len(),
        is_playing: state.now.state.as_deref() == Some("play"),
    }
}

/// Queue a version-gated refresh, unless one is already in flight (so a wake-storm -
/// or a burst of mutations - collapses to a single refresh). Cleared when the
/// Snapshot lands.
fn request_refresh(tx: &Sender<Req>, state: &mut TuiState) {
    if state.refresh_in_flight {
        // The in-flight refresh may have read the server state before this mutation's
        // effect landed; mark dirty so the gate re-arms one catch-up refresh.
        state.refresh_dirty = true;
        return;
    }
    state.refresh_in_flight = true;
    let _ = tx.send(Req::Refresh { known_version: state.queue_version });
}

/// Clear the in-flight refresh gate as a response lands. If a wake (or a mutation)
/// was suppressed while that refresh was outstanding (`refresh_dirty`), it may not be
/// reflected in the response we just got, so re-arm exactly one catch-up refresh -
/// otherwise the lost change waits for the 5s safety net.
fn clear_refresh_gate(tx: &Sender<Req>, state: &mut TuiState) {
    state.refresh_in_flight = false;
    if state.refresh_dirty {
        state.refresh_dirty = false;
        request_refresh(tx, state);
    }
}

/// Whether the daemon's `X-Server` just moved from a known not-online word to
/// `online`. Only a KNOWN prior state counts: the first snapshot after connecting
/// (`None` before) is not a return, it is the first look.
fn server_returned(before: Option<&str>, after: Option<&str>) -> bool {
    before.is_some_and(|b| b != "online") && after == Some("online")
}

/// The server came back: an Albums root that was listed while it was gone is the
/// on-disk FALLBACK (or carries availability words from then), and nothing else
/// would ever replace it, so list the root again. Only the root, and only once it
/// was loaded: a drilled level is server data already, and an unvisited pane fetches
/// fresh on first visit anyway. The cursor stays on the row it was on.
fn refresh_albums_root(tx: &Sender<Req>, state: &mut TuiState) {
    let b = &mut state.albums;
    if !b.loaded || b.path != "albums/all" || !b.stack.is_empty() {
        return;
    }
    b.keep_uri = b.rows.get(b.selected).map(|r| r.uri.clone());
    let _ = tx.send(Req::Browse {
        target: Screen::Albums,
        command: "lsinfo albums/all".into(),
        path: "albums/all".into(),
        title: "Albums".into(),
        restore_sel: None,
    });
}

/// Switch to a screen: Queue just refreshes; a browse screen lazily fetches its root
/// on first visit (the worker runs the lsinfo/listplaylists off the render path).
fn show_screen(tx: &Sender<Req>, state: &mut TuiState, screen: Screen) {
    match screen {
        // The DJ pane shows the queue alongside; keep it live-refreshed like Queue.
        Screen::Queue | Screen::Dj => request_refresh(tx, state),
        // Find sends NOTHING on entry: a query surface with no query has nothing to
        // ask, so opening the tab is instant and never touches a socket.
        Screen::Find => {}
        Screen::Albums => {
            if !state.albums.loaded {
                // The flat A-Z index, not the newest-100 smart list: an artist whose
                // albums never entered that window was otherwise unreachable by
                // browsing. The shelves are the first row of it.
                let _ = tx.send(Req::Browse {
                    target: Screen::Albums,
                    command: "lsinfo albums/all".into(),
                    path: "albums/all".into(),
                    title: "Albums".into(),
                    restore_sel: None,
                });
            }
        }
        Screen::Artists => {
            if !state.artists.loaded {
                let _ = tx.send(Req::Browse {
                    target: Screen::Artists,
                    command: "lsinfo artists".into(),
                    path: "artists".into(),
                    title: "Artists".into(),
                    restore_sel: None,
                });
            }
        }
        Screen::Playlists => {
            if !state.playlists.loaded {
                // The server exposes only the synthetic `Starred` playlist today.
                let _ = tx.send(Req::Browse {
                    target: Screen::Playlists,
                    command: "listplaylists".into(),
                    path: String::new(),
                    title: "Playlists".into(),
                    restore_sel: None,
                });
            }
        }
    }
}

/// Drill into a browse directory: push the current level onto the nav stack now
/// (render-side), and ask the worker to fetch the children. The rows land as a
/// Browse response, applied to the target screen's list.
fn browse_into(tx: &Sender<Req>, state: &mut TuiState, path: String) {
    let target = state.screen;
    // ENTERING a Find drill from a hit row. The drill is a SEPARATE Browse layered
    // over the frozen hits, started at depth 0 with an EMPTY stack and pushing
    // nothing: at depth 0 the "parent path" would be "", and browse_back would
    // re-fetch that as `lsinfo ""` - the whole artist root - instead of returning to
    // the hits. The hits are never overwritten, so backing out is free.
    if state.screen == Screen::Find && !state.find.drilling {
        state.find.drilling = true;
        state.find.drill_loading = true;
        state.find.drill.rows.clear();
        state.find.drill.stack.clear();
        state.find.drill.selected = 0;
        state.find.drill.offset.set(0);
        state.find.drill.path = path.clone();
        state.find.drill.title = drill_title(state, &path);
        let title = state.find.drill.title.clone();
        let _ = tx.send(Req::Browse {
            target,
            command: format!("lsinfo {}", quote_arg(&path)),
            path,
            title,
            restore_sel: None,
        });
        return;
    }
    let (cur_path, cur_sel) = match state.active_browse() {
        Some(b) => (b.path.clone(), b.selected),
        None => return,
    };
    let title = drill_title(state, &path);
    if let Some(b) = state.active_browse() {
        b.stack.push((cur_path, cur_sel));
    }
    let _ = tx.send(Req::Browse {
        target,
        command: format!("lsinfo {}", quote_arg(&path)),
        path,
        title,
        restore_sel: None,
    });
}

/// Pop one browse level and ask the worker to re-fetch the parent, restoring its
/// cursor when the rows land (restore_sel).
fn browse_back(tx: &Sender<Req>, state: &mut TuiState) {
    let target = state.screen;
    let popped = state.active_browse().and_then(|b| b.stack.pop());
    let Some((path, sel)) = popped else { return };
    let title = browse_title(&path);
    let _ = tx.send(Req::Browse {
        target,
        command: format!("lsinfo {}", quote_arg(&path)),
        path,
        title,
        restore_sel: Some(sel),
    });
}

/// Title for a level being ENTERED: the label of the row the user drilled from, when
/// one on screen names `path`, so a drilled album reads "Junjo" and not its opaque
/// `album/<id>` uri. Entries that come from elsewhere (a menu "go to album" off a queue
/// row) have no such row and keep the path, which the worker then replaces from the
/// listing itself - see [`state::listing_title`].
fn drill_title(state: &mut TuiState, path: &str) -> String {
    let from_hits = (state.screen == Screen::Find)
        .then(|| state.find.hits.rows.iter().find(|r| r.uri == path).map(|r| r.label.clone()))
        .flatten();
    let from_rows = || {
        state
            .active_browse()
            .and_then(|b| b.rows.iter().find(|r| r.is_dir && r.uri == path).map(|r| r.label.clone()))
    };
    from_hits.or_else(from_rows).unwrap_or_else(|| browse_title(path))
}

/// Display title for a browse path (the Albums root gets a friendly label).
fn browse_title(path: &str) -> String {
    if path == "list/newest" {
        "Albums (newest)".to_string()
    } else if path == "artists" {
        "Artists".to_string()
    } else if path == "albums/all" {
        // The A-Z root, reached again by backing out of an album: the same title it
        // opened with, never its path.
        "Albums".to_string()
    } else {
        path.to_string()
    }
}

/// Fold one inbound worker message into TuiState. Stale responses (an older epoch,
/// from before a reconnect) are dropped; a wake enqueues a coalesced refresh; art is
/// adopted only if it still matches the current track.
fn apply_inbound(tx: &Sender<Req>, state: &mut TuiState, msg: Inbound) {
    match msg {
        Inbound::Resp { epoch, kind } => {
            if state::resp_is_stale(epoch, state.epoch) {
                return;
            }
            apply_resp(tx, state, kind);
        }
        Inbound::Wake(subsystems) => {
            // An announcement was made, lengthened or settled on some connection:
            // read where they all stand, then refresh as for any wake (a settle
            // usually changed the queue or the player too).
            if subsystems.iter().any(|s| s == hypodj_client::announce::IDLE_SUBSYSTEM) {
                let _ = tx.send(Req::AnnounceStatus);
            }
            // Any wake -> a single version-gated refresh (the daemon's idle is a
            // deliberate `changed: player` stub, so liveness rides on any-wake, not
            // on subsystem granularity). Skipped if a refresh is already in flight.
            if state::wake_wants_refresh(state.refresh_in_flight) {
                state.refresh_in_flight = true;
                let _ = tx.send(Req::Refresh { known_version: state.queue_version });
            } else {
                // A wake arrived while a refresh is already in flight: that refresh may
                // have read the server state before this change landed, so dropping the
                // wake outright would leave the now-playing stale until the 5s safety
                // net. Mark dirty; the in-flight Snapshot re-arms one catch-up refresh.
                state.refresh_dirty = true;
            }
        }
        Inbound::Info { uri, pairs } => {
            // Adopt only while the card is still open ON THIS ROW. A reply for a card
            // the user has closed, or moved off, is dropped - the `Art` gate, reused.
            if state.card_uri.as_deref() == Some(uri.as_str()) {
                let rows = state::card_rows_from_pairs(&pairs);
                if rows.is_empty() {
                    state.set_status("nothing known about that one");
                    state.card = None;
                    state.card_uri = None;
                } else {
                    state.card = Some(rows);
                }
            }
        }
        Inbound::InfoMore { uri, pairs } => {
            // APPENDS, and on an empty answer does NOTHING. Both halves matter: notes
            // and lyrics are usually absent, and a reply that closed the card or set a
            // status on "nothing found" would destroy the base answer the user already
            // has. Only the base `info` reply is allowed to conclude there is nothing.
            if state.card_uri.as_deref() == Some(uri.as_str()) {
                // Stored beside the card, not into it: the base reply replaces `card`
                // wholesale, so an enrichment that won the race would otherwise be
                // discarded. It does not require the card to exist YET, either.
                state.card_more = state::more_rows_from_pairs(&pairs);
            }
        }
        Inbound::Art { key, art } => {
            // TWO SUBJECTS share one worker, so the reply is routed by whichever still
            // wants it: the now-playing pane, or the open info card. A reply nobody
            // wants any more is dropped rather than cancelled - a superseded fetch
            // completes, costs nothing, and is discarded here.
            //
            // Each subject is checked on its own, never `else if`: when the card is
            // open on the PLAYING song both want the same key, and an `else` let the
            // pane take the reply while the card drew no cover.
            if state.card_art_key.as_ref() == Some(&key.0) {
                // The card's own cover. Keyed so a reply for a card that has since
                // closed or moved to another row is dropped rather than drawn.
                state.card_art = art.clone();
            }
            if art_want(&state.now) == Some(key.clone()) {
                state.art_album = art.as_ref().map(|_| state.album_identity());
                state.art_retry = art_retry_after(art.is_some(), state.art_retry, Instant::now());
                state.art = art;
            }
        }
        Inbound::GridArt { uri, art } => {
            state.grid_pending.remove(&uri);
            state.grid_art.insert(uri, art);
        }
        Inbound::Connected { epoch } => {
            state.epoch = epoch;
            state.mark_connected();
            let _ = tx.send(Req::AnnounceStatus);
        }
        Inbound::Disconnected => state.mark_disconnected(),
        Inbound::CcProgress(phase) => {
            // An empty phase clears the spinner line (call settled).
            state.dj_phase = if phase.is_empty() { None } else { Some(phase) };
        }
        Inbound::CcLine(line) => {
            // A discrete line (result summary / miss / error).
            state.push_dj_log(line);
        }
        Inbound::EgressNeeded { id, phrase } => {
            state.dj_phase = None;
            state.egress_needed(&id, phrase);
        }
        Inbound::CcAnnounce(line) => {
            // The settled, validated plan announces on the command socket like any
            // other request; the record lands on the board.
            state.dj_phase = None;
            let _ = tx.send(Req::Announce(line));
        }
    }
}

/// Apply a (non-stale) command-worker response to TuiState.
fn apply_resp(tx: &Sender<Req>, state: &mut TuiState, kind: RespKind) {
    match kind {
        // THE STALENESS GATE: fold only when the echoed query is the one still in
        // flight. There is no request cancellation anywhere in this codebase, so
        // submitting three queries in a row lands three responses - and only the
        // last one may be allowed to paint. Same guarantee as a generation counter,
        // no new plumbing, and the degenerate case (the same query twice) is
        // harmless because the two answers are identical.
        // A failed meaning ask leaves the jump literal-only; it says why only through
        // the absence of related rows, because the `/` line is mid-typing.
        RespKind::Meaning { query, result } => {
            if let Ok(hits) = result {
                state.fold_meaning(query, hits);
            }
        }
        RespKind::Find { query, result } => {
            let awaited = matches!(&state.find.phase, crate::find::Phase::Loading(q) if *q == query);
            if !awaited {
                return;
            }
            match result {
                Ok(hits) => {
                    let on: Vec<(String, bool)> =
                        hits.rows.iter().map(|r| (r.uri.clone(), hits.starred.contains(&r.uri))).collect();
                    state.learn_starred(on.iter().map(|(u, b)| (u.as_str(), *b)));
                    state.find.hits = hits;
                    state.find.selected = 0;
                    state.find.offset.set(0);
                    state.find.phase = crate::find::Phase::Done;
                    // Land the cursor on the results so the next keystroke acts on a
                    // hit rather than appending to the query that produced it.
                    if !state.find.hits.rows.is_empty() {
                        state.find.focus = crate::find::Focus::Results;
                    }
                }
                // The previous hits stay visible underneath a failure: they are a
                // truthful answer to a question the user asked, and re-running is
                // one Enter away.
                Err(reason) => state.find.phase = crate::find::Phase::Failed(reason),
            }
        }
        RespKind::Snapshot { now, queue, version, undo, plans, star_version } => {
            // A star write from ANY client moved the daemon's star version: the queue
            // rows' marks are now stale and no playlist version says so, so the next
            // refresh re-reads the whole queue (and with it the one starred truth).
            let stars_moved = state.star_version.is_some() && star_version != state.star_version;
            state.star_version = star_version;
            // The footer offer rides the snapshot, so it can never be older than the
            // frame it is drawn on.
            state.undo_offer = undo;
            state.held_plans = plans;
            let server_back = server_returned(state.now.server.as_deref(), now.server.as_deref());
            // Any change of the server word re-reads the WHOLE queue once: each row's
            // "on disk" / "stream only" rides `playlistinfo`, and a song the mirror
            // fetched after the last queue edit does not bump the playlist version, so
            // the version gate would keep saying "stream only" at exactly the moment
            // it matters - when the server goes and only what is on disk can play.
            let server_moved =
                state.now.server.is_some() && now.server.is_some() && state.now.server != now.server;
            match queue {
                Some(q) => {
                    // An open context menu is a SNAPSHOT of one row, and a
                    // pos-addressed target (play / delete) is only valid for the queue
                    // it was built from. A length change means rows moved under the
                    // popup, so close it rather than let it describe a row that is no
                    // longer there; dispatch additionally re-checks the uri at the
                    // snapshot pos, which catches a same-length reorder.
                    if state.menu.as_ref().is_some_and(|m| m.queue_len != q.len()) {
                        state.menu = None;
                    }
                    state.apply_snapshot(now, q);
                    state.queue_version = version;
                }
                None => state.apply_now(now),
            }
            if server_back {
                refresh_albums_root(tx, state);
            }
            if server_moved || stars_moved {
                state.queue_version = None;
                state.refresh_dirty = true;
            }
            clear_refresh_gate(tx, state);
        }
        RespKind::Starred { uri, on } => {
            state.starred.insert(uri, on);
        }
        RespKind::Announced { recs, own } => {
            let acted = recs.iter().any(|a| a.too_late());
            state.absorb_announcements(recs, own, false);
            // A go that acted changed the world: read it back now.
            if acted {
                request_refresh(tx, state);
            }
        }
        RespKind::AnnounceSync(recs) => {
            let settled = recs.iter().any(|a| a.is_terminal())
                && state.board.items().iter().any(|s| s.a.is_live());
            state.absorb_announcements(recs, false, true);
            if settled {
                request_refresh(tx, state);
            }
        }
        RespKind::Banner(reply) => {
            // A refresh that ACKed lands here (not as a Snapshot); clear the gate so a
            // rare status/currentsong ACK never permanently wedges wake-driven
            // refreshes. Clearing on an unrelated banner costs at most one extra cheap
            // refresh.
            // One reply, every part. The DJ scrollback and the status bar both keep
            // the whole utterance, so a later plan cannot erase an earlier one.
            if state.screen == Screen::Dj {
                for part in &reply.parts {
                    state.push_spoken(part.clone());
                }
            }
            state.set_reply(reply);
            clear_refresh_gate(tx, state);
        }
        RespKind::Heard(lines) => {
            // The ledger read-back, whole. It opens ON ARRIVAL rather than at the
            // keypress so the panel never stands empty around an answer still in
            // flight, and it does NOT touch the refresh gate: reading is not a mutation
            // and `heard` cannot move the queue.
            state.open_heard(lines);
        }
        RespKind::Why(lines) => state.open_why(lines),
        RespKind::Arcs { rows, notes } => state.open_arcs(rows, notes),
        RespKind::Journal(lines) => {
            // The undo ring, in the same full-frame overlay the ledger uses. Opens ON
            // ARRIVAL for the same reason: a panel that stood empty around an answer
            // still in flight reads as a broken key.
            state.open_journal(lines);
        }
        RespKind::Egress { status, mut note, switched } => {
            // The daemon's view replaces the file's, but only while the page is still
            // up and not showing an echo that waits for `y`. After a switch, the shared
            // check says whether the daemon agrees (the same notes djc, djg and djq show).
            if state.heard_open && state.panel == state::Panel::Egress && state.egress_ask.is_none() {
                if let Some((id, enabled)) = switched {
                    let check = hypodj_setup::egress::check_daemon(Some(&status), state.egress_gk.file.as_deref(), &id, enabled);
                    note.extend(check.notes);
                }
                state.open_egress(&status, note);
            }
        }
        RespKind::KnobUnknown(line) => {
            // Graceful knob -> setvol fallback: an OLD daemon ACKs `unknown command
            // "knob"`. Compute a setvol from the last-known volume so the volume keys
            // work against both old and new daemons; when the volume was never polled
            // there is no base to step from, so show a banner and skip.
            match state.now.volume {
                Some(v) if v >= 0 => {
                    let delta = if line == "knob up" { KNOB_STEP } else { -KNOB_STEP };
                    let new = (v + delta).clamp(0, 100);
                    let _ = tx.send(Req::Command(format!("setvol {new}")));
                    request_refresh(tx, state);
                }
                _ => {
                    state.set_status("volume unknown - can't step it on this older daemon")
                }
            }
        }
        RespKind::Browse { target, rows, path, title, restore_sel, held } => {
            // browse_for(Find) returns the drill ONLY while `drilling`, which is the
            // staleness gate: a drill response that lands after the user already
            // backed out is dropped here rather than left as stale rows waiting to
            // flash under the NEXT drill's title. Req::Browse carries no request
            // identity and Browse::apply latches `loaded`, so without this gate the
            // late response would silently win.
            if target == Screen::Find {
                state.find.drill_loading = false;
            }
            // Fold the fresh marks in BEFORE the (staleness-gated) apply: a drill the
            // user backed out of is dropped as a LISTING, but its rows are still what
            // the daemon just said about those songs.
            let seen: Vec<(String, bool)> =
                rows.iter().filter(|r| !r.is_dir).map(|r| (r.uri.clone(), r.starred)).collect();
            state.learn_starred(seen.iter().map(|(u, b)| (u.as_str(), *b)));
            if let Some(b) = state.browse_for(target) {
                b.apply(rows, path, title);
                b.held_known = held.is_some();
                b.held = held.unwrap_or_default();
                if let Some(sel) = restore_sel {
                    if !b.rows.is_empty() {
                        b.selected = sel.min(b.rows.len() - 1);
                    }
                }
                if let Some(uri) = b.keep_uri.take() {
                    if let Some(i) = b.rows.iter().position(|r| r.uri == uri) {
                        b.selected = i;
                    }
                }
            }
            // Offline, a fresh listing must not leave the cursor on a row that cannot
            // play.
            state.snap_cursors();
        }
    }
}

/// The art the current now-playing WANTS, as a `(file uri, cover url)` key, or
/// `None` when nothing wants art (task kmrhj8m). A library `song/<id>` wants its
/// Subsonic cover keyed `(uri, None)` - byte-identical to before. Any other uri
/// (a raw stream) wants art ONLY when a cover was recognized (`now.cover` is
/// `Some`), keyed `(uri, Some(cover))`; a coverless stream or nothing playing
/// wants nothing. This is the single source of truth the render thread and the
/// late-response adoption gate both consult, so a fetch fires exactly once per key.
fn art_want(now: &hypodj_client::model::NowPlaying) -> Option<(String, Option<String>)> {
    let uri = now.file.as_ref()?;
    if uri.starts_with("song/") {
        return Some((uri.clone(), None));
    }
    now.cover.as_ref().map(|c| (uri.clone(), Some(c.clone())))
}

/// On an art-KEY change, ask the art worker to fetch the new cover once. The art worker
/// posts the decoded cover back as an [`Inbound::Art`] carrying the key, so a late
/// response for a since-changed key is rejected.
///
/// The OUTGOING cover is held until the replacement lands, rather than cleared here.
/// Clearing on the key change was a guaranteed blank frame: the fetch is a round trip
/// through the worker, so the pane fell back to the placeholder or sigil for at least
/// one frame on every track change, and the eye reads that flash to empty and back as
/// the art breaking rather than as the art loading. Holding the previous cover for that
/// window is what every music player does, and it is the smaller lie - the pane is
/// briefly one track behind instead of briefly empty.
///
/// It also stops a TRANSIENT key from wiping the pane. `art_want` is `None` whenever
/// `currentsong` arrives without a `file` (a seek, a reconnect, a refresh that races
/// the daemon mid-change), so the old code cleared the cover and refetched it on every
/// one of those, which is the blink seen while seeking a track that never changed.
///
/// Two cases still clear, and both are honest: nothing is playing (or a coverless
/// stream) has no cover to hold FOR, and a fetch that resolves to `None` adopts that
/// `None` in the [`Inbound::Art`] arm, which drops the held cover.
fn request_art(art_tx: &Sender<(String, Option<String>)>, state: &mut TuiState) {
    request_art_at(art_tx, state, Instant::now())
}

/// Most times a failed cover fetch is asked again for one key. With the doubling from
/// [`ART_RETRY_FIRST`] that is about five minutes of trying, after which the miss is
/// taken as real (a station image that is genuinely gone).
const ART_RETRY_MAX: u32 = 6;
const ART_RETRY_FIRST: Duration = Duration::from_secs(5);

/// The retry slot after a fetch for the current key resolves: cleared on a hit,
/// otherwise the next attempt, doubling from [`ART_RETRY_FIRST`], until
/// [`ART_RETRY_MAX`] failures. `None` with failures spent means give up.
fn art_retry_after(hit: bool, prev: Option<(Instant, u32)>, now: Instant) -> Option<(Instant, u32)> {
    if hit {
        return None;
    }
    let failures = prev.map_or(0, |(_, n)| n) + 1;
    (failures <= ART_RETRY_MAX)
        .then(|| (now + ART_RETRY_FIRST.saturating_mul(1 << (failures - 1)), failures))
}

fn request_art_at(art_tx: &Sender<(String, Option<String>)>, state: &mut TuiState, now: Instant) {
    let want = art_want(&state.now);
    if state.art_req_key == want {
        // Same key: only a due retry of a failed fetch asks again. The slot keeps its
        // failure count but moves its deadline out of reach until the reply resets it,
        // so one due retry is one request, not one per frame.
        if let (Some(key), Some((at, n))) = (want, state.art_retry) {
            if now >= at {
                state.art_retry = Some((now + Duration::from_secs(3600), n));
                let _ = art_tx.send(key);
            }
        }
        return;
    }
    state.art_req_key = want.clone();
    state.art_retry = None;
    match want {
        Some(key) => {
            let _ = art_tx.send(key);
        }
        // No key wanted. Two very different situations share that shape, and only one
        // of them should clear:
        //
        // - `file` IS present, so this is a stream with no recognized cover. Genuinely
        //   coverless: holding the last album's art would leave a library cover sitting
        //   over an internet radio station indefinitely. Clear.
        // - `file` is ABSENT. Either nothing is playing, or `currentsong` raced the
        //   daemon mid-change and came back without one. Those are indistinguishable
        //   here, so hold the cover and let the next refresh settle it - a held cover
        //   costs a moment of staleness, while clearing costs the blink to empty and
        //   back that a seek should never produce.
        None => {
            if state.now.file.is_some() {
                state.art = None;
            }
        }
    }
}



/// Most grid covers kept decoded at once. At [`art::GRID_THUMB`] px one is ~110 KB, so
/// this bounds the cache near 10 MB however long the library is scrolled.
const GRID_ART_CAP: usize = 160;

/// Ask the grid art worker for every visible Albums cell that has never been asked.
///
/// The renderer records what it showed; this diffs that against what is cached or in
/// flight, so each cover is fetched once per session. Over the cap, every cover not on
/// screen is dropped (they are cheap to ask again) rather than growing without bound.
fn request_grid_art(tx: &Sender<String>, state: &mut TuiState) {
    if state.screen != Screen::Albums {
        return;
    }
    let visible = state.grid_visible.borrow().clone();
    if state.grid_art.len() > GRID_ART_CAP {
        let keep: std::collections::HashSet<&String> = visible.iter().collect();
        state.grid_art.retain(|k, _| keep.contains(k));
    }
    for uri in visible {
        if state.grid_art.contains_key(&uri) || state.grid_pending.contains(&uri) {
            continue;
        }
        if tx.send(uri.clone()).is_ok() {
            state.grid_pending.insert(uri);
        }
    }
}

/// Ask the art worker for the OPEN CARD's cover, at most once per card.
///
/// The third caller of the same shape as `request_art`: compute what the current state
/// wants, compare against what was last asked for, fire only on a change. Closing the
/// card drops the want, so nothing is fetched for a card nobody is looking at.
///
/// Only `song/<id>` can be asked for - the daemon's albumart path refuses an
/// `album/<id>` uri - and the reply is adopted only while the key still matches, so a
/// cover for a card the user has moved off is discarded rather than drawn.
fn request_card_art(art_tx: &Sender<(String, Option<String>)>, state: &mut TuiState) {
    let want = state
        .card
        .as_ref()
        .and(state.card_uri.clone())
        .filter(|u| u.starts_with("song/"));
    if state.card_art_key == want {
        return;
    }
    state.card_art_key = want.clone();
    match want {
        Some(uri) => {
            state.card_art = None;
            let _ = art_tx.send((uri, None));
        }
        None => state.card_art = None,
    }
}

/// Rebuild the album sigil when the album identity changes, so it is static per album
/// and cached (no per-frame regen). Only meaningful when no inline-image protocol is
/// available (the renderer only draws the sigil in that image-less path), but we build
/// it regardless so a capability change is cheap. The palette comes from the cover the
/// art worker already fetched (DECORATION policy inside the sigil); no cover -> a
/// hash-only identicon over the neutral palette. Nothing playing clears the sigil.
fn update_sigil(state: &mut TuiState) {
    let empty = state.now.title.is_none() && state.now.artist.is_none() && state.now.album.is_none();
    if empty {
        state.sigil = None;
        return;
    }
    let identity = sigil::album_identity(&state.now);
    // Only a cover that belongs to THIS album may colour its sigil: the held cover of
    // the album before would tint the new album's mark with the old one's palette.
    let has_art = state.art_for_now().is_some();
    if let Some(s) = &state.sigil {
        // Up to date: same album, and not still waiting to upgrade to a real palette.
        if s.identity == identity && (s.has_palette || !has_art) {
            return;
        }
    }
    let palette = state.art_for_now().map(|a| &a.palette);
    state.sigil = Some(sigil::Sigil::build(
        &identity,
        palette,
        state.term_bg,
        state.truecolor,
    ));
}

/// Emit the OSC terminal title for the current now-playing, but only when it
/// differs from `last` (deduped so the tick never spams the tty). Best-effort:
/// a failed write is swallowed - the title is cosmetic and must never break the UI.
fn sync_title(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    state: &TuiState,
    last: &mut String,
) {
    let title = ui::window_title(&state.now);
    if title != *last {
        terminal.backend_mut().execute(SetTitle(&title)).ok();
        *last = title;
    }
}

/// Quit teardown: tell the command worker to drain, set the shared stop flag, and
/// `shutdown(Both)` the stored socket handles to unblock the parked reads (idle in
/// particular). Best-effort and non-blocking: we do NOT join (a handle may be stale
/// after a worker-side reconnect); process exit reaps the IO-only threads.
fn teardown(workers: &Workers) {
    let _ = workers.req_tx.send(Req::Shutdown);
    let _ = workers.cc_tx.send(Req::Shutdown);
    workers.stop.store(true, Ordering::Relaxed);
    let _ = workers.cmd_shutdown.shutdown(Shutdown::Both);
    if let Some(h) = &workers.idle_shutdown {
        let _ = h.shutdown(Shutdown::Both);
    }
    // Unblock the viz worker if it is parked in a blocking next_sample read.
    if let Ok(g) = workers.viz_shutdown.lock() {
        if let Some(h) = g.as_ref() {
            let _ = h.shutdown(Shutdown::Both);
        }
    }
}

/// Run one support / feedback intent in the interactive loop.
fn run_local(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    state: &mut TuiState,
    local: &mut Local,
    sixels: &mut ui::SixelScreen,
    intent: Intent,
) {
    use hypodj_client::support::copy::{self, gui};
    match intent {
        Intent::Supporter(yes) => {
            local.sup.set_supporter(state, yes, support::today());
            state.open_support();
            state.set_status(if yes { copy::THANKS } else { copy::FORGOTTEN });
        }
        Intent::OpenUrl(url) => {
            if hypodj_app::support::open_uri(&url) {
                state.set_status(gui::HANDED);
            } else {
                state.set_status(format!("{} {url}", gui::NO_HANDLER));
            }
        }
        Intent::Feedback => match editor() {
            Some(editor) => match write_feedback(terminal, local, sixels, &editor) {
                Ok(Some(text)) => state.open_draft(text),
                Ok(None) => state.set_status("Nothing written; nothing sent."),
                Err(e) => state.set_status(e),
            },
            // No editor: the input line (`feedback> `) is the text area.
            None => state.open_feedback_line(),
        },
        Intent::FeedbackLine(body) => {
            let mut conn = hypodj_client::mpd::MpdConn::connect(local.host, local.port).ok();
            let ctx = draft_context(terminal, conn.as_mut());
            match hypodj_app::support::draft_text(&ctx, &body, false, &[]) {
                Some(text) => state.open_draft(text),
                None => state.set_status("Nothing written; nothing sent."),
            }
        }
        Intent::CopyDraft(text) => {
            // OSC 52: the terminal owns the clipboard, so this works over ssh and
            // spawns nothing. Only ever on the person's `c`.
            let seq = osc52(&text);
            let _ = io::Write::write_all(terminal.backend_mut(), seq.as_bytes());
            let _ = io::Write::flush(terminal.backend_mut());
            state.set_status(copy::SENT_TO_TERMINAL);
            // The draft panel covers the status bar, so the offer line in the panel
            // itself becomes the answer.
            if let Some(l) = state.heard_lines.iter_mut().find(|l| l.as_str() == copy::COPY_CHOOSER) {
                *l = copy::SENT_TO_TERMINAL.to_string();
            }
        }
        _ => {}
    }
}

/// The feedback draft: the template in `$VISUAL`/`$EDITOR` with the TUI suspended
/// (as `git commit` does), then the person's text plus, only if they ticked the box,
/// the DJ's last actions scrubbed of anything naming the server. `Ok(None)` when they
/// wrote nothing. The temp file is gone before this returns.
fn write_feedback(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    local: &Local,
    sixels: &mut ui::SixelScreen,
    editor: &str,
) -> Result<Option<String>, String> {
    use hypodj_client::feedback;
    // A short-lived socket of its own: the version now, the journal later if asked.
    let mut conn = hypodj_client::mpd::MpdConn::connect(local.host, local.port).ok();
    let ctx = draft_context(terminal, conn.as_mut());
    let draft = feedback::Draft::create(&feedback::template(&ctx))
        .map_err(|e| format!("could not write the draft: {e}"))?;
    // Hand the terminal to the editor, then take it back whatever happened.
    let _ = disable_raw_mode();
    let _ = terminal.backend_mut().execute(LeaveAlternateScreen);
    let _ = terminal.show_cursor();
    // Through sh so an EDITOR with arguments (`code --wait`) works, as git does.
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("{editor} \"$1\""))
        .arg("sh")
        .arg(draft.path())
        .status();
    let _ = enable_raw_mode();
    let _ = terminal.backend_mut().execute(EnterAlternateScreen);
    let _ = terminal.clear();
    sixels.invalidate();
    let saved = draft.read();
    drop(draft);
    let saved = match (status, saved) {
        (Ok(s), Ok(t)) if s.success() => t,
        _ => return Err("the editor did not finish; nothing was sent".to_string()),
    };
    let edited = feedback::parse_edited(&saved);
    if edited.is_untouched(&ctx) {
        return Ok(None);
    }
    let journal: Vec<String> = match (&mut conn, edited.attach_journal) {
        (Some(c), true) => c
            .command("journal")
            .map(|p| {
                hypodj_client::model::parse_journal(&p)
                    .into_iter()
                    .map(|e| hypodj_app::support::scrub(&e.did))
                    .collect()
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    Ok(Some(feedback::final_text(&edited, &journal)))
}

/// `$VISUAL`, else `$EDITOR`, when set to something.
fn editor() -> Option<String> {
    std::env::var("VISUAL")
        .ok()
        .filter(|e| !e.trim().is_empty())
        .or_else(|| std::env::var("EDITOR").ok())
        .filter(|e| !e.trim().is_empty())
}

/// The draft's context line for dj-gui: nothing beyond the five public fields.
fn draft_context(
    terminal: &Terminal<CrosstermBackend<Stdout>>,
    conn: Option<&mut hypodj_client::mpd::MpdConn>,
) -> hypodj_client::feedback::Context {
    use hypodj_client::feedback::Context;
    Context {
        version: hypodj_build_info::version(env!("CARGO_PKG_VERSION"), option_env!("HYPODJ_BUILD_INFO")),
        front_end: "dj-gui".into(),
        daemon: conn.map(|c| c.protocol_version().to_string()),
        os: Context::os_name(std::fs::read_to_string("/etc/os-release").ok().as_deref(), std::env::consts::OS),
        layout: terminal.size().ok().map(|s| format!("{}x{}", s.width, s.height)),
    }
}

/// The OSC 52 "set clipboard" sequence for `text` (standard base64).
fn osc52(text: &str) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let b = text.as_bytes();
    let mut out = String::from("\x1b]52;c;");
    for c in b.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out.push('\x07');
    out
}

fn setup_terminal() -> io::Result<Terminal<CrosstermBackend<Stdout>>> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    stdout.execute(EnterAlternateScreen)?;
    stdout.execute(SetTitle("HypoDJ"))?;
    // Restore the terminal even if a later panic unwinds past the normal teardown.
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        // Same reason as restore_terminal: clear the cover before leaving, or a panic
        // leaves an image sitting on the shell.
        let _ = std::io::Write::write_all(&mut io::stdout(), b"\x1b[2J");
        let _ = io::stdout().execute(LeaveAlternateScreen);
        // Clear the stale "HypoDJ - ..." title; the shell repaints its own on the
        // next prompt (VTE/kgx has no title stack to restore from).
        let _ = io::stdout().execute(SetTitle(""));
        prev(info);
    }));
    Terminal::new(CrosstermBackend::new(stdout))
}

/// Cell size in pixels, when the terminal can actually draw sixel at it.
///
/// Two independent questions, and BOTH have to answer yes. DA1 says the terminal
/// decodes sixel; TIOCGWINSZ says how big a cell is, which is what turns a pane in
/// cells into an image in pixels. A terminal can advertise sixel and report no pixel
/// geometry (tmux, some multiplexers), and sizing an image from a zero cell would ask
/// for a zero-pixel image.
///
/// `HYPODJ_ART_CELLS=sixel` forces it, so a terminal that draws sixel but answers DA1
/// badly is still usable without a rebuild.
/// Write one whole frame: ratatui's cell diff, then the images the screen does not
/// already show, as ONE atomic update with the cursor hidden throughout.
///
/// Why the cursor is hidden here and not left to ratatui: `Terminal::draw` writes the
/// diff with the cursor in whatever state the LAST frame left it, and only then hides
/// it or shows it at the input. On the DJ view the input owns a visible caret, so every
/// frame the terminal drew that caret hopping across each cell the frame changed (the
/// level meter, the spinner, the clock) before it settled - and the images written
/// after the draw left it parked on the art until the next frame. Hiding first,
/// writing everything, then putting the caret back where the frame asked is the only
/// order in which a visible caret is ever seen at one place. The synchronized-update
/// bracket (DEC mode 2026) lets a terminal that supports it paint the frame at once;
/// one that does not ignores the mode, and the hidden cursor alone still fixes it.
fn draw_frame<W: io::Write>(
    terminal: &mut Terminal<CrosstermBackend<W>>,
    state: &mut TuiState,
    sixels: &mut ui::SixelScreen,
) -> io::Result<()> {
    use std::io::Write as _;
    write!(terminal.backend_mut(), "\x1b[?2026h\x1b[?25l")?;
    terminal.draw(|f| ui::render(f, state))?;
    let caret = state.caret.get();
    // Images go out AFTER the frame, beside ratatui's diff rather than inside it (see
    // `TuiState::sixel_frame`), and only the ones the screen does not already show.
    // ratatui ends its draw by revealing the caret; hide it again so the images below
    // are never written past a visible cursor.
    write!(terminal.backend_mut(), "\x1b[?25l")?;
    let send = sixels.plan(state.sixel_frame.take(), state.sixel_covered.get());
    ui::emit_sixels(terminal.backend_mut(), &send)?;
    let out = terminal.backend_mut();
    if let Some((x, y)) = caret {
        // Park the caret back at the input, and only then reveal it.
        write!(out, "\x1b[{};{}H\x1b[?25h", y + 1, x + 1)?;
    }
    write!(out, "\x1b[?2026l")?;
    out.flush()
}

fn sixel_supported(terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> bool {
    crate::art::art_mode() == crate::art::ArtMode::Sixel
        || album_color::probe_sixel(terminal.backend_mut(), Duration::from_millis(150))
}

/// Pixel size of one cell, from TIOCGWINSZ. No escape handshake, so this cannot hang.
fn cell_px(terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> Option<(u16, u16)> {
    use ratatui::backend::Backend;
    let ws = terminal.backend_mut().window_size().ok()?;
    let (cols, rows) = (ws.columns_rows.width, ws.columns_rows.height);
    let (pw, ph) = (ws.pixels.width, ws.pixels.height);
    if cols == 0 || rows == 0 || pw == 0 || ph == 0 {
        return None;
    }
    Some((pw / cols, ph / rows))
}


fn restore_terminal(terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> io::Result<()> {
    disable_raw_mode()?;
    // Clear BEFORE leaving the alternate screen. An image lives in the cells it
    // covers, and leaving the alternate screen does not erase those cells, so without
    // this the last cover stays on the user's shell.
    terminal.clear().ok();
    // Neutral title on clean exit; the shell reclaims its own on the next prompt.
    terminal.backend_mut().execute(SetTitle("")).ok();
    terminal.backend_mut().execute(LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    Ok(())
}

#[cfg(test)]
mod frame_tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// A writer the test can read back while the terminal still owns it.
    #[derive(Clone, Default)]
    struct Tape(Rc<RefCell<Vec<u8>>>);
    impl io::Write for Tape {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// The DJ input's caret must never be visible while a frame is being written: the
    /// bytes of a frame show it exactly once, as the last thing, at the input.
    /// Reported live: the caret "flashing all over" the DJ view, because ratatui wrote
    /// each frame's changed cells with the caret still visible from the last frame.
    #[test]
    fn the_caret_is_hidden_while_a_frame_is_written_and_shown_once_at_the_end() {
        let mut state = TuiState::default();
        state.screen = Screen::Dj;
        state.now.state = Some("play".into());
        state.now.title = Some("Song".into());
        let tape = Tape::default();
        // A FIXED viewport: a fullscreen one asks the host terminal its size, and the
        // Nix build sandbox has none, so the frame came out empty there and no caret.
        let mut terminal = Terminal::with_options(
            CrosstermBackend::new(tape.clone()),
            ratatui::TerminalOptions { viewport: ratatui::Viewport::Fixed(ratatui::layout::Rect::new(0, 0, 80, 24)) },
        )
        .unwrap();
        let mut sixels = ui::SixelScreen::default();
        for frame in 0..3 {
            // Something on screen changes every frame, as the meter and clock do live.
            state.now.elapsed = Some(frame as f64 * 7.0);
            tape.0.borrow_mut().clear();
            draw_frame(&mut terminal, &mut state, &mut sixels).unwrap();
            let out = String::from_utf8_lossy(&tape.0.borrow()).to_string();
            let caret = state.caret.get().expect("the DJ input shows a caret");
            let show = "\x1b[?25h";
            assert!(out.starts_with("\x1b[?2026h\x1b[?25l"), "frame {frame} hides first: {out:?}");
            assert_eq!(out.matches(show).count(), 2, "ratatui's reveal and ours, frame {frame}: {out:?}");
            let tail = format!("\x1b[{};{}H{show}\x1b[?2026l", caret.1 + 1, caret.0 + 1);
            assert!(out.ends_with(&tail), "frame {frame} reveals only at the input, last: {out:?}");
            // ratatui's own reveal is immediately hidden again before anything else.
            let first = out.find(show).unwrap();
            let after = &out[first + show.len()..];
            let hide_next = after.find("\x1b[?25l").unwrap();
            assert!(!after[..hide_next].chars().any(|c| c.is_alphanumeric() && !c.is_ascii_digit() && c != 'H'), "nothing is drawn while ratatui's reveal stands: {:?}", &after[..hide_next]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    // ── egress: the page, the once-only ask, and parity with djc ─────────────

    fn egress_tmp(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("dj-gui-egress-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.join(hypodj_setup::egress::FILE)
    }

    fn press(state: &mut TuiState, tx: &mpsc::Sender<Req>, cc: &mpsc::Sender<Req>, c: char) {
        let k = crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Char(c), crossterm::event::KeyModifiers::NONE);
        let mut k = k;
        if c.is_ascii_uppercase() {
            k.modifiers = crossterm::event::KeyModifiers::SHIFT;
        }
        if let Some(i) = state.handle_key(k) {
            let (f, a, b) = (mpsc::channel().0, mpsc::channel().0, mpsc::channel().0);
            dispatch(tx, cc, &f, &a, &b, state, vec![i]);
        }
    }

    fn gui_state(file: &std::path::Path) -> TuiState {
        let mut s = TuiState::new();
        s.egress_gk = hypodj_setup::egress::Gatekeeper::at(file);
        s
    }

    #[test]
    fn egress_page_lists_every_path_off_and_an_enable_waits_for_y() {
        let file = egress_tmp("page");
        let (tx, rx) = mpsc::channel::<Req>();
        let (cc, _cc_rx) = mpsc::channel::<Req>();
        let mut st = gui_state(&file);
        press(&mut st, &tx, &cc, 'E');
        assert!(st.heard_open && st.panel == state::Panel::Egress);
        assert!(matches!(rx.try_recv(), Ok(Req::Egress { .. })), "the daemon's view is asked for");
        // The page is the core's words, numbered: every core status line is on it.
        let core = st.egress_gk.status("file").lines();
        for l in &core {
            assert!(st.heard_lines.iter().any(|x| x.ends_with(l.as_str())), "missing core line {l:?}");
        }
        assert_eq!(st.egress_targets.len(), hypodj_setup::egress::gated_ids().count());
        assert!(st.egress_targets.iter().all(|(_, on)| !on));
        // `1` (listenbrainz, off) shows the echo and changes nothing.
        press(&mut st, &tx, &cc, '1');
        assert!(st.egress_ask.is_some());
        let echo = hypodj_setup::egress::echo(hypodj_setup::egress::info("listenbrainz").unwrap(), true).lines;
        assert_eq!(&st.heard_lines[..echo.len()], &echo[..]);
        assert!(!file.exists());
        // Any key but `y` keeps it off.
        press(&mut st, &tx, &cc, 'n');
        assert!(!file.exists());
        assert!(hypodj_setup::egress::gate_at(Some(&file), "listenbrainz").is_err());
        // `E`, `1`, `y` turns it on; the page comes back with the row on.
        press(&mut st, &tx, &cc, 'E');
        press(&mut st, &tx, &cc, '1');
        press(&mut st, &tx, &cc, 'y');
        assert!(hypodj_setup::egress::gate_at(Some(&file), "listenbrainz").is_ok());
        assert_eq!(hypodj_setup::egress::load(&file).unwrap().entries["listenbrainz"].by, "dj-gui");
        assert_eq!(st.egress_targets[0], ("listenbrainz".to_string(), true));
        // `1` again turns it off at once (no yes for less egress).
        press(&mut st, &tx, &cc, '1');
        assert!(hypodj_setup::egress::gate_at(Some(&file), "listenbrainz").is_err());
    }

    #[test]
    fn egress_page_shows_claudes_terms_under_its_numbered_row() {
        let file = egress_tmp("terms");
        let mut st = gui_state(&file);
        let status = st.egress_gk.status("file");
        st.open_egress(&status, Vec::new());
        let n = st.egress_targets.iter().position(|(id, _)| id == hypodj_setup::egress::CLAUDE).unwrap() + 1;
        let at = st.heard_lines.iter().position(|l| l.starts_with(&format!("{n}  claude "))).unwrap();
        assert_eq!(st.heard_lines[at + 1].trim(), hypodj_setup::egress::CLAUDE_TERMS);
        // The page carries every core listing line, terms included, in order.
        let core = st.egress_gk.status("file").lines();
        let page: Vec<&str> = st.heard_lines.iter().map(|l| l.as_str()).collect();
        let mut i = 0;
        for l in &core {
            i += page[i..].iter().position(|x| x.ends_with(l.as_str())).unwrap_or_else(|| panic!("missing {l:?}")) + 1;
        }
    }

    #[test]
    fn a_dj_ask_that_needs_claude_asks_once_then_only_refuses() {
        let file = egress_tmp("ask");
        let (tx, _rx) = mpsc::channel::<Req>();
        let (cc, cc_rx) = mpsc::channel::<Req>();
        let mut st = gui_state(&file);
        st.screen = Screen::Dj;
        apply_inbound(&tx, &mut st, Inbound::EgressNeeded { id: "claude".into(), phrase: "something mellow".into() });
        assert!(st.egress_ask.is_some(), "the first need asks");
        assert!(st.heard_lines.iter().any(|l| l.contains("Anthropic")));
        press(&mut st, &tx, &cc, 'n');
        assert!(file.exists(), "the decline is remembered");
        let e = &hypodj_setup::egress::load(&file).unwrap().entries["claude"];
        assert!(!e.enabled);
        assert!(cc_rx.try_recv().is_err(), "declined: nothing goes to Claude Code");
        // The second need this run does not ask again: the refusal sentence is the answer.
        apply_inbound(&tx, &mut st, Inbound::EgressNeeded { id: "claude".into(), phrase: "again".into() });
        assert!(st.egress_ask.is_none() && !st.heard_open);
        let sentence = hypodj_setup::egress::refusal_sentence("claude");
        assert!(st.dj_log.iter().any(|l| l.contains(&sentence)), "{:?}", st.dj_log);
        // A fresh run does not ask again: the decline was remembered (once ever).
        let mut st = gui_state(&file);
        st.screen = Screen::Dj;
        apply_inbound(&tx, &mut st, Inbound::EgressNeeded { id: "claude".into(), phrase: "third".into() });
        assert!(st.egress_ask.is_none() && !st.heard_open, "asked once ever");
        // With the remembered decline cleared, a fresh run asks, and `y` arms.
        std::fs::remove_file(&file).unwrap();
        let mut st = gui_state(&file);
        st.screen = Screen::Dj;
        apply_inbound(&tx, &mut st, Inbound::EgressNeeded { id: "claude".into(), phrase: "something mellow".into() });
        press(&mut st, &tx, &cc, 'y');
        assert!(hypodj_setup::egress::gate_at(Some(&file), "claude").is_ok());
        match cc_rx.try_recv() {
            Ok(Req::Cc { phrase, .. }) => assert_eq!(phrase, "something mellow"),
            _ => panic!("the ask that needed it goes on to Claude Code"),
        }
    }

    /// The DJ View's one-time `claude` ask has three answers, and only an explicit
    /// one is saved. `y` (lowercase, the one confirm key) saves on and sends the
    /// phrase on; `n`, `N` and `Esc` save an explicit off; any other key (a stray
    /// letter, `Enter`, which is not the confirm key) writes nothing, keeps Claude
    /// off, shows only the refusal sentence, is not asked again this run, and is
    /// asked again in a fresh state (the next launch).
    #[test]
    fn the_claude_ask_saves_only_an_explicit_answer() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use hypodj_setup::egress;
        let sentence = egress::refusal_sentence(egress::CLAUDE);
        let need = |st: &mut TuiState, tx: &mpsc::Sender<Req>, phrase: &str| {
            apply_inbound(tx, st, Inbound::EgressNeeded { id: egress::CLAUDE.into(), phrase: phrase.into() });
        };
        let key = |st: &mut TuiState, tx: &mpsc::Sender<Req>, cc: &mpsc::Sender<Req>, k: KeyEvent| {
            if let Some(i) = st.handle_key(k) {
                let (f, a, b) = (mpsc::channel().0, mpsc::channel().0, mpsc::channel().0);
                dispatch(tx, cc, &f, &a, &b, st, vec![i]);
            }
        };
        let fresh = |file: &std::path::Path| {
            let mut st = gui_state(file);
            st.screen = Screen::Dj;
            st
        };
        let k = |c: KeyCode, m: KeyModifiers| KeyEvent::new(c, m);
        // Explicit answers.
        for (tag, ev, on) in [
            ("y", k(KeyCode::Char('y'), KeyModifiers::NONE), Some(true)),
            ("n", k(KeyCode::Char('n'), KeyModifiers::NONE), Some(false)),
            ("shift-n", k(KeyCode::Char('N'), KeyModifiers::SHIFT), Some(false)),
            ("esc", k(KeyCode::Esc, KeyModifiers::NONE), Some(false)),
            ("stray", k(KeyCode::Char('x'), KeyModifiers::NONE), None),
            ("enter", k(KeyCode::Enter, KeyModifiers::NONE), None),
            ("space", k(KeyCode::Char(' '), KeyModifiers::NONE), None),
        ] {
            let file = egress_tmp(&format!("ask3-{tag}"));
            let (tx, _rx) = mpsc::channel::<Req>();
            let (cc, cc_rx) = mpsc::channel::<Req>();
            let mut st = fresh(&file);
            need(&mut st, &tx, "something mellow");
            assert!(st.egress_ask.is_some(), "{tag}: the first need asks");
            // The ask names all three answers, in the core's words.
            for w in [egress::CHOICE_ON, egress::CHOICE_OFF, egress::CHOICE_LATER] {
                assert!(st.heard_lines.iter().any(|l| l.ends_with(w)), "{tag}: {w} missing from {:?}", st.heard_lines);
            }
            // And names every key that says no: `N` and `Esc` as well as `n`.
            let no = format!("n, N or Esc  {}", egress::CHOICE_OFF);
            assert!(st.heard_lines.iter().any(|l| l.contains(&no)), "{tag}: {no:?} missing from {:?}", st.heard_lines);
            key(&mut st, &tx, &cc, ev);
            assert!(st.egress_ask.is_none() && !st.heard_open, "{tag}: the ask closes");
            match on {
                Some(on) => {
                    let e = &egress::load(&file).unwrap().entries[egress::CLAUDE];
                    assert_eq!((e.enabled, e.by.as_str()), (on, egress::BY_DJ_GUI), "{tag}");
                    assert_eq!(matches!(cc_rx.try_recv(), Ok(Req::Cc { .. })), on, "{tag}: only a yes reaches Claude Code");
                    // Decided: a fresh launch does not ask again.
                    let mut again = fresh(&file);
                    need(&mut again, &tx, "later");
                    assert!(again.egress_ask.is_none(), "{tag}: an explicit answer is not asked again");
                }
                None => {
                    assert!(!file.exists(), "{tag}: an unanswered ask writes no file");
                    assert!(egress::gate_at(Some(&file), egress::CLAUDE).is_err(), "{tag}: Claude stays off");
                    assert!(cc_rx.try_recv().is_err(), "{tag}: nothing goes to Claude Code");
                    assert!(st.dj_log.iter().any(|l| l.contains(&sentence)), "{tag}: {:?}", st.dj_log);
                    // Not asked again this run: the refusal sentence is the whole answer.
                    let before = st.dj_log.len();
                    need(&mut st, &tx, "again");
                    assert!(st.egress_ask.is_none() && !st.heard_open, "{tag}: no nagging within a run");
                    assert!(st.dj_log[before..].iter().any(|l| l.contains(&sentence)), "{tag}");
                    assert!(!file.exists(), "{tag}");
                    // A fresh state (the next launch) asks again.
                    let mut next = fresh(&file);
                    need(&mut next, &tx, "next launch");
                    assert!(next.egress_ask.is_some() && next.heard_open, "{tag}: asked again next launch");
                }
            }
        }
    }

    /// PARITY of the trash door's row: the daemon's view of `[acquire.door]` (not
    /// configured, then configured) reaches `djc egress` (text and `--json`) and the
    /// dj-gui page through the worker pump as the same row and the same words.
    #[test]
    fn the_trash_door_row_is_the_daemons_view_on_djc_and_dj_gui() {
        use hypodj_setup::egress;
        for has in [false, true] {
            let f = egress_tmp(&format!("door-{has}"));
            let mut dgk = egress::Gatekeeper::at(&f);
            dgk.configured.insert(egress::TRASH_DOOR, has);
            let pairs = dgk.status("daemon").to_pairs();
            // djc, text and JSON.
            let djc = |args: &[&str]| -> String {
                let mut out = Vec::new();
                let p = pairs.clone();
                let daemon = move || Some(p.clone());
                let code = {
                    let mut io = hypodj_cli::egress::Io {
                        out: &mut out,
                        ansi: hypodj_style::Ansi::off(),
                        daemon: &daemon,
                        gatekeeper: egress::Gatekeeper::at(&f),
                        now: None,
                    };
                    hypodj_cli::egress::run(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>(), &mut io)
                };
                assert_eq!(code, 0);
                String::from_utf8(out).unwrap()
            };
            let j: serde_json::Value = serde_json::from_str(djc(&["--json"]).trim()).unwrap();
            let djc_row = j["paths"].as_array().unwrap().iter().find(|p| p["id"] == egress::TRASH_DOOR).unwrap().clone();
            let text = djc(&[]);
            let djc_line = text.lines().find(|l| l.starts_with(egress::TRASH_DOOR)).unwrap().to_string();
            // dj-gui: the page, then the worker's reply as the pump delivers it.
            let (tx, _rx) = mpsc::channel::<Req>();
            let (cc, _cc_rx) = mpsc::channel::<Req>();
            let mut st = gui_state(&f);
            press(&mut st, &tx, &cc, 'E');
            let status = egress::Status::from_pairs(&pairs).unwrap();
            let epoch = st.epoch;
            apply_inbound(&tx, &mut st, Inbound::Resp { epoch, kind: RespKind::Egress { status: status.clone(), note: Vec::new(), switched: None } });
            let gui_line = st.heard_lines.iter().find(|l| l.trim_start().starts_with(egress::TRASH_DOOR)).unwrap().trim_start().to_string();
            assert_eq!(gui_line, djc_line, "has={has}");
            let gui_row = status.to_json()["paths"].as_array().unwrap().iter().find(|p| p["id"] == egress::TRASH_DOOR).unwrap().clone();
            assert_eq!(gui_row, djc_row, "has={has}");
            let want = if has { "configured" } else { "not configured" };
            assert_eq!(djc_row["state"], want);
            assert!(djc_line.contains(want) && djc_line.contains("[acquire.door] ssh"), "{djc_line}");
        }
    }

    /// PARITY of the daemon check: after the same switch against the same running
    /// daemon, djc, the dj-gui page and the djg/djq page (hypodj-app) show the same
    /// notes, for a daemon that reads another file and for one whose environment
    /// opt-out still wins.
    #[test]
    fn the_daemon_check_notes_are_the_same_on_every_surface() {
        use hypodj_setup::egress::{self, Legacy, Source};
        let mut env_off = Legacy::default();
        env_off.off.insert(egress::LISTENBRAINZ, Source::Environment);
        for (tag, elsewhere, legacy) in [("elsewhere", true, Legacy::default()), ("refuses", false, env_off)] {
            let ours = |surface: &str| egress_tmp(&format!("notes-{tag}-{surface}"));
            let daemon_file = |own: &std::path::Path| {
                if elsewhere { egress_tmp(&format!("notes-{tag}-daemon")) } else { own.to_path_buf() }
            };
            // djc
            let f = ours("djc");
            let df = daemon_file(&f);
            let lg = legacy.clone();
            let daemon = move || Some(egress::status_at(Some(&df), &lg, "daemon").to_pairs());
            let mut out = Vec::new();
            {
                let mut io = hypodj_cli::egress::Io {
                    out: &mut out,
                    ansi: hypodj_style::Ansi::off(),
                    daemon: &daemon,
                    gatekeeper: egress::Gatekeeper::at(&f),
                    now: None,
                };
                let code = hypodj_cli::egress::run(&["enable".into(), "listenbrainz".into(), "--yes".into()], &mut io);
                assert_eq!(code, if elsewhere { 5 } else { 6 });
            }
            let djc_out = String::from_utf8(out).unwrap();
            let want = egress::check_daemon(
                Some(&egress::status_at(Some(&daemon_file(&f)), &legacy, "daemon")),
                Some(&f),
                egress::LISTENBRAINZ,
                true,
            )
            .notes;
            assert_eq!(want.len(), 1, "{tag}");
            assert!(djc_out.contains(&want[0]), "djc {tag}: {djc_out}");
            // dj-gui: the keys, then the worker's reply carrying the daemon's view.
            let f = ours("gui");
            let (tx, rx) = mpsc::channel::<Req>();
            let (cc, _cc_rx) = mpsc::channel::<Req>();
            let mut st = gui_state(&f);
            for k in ['E', '1', 'y'] {
                press(&mut st, &tx, &cc, k);
            }
            let (note, switched) = rx
                .try_iter()
                .filter_map(|r| match r {
                    Req::Egress { note, switched: Some(s) } => Some((note, Some(s))),
                    _ => None,
                })
                .last()
                .expect("the switch asks for the daemon's view");
            let status = egress::status_at(Some(&daemon_file(&f)), &legacy, "daemon");
            let epoch = st.epoch;
            apply_inbound(&tx, &mut st, Inbound::Resp { epoch, kind: RespKind::Egress { status, note, switched } });
            let want_gui = egress::check_daemon(
                Some(&egress::status_at(Some(&daemon_file(&f)), &legacy, "daemon")),
                Some(&f),
                egress::LISTENBRAINZ,
                true,
            )
            .notes;
            let gui_notes: Vec<String> = st.heard_lines.iter().filter(|l| want_gui.contains(l)).cloned().collect();
            assert_eq!(gui_notes, want_gui, "dj-gui {tag}: {:?}", st.heard_lines);
            // djg / djq (hypodj-app).
            let f = ours("app");
            let df = daemon_file(&f);
            let lg = legacy.clone();
            let mut page = hypodj_app::egress::Page::open(
                egress::Gatekeeper::at(&f),
                egress::BY_DJG,
                Box::new(move || Some(egress::status_at(Some(&df), &lg, "daemon").to_pairs())),
            );
            page.toggle(egress::LISTENBRAINZ, true);
            page.confirm();
            let want_app = egress::check_daemon(
                Some(&egress::status_at(Some(&daemon_file(&f)), &legacy, "daemon")),
                Some(&f),
                egress::LISTENBRAINZ,
                true,
            )
            .notes;
            assert!(page.said.ends_with(&want_app), "app {tag}: {:?}", page.said);
            // Same words everywhere once the per-surface file names are set aside.
            let strip = |v: &[String], f: &std::path::Path, d: &std::path::Path| -> Vec<String> {
                v.iter().map(|l| l.replace(&d.display().to_string(), "<daemon>").replace(&f.display().to_string(), "<ours>")).collect()
            };
            let fd = ours("djc");
            let fg = ours("gui");
            let fa = ours("app");
            assert_eq!(strip(&want, &fd, &daemon_file(&fd)), strip(&want_gui, &fg, &daemon_file(&fg)), "{tag}");
            assert_eq!(strip(&want, &fd, &daemon_file(&fd)), strip(&want_app, &fa, &daemon_file(&fa)), "{tag}");
        }
    }

    /// PARITY: the same enable/disable sequence through `djc egress` and through the
    /// dj-gui keys writes the same consent file (byte for byte once the surface name
    /// in `by` is set aside) and the same `djc egress --json`.
    #[test]
    fn djc_and_dj_gui_write_the_same_consent() {
        const AT: &str = "2026-12-07T12:00:00Z";
        let (a, b) = (egress_tmp("parity-djc"), egress_tmp("parity-gui"));
        let djc = |args: &[&str]| -> (i32, String) {
            let mut out = Vec::new();
            let none = || None;
            let code = {
                let mut io = hypodj_cli::egress::Io {
                    out: &mut out,
                    ansi: hypodj_style::Ansi::off(),
                    daemon: &none,
                    gatekeeper: hypodj_setup::egress::Gatekeeper::at(&a),
                    now: Some(AT.to_string()),
                };
                hypodj_cli::egress::run(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>(), &mut io)
            };
            (code, String::from_utf8(out).unwrap())
        };
        // djc: echo without --yes, then arm two, then drop one.
        assert_eq!(djc(&["enable", "listenbrainz"]).0, 3);
        assert_eq!(djc(&["enable", "listenbrainz", "--yes"]).0, 0);
        assert_eq!(djc(&["enable", "stations", "--yes"]).0, 0);
        assert_eq!(djc(&["disable", "listenbrainz"]).0, 0);
        // dj-gui: the same sequence by keys (`1` listenbrainz, `4` stations).
        let (tx, _rx) = mpsc::channel::<Req>();
        let (cc, _cc_rx) = mpsc::channel::<Req>();
        let mut st = gui_state(&b);
        st.egress_now = Some(AT.to_string());
        for k in ['E', '1', 'n', 'E', '1', 'y', '4', 'y', '1'] {
            press(&mut st, &tx, &cc, k);
        }
        let fa = std::fs::read_to_string(&a).unwrap();
        let fb = std::fs::read_to_string(&b).unwrap();
        assert!(fb.contains("by = \"dj-gui\"") && fa.contains("by = \"djc\""));
        assert_eq!(fb.replace("by = \"dj-gui\"", "by = \"djc\""), fa, "consent files differ");
        let json = |f: &std::path::Path| {
            let mut j = hypodj_setup::egress::Gatekeeper::at(f).status("file").to_json();
            j["file"] = serde_json::Value::Null;
            for p in j["paths"].as_array_mut().unwrap() {
                if p["by"] == "dj-gui" {
                    p["by"] = "djc".into();
                }
            }
            j
        };
        assert_eq!(json(&a), json(&b));
        // And `djc egress --json` itself reads the dj-gui file the same way.
        let (code, out) = {
            let mut out = Vec::new();
            let none = || None;
            let code = {
                let mut io = hypodj_cli::egress::Io {
                    out: &mut out,
                    ansi: hypodj_style::Ansi::off(),
                    daemon: &none,
                    gatekeeper: hypodj_setup::egress::Gatekeeper::at(&b),
                    now: Some(AT.to_string()),
                };
                hypodj_cli::egress::run(&["--json".to_string()], &mut io)
            };
            (code, String::from_utf8(out).unwrap())
        };
        assert_eq!(code, 0);
        let mut got: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
        got["file"] = serde_json::Value::Null;
        for p in got["paths"].as_array_mut().unwrap() {
            if p["by"] == "dj-gui" {
                p["by"] = "djc".into();
            }
        }
        assert_eq!(got, json(&a));
    }

    /// A drilled album is titled by its NAME, never its opaque uri. Reported from a
    /// live screenshot whose Albums pane header read "album/0R99v..." over Junjo's
    /// tracks: `browse_title` returned the path verbatim for every non-root level.
    #[test]
    fn drilling_an_album_row_titles_the_pane_with_the_rows_label() {
        let (tx, rx) = mpsc::channel::<Req>();
        let mut state = TuiState::new();
        state.screen = Screen::Albums;
        state.albums.rows = state::parse_browse(&[
            ("directory".into(), "album/0R99v5y8Ta6qQroEdhZXY6".into()),
            ("Album".into(), "Junjo".into()),
        ]);
        browse_into(&tx, &mut state, "album/0R99v5y8Ta6qQroEdhZXY6".into());
        match rx.try_recv().unwrap() {
            Req::Browse { title, .. } => assert_eq!(title, "Junjo"),
            _ => panic!("expected a browse request"),
        }
        // No row on screen names it (a "go to album" off a queue row): the request
        // keeps the path, and the worker names it from the listing.
        browse_into(&tx, &mut state, "album/elsewhere".into());
        match rx.try_recv().unwrap() {
            Req::Browse { title, .. } => assert_eq!(title, "album/elsewhere"),
            _ => panic!("expected a browse request"),
        }
    }

    #[test]
    fn every_handler_shape_renders_through_apply_resp() {
        use hypodj_client::spoken::{speak_shape, reply_shapes};
        use hypodj_style::State;
        use ratatui::style::{Color, Modifier};

        let (tx, _rx) = mpsc::channel::<Req>();
        let mut state = TuiState::new();
        state.screen = Screen::Queue;
        state.truecolor = true;
        assert_eq!(
            state.term_bg.source,
            hypodj_style::BgSource::DarkDefault,
            "the fallback room is not a reported background"
        );

        for shape in reply_shapes() {
            let spoken = speak_shape(&shape);
            apply_resp(&tx, &mut state, RespKind::Banner(spoken.clone().into()));
            assert_eq!(state.status_state, Some(shape.state), "{}", shape.name);
            assert_eq!(
                state.status_msg.as_deref(),
                Some(spoken.text()).as_deref(),
                "{}",
                shape.name
            );
            if spoken.text().is_empty() {
                continue;
            }
            let first = spoken.lines.first().map(String::as_str).unwrap_or("");
            let needle: String = first.chars().take(40).collect();
            let (text, style) = frame_style(&state, needle.trim());
            assert!(text.contains(needle.trim()), "{}\n{text}", shape.name);
            match shape.state {
                State::Live => {
                    assert_eq!(style.fg, Some(Color::Reset), "live under the fallback is Reset");
                    assert!(style.add_modifier.contains(Modifier::BOLD), "{}", shape.name);
                }
                State::Refused => {
                    assert_eq!(style.fg, Some(Color::Reset), "{}", shape.name);
                    assert!(!style.add_modifier.contains(Modifier::BOLD), "{}", shape.name);
                }
                State::Armed => {
                    let ember = hypodj_style::ratatui::ember_color(state.term_bg, true);
                    assert_eq!(style.fg, Some(ember), "{}", shape.name);
                }
                _ => {}
            }
        }
    }

    fn frame_style(state: &TuiState, needle: &str) -> (String, ratatui::style::Style) {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| ui::render(f, state)).unwrap();
        let buf = terminal.backend().buffer().clone();
        let text = (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        let want: Vec<char> = needle.chars().collect();
        for y in 0..buf.area.height {
            let line: Vec<char> = (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol().chars().next().unwrap_or(' '))
                .collect();
            if let Some(x) = line.windows(want.len()).position(|w| w == want.as_slice()) {
                return (text, buf[(x as u16, y)].style());
            }
        }
        panic!("{needle:?} is not on screen:\n{text}");
    }

    fn pairs(raw: &[(&str, &str)]) -> Vec<(String, String)> {
        raw.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// A Find hit's menu said "star" for a starred song: the target hardcoded
    /// `starred: false` and the hit's `X-Starred` was parsed and dropped.
    #[test]
    fn o_on_a_starred_find_hit_offers_unstar() {
        let (tx, _rx) = mpsc::channel::<Req>();
        let mut state = TuiState::new();
        state.screen = state::Screen::Find;
        state.find.phase = crate::find::Phase::Loading("sweden".into());
        let hits = crate::find::parse_searchall_hits(&pairs(&[
            ("file", "song/5"),
            ("Title", "Sweden"),
            ("X-Starred", "1"),
            ("file", "song/6"),
            ("Title", "Wet Hands"),
        ]));
        apply_resp(&tx, &mut state, RespKind::Find { query: "sweden".into(), result: Ok(hits) });
        state.find.selected = 0;
        assert!(state.cursor_target().unwrap().starred, "the starred hit says so");
        state.find.selected = 1;
        assert!(!state.cursor_target().unwrap().starred);
    }

    /// A browse row keeps the mark it was LISTED with; starring that song as it plays
    /// (`O`) must reach `o` on the row too, not wait for the album to be listed again.
    #[test]
    fn o_on_a_browse_row_follows_a_star_made_after_the_listing() {
        let (tx, _rx) = mpsc::channel::<Req>();
        let mut state = TuiState::new();
        state.screen = state::Screen::Albums;
        let rows = state::parse_browse(&pairs(&[("file", "song/7"), ("Title", "Haggstrom")]));
        apply_resp(
            &tx,
            &mut state,
            RespKind::Browse {
                target: state::Screen::Albums,
                rows,
                path: "album/1".into(),
                title: "C418".into(),
                restore_sel: None,
                held: None,
            },
        );
        assert!(!state.cursor_target().unwrap().starred);
        state.apply_now(hypodj_client::model::NowPlaying {
            file: Some("song/7".into()),
            starred: true,
            ..Default::default()
        });
        assert!(state.cursor_target().unwrap().starred, "the row follows the playing song's heart");
    }

    /// The offline Albums fallback is replaced by the server's list the moment the
    /// daemon reports the server back, with the cursor kept on its album; a snapshot
    /// that stays offline, or the first look after connecting, asks for nothing.
    #[test]
    fn the_albums_fallback_relists_when_the_server_returns() {
        use hypodj_client::model::NowPlaying;
        let (tx, rx) = mpsc::channel::<Req>();
        let mut state = TuiState::new();
        let snap = |server: &str| RespKind::Snapshot {
            now: NowPlaying { server: Some(server.into()), ..NowPlaying::default() },
            queue: None,
            version: None,
            undo: None,
            plans: Vec::new(),
            star_version: None,
        };
        let row = |uri: &str| state::BrowseRow {
            label: uri.into(),
            uri: uri.into(),
            is_dir: true,
            song_count: Some(3),
            artist: None,
            album_uri: None,
            artist_uri: None, on_disk: None, starred: false,
        };
        apply_resp(&tx, &mut state, snap("unreachable"));
        state.albums.apply(vec![row("album/held")], "albums/all".into(), "Albums".into());
        apply_resp(&tx, &mut state, snap("no-network"));
        let reqs: Vec<Req> = rx.try_iter().collect();
        assert!(!reqs.iter().any(|r| matches!(r, Req::Browse { .. })), "still offline");
        // But the server word moved, so the whole queue (its on-disk words) is re-read.
        assert!(
            reqs.iter().any(|r| matches!(r, Req::Refresh { known_version: None })),
            "a moved server word forces a full queue read"
        );
        apply_resp(&tx, &mut state, snap("online"));
        let asked: Vec<_> = rx
            .try_iter()
            .filter_map(|r| match r {
                Req::Browse { path, .. } => Some(path),
                _ => None,
            })
            .collect();
        assert_eq!(asked, vec!["albums/all".to_string()]);
        // The server list lands with the held album second; the cursor follows it.
        let held = Some(std::collections::HashMap::from([("album/held".to_string(), 3u32)]));
        apply_resp(
            &tx,
            &mut state,
            RespKind::Browse {
                target: Screen::Albums,
                rows: vec![row("album/a-stream"), row("album/held")],
                path: "albums/all".into(),
                title: "Albums".into(),
                restore_sel: None,
                held,
            },
        );
        assert_eq!(state.albums.rows.len(), 2);
        assert_eq!(state.albums.rows[state.albums.selected].uri, "album/held");
        // Online to online is not a return.
        apply_resp(&tx, &mut state, snap("online"));
        assert!(!rx.try_iter().any(|r| matches!(r, Req::Browse { .. })));
        // Nor is the first look: a fresh state has no prior word.
        assert!(!server_returned(None, Some("online")));
    }

    #[test]
    fn a_long_mark_reaches_the_bar_through_apply_resp() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;
        let (tx, _rx) = mpsc::channel::<Req>();
        let mut state = TuiState::new();
        let sentence = "noted: NTS 2 at 23:17 - kept 5m of audio (window); `dj heard` has it";
        let pairs = [("mark_result".into(), sentence.to_string())];
        let super::worker::Reply::Banner(spoken) =
            super::worker::command_reply("mark", &pairs).expect("mark speaks")
        else {
            panic!("mark is a banner");
        };
        apply_resp(&tx, &mut state, RespKind::Banner(spoken.into()));
        let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();
        terminal.draw(|f| ui::render(f, &state)).unwrap();
        let buf = terminal.backend().buffer().clone();
        let rows: Vec<String> = (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        let flat = rows.join("\n");
        assert!(flat.contains("kept 5m of audio"), "{flat}");
        assert!(flat.contains("heard` has it"), "{flat}");
        let head = rows.iter().position(|r| r.contains("kept 5m of audio")).unwrap();
        let tail = rows.iter().position(|r| r.contains("heard` has it")).unwrap();
        assert_eq!(tail, head + 1, "{rows:#?}");
    }

    fn live_rec(id: &str, say: &str) -> hypodj_client::announce::Announcement {
        hypodj_client::announce::Announcement {
            id: id.into(),
            state: "announced".into(),
            kind: "playback".into(),
            say: say.into(),
            will: vec![say.into()],
            at: "2026-12-15T21:04:13Z".into(),
            in_secs: 5,
            ..Default::default()
        }
    }

    fn frame_of(state: &TuiState, w: u16, h: u16) -> String {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| ui::render(f, state)).unwrap();
        let buf = terminal.backend().buffer().clone();
        (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The strip: the sentence and a live countdown on every screen, the keys that
    /// answer it, then the terminal line once it settles.
    #[test]
    fn the_announcement_strip_counts_down_and_settles() {
        let (tx, _rx) = mpsc::channel::<Req>();
        for screen in [Screen::Queue, Screen::Dj] {
            let mut state = TuiState::new();
            state.screen = screen;
            let t0 = state.board_now;
            apply_resp(&tx, &mut state, RespKind::Announced { recs: vec![live_rec("nl-a1", "fade out over 30 seconds, then pause")], own: true });
            let f = frame_of(&state, 100, 30);
            assert!(f.contains("fade out over 30 seconds, then pause, in 5 s, at "), "{screen:?}:\n{f}");
            assert!(f.contains("esc: no") && f.contains("enter: go now"), "{screen:?}:\n{f}");
            state.board_now = t0 + Duration::from_millis(1200);
            let f = frame_of(&state, 100, 30);
            assert!(f.contains("pause, in 4 s, at "), "ticks on the surface clock:\n{f}");
            let mut done = live_rec("nl-a1", "fade out over 30 seconds, then pause");
            done.state = "cancelled".into();
            done.by = Some("cancel".into());
            apply_resp(&tx, &mut state, RespKind::AnnounceSync(vec![done]));
            let f = frame_of(&state, 100, 30);
            assert!(f.contains("cancelled: fade out over 30 seconds, then pause"), "{screen:?}:\n{f}");
            assert!(!f.contains("enter: go now"), "nothing left to answer:\n{f}");
        }
    }

    /// `u` right after a remove-from-library ACTED sends `restore`; once, and only
    /// until another command goes out.
    #[test]
    fn u_right_after_a_library_remove_restores_it() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let (tx, rx) = mpsc::channel::<Req>();
        let (cc_tx, _cc_rx) = mpsc::channel::<Req>();
        let (find_tx, _find_rx) = mpsc::channel::<Req>();
        let (info_tx, _info_rx) = mpsc::channel::<Req>();
        let (more_tx, _more_rx) = mpsc::channel::<Req>();
        let mut state = TuiState::new();
        state.now.file = Some("song/abc".into());
        state.input = "remove".into();
        state.mode = crate::state::Mode::Command;
        let i = state.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(i, Some(Intent::Nl("remove song/abc from the library".into())), "remove announces");
        let mut rec = live_rec("nl-r1", "remove \"Ether\" from the library (A/b.flac), into the trash for 30 days");
        rec.kind = "library".into();
        apply_resp(&tx, &mut state, RespKind::Announced { recs: vec![rec.clone()], own: true });
        assert!(!state.restore_on_undo, "nothing moved yet");
        rec.state = "acted".into();
        apply_resp(&tx, &mut state, RespKind::AnnounceSync(vec![rec]));
        assert!(state.restore_on_undo);
        let u = || KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE);
        let i = state.handle_key(u());
        assert_eq!(i, Some(Intent::Command("restore".into())));
        let i = state.handle_key(u());
        assert_eq!(i, Some(Intent::Command("undo".into())), "only once");
        // Another command in between ends it.
        state.restore_on_undo = true;
        dispatch(&tx, &cc_tx, &find_tx, &info_tx, &more_tx, &mut state, vec![Intent::Command("next".into())]);
        assert_eq!(state.handle_key(u()), Some(Intent::Command("undo".into())));
        drop(rx);
    }

    /// Enter on a live announcement sends `nl go` once on the command socket, and Esc
    /// sends `nl cancel`; on the DJ screen each is echoed into the chat at once.
    #[test]
    fn enter_goes_and_esc_cancels_through_the_command_socket() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let (tx, rx) = mpsc::channel::<Req>();
        let (cc_tx, _cc_rx) = mpsc::channel::<Req>();
        let (find_tx, _find_rx) = mpsc::channel::<Req>();
        let (info_tx, _info_rx) = mpsc::channel::<Req>();
        let (more_tx, _more_rx) = mpsc::channel::<Req>();
        let mut state = TuiState::new();
        state.screen = Screen::Dj;
        apply_resp(&tx, &mut state, RespKind::Announced { recs: vec![live_rec("nl-a1", "add 5 calmer tracks")], own: true });
        let go = state.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)).expect("go");
        dispatch(&tx, &cc_tx, &find_tx, &info_tx, &more_tx, &mut state, vec![go]);
        assert!(state.dj_log.iter().any(|l| l.contains("> go now")), "echoed to chat");
        let no = state.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)).expect("cancel");
        dispatch(&tx, &cc_tx, &find_tx, &info_tx, &more_tx, &mut state, vec![no]);
        assert!(state.dj_log.iter().any(|l| l.contains("> no")));
        let reqs: Vec<Req> = rx.try_iter().collect();
        assert_eq!(reqs.iter().filter(|r| matches!(r, Req::Go(id) if id == "nl-a1")).count(), 1);
        assert_eq!(reqs.iter().filter(|r| matches!(r, Req::CancelAnnouncement(id) if id == "nl-a1")).count(), 1);
    }

    // ── art-request key gating (task kmrhj8m) ───────────────────────────────

    fn np(file: Option<&str>, cover: Option<&str>) -> hypodj_client::model::NowPlaying {
        hypodj_client::model::NowPlaying {
            file: file.map(str::to_string),
            cover: cover.map(str::to_string),
            ..Default::default()
        }
    }

    fn pal() -> crate::album_color::Palette {
        crate::album_color::Palette { vibrant: [1, 2, 3], muted: [4, 5, 6], swatches: vec![[1, 2, 3]] }
    }

    #[test]
    fn a_track_change_holds_the_outgoing_cover_instead_of_blinking_to_empty() {
        // The reported symptom: the pane shows the empty placeholder and then the real
        // cover on every switch. Clearing on the key change guaranteed it, because the
        // replacement only arrives after a round trip through the art worker.
        let (tx, rx) = mpsc::channel::<(String, Option<String>)>();
        let mut state = TuiState::new();
        state.now = np(Some("song/1"), None);
        request_art(&tx, &mut state);
        let _ = rx.try_iter().count();
        state.art = Some(crate::art::AlbumArt::for_test(pal()));

        // Next track: the request goes out and the OLD cover stays on screen.
        state.now = np(Some("song/2"), None);
        request_art(&tx, &mut state);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), vec![("song/2".into(), None)]);
        assert!(state.art.is_some(), "no blank frame while the new cover is fetched");
    }

    #[test]
    fn a_currentsong_without_a_file_does_not_wipe_the_cover() {
        // A seek does not change the track, but a `currentsong` that races the daemon
        // mid-change comes back with no `file`, which flips the art key to None. Wiping
        // on that is the blink seen while seeking a track that never changed.
        let (tx, rx) = mpsc::channel::<(String, Option<String>)>();
        let mut state = TuiState::new();
        state.now = np(Some("song/1"), None);
        request_art(&tx, &mut state);
        let _ = rx.try_iter().count();
        state.art = Some(crate::art::AlbumArt::for_test(pal()));

        state.now = np(None, None); // the transient
        request_art(&tx, &mut state);
        assert!(state.art.is_some(), "a transient missing file holds the cover");
        assert!(rx.try_iter().next().is_none(), "and asks for nothing");

        // It settles back to the same track: still no refetch, still the same cover.
        state.now = np(Some("song/1"), None);
        request_art(&tx, &mut state);
        assert!(state.art.is_some());
    }

    #[test]
    fn a_genuinely_coverless_stream_does_clear_the_held_cover() {
        // The other half: `file` IS present and has no cover, so there is nothing
        // incoming. Holding would leave a library cover sitting over a radio station.
        let (tx, rx) = mpsc::channel::<(String, Option<String>)>();
        let mut state = TuiState::new();
        state.now = np(Some("song/1"), None);
        request_art(&tx, &mut state);
        let _ = rx.try_iter().count();
        state.art = Some(crate::art::AlbumArt::for_test(pal()));

        state.now = np(Some("https://s/live"), None);
        request_art(&tx, &mut state);
        assert!(state.art.is_none(), "a coverless stream clears the held cover");
        assert!(rx.try_iter().next().is_none());
    }

    #[test]
    fn an_enrichment_that_arrives_first_is_not_lost_by_the_base_reply() {
        use std::sync::mpsc::channel;
        let (tx, _rx) = channel::<Req>();
        let mut state = TuiState::new();
        state.card_uri = Some("song/1".to_string());
        state.card = Some(vec![(String::new(), "looking it up...".to_string())]);

        // ENRICHMENT FIRST.
        apply_inbound(
            &tx,
            &mut state,
            Inbound::InfoMore {
                uri: "song/1".to_string(),
                pairs: vec![("X-Lyric".to_string(), "a line of it".to_string())],
            },
        );
        assert!(!state.card_more.is_empty(), "held beside the card, not inside it");

        // THEN the base reply, which replaces `card` wholesale.
        apply_inbound(
            &tx,
            &mut state,
            Inbound::Info {
                uri: "song/1".to_string(),
                pairs: vec![
                    ("Title".to_string(), "Heroes".to_string()),
                    ("X-Plays".to_string(), "3".to_string()),
                ],
            },
        );
        let card = state.card.as_ref().expect("the base reply opened the card");
        assert!(card.iter().any(|(_, v)| v == "Heroes"), "base rows present");
        assert!(
            !state.card_more.is_empty(),
            "and the enrichment SURVIVED the replacement - this is the whole point"
        );

        // A reply for a DIFFERENT row is dropped rather than attached to this card.
        apply_inbound(
            &tx,
            &mut state,
            Inbound::InfoMore {
                uri: "song/999".to_string(),
                pairs: vec![("X-Lyric".to_string(), "wrong song".to_string())],
            },
        );
        assert!(
            !state.card_more.iter().any(|(_, v)| v == "wrong song"),
            "a stale reply never lands on the open card"
        );
    }

    #[test]
    fn art_want_keys_library_stream_and_coverless() {
        // A library song wants its Subsonic cover keyed (uri, None) - unchanged.
        assert_eq!(art_want(&np(Some("song/42"), None)), Some(("song/42".into(), None)));
        // The song/ path is cover-less by key, ignoring any stray cover pair.
        assert_eq!(
            art_want(&np(Some("song/42"), Some("https://x/y.jpg"))),
            Some(("song/42".into(), None))
        );
        // A stream WITH a recognized cover wants (uri, Some(cover)).
        assert_eq!(
            art_want(&np(Some("https://s/live"), Some("https://x/y.jpg"))),
            Some(("https://s/live".into(), Some("https://x/y.jpg".into())))
        );
        // A coverless stream wants nothing; nothing playing wants nothing.
        assert_eq!(art_want(&np(Some("https://s/live"), None)), None);
        assert_eq!(art_want(&np(None, None)), None);
    }

    #[test]
    fn backing_out_to_the_albums_root_titles_it_albums_not_its_path() {
        assert_eq!(browse_title("albums/all"), "Albums");
        assert_eq!(browse_title("list/newest"), "Albums (newest)");
    }

    #[test]
    fn request_grid_art_asks_each_visible_album_once() {
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let mut state = TuiState::new();
        state.screen = Screen::Albums;
        *state.grid_visible.borrow_mut() = vec!["album/1".into(), "album/2".into()];
        request_grid_art(&tx, &mut state);
        request_grid_art(&tx, &mut state);
        let asked: Vec<String> = rx.try_iter().collect();
        assert_eq!(asked, ["album/1", "album/2"], "in flight is not asked again");
        state.grid_pending.remove("album/1");
        state.grid_art.insert("album/1".into(), None);
        request_grid_art(&tx, &mut state);
        assert_eq!(rx.try_iter().count(), 0, "an answered None is not asked again");
        state.screen = Screen::Queue;
        *state.grid_visible.borrow_mut() = vec!["album/9".into()];
        request_grid_art(&tx, &mut state);
        assert_eq!(rx.try_iter().count(), 0, "off the Albums tab nothing is asked");
    }

    #[test]
    fn a_failed_cover_is_asked_again_on_the_same_key_then_given_up() {
        let (tx, rx) = mpsc::channel::<(String, Option<String>)>();
        let mut state = TuiState::new();
        state.now = np(Some("https://s/live"), Some("https://x/a.jpg"));
        let t0 = Instant::now();
        request_art_at(&tx, &mut state, t0);
        assert_eq!(rx.try_iter().count(), 1);
        // The fetch misses: a retry is scheduled, not a give-up.
        state.art_retry = art_retry_after(false, state.art_retry, t0);
        request_art_at(&tx, &mut state, t0 + Duration::from_secs(4));
        assert_eq!(rx.try_iter().count(), 0, "not before the backoff");
        request_art_at(&tx, &mut state, t0 + Duration::from_secs(5));
        assert_eq!(rx.try_iter().count(), 1, "the same key is asked again");
        request_art_at(&tx, &mut state, t0 + Duration::from_secs(6));
        assert_eq!(rx.try_iter().count(), 0, "one request per due retry, not per frame");
        // A hit clears it; a key change resets it.
        assert_eq!(art_retry_after(true, state.art_retry, t0), None);
        let mut slot = None;
        for _ in 0..ART_RETRY_MAX {
            slot = art_retry_after(false, slot, t0);
            assert!(slot.is_some());
        }
        assert_eq!(art_retry_after(false, slot, t0), None, "gives up after the cap");
    }

    #[test]
    fn request_art_fires_once_per_key_transition() {
        let (tx, rx) = mpsc::channel::<(String, Option<String>)>();
        let mut state = TuiState::new();

        // A coverless stream sends nothing and stores no key.
        state.now = np(Some("https://s/live"), None);
        request_art(&tx, &mut state);
        assert!(rx.try_iter().next().is_none(), "a coverless stream sends nothing");
        assert_eq!(state.art_req_key, None);

        // Cover appears mid-track: exactly one request, key stored, stale art cleared.
        state.art = Some(crate::art::AlbumArt::for_test(pal()));
        state.now = np(Some("https://s/live"), Some("https://x/a.jpg"));
        request_art(&tx, &mut state);
        let sent: Vec<_> = rx.try_iter().collect();
        assert_eq!(sent, vec![("https://s/live".into(), Some("https://x/a.jpg".into()))]);
        // The cover is HELD across a key change now, not cleared: clearing here was a
        // guaranteed blank frame on every track change. It is dropped when the fetch
        // resolves (the Inbound::Art arm adopts None) or when the new track is a
        // genuinely coverless stream, both covered below.
        assert!(state.art.is_some(), "the outgoing cover is held until the new one lands");

        // The same key again fires no new request (never per frame).
        request_art(&tx, &mut state);
        assert!(rx.try_iter().next().is_none(), "no refetch on an unchanged key");

        // A re-identify swaps the cover on the SAME uri: exactly one new request.
        state.now = np(Some("https://s/live"), Some("https://x/b.jpg"));
        request_art(&tx, &mut state);
        let sent2: Vec<_> = rx.try_iter().collect();
        assert_eq!(sent2, vec![("https://s/live".into(), Some("https://x/b.jpg".into()))]);
    }

    #[test]
    fn a_failed_cover_fetch_is_retried_on_the_same_key() {
        let (tx, rx) = mpsc::channel::<(String, Option<String>)>();
        let mut state = TuiState::new();
        state.now = np(Some("https://s/live"), Some("https://x/a.jpg"));
        let t0 = Instant::now();
        request_art_at(&tx, &mut state, t0);
        assert_eq!(rx.try_iter().count(), 1);
        // The fetch misses: a retry is scheduled, not before it is due.
        state.art_retry = art_retry_after(false, state.art_retry, t0);
        request_art_at(&tx, &mut state, t0 + Duration::from_secs(1));
        assert_eq!(rx.try_iter().count(), 0, "not before the backoff");
        request_art_at(&tx, &mut state, t0 + ART_RETRY_FIRST);
        assert_eq!(rx.try_iter().count(), 1, "the same key is asked again");
        request_art_at(&tx, &mut state, t0 + ART_RETRY_FIRST);
        assert_eq!(rx.try_iter().count(), 0, "one request per due retry, not per frame");
        // A hit clears it; ART_RETRY_MAX misses give up.
        assert_eq!(art_retry_after(true, state.art_retry, t0), None);
        let mut slot = None;
        for _ in 0..ART_RETRY_MAX {
            slot = art_retry_after(false, slot, t0);
            assert!(slot.is_some());
        }
        assert_eq!(art_retry_after(false, slot, t0), None);
    }

    #[test]
    fn late_art_with_stale_key_is_rejected() {
        let (tx, _rx) = mpsc::channel::<Req>();
        let mut state = TuiState::new();
        state.now = np(Some("https://s/live"), Some("https://x/b.jpg"));
        // A late response for the OLD cover of the same stream uri is discarded.
        let stale = ("https://s/live".to_string(), Some("https://x/a.jpg".to_string()));
        apply_inbound(
            &tx,
            &mut state,
            Inbound::Art { key: stale, art: Some(crate::art::AlbumArt::for_test(pal())) },
        );
        assert!(state.art.is_none(), "a stale-key art is not adopted");
        // The response for the CURRENT key is adopted.
        let cur = ("https://s/live".to_string(), Some("https://x/b.jpg".to_string()));
        apply_inbound(
            &tx,
            &mut state,
            Inbound::Art { key: cur, art: Some(crate::art::AlbumArt::for_test(pal())) },
        );
        assert!(state.art.is_some(), "the current-key art is adopted");
    }

    #[test]
    fn the_info_card_on_the_playing_song_gets_its_cover_too() {
        let (tx, _rx) = mpsc::channel::<Req>();
        let mut state = TuiState::new();
        state.now.file = Some("song/7".to_string());
        state.card_art_key = Some("song/7".to_string());
        apply_inbound(
            &tx,
            &mut state,
            Inbound::Art {
                key: ("song/7".to_string(), None),
                art: Some(crate::art::AlbumArt::for_test(pal())),
            },
        );
        assert!(state.art.is_some(), "the now-playing pane adopts the cover");
        assert!(state.card_art.is_some(), "the card on the same song adopts it as well");
    }

    /// Approach A headless key pump (see docs/product/agent-driven-surface-tests):
    /// KeyEvents into handle_key, dispatch onto the REAL worker, drain inbounds
    /// through apply_inbound exactly like the live loop, then assert daemon truth.
    /// Headless (TestBackend only, no DISPLAY), silent (a fake MPD deck, never the
    /// live daemon or real audio), rules pinned via the state field (the hermetic
    /// twin of HYPODJ_NL_TRANSLATOR=rules, which stays out of the test process env
    /// so parallel tests cannot see it).
    #[test]
    fn nl_key_pump_announce_then_go_moves_the_deck() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use hypodj_client::mpd::MpdConn;
        use std::io::{BufRead, BufReader, Write};
        use std::net::{TcpListener, TcpStream};
        use std::sync::{Arc, Mutex};
        use std::time::{Duration, Instant};

        /// The fake deck: one seeded track, then the six track calmer deck after arm.
        struct Deck {
            armed: bool,
        }

        fn status_of(deck: &Deck) -> String {
            let len = if deck.armed { 6 } else { 1 };
            format!("volume: 50\nstate: play\nsong: 0\nplaylist: 3\nplaylistlength: {len}\nOK\n")
        }

        fn current_of(deck: &Deck) -> String {
            if deck.armed {
                "file: song/heater\nTitle: Heater\nArtist: Perila & Ulla\nAlbum: Calmer Cuts\nOK\n"
                    .to_string()
            } else {
                "file: song/everest\nTitle: Everest\nArtist: Klangstof\nAlbum: Seed\nOK\n"
                    .to_string()
            }
        }

        fn queue_of(deck: &Deck) -> String {
            let tracks: &[(&str, &str, &str)] = if deck.armed {
                &[
                    ("song/everest", "Everest", "Klangstof"),
                    ("song/heater", "Heater", "Perila & Ulla"),
                    ("song/desert-blue", "Desert Blue", "Calmer Cuts"),
                    ("song/misery-goats", "Misery Goats", "Calmer Cuts"),
                    ("song/this-is-a-low", "This Is A Low", "Calmer Cuts"),
                    ("song/get-your-snack-on", "Get Your Snack On", "Calmer Cuts"),
                ]
            } else {
                &[("song/everest", "Everest", "Klangstof")]
            };
            let mut out = String::new();
            for (i, (file, title, artist)) in tracks.iter().enumerate() {
                out.push_str(&format!(
                    "file: {file}\nTitle: {title}\nArtist: {artist}\nPos: {i}\nId: {i}\n"
                ));
            }
            out.push_str("OK\n");
            out
        }

        fn serve_one(stream: TcpStream, deck: Arc<Mutex<Deck>>) {
            let reader_stream = stream.try_clone().expect("clone fake conn");
            let mut reader = BufReader::new(reader_stream);
            let mut stream = stream;
            stream.write_all(b"OK MPD 0.24.0\n").expect("greet");
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {}
                }
                let cmd = line.trim_end().to_string();
                // Hold idle briefly so the idle worker parks instead of hot looping.
                if cmd.starts_with("idle") {
                    std::thread::sleep(Duration::from_millis(50));
                }
                let rec = |state: &str, extra: &str| {
                    format!(
                        "nl_id: nl-0000000000000001\nnl_state: {state}\nnl_kind: queue\nnl_say: play 5 calmer tracks now\nnl_will: play 5 calmer tracks now\nnl_at: 2026-12-15T21:04:13Z\nnl_in_secs: 5\nnl_origin: nl:rules\nnl_via: rules\n{extra}OK\n"
                    )
                };
                let reply = {
                    let mut deck = deck.lock().expect("deck");
                    if cmd.starts_with("nl go") {
                        deck.armed = true;
                        rec("acted", "nl_by: go\nnl_result: played \"Heater\"\n")
                    } else if cmd == "nl status" {
                        if deck.armed { rec("acted", "nl_by: go\nnl_result: played \"Heater\"\n") } else { rec("announced", "") }
                    } else if cmd.starts_with("nl cancel") || cmd == "noidle" {
                        "OK\n".to_string()
                    } else if cmd.starts_with("nl ") {
                        rec("announced", "")
                    } else if cmd == "status" {
                        status_of(&deck)
                    } else if cmd == "currentsong" {
                        current_of(&deck)
                    } else if cmd == "playlistinfo" {
                        queue_of(&deck)
                    } else if cmd.starts_with("idle") {
                        "changed: player\nOK\n".to_string()
                    } else {
                        "OK\n".to_string()
                    }
                };
                if stream.write_all(reply.as_bytes()).is_err() {
                    return;
                }
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").expect("fake bind");
        let port = listener.local_addr().expect("fake addr").port();
        let deck = Arc::new(Mutex::new(Deck { armed: false }));
        let accept_deck = deck.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let deck = accept_deck.clone();
                std::thread::spawn(move || serve_one(stream, deck));
            }
        });

        let workers = worker::spawn("127.0.0.1", port).expect("fake daemon accepts");
        let mut state = TuiState::new();
        state.nl_translator = NlTranslatorPin::Rules;

        // Headless renderer for the soft witness: TestBackend frames, no display.
        let render_text = |state: &TuiState| -> String {
            use ratatui::backend::TestBackend;
            use ratatui::Terminal;
            let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("test backend");
            terminal.draw(|f| ui::render(f, state)).expect("draw");
            let buf = terminal.backend().buffer().clone();
            (0..buf.area.height)
                .map(|y| {
                    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        // Storyboard for feel discovery: one snapshot per flow stage, each headed by
        // the interaction facts a screenshot cannot carry (mode, screen, queue shape,
        // pending steps). Written to a temp file and printed, so a headless agent can
        // read the chrome evolution (command line, popup wording, armed feedback) and
        // seed follow up ideas about prompts and flow, all without a display. The
        // verdict still comes from daemon truth below, never from these frames.
        let mut story: Vec<(String, String)> = Vec::new();
        let mut snap = |stage: &str, state: &TuiState| -> String {
            let header = format!(
                "mode={:?} screen={:?} queue={} now={:?} status={:?} board={:?}",
                state.mode,
                state.screen,
                state.queue.len(),
                state.now.title,
                state.status_msg,
                state.board.items().iter().map(|s| s.a.state_line()).collect::<Vec<_>>()
            );
            let frame = format!("{header}\n{}", render_text(state));
            story.push((stage.to_string(), frame.clone()));
            frame
        };

        // The live loop wiring, extracted inline: coalesce, dispatch, fold inbounds.
        let pump_keys = |state: &mut TuiState, keys: Vec<KeyEvent>| -> Vec<Intent> {
            let mut intents = Vec::new();
            for k in keys {
                if let Some(intent) = state.handle_key(k) {
                    intents.push(intent);
                }
            }
            intents
        };
        let dispatch_all = |state: &mut TuiState, intents: Vec<Intent>| {
            dispatch(
                &workers.req_tx,
                &workers.cc_tx,
                &workers.find_tx,
                &workers.info_tx,
                &workers.more_tx,
                state,
                coalesce_intents(intents),
            );
        };
        let drain_once = |state: &mut TuiState| {
            while let Ok(msg) = workers.inbound_rx.try_recv() {
                apply_inbound(&workers.req_tx, state, msg);
            }
        };
        let drain_until =
            |state: &mut TuiState, done: &mut dyn FnMut(&TuiState) -> bool, what: &str| {
                let deadline = Instant::now() + Duration::from_secs(10);
                while !done(state) {
                    assert!(Instant::now() < deadline, "timed out waiting for {what}");
                    match workers.inbound_rx.recv_timeout(Duration::from_millis(200)) {
                        Ok(msg) => apply_inbound(&workers.req_tx, state, msg),
                        Err(_) => {}
                    }
                }
                drain_once(state);
            };

        let key = |c: KeyCode| KeyEvent::new(c, KeyModifiers::NONE);
        let ch = |c: char| key(KeyCode::Char(c));

        // Colon, the phrase, Enter. Only the submit yields an intent, and the rules
        // pin routes it to daemon nl (never the CC door, so no thinking phase).
        // Snapshot the typed command line first: it is the opening chrome frame.
        let mut keys = vec![key(KeyCode::Char(':'))];
        keys.extend("play something calmer".chars().map(ch));
        let typed = pump_keys(&mut state, keys);
        assert!(typed.is_empty(), "typing the phrase yields no intent yet");
        snap("typed", &state);
        let intents = pump_keys(&mut state, vec![key(KeyCode::Enter)]);
        assert_eq!(intents.len(), 1, "colon submit yields one intent");
        assert!(
            matches!(&intents[0], Intent::Nl(p) if p == "play something calmer"),
            "phrase routes to NL, got {:?}", intents[0]
        );
        assert!(state.dj_phase.is_none(), "rules pin opens no CC thinking phase");
        dispatch_all(&mut state, intents);

        // The worker runs nl on the command socket; the announcement lands on the
        // board and the strip shows it with its countdown.
        drain_until(&mut state, &mut |s| s.board.newest_live().is_some(), "the announcement");
        assert_eq!(state.board.newest_live().unwrap().a.id, "nl-0000000000000001");
        let strip = snap("announced", &state);
        assert!(strip.contains("play 5 calmer tracks now, in 5 s, at "), "strip shows the countdown:\n{strip}");
        assert!(strip.contains("enter: go now"), "strip names the keys:\n{strip}");
        assert!(!deck.lock().expect("deck").armed, "nothing acted before the go");

        // Enter goes now, through `nl go` on the command socket.
        let intent = state.handle_key(key(KeyCode::Enter));
        assert_eq!(intent, Some(Intent::Go("nl-0000000000000001".into())), "Enter goes now");
        dispatch_all(&mut state, vec![intent.unwrap()]);
        drain_until(
            &mut state,
            &mut |s| s.queue.len() == 6 && s.board.items().iter().any(|i| i.a.state == "acted"),
            "the acted record and the refreshed queue",
        );
        let done = snap("acted", &state);
        assert!(done.contains("played \"Heater\""), "the terminal line:\n{done}");

        // Daemon truth on a second conn: the pass criterion. Queue grew 1 to 6,
        // now playing moved to the armed track. The storyboard file path rides along
        // in the failure message as the headless soft witness (chrome context for
        // the agent, both for bugs and for feel follow ups, never the verdict).
        assert!(deck.lock().expect("deck").armed, "fake deck armed");
        snap("armed", &state);
        let witness_path = std::env::temp_dir().join("hypodj-tui-keypump-story.txt");
        let body = story
            .iter()
            .map(|(s, f)| format!("=== {s} ===\n{f}\n"))
            .collect::<String>();
        std::fs::write(&witness_path, &body).expect("storyboard write");
        println!("keypump storyboard: {}", witness_path.display());
        let witness = format!("storyboard: {}", witness_path.display());
        let mut conn = MpdConn::connect("127.0.0.1", port).expect("second conn");
        let status = conn.command("status").expect("status");
        let len = status
            .iter()
            .find(|(k, _)| k == "playlistlength")
            .and_then(|(_, v)| v.parse::<usize>().ok());
        assert_eq!(len, Some(6), "queue length after arm\n{witness}");
        let current = conn.command("currentsong").expect("currentsong");
        let title = current.iter().find(|(k, _)| k == "Title").map(|(_, v)| v.clone());
        assert_eq!(title.as_deref(), Some("Heater"), "now playing after arm\n{witness}");
        let queue = conn.command("playlistinfo").expect("playlistinfo");
        assert_eq!(
            queue.iter().filter(|(k, _)| k == "file").count(),
            6,
            "six queue entries\n{witness}"
        );

        teardown(&workers);
    }

    /// "go to album" then "go to artist" end to end, the way a human drives it: keys
    /// into handle_key, dispatch onto the REAL worker against a fake MPD deck, inbounds
    /// folded through apply_inbound. The pass criterion is the deck's own log (it was
    /// asked for `lsinfo "album/7"` then `lsinfo "artist/3"`) plus the drill the user
    /// sees; the frames are dumped to a temp file as the headless witness.
    #[test]
    fn go_to_album_then_go_to_artist_navigates_through_the_real_worker() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use std::io::{BufRead, BufReader, Write};
        use std::net::{TcpListener, TcpStream};
        use std::sync::{Arc, Mutex};
        use std::time::{Duration, Instant};

        const SONG: &str = "Title: Everest\nArtist: Klangstof\nAlbum: Seed\n\
            X-AlbumUri: album/7\nX-ArtistUri: artist/3\nTime: 241\n";

        fn reply(cmd: &str) -> String {
            match cmd {
                "status" => "volume: 50\nstate: play\nsong: 0\nplaylist: 3\nplaylistlength: 1\nOK\n".into(),
                "currentsong" => format!("file: song/everest\n{SONG}OK\n"),
                "playlistinfo" => format!("file: song/everest\n{SONG}Pos: 0\nId: 0\nOK\n"),
                "idle" => "changed: player\nOK\n".into(),
                "lsinfo \"album/7\"" => format!(
                    "file: song/everest\n{SONG}file: song/close\nTitle: Close To Me\n\
                     Artist: Klangstof\nAlbum: Seed\nX-AlbumUri: album/7\nX-ArtistUri: artist/3\nOK\n"
                ),
                "lsinfo \"artist/3\"" => "directory: album/7\nAlbum: Seed\nX-SongCount: 2\n\
                    directory: album/8\nAlbum: Close Encounters\nX-SongCount: 9\nOK\n"
                    .into(),
                _ => "OK\n".into(),
            }
        }

        fn serve_one(stream: TcpStream, log: Arc<Mutex<Vec<String>>>) {
            let mut reader = BufReader::new(stream.try_clone().expect("clone fake conn"));
            let mut stream = stream;
            stream.write_all(b"OK MPD 0.24.0\n").expect("greet");
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {}
                }
                let cmd = line.trim_end().to_string();
                if cmd == "idle" {
                    std::thread::sleep(Duration::from_millis(50));
                } else {
                    log.lock().expect("log").push(cmd.clone());
                }
                if stream.write_all(reply(&cmd).as_bytes()).is_err() {
                    return;
                }
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").expect("fake bind");
        let port = listener.local_addr().expect("fake addr").port();
        let log = Arc::new(Mutex::new(Vec::<String>::new()));
        let accept_log = log.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let log = accept_log.clone();
                std::thread::spawn(move || serve_one(stream, log));
            }
        });

        let workers = worker::spawn("127.0.0.1", port).expect("fake daemon accepts");
        let mut state = TuiState::new();
        let render_text = |state: &TuiState| -> String {
            use ratatui::backend::TestBackend;
            use ratatui::Terminal;
            let mut terminal = Terminal::new(TestBackend::new(100, 24)).expect("test backend");
            terminal.draw(|f| ui::render(f, state)).expect("draw");
            let buf = terminal.backend().buffer().clone();
            (0..buf.area.height)
                .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let mut story = String::new();
        let mut snap = |stage: &str, state: &TuiState| {
            story.push_str(&format!(
                "=== {stage} === screen={:?} drilling={} drill_path={:?} status={:?}\n{}\n",
                state.screen,
                state.find.drilling,
                state.find.drill.path,
                state.status_msg,
                render_text(state)
            ));
        };
        let drain_until = |state: &mut TuiState, done: &dyn Fn(&TuiState) -> bool, what: &str| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !done(state) {
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                if let Ok(msg) = workers.inbound_rx.recv_timeout(Duration::from_millis(200)) {
                    apply_inbound(&workers.req_tx, state, msg);
                }
            }
            while let Ok(msg) = workers.inbound_rx.try_recv() {
                apply_inbound(&workers.req_tx, state, msg);
            }
        };
        let press = |state: &mut TuiState, c: char| {
            let intents: Vec<Intent> =
                state.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)).into_iter().collect();
            dispatch(
                &workers.req_tx,
                &workers.cc_tx,
                &workers.find_tx,
                &workers.info_tx,
                &workers.more_tx,
                state,
                coalesce_intents(intents),
            );
        };

        request_refresh(&workers.req_tx, &mut state);
        drain_until(
            &mut state,
            &|s| s.queue.first().is_some_and(|it| it.artist_uri.is_some()),
            "the queue with its artist uri",
        );
        snap("queue", &state);

        // Queue row -> menu -> go to album.
        press(&mut state, 'o');
        snap("menu on queue row", &state);
        press(&mut state, 'b');
        drain_until(
            &mut state,
            &|s| s.find.drilling && !s.find.drill_loading && s.find.drill.rows.len() == 2,
            "the album drill",
        );
        snap("after go to album", &state);
        assert_eq!(state.screen, Screen::Find);
        assert_eq!(state.find.drill.path, "album/7");
        assert_eq!(
            state.find.drill.rows[0].artist_uri.as_deref(),
            Some("artist/3"),
            "a drilled song row keeps its artist uri"
        );

        // Drilled song row -> menu -> go to artist: a real jump now, not a search.
        press(&mut state, 'o');
        let label = state
            .menu
            .as_ref()
            .and_then(|m| m.rows.iter().find(|r| r.item == crate::menu::MenuItem::GoToArtist))
            .map(|r| r.label.clone());
        assert_eq!(label.as_deref(), Some("go to artist"), "jump, not (search)");
        snap("menu on drilled song row", &state);
        press(&mut state, 't');
        drain_until(
            &mut state,
            &|s| s.find.drilling && !s.find.drill_loading && s.find.drill.path == "artist/3"
                && s.find.drill.rows.len() == 2,
            "the artist drill",
        );
        snap("after go to artist", &state);
        assert_eq!(state.status_msg.as_deref(), Some("showing Klangstof"), "names the artist");
        let frame = render_text(&state);
        assert!(frame.contains("Close Encounters"), "the artist's albums are on screen");

        let asked = log.lock().expect("log").clone();
        let pos = |c: &str| asked.iter().position(|x| x == c);
        let (al, ar) = (pos("lsinfo \"album/7\""), pos("lsinfo \"artist/3\""));
        assert!(al.is_some() && ar.is_some() && al < ar, "deck was asked album then artist: {asked:?}");
        assert!(!asked.iter().any(|c| c.starts_with("search")), "no name search: {asked:?}");

        let witness = std::env::temp_dir().join("hypodj-tui-goto-story.txt");
        std::fs::write(&witness, &story).expect("storyboard write");
        println!("goto storyboard: {}", witness.display());
        teardown(&workers);
    }
}
