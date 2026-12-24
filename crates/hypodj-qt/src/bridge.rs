//! The one QObject QML talks to. It owns the request sender into the shared worker
//! (`hypodj_app::worker`, the same sockets and routing djg uses), folds each
//! [`Msg`] into JSON properties on the GUI thread, and decides nothing of its own:
//! every word comes from `hypodj_app::view` or hypodj-client.

#[cxx_qt::bridge]
pub mod qobject {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;
    }

    unsafe extern "C++Qt" {
        include!(<QtQuick/QQuickWindow>);
        #[qobject]
        type QQuickWindow;
    }

    unsafe extern "C++" {
        include!("hypodj-qt/cpp/shim.h");
        fn djq_setup_app();
        unsafe fn djq_grab(w: *mut QQuickWindow, path: &QString) -> bool;
    }

    unsafe extern "RustQt" {
        #[qobject]
        #[qml_element]
        /// The Playing page as JSON: words, transport, volume, Up Next, status.
        #[qproperty(QString, now)]
        /// The Albums page as JSON: `{rows, note}`.
        #[qproperty(QString, albums)]
        /// The opened album as JSON: `{uri, title, rows}`.
        #[qproperty(QString, album)]
        /// The Artists page as JSON: `{rows, note}`.
        #[qproperty(QString, artists)]
        /// The opened artist as JSON: `{uri, name, rows}` (its albums).
        #[qproperty(QString, artist)]
        /// The search page as JSON: `{query, error, hits}`.
        #[qproperty(QString, search)]
        /// The cover as a `data:` URL, or empty.
        #[qproperty(QString, cover)]
        /// The instrument's colours as JSON, or empty under high contrast (the room).
        #[qproperty(QString, instrument)]
        /// HypoDJ's last reply; QML shows it in the reply card above the ask entry.
        #[qproperty(QString, reply)]
        /// Every support and feedback word, as JSON (hypodj_client copy::gui).
        #[qproperty(QString, words)]
        /// The first-run setup pane as JSON: `{config, state, lines, armable, busy,
        /// done}`; empty when setup is not needed. Every word is hypodj-setup's.
        #[qproperty(QString, setup)]
        /// The egress page as JSON (hypodj_app::egress::Page::to_json): every word
        /// is hypodj-setup's. Empty until `egressOpen`.
        #[qproperty(QString, egress)]
        /// The announcement row as JSON, newest first: `[{id, line, detail, live,
        /// newest}]` (hypodj_app::announce, every word the shared formatter's).
        #[qproperty(QString, announcements)]
        /// The person said they support (honour system).
        #[qproperty(bool, supporter)]
        /// The one unasked mention is on screen.
        #[qproperty(bool, mention)]
        type Backend = super::BackendRust;

        #[qsignal]
        #[cxx_name = "showPlaying"]
        fn show_playing(self: Pin<&mut Backend>);
        /// A new reply landed (the same text can arrive twice; the card reopens).
        #[qsignal]
        fn said(self: Pin<&mut Backend>);
        #[qsignal]
        #[cxx_name = "albumOpened"]
        fn album_opened(self: Pin<&mut Backend>);
        #[qsignal]
        #[cxx_name = "artistOpened"]
        fn artist_opened(self: Pin<&mut Backend>);
        /// The feedback draft's context line and the journal it would attach
        /// (newline separated, newest first; empty when none).
        #[qsignal]
        #[cxx_name = "feedbackReady"]
        fn feedback_ready(self: Pin<&mut Backend>, context: QString, journal: QString);

        /// After a setup write, the daemon answered: QML calls `start` now.
        #[qsignal]
        #[cxx_name = "setupConnected"]
        fn setup_connected(self: Pin<&mut Backend>);

        /// First run? (no daemon answering and no config: `hypodj_setup::first_run_target`,
        /// the rule every front shares). True fills `setup`; QML shows the setup
        /// dialog instead of calling `start`.
        #[qinvokable]
        #[cxx_name = "setupNeeded"]
        unsafe fn setup_needed(self: Pin<&mut Backend>, window: *mut QQuickWindow) -> bool;
        /// Validate, test the server and echo the plan (writes nothing).
        /// `store`: 0 auto, 1 keyring, 2 file.
        #[qinvokable]
        #[cxx_name = "setupTest"]
        fn setup_test(self: Pin<&mut Backend>, url: &QString, user: &QString, password: &QString, store: i32);
        /// Apply the echoed plan, then wait for the daemon.
        #[qinvokable]
        #[cxx_name = "setupWrite"]
        fn setup_write(self: Pin<&mut Backend>);

        #[qinvokable]
        unsafe fn start(self: Pin<&mut Backend>, window: *mut QQuickWindow);
        /// One MPD command line (transport, setvol, play N).
        #[qinvokable]
        fn command(self: &Backend, line: &QString);
        #[qinvokable]
        #[cxx_name = "playUri"]
        fn play_uri(self: &Backend, uri: &QString);
        /// The ask entry, routed exactly like `djc`.
        #[qinvokable]
        fn ask(self: &Backend, text: &QString);
        /// Say no to an announcement (its Cancel button).
        #[qinvokable]
        #[cxx_name = "announceCancel"]
        fn announce_cancel(self: &Backend, id: &QString);
        /// Act on an announcement now (its Go now button).
        #[qinvokable]
        #[cxx_name = "announceGo"]
        fn announce_go(self: &Backend, id: &QString);
        /// The row's clock (QML's timer): retitle the countdowns, let settled lines
        /// go, and re-read `nl status` once a second while something counts down.
        #[qinvokable]
        #[cxx_name = "announceTick"]
        fn announce_tick(self: Pin<&mut Backend>);
        #[qinvokable]
        #[cxx_name = "openAlbum"]
        fn open_album(self: &Backend, uri: &QString, title: &QString);
        #[qinvokable]
        #[cxx_name = "openArtist"]
        fn open_artist(self: &Backend, uri: &QString, name: &QString);
        #[qinvokable]
        #[cxx_name = "searchFor"]
        fn search_for(self: Pin<&mut Backend>, query: &QString);
        /// The host room changed (palette lightness, contrast): repaint the instrument.
        #[qinvokable]
        #[cxx_name = "setRoom"]
        fn set_room(self: Pin<&mut Backend>, dark: bool, high_contrast: bool);
        /// The headless proof hook's inputs (`DJQ_*`), read by QML.
        #[qinvokable]
        fn env(self: &Backend, name: &QString) -> QString;
        #[qinvokable]
        fn screenshot(self: &Backend, path: &QString) -> bool;
        /// Open Send Feedback: asks the daemon for its version and journal, then
        /// `feedbackReady`. `layout` is the window size.
        #[qinvokable]
        #[cxx_name = "requestFeedback"]
        fn request_feedback(self: Pin<&mut Backend>, layout: &QString);
        /// The hand-off URL for the draft, or empty when nothing was written.
        #[qinvokable]
        #[cxx_name = "feedbackUrl"]
        fn feedback_url(self: &Backend, mail: bool, body: &QString, attach: bool) -> QString;
        /// The full draft text, only for the person's "Copy Full Text" when the
        /// hand-off link had to cut it (empty when it did not).
        #[qinvokable]
        #[cxx_name = "feedbackCutText"]
        fn feedback_cut_text(self: &Backend, mail: bool, body: &QString, attach: bool) -> QString;
        /// Hand a URL to the person's own browser or mail app. False: no handler.
        #[qinvokable]
        #[cxx_name = "openUrl"]
        fn open_url(self: &Backend, url: &QString) -> bool;
        #[qinvokable]
        #[cxx_name = "markSupporter"]
        fn mark_supporter(self: Pin<&mut Backend>);
        #[qinvokable]
        #[cxx_name = "forgetSupporter"]
        fn forget_supporter(self: Pin<&mut Backend>);
        /// Look again whether the mention is due (QML's timer; `typing` is a
        /// focused text field).
        #[qinvokable]
        #[cxx_name = "considerMention"]
        fn consider_mention(self: Pin<&mut Backend>, typing: bool);
        #[qinvokable]
        #[cxx_name = "hideMention"]
        fn hide_mention(self: Pin<&mut Backend>);
        /// Open (or re-read) the egress page.
        #[qinvokable]
        #[cxx_name = "egressOpen"]
        fn egress_open(self: Pin<&mut Backend>);
        /// A switch was flipped: ON shows the echo and writes nothing; OFF applies.
        #[qinvokable]
        #[cxx_name = "egressToggle"]
        fn egress_toggle(self: Pin<&mut Backend>, id: &QString, on: bool);
        /// The yes under an enable echo.
        #[qinvokable]
        #[cxx_name = "egressConfirm"]
        fn egress_confirm(self: Pin<&mut Backend>);
        /// The no under an enable echo: nothing changes.
        #[qinvokable]
        #[cxx_name = "egressCancel"]
        fn egress_cancel(self: Pin<&mut Backend>);
    }

    impl cxx_qt::Threading for Backend {}
}

use std::pin::Pin;
use std::sync::mpsc::Sender;

use cxx_qt::{CxxQtType, Threading};
use cxx_qt_lib::{QByteArray, QByteArrayBase64Options, QImage, QString};
use serde_json::{json, Value};

use hypodj_app::view::{self, HitKind};
use hypodj_app::worker::{self, Msg, Req};
use hypodj_client::config::{self, Env};
use hypodj_client::feedback::{self, Context};
use hypodj_client::model::{NowPlaying, QueueItem};
use hypodj_client::support::copy::{self, gui};
use hypodj_app::support::{self as app_support, Asker};

use qobject::*;

#[derive(Default)]
pub struct BackendRust {
    now: QString,
    albums: QString,
    album: QString,
    artists: QString,
    artist: QString,
    search: QString,
    cover: QString,
    instrument: QString,
    reply: QString,
    words: QString,
    announcements: QString,
    /// The announcement row's state (hypodj_app::announce, shared with djg).
    strip: hypodj_app::announce::Strip,
    setup: QString,
    egress: QString,
    /// The egress page state (hypodj_app::egress, shared with djg).
    egress_page: Option<hypodj_app::egress::Page>,
    supporter: bool,
    mention: bool,
    tx: Option<Sender<Req>>,
    /// The QQuickWindow, for the screenshot hook only (address; GUI thread only).
    window: usize,
    art_file: Option<String>,
    cover_avg: Option<[u8; 3]>,
    dark: bool,
    high_contrast: bool,
    search_query: String,
    /// Support state; `None` until `start`.
    asker: Option<Asker>,
    opened: Option<std::time::Instant>,
    /// The draft context from the last `request_feedback`, and its journal.
    fb_ctx: Option<Context>,
    fb_journal: Vec<String>,
    fb_layout: String,
    /// First-run setup: where the config goes, and the echoed plan (which holds
    /// the password it was tested with, only between Test and Write).
    setup_cfg: Option<std::path::PathBuf>,
    setup_plan: Option<hypodj_setup::Plan>,
}

/// The announcement row as QML reads it.
pub fn announcements_json(strip: &hypodj_app::announce::Strip, now: std::time::Instant) -> Value {
    Value::Array(
        strip
            .rows(now)
            .into_iter()
            .map(|r| json!({"id": r.id, "line": r.line, "detail": r.detail.join("\n"), "live": r.live, "newest": r.newest}))
            .collect(),
    )
}

/// The setup pane's JSON from a spoken reply.
/// The plan for one apply, taken so it cannot run twice.
fn take_for_write(plan: &mut Option<hypodj_setup::Plan>) -> Option<hypodj_setup::Plan> {
    plan.take()
}

fn setup_json(cfg: &std::path::Path, s: &hypodj_style::Spoken, armable: bool, busy: bool, done: bool) -> Value {
    let state = match s.state {
        hypodj_style::State::Echo => "echo",
        hypodj_style::State::Armed => "armed",
        hypodj_style::State::Live => "live",
        hypodj_style::State::Refused => "refused",
        hypodj_style::State::Note => "note",
    };
    json!({ "config": cfg.display().to_string(), "state": state, "lines": s.lines, "armable": armable, "busy": busy, "done": done })
}


fn join(a: Option<&str>, b: Option<&str>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) => Some(format!("{a} \u{b7} {b}")),
        (Some(x), None) | (None, Some(x)) => Some(x.to_string()),
        (None, None) => None,
    }
}

fn q(s: &str) -> QString {
    QString::from(s)
}

/// The Playing page in words: the same fold as djg's `App::now_playing`.
pub fn now_json(now: &NowPlaying, queue: &[QueueItem]) -> Value {
    let st = view::status(now.server.as_deref(), now.store.as_deref());
    let banner = st.problem.then(|| {
        format!(
            "{} - songs on disk still play",
            hypodj_client::model::server_words(now.server.as_deref().unwrap_or("")).0
        )
    });
    let nothing = now.title.is_none() && now.name.is_none() && now.file.is_none();
    let title = if nothing {
        "Nothing playing"
    } else {
        now.title.as_deref().or(now.name.as_deref()).unwrap_or("Unknown")
    };
    let album = now
        .album
        .as_deref()
        .unwrap_or(if nothing { "Ask for something below, or pick an album." } else { "" });
    // Ember marks only what HypoDJ is holding for you: kept, or armed.
    let mut held: Vec<String> = Vec::new();
    if now.starred {
        held.push("kept".into());
    }
    for s in hypodj_client::spoken::armed_hold(&now.armed) {
        held.push(s.text());
    }
    let playing = now.state.as_deref() == Some("play");
    // Resume is `pause 0` (startle-safe, from the playhead), never `play`, which
    // restarts the track.
    let verb = match now.state.as_deref() {
        Some("play") => "pause 1",
        Some("pause") => "pause 0",
        _ => "play",
    };
    let start = now.song.map(|s| s + 1).unwrap_or(0);
    let up_next: Vec<Value> = queue
        .iter()
        .skip(start)
        .take(8)
        .map(|it| {
            json!({
                "title": it.title,
                "sub": join(it.artist.as_deref(), view::queue_availability(it)).unwrap_or_default(),
                "pos": it.pos,
                "onDisk": view::queue_on_disk(it),
            })
        })
        .collect();
    json!({
        "title": title,
        "artist": now.artist.clone().unwrap_or_default(),
        "album": album,
        "held": held.join(" \u{b7} "),
        "playing": playing,
        "verb": verb,
        "volume": now.volume.filter(|v| *v >= 0).unwrap_or(-1),
        "upNext": up_next,
        "status": { "label": st.label, "problem": st.problem, "details": st.details.join("\n"), "icon": st.icon },
        "banner": banner.unwrap_or_default(),
        // The server is down: Rows keeps only on-disk rows enabled.
        "down": view::server_down(now.server.as_deref()),
    })
}

/// Every support and feedback word QML shows, from the one copy module.
pub fn words_json() -> Value {
    json!({
        "menuSupport": gui::MENU_SUPPORT, "menuEgress": hypodj_setup::egress::TITLE, "menuFeedback": gui::MENU_FEEDBACK,
        "intro": gui::PAGE_INTRO, "payOnce": gui::PAY_ONCE, "payOnceUrl": gui::PAY_ONCE_URL,
        "monthly": gui::MONTHLY, "monthlyUrl": gui::MONTHLY_URL, "vendor": gui::VENDOR_NOTE,
        "supporterIntro": gui::SUPPORTER_INTRO, "portal": gui::PORTAL, "portalWhere": gui::PORTAL_WHERE,
        "iSupport": gui::I_SUPPORT, "forget": gui::FORGET, "thanks": copy::THANKS, "forgotten": copy::FORGOTTEN,
        "mentionTitle": gui::MENTION_TITLE, "mentionTell": gui::MENTION_TELL, "mentionSupport": gui::MENTION_SUPPORT,
        "draftNote": gui::DRAFT_NOTE, "prompt": copy::DRAFT_PROMPT, "included": gui::CONTEXT_LABEL,
        "journalBox": gui::JOURNAL_BOX, "journalNone": gui::JOURNAL_NONE,
        "sendMail": gui::SEND_MAIL, "sendIssue": gui::SEND_ISSUE,
        "confirmMail": gui::CONFIRM_MAIL, "confirmIssue": gui::CONFIRM_ISSUE, "confirmBody": gui::CONFIRM_BODY,
        "handed": gui::HANDED, "noHandler": gui::NO_HANDLER,
        "copyFull": gui::COPY_FULL, "cutNote": gui::CUT_NOTE, "copied": copy::COPIED,
        "open": gui::OPEN, "cancel": gui::CANCEL, "close": gui::CLOSE,
        "version": env!("CARGO_PKG_VERSION"),
    })
}

/// The cover's average colour on a coarse grid, and the cover as a `data:` URL.
fn cover_of(bytes: &[u8]) -> Option<([u8; 3], QString)> {
    let img = QImage::from_data(bytes, None)?;
    let (w, h) = (img.width().max(1), img.height().max(1));
    let step = (w.max(h) / 32).max(1);
    let (mut r, mut g, mut b, mut n) = (0u64, 0u64, 0u64, 0u64);
    for y in (0..h).step_by(step as usize) {
        for x in (0..w).step_by(step as usize) {
            let c = img.pixel_color(x, y);
            r += c.red() as u64;
            g += c.green() as u64;
            b += c.blue() as u64;
            n += 1;
        }
    }
    let n = n.max(1);
    let b64 = QByteArray::from(bytes).to_base64(QByteArrayBase64Options::default());
    let url = format!("data:image/*;base64,{}", String::from_utf8_lossy(b64.as_slice()));
    Some(([(r / n) as u8, (g / n) as u8, (b / n) as u8], QString::from(&url)))
}

impl qobject::Backend {
    fn send(&self, r: Req) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(r);
        }
    }

    /// Start the worker and the pump that brings its messages to the GUI thread.
    unsafe fn start(mut self: Pin<&mut Self>, window: *mut QQuickWindow) {
        if self.tx.is_some() {
            return;
        }
        let env = Env { get: &|k| std::env::var(k).ok() };
        let (host, port) = config::resolve(None, None, &env);
        let (out_tx, out_rx) = async_channel::unbounded::<Msg>();
        let handles = worker::spawn(host, port, "djq", out_tx);
        let asker = Asker::open_default(app_support::today());
        let supporter = asker.is_supporter();
        {
            let mut me = self.as_mut().rust_mut();
            me.tx = Some(handles.cmd);
            me.window = window as usize;
            me.asker = Some(asker);
            me.opened = Some(std::time::Instant::now());
        }
        self.as_mut().set_words(q(&words_json().to_string()));
        self.as_mut().set_supporter(supporter);
        let qt = self.qt_thread();
        std::thread::spawn(move || {
            while let Ok(msg) = out_rx.recv_blocking() {
                // Err after teardown: the window is gone, nothing to fold into.
                if qt.queue(move |b| b.apply(msg)).is_err() {
                    return;
                }
            }
        });
        self.restyle();
    }

    unsafe fn setup_needed(mut self: Pin<&mut Self>, window: *mut QQuickWindow) -> bool {
        let env = Env { get: &|k| std::env::var(k).ok() };
        let (host, port) = config::resolve(None, None, &env);
        let Some(cfg) = hypodj_setup::first_run_target(&host, port) else { return false };
        self.as_mut().rust_mut().window = window as usize;
        let hello = hypodj_style::Spoken::new(hypodj_style::State::Note, vec![]);
        self.as_mut().set_setup(q(&setup_json(&cfg, &hello, false, false, false).to_string()));
        self.as_mut().rust_mut().setup_cfg = Some(cfg);
        true
    }

    fn setup_test(mut self: Pin<&mut Self>, url: &QString, user: &QString, password: &QString, store: i32) {
        let Some(cfg) = self.setup_cfg.clone() else { return };
        let env = Env { get: &|k| std::env::var(k).ok() };
        let (host, port) = config::resolve(None, None, &env);
        let req = hypodj_setup::SetupRequest {
            url: url.to_string(),
            username: user.to_string(),
            password: hypodj_setup::Password::new(password.to_string()),
            store: [hypodj_setup::StoreChoice::Auto, hypodj_setup::StoreChoice::Keyring, hypodj_setup::StoreChoice::File]
                [store.clamp(0, 2) as usize],
            config_path: cfg.clone(),
            mpd_bind: hypodj_setup::mpd_bind_for_front(&host, port),
            replace: false,
            offline: false,
        };
        self.as_mut().rust_mut().setup_plan = None;
        let testing = hypodj_style::Spoken::new(hypodj_style::State::Note, vec!["Testing the connection to the server...".into()]);
        self.as_mut().set_setup(q(&setup_json(&cfg, &testing, false, true, false).to_string()));
        let qt = self.qt_thread();
        std::thread::spawn(move || {
            let res = hypodj_setup::plan::prepare(&req, &hypodj_setup::OsKeyring);
            let _ = qt.queue(move |mut b| {
                let (spoken, armable) = match &res {
                    Ok(p) => (p.spoken(), p.armable()),
                    Err(e) => (e.spoken(), false),
                };
                b.as_mut().set_setup(q(&setup_json(&cfg, &spoken, armable, false, false).to_string()));
                b.as_mut().rust_mut().setup_plan = res.ok();
            });
        });
    }

    fn setup_write(mut self: Pin<&mut Self>) {
        let Some(cfg) = self.setup_cfg.clone() else { return };
        // The plan is taken, not copied: a second Write (a double click) finds none
        // and does nothing, so one yes is one apply and one daemon wait.
        let Some(plan) = take_for_write(&mut self.as_mut().rust_mut().setup_plan) else { return };
        let writing = hypodj_style::Spoken::new(hypodj_style::State::Note, vec!["Storing the password and writing the config...".into()]);
        self.as_mut().set_setup(q(&setup_json(&cfg, &writing, false, true, false).to_string()));
        let env = Env { get: &|k| std::env::var(k).ok() };
        let (host, port) = config::resolve(None, None, &env);
        let qt = self.qt_thread();
        std::thread::spawn(move || {
            let res = hypodj_setup::plan::apply(&plan, &hypodj_setup::OsKeyring);
            let ok = res.is_ok();
            let cfg2 = cfg.clone();
            let (h2, p2) = (host.clone(), port);
            let _ = qt.queue(move |mut b| {
                let s = match &res {
                    Ok(done) => {
                        let mut s = done.spoken();
                        s.lines.push(format!("Waiting for hypodj on {h2}:{p2}; HypoDJ opens when it answers."));
                        s
                    }
                    Err(e) => hypodj_setup::plan::apply_failed_spoken(e),
                };
                b.as_mut().set_setup(q(&setup_json(&cfg2, &s, false, false, ok).to_string()));
            });
            if !ok {
                return;
            }
            // Wait for the daemon (the service restarts itself; a person may start it).
            loop {
                if hypodj_setup::daemon_up(&host, port) {
                    let _ = qt.queue(|b| b.setup_connected());
                    return;
                }
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        });
    }

    fn command(&self, line: &QString) {
        self.send(Req::Command(line.to_string()));
    }

    fn play_uri(&self, uri: &QString) {
        self.send(Req::PlayUri(uri.to_string()));
    }

    fn ask(&self, text: &QString) {
        let t = text.to_string().trim().to_string();
        if !t.is_empty() {
            self.send(Req::Ask(t));
        }
    }

    fn announce_cancel(&self, id: &QString) {
        self.send(Req::CancelAnnouncement(id.to_string()));
    }

    fn announce_go(&self, id: &QString) {
        self.send(Req::Go(id.to_string()));
    }

    fn announce_tick(mut self: Pin<&mut Self>) {
        let now = std::time::Instant::now();
        if self.as_mut().rust_mut().strip.tick(now) {
            self.send(Req::AnnounceStatus);
        }
        self.publish_announcements();
    }

    fn publish_announcements(mut self: Pin<&mut Self>) {
        let v = announcements_json(&self.strip, std::time::Instant::now()).to_string();
        if self.announcements.to_string() != v {
            self.as_mut().set_announcements(q(&v));
        }
    }

    fn open_album(&self, uri: &QString, title: &QString) {
        self.send(Req::Album { uri: uri.to_string(), title: title.to_string() });
    }

    fn open_artist(&self, uri: &QString, name: &QString) {
        self.send(Req::Artist { uri: uri.to_string(), name: name.to_string() });
    }

    fn search_for(mut self: Pin<&mut Self>, query: &QString) {
        let qy = query.to_string().trim().to_string();
        self.as_mut().rust_mut().search_query = qy.clone();
        if !qy.is_empty() {
            self.send(Req::Search(qy));
        }
    }

    fn set_room(mut self: Pin<&mut Self>, dark: bool, high_contrast: bool) {
        {
            let mut me = self.as_mut().rust_mut();
            me.dark = dark;
            me.high_contrast = high_contrast;
        }
        self.restyle();
    }

    fn env(&self, name: &QString) -> QString {
        let n = name.to_string();
        if !n.starts_with("DJQ_") {
            return QString::default();
        }
        std::env::var(n).map(|v| q(&v)).unwrap_or_default()
    }

    fn screenshot(&self, path: &QString) -> bool {
        unsafe { djq_grab(self.window as *mut QQuickWindow, path) }
    }

    fn request_feedback(mut self: Pin<&mut Self>, layout: &QString) {
        self.as_mut().rust_mut().fb_layout = layout.to_string();
        self.send(Req::Feedback);
    }

    fn feedback_url(&self, mail: bool, body: &QString, attach: bool) -> QString {
        let Some(ctx) = &self.fb_ctx else { return QString::default() };
        match app_support::draft_text(ctx, &body.to_string(), attach, &self.fb_journal) {
            Some(t) => q(&if mail { feedback::mailto_url(&t) } else { feedback::issue_url(&t) }),
            None => QString::default(),
        }
    }

    fn feedback_cut_text(&self, mail: bool, body: &QString, attach: bool) -> QString {
        let Some(ctx) = &self.fb_ctx else { return QString::default() };
        match app_support::draft_text(ctx, &body.to_string(), attach, &self.fb_journal) {
            Some(t) => {
                let url = if mail { feedback::mailto_url(&t) } else { feedback::issue_url(&t) };
                if feedback::is_cut(&url, &t) { q(&t) } else { QString::default() }
            }
            None => QString::default(),
        }
    }

    fn open_url(&self, url: &QString) -> bool {
        app_support::open_uri(&url.to_string())
    }

    fn egress_publish(mut self: Pin<&mut Self>) {
        let j = self.egress_page.as_ref().map(|p| p.to_json().to_string()).unwrap_or_default();
        self.as_mut().set_egress(q(&j));
    }

    fn egress_open(mut self: Pin<&mut Self>) {
        let env = Env { get: &|k| std::env::var(k).ok() };
        let (host, port) = config::resolve(None, None, &env);
        let page = hypodj_app::egress::Page::open(
            hypodj_setup::egress::Gatekeeper::from_env(),
            hypodj_setup::egress::BY_DJQ,
            hypodj_app::egress::daemon_view(host, port),
        );
        self.as_mut().rust_mut().egress_page = Some(page);
        self.egress_publish();
    }

    fn egress_toggle(mut self: Pin<&mut Self>, id: &QString, on: bool) {
        if let Some(p) = self.as_mut().rust_mut().egress_page.as_mut() {
            p.toggle(&id.to_string(), on);
        }
        self.egress_publish();
    }

    fn egress_confirm(mut self: Pin<&mut Self>) {
        if let Some(p) = self.as_mut().rust_mut().egress_page.as_mut() {
            p.confirm();
        }
        self.egress_publish();
    }

    fn egress_cancel(mut self: Pin<&mut Self>) {
        if let Some(p) = self.as_mut().rust_mut().egress_page.as_mut() {
            p.cancel();
        }
        self.egress_publish();
    }

    fn mark_supporter(mut self: Pin<&mut Self>) {
        if let Some(a) = self.as_mut().rust_mut().asker.as_mut() {
            a.mark_supporter(app_support::today());
        }
        self.as_mut().set_mention(false);
        self.as_mut().set_supporter(true);
        self.say(copy::THANKS);
    }

    fn forget_supporter(mut self: Pin<&mut Self>) {
        if let Some(a) = self.as_mut().rust_mut().asker.as_mut() {
            a.forget_supporter(app_support::today());
        }
        self.as_mut().set_supporter(false);
        self.say(copy::FORGOTTEN);
    }

    /// Show the mention if this is the moment, and retire it in the same motion:
    /// shown once, whatever the person does next.
    fn consider_mention(mut self: Pin<&mut Self>, typing: bool) {
        if *self.mention() {
            return;
        }
        let open = self.opened.map(|o| o.elapsed().as_secs()).unwrap_or(0);
        let due = self.asker.as_ref().is_some_and(|a| a.should_mention(open, typing));
        if due {
            if let Some(a) = self.as_mut().rust_mut().asker.as_mut() {
                a.retire(app_support::today());
            }
            self.set_mention(true);
        }
    }

    fn hide_mention(self: Pin<&mut Self>) {
        self.set_mention(false);
    }

    fn restyle(self: Pin<&mut Self>) {
        let inst = hypodj_style::qt::instrument(self.cover_avg, self.dark, self.high_contrast)
            .map(|i| json!({"ground": i.ground, "ink": i.ink, "quiet": i.ink_quiet, "ember": i.ember}).to_string())
            .unwrap_or_default();
        self.set_instrument(q(&inst));
    }

    fn say(mut self: Pin<&mut Self>, text: &str) {
        self.as_mut().set_reply(q(text));
        self.said();
    }

    fn apply(mut self: Pin<&mut Self>, msg: Msg) {
        match msg {
            Msg::Snapshot { now, queue } => {
                self.as_mut().set_now(q(&now_json(&now, &queue).to_string()));
                // Count the listening day; anything playing takes the mention down
                // (already retired; this only clears the screen).
                if let Some(a) = self.as_mut().rust_mut().asker.as_mut() {
                    a.snapshot(&now, queue.len(), app_support::today());
                }
                if !app_support::stopped_and_done(&now, queue.len()) {
                    self.as_mut().set_mention(false);
                }
                // Cover: ask once per track.
                if self.art_file != now.file {
                    {
                        let mut me = self.as_mut().rust_mut();
                        me.art_file = now.file.clone();
                        me.cover_avg = None;
                    }
                    self.as_mut().set_cover(QString::default());
                    self.as_mut().restyle();
                    if let Some(f) = now.file.clone() {
                        if f.starts_with("song/") || now.cover.is_some() {
                            self.send(Req::Art(f));
                        }
                    }
                }
            }
            Msg::Down(why) => {
                eprintln!("djq: down - {why}");
                // What the daemon says when it is back is likely a resume, not rest.
                if let Some(a) = self.as_mut().rust_mut().asker.as_mut() {
                    a.lost();
                }
                self.as_mut().set_mention(false);
                // The row's Cancel and Go now cannot reach a daemon that is gone:
                // clear it (the worker refills it from `nl status` on reconnect).
                self.as_mut().rust_mut().strip.fold(&Msg::Down(why.clone()), std::time::Instant::now());
                self.as_mut().publish_announcements();
                let v = json!({
                    "title": "Nothing playing", "artist": "", "album": "", "held": "",
                    "playing": false, "verb": "play", "volume": -1, "upNext": [],
                    "status": {"label": "Not connected", "problem": true, "details": why, "icon": "network-offline-symbolic"},
                    "banner": why,
                });
                // Keep the last state on screen: only the status and banner change.
                let mut cur: Value = serde_json::from_str(&self.now.to_string()).unwrap_or(v.clone());
                cur["status"] = v["status"].clone();
                cur["banner"] = v["banner"].clone();
                cur["down"] = json!(false);
                self.set_now(q(&cur.to_string()));
            }
            Msg::Albums { rows, note } => {
                let rows: Vec<Value> = rows
                    .iter()
                    .map(|a| {
                        json!({
                            "title": a.title,
                            "sub": join(a.artist.as_deref(), a.availability().as_deref()).unwrap_or_default(),
                            "uri": a.uri,
                            "onDisk": a.on_disk(),
                        })
                    })
                    .collect();
                self.set_albums(q(&json!({"rows": rows, "note": note.unwrap_or_default()}).to_string()));
            }
            Msg::Album { uri, title, rows } => {
                let rows: Vec<Value> = rows
                    .iter()
                    .map(|s| {
                        json!({
                            "title": s.title,
                            "sub": join(s.artist.as_deref(), s.availability).unwrap_or_default(),
                            "uri": s.uri,
                            "onDisk": s.on_disk(),
                        })
                    })
                    .collect();
                self.as_mut().set_album(q(&json!({"uri": uri, "title": title, "rows": rows}).to_string()));
                self.album_opened();
            }
            Msg::Artists { rows, note } => {
                let rows: Vec<Value> = rows.iter().map(|a| json!({"title": a.name, "sub": "", "uri": a.uri})).collect();
                self.set_artists(q(&json!({"rows": rows, "note": note.unwrap_or_default()}).to_string()));
            }
            Msg::Artist { uri, name, rows } => {
                let rows: Vec<Value> = rows
                    .iter()
                    .map(|a| {
                        json!({
                            "title": a.title,
                            "sub": a.availability().unwrap_or_default(),
                            "uri": a.uri,
                            "onDisk": a.on_disk(),
                        })
                    })
                    .collect();
                self.as_mut().set_artist(q(&json!({"uri": uri, "name": name, "rows": rows}).to_string()));
                self.artist_opened();
            }
            Msg::Search { query, result } => {
                if self.search_query != query {
                    return; // a late answer for a query since retyped
                }
                let v = match result {
                    Err(why) => json!({"query": query, "error": why, "hits": []}),
                    Ok(hits) => {
                        let hits: Vec<Value> = hits
                            .iter()
                            .map(|h| {
                                json!({
                                    "kind": match h.kind { HitKind::Artist => "artist", HitKind::Album => "album", HitKind::Song => "song", HitKind::Station => "station" },
                                    "title": h.title,
                                    "sub": h.subtitle.clone().unwrap_or_default(),
                                    "uri": h.uri,
                                })
                            })
                            .collect();
                        json!({"query": query, "error": "", "hits": hits})
                    }
                };
                self.set_search(q(&v.to_string()));
            }
            Msg::Art { file, bytes } => {
                if self.art_file.as_deref() != Some(file.as_str()) {
                    return; // a late answer for a track that has since changed
                }
                let got = bytes.as_deref().and_then(cover_of);
                let url = got.as_ref().map(|(_, u)| u.clone()).unwrap_or_default();
                self.as_mut().rust_mut().cover_avg = got.map(|(a, _)| a);
                self.as_mut().set_cover(url);
                self.restyle();
            }
            Msg::Say(text) => self.say(&text),
            Msg::Announced { recs, own } => {
                let acted = recs.iter().any(|a| a.too_late());
                self.as_mut().rust_mut().strip.absorb(recs, own, false, std::time::Instant::now());
                self.as_mut().publish_announcements();
                if acted {
                    self.send(Req::Refresh);
                }
            }
            Msg::AnnounceSync(recs) => {
                self.as_mut().rust_mut().strip.absorb(recs, false, true, std::time::Instant::now());
                self.as_mut().publish_announcements();
            }
            Msg::ShowPlaying => self.show_playing(),
            Msg::Feedback { daemon, journal } => {
                let layout = Some(self.fb_layout.clone()).filter(|l| !l.is_empty());
                let ctx = app_support::context("djq", daemon, layout);
                let line = ctx.line();
                let journal: Vec<String> = journal.into_iter().take(feedback::JOURNAL_LINES).collect();
                let shown = journal.join("\n");
                {
                    let mut me = self.as_mut().rust_mut();
                    me.fb_ctx = Some(ctx);
                    me.fb_journal = journal;
                }
                self.feedback_ready(q(&line), q(&shown));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hypodj_client::model::now_playing;

    #[test]
    fn a_second_write_finds_no_plan() {
        let Some(srv) = hypodj_setup::testing::FakeServer::start(hypodj_setup::testing::Mode::Navidrome, "alice", "right") else { return };
        let req = hypodj_setup::SetupRequest {
            url: srv.url(),
            username: "alice".into(),
            password: hypodj_setup::Password::new("right"),
            store: hypodj_setup::StoreChoice::Keyring,
            config_path: std::env::temp_dir().join(format!("djq-twice-{}/config.toml", std::process::id())),
            mpd_bind: None,
            replace: false,
            offline: false,
        };
        let mut plan = Some(hypodj_setup::plan::prepare(&req, &hypodj_setup::secret::MemKeyring::default()).unwrap());
        assert!(take_for_write(&mut plan).is_some());
        assert!(take_for_write(&mut plan).is_none(), "the double click does nothing");
        assert!(take_for_write(&mut None).is_none());
    }

    fn p(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// Paused resumes with `pause 0` (from the playhead), never `play`.
    #[test]
    fn paused_resumes_from_the_playhead_and_up_next_starts_after_the_current_row() {
        let status = p(&[("state", "pause"), ("song", "0"), ("volume", "40")]);
        let cur = p(&[("file", "song/1"), ("Title", "One")]);
        let queue = hypodj_client::model::parse_queue(&p(&[
            ("file", "song/1"), ("Title", "One"), ("Pos", "0"),
            ("file", "song/2"), ("Title", "Two"), ("Pos", "1"),
        ]));
        let v = now_json(&now_playing(&status, &cur), &queue);
        assert_eq!(v["verb"], "pause 0");
        assert_eq!(v["volume"], 40);
        assert_eq!(v["upNext"][0]["title"], "Two");
        assert_eq!(v["upNext"].as_array().unwrap().len(), 1);
    }

    /// The announcement row reaches QML as JSON: id, line, live and newest per row.
    #[test]
    fn the_announcement_row_is_json_qml_can_read() {
        let mut s = hypodj_app::announce::Strip::default();
        let t0 = std::time::Instant::now();
        s.absorb(
            vec![hypodj_client::announce::Announcement {
                id: "nl-a1".into(),
                state: "announced".into(),
                say: "pause".into(),
                at: "2026-12-15T21:04:13Z".into(),
                in_secs: 5,
                ..Default::default()
            }],
            true,
            false,
            t0,
        );
        let v = announcements_json(&s, t0);
        assert_eq!(v[0]["id"], json!("nl-a1"));
        assert_eq!(v[0]["live"], json!(true));
        assert_eq!(v[0]["newest"], json!(true));
        assert!(v[0]["line"].as_str().unwrap().starts_with("pause, in 5 s, at "));
    }

    /// QML reads every support word from here; none may be missing or empty.
    #[test]
    fn support_words_are_all_present() {
        let w = words_json();
        for (k, v) in w.as_object().unwrap() {
            assert!(v.as_str().is_some_and(|s| !s.is_empty()), "{k}");
        }
        assert_eq!(w["payOnceUrl"], "https://hypodj.familiartools.tech/#get");
    }

    #[test]
    fn nothing_playing_says_so_in_words() {
        let v = now_json(&now_playing(&[], &[]), &[]);
        assert_eq!(v["title"], "Nothing playing");
        assert_eq!(v["verb"], "play");
        assert_eq!(v["volume"], -1);
    }
}
