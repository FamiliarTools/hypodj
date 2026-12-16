//! Support and feedback for the window apps (djg, djq): the toolkit-free half.
//! Design: `docs/design/support-and-feedback.md`.
//!
//! The state machine, the copy and the draft renderings are hypodj-client's
//! (`support`, `feedback`); this module only folds what a window app already sees
//! (snapshots, how long it has been open, whether a text field has focus) into
//! them, so djg and djq decide the one mention identically. Every function takes
//! `today` and `open_secs` as arguments; only the toolkit's timer reads a clock.

use std::path::PathBuf;

use hypodj_client::config::Env;
use hypodj_client::feedback::{self, Context, Edited};
use hypodj_client::model::NowPlaying;
use hypodj_client::support::{self, Day, Moment, SupportState};

/// Today from the wall clock. Only the toolkit shells call this.
pub fn today() -> Day {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Day::from_unix_secs(secs)
}

/// The player is stopped and nothing is left to play: the queue is empty. Paused is not a resting moment; it waits for the person.
pub fn stopped_and_done(now: &NowPlaying, queue_len: usize) -> bool {
    // An unknown state (no status yet) is not a resting moment, and rows still
    // queued are not "nothing left", whatever the current song says.
    now.state.as_deref() == Some("stop") && queue_len == 0
}

enum Disk {
    Missing,
    Ok(SupportState),
    Unreadable,
}

/// Read the file, telling a missing file (a first run) from one that exists
/// but is corrupt or partial: no `first_seen`, or a `mention` that is absent or
/// not one of the three values the writers emit. `support::load` would read
/// the latter as `not-yet`, which can later turn due; here it is doubt.
fn read(p: &std::path::Path) -> Disk {
    let Ok(text) = std::fs::read_to_string(p) else {
        return if p.exists() { Disk::Unreadable } else { Disk::Missing };
    };
    let mention_ok = text.lines().any(|l| {
        l.trim().split_once('=').is_some_and(|(k, v)| {
            k.trim() == "mention" && matches!(v.trim().trim_matches('"'), "not-yet" | "due" | "retired")
        })
    });
    match support::SupportState::from_toml(&text) {
        Some(st) if mention_ok => Disk::Ok(st),
        _ => Disk::Unreadable,
    }
}

/// One window app's view of the person: it records the run and the listening
/// days, and says when the one mention may show. Writes go through
/// `support::update`, so a mention retired in dj-gui stays retired here.
pub struct Asker {
    path: Option<PathBuf>,
    state: SupportState,
    /// The day this app last counted, so a day is written once, not per snapshot.
    counted: Option<Day>,
    /// The last snapshot was a resting moment.
    resting: bool,
    /// The `open_secs` at which the current resting moment was first asked about.
    /// A restarting daemon answers stopped and empty for the seconds before its
    /// resume restores the deck, so a moment younger than
    /// [`support::RESUME_SETTLE_SECS`] counts as a resume, never as rest.
    resting_since: std::cell::Cell<Option<u64>>,
}

impl Asker {
    /// Record the client run (creates the file with `first_seen` on a first run).
    pub fn open(path: Option<PathBuf>, today: Day) -> Asker {
        let mut a = Asker { path, state: SupportState::new(today), counted: None, resting: false, resting_since: std::cell::Cell::new(None) };
        a.write(today, |s| s.advance(today));
        a
    }

    /// The real per-user file (`$XDG_STATE_HOME/hypodj/support.toml`).
    pub fn open_default(today: Day) -> Asker {
        let path = support::state_path(&Env { get: &|k| std::env::var(k).ok() });
        Asker::open(path, today)
    }

    /// The file is the truth: apply the operation itself to the freshly loaded
    /// state (never write back this app's possibly stale copy), then refresh
    /// the copy from what was written. A file that exists but cannot be read
    /// is rewritten retired: on doubt, never nag.
    fn write(&mut self, today: Day, f: impl Fn(&mut SupportState)) {
        match &self.path {
            Some(p) => {
                let doubt = matches!(read(p), Disk::Unreadable);
                let op = |s: &mut SupportState| {
                    f(s);
                    if doubt {
                        s.retire();
                    }
                };
                match support::update(p, today, &op) {
                    Ok(st) => self.state = st,
                    // A failed write keeps the in-memory answer: the person
                    // still sees their choice honoured for this run.
                    Err(_) => op(&mut self.state),
                }
            }
            None => f(&mut self.state),
        }
    }

    /// The state as it stands now: the file merged (monotone) with this app's
    /// copy, so a mention retired by another app is seen at once.
    fn current(&self) -> SupportState {
        let Some(p) = &self.path else { return self.state.clone() };
        match read(p) {
            Disk::Ok(disk) => disk.merge(&self.state),
            Disk::Missing => self.state.clone(),
            Disk::Unreadable => {
                let mut s = self.state.clone();
                s.retire();
                s
            }
        }
    }

    /// Fold a snapshot: count today once if something plays, remember whether
    /// this is a resting moment.
    pub fn snapshot(&mut self, now: &NowPlaying, queue_len: usize, today: Day) {
        if now.state.as_deref() == Some("play") && self.counted != Some(today) {
            self.counted = Some(today);
            self.write(today, |s| s.observe_listening(today));
        }
        self.resting = stopped_and_done(now, queue_len);
        if !self.resting {
            self.resting_since.set(None);
        }
    }

    /// The daemon went away (or the connection dropped). Whatever it says when it
    /// answers again is a fresh moment: a resume is likely, rest is not known.
    pub fn lost(&mut self) {
        self.resting = false;
        self.resting_since.set(None);
    }

    /// Show the one mention now? Re-reads the file (small) before deciding.
    /// `open_secs` is the only clock: the resting moment's age is measured on it.
    pub fn should_mention(&self, open_secs: u64, input_focused: bool) -> bool {
        let since = match (self.resting, self.resting_since.get()) {
            (false, _) => None,
            (true, Some(t)) => Some(t.min(open_secs)),
            (true, None) => Some(open_secs),
        };
        self.resting_since.set(since);
        let settled = since.is_some_and(|t| open_secs - t >= support::RESUME_SETTLE_SECS);
        support::should_mention(
            &self.current(),
            Moment { stopped_and_done: self.resting, resuming: !settled, open_secs, input_focused },
        )
    }

    /// The mention was shown: retired for good, whatever the person does next.
    pub fn retire(&mut self, today: Day) {
        self.write(today, |s| s.retire());
    }

    pub fn mark_supporter(&mut self, today: Day) {
        self.write(today, |s| s.mark_supporter(today));
    }

    pub fn forget_supporter(&mut self, today: Day) {
        self.write(today, |s| s.forget_supporter());
    }

    pub fn is_supporter(&self) -> bool {
        self.state.supporter.is_some()
    }

    pub fn state(&self) -> &SupportState {
        &self.state
    }
}

/// The draft's context for a window app. `daemon` is the MPD greeting version,
/// `layout` the window size. Nothing else can ride in: [`Context`] has no field
/// for it.
pub fn context(front_end: &str, daemon: Option<String>, layout: Option<String>) -> Context {
    Context {
        version: hypodj_build_info::version(env!("CARGO_PKG_VERSION"), None),
        front_end: front_end.into(),
        daemon,
        os: Context::os_name(
            std::fs::read_to_string("/etc/os-release").ok().as_deref(),
            std::env::consts::OS,
        ),
        layout,
    }
}

/// The text that would be handed over: the context line, what the person wrote,
/// and the journal only when they ticked the box, scrubbed by [`scrub`]. `None`
/// when they wrote nothing.
pub fn draft_text(ctx: &Context, body: &str, attach_journal: bool, journal: &[String]) -> Option<String> {
    let body = body.trim();
    if body.is_empty() {
        return None;
    }
    let journal: Vec<String> = journal.iter().map(|l| scrub(l)).collect();
    let edited = Edited { text: format!("{}\n\n{body}", ctx.line()), attach_journal };
    Some(feedback::final_text(&edited, &journal))
}

/// One shared scrub for every front end: see `hypodj_client::feedback::scrub`.
pub use hypodj_client::feedback::scrub;

/// Hand a URL to the person's own mail client or browser, as `djc` does. True
/// when a handler took it; the caller then shows the URL itself on false.
pub fn open_uri(url: &str) -> bool {
    std::process::Command::new("xdg-open")
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hypodj_client::model::now_playing;
    use hypodj_client::support::{Mention, THRESHOLD_SPAN_DAYS};

    fn p(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hypodj-app-support-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn resting_means_stopped_with_nothing_left() {
        let stop = now_playing(&p(&[("state", "stop")]), &[]);
        assert!(stopped_and_done(&stop, 0));
        let stop_mid = now_playing(&p(&[("state", "stop"), ("song", "0")]), &[]);
        assert!(!stopped_and_done(&stop_mid, 3), "stopped with rows still to play");
        let stop_end = now_playing(&p(&[("state", "stop"), ("song", "2")]), &[]);
        assert!(!stopped_and_done(&stop_end, 3), "rows still queued");
        let paused = now_playing(&p(&[("state", "pause")]), &[]);
        assert!(!stopped_and_done(&paused, 0));
        let playing = now_playing(&p(&[("state", "play")]), &[]);
        assert!(!stopped_and_done(&playing, 0));
    }

    /// The whole arc on disk: a due person, a resting moment, the mention shows
    /// once, and a second app opened later never shows it again.
    #[test]
    fn mention_shows_once_and_retires_across_apps() {
        let dir = tmp("arc");
        let path = dir.join("hypodj/support.toml");
        let d0 = Day(20_000);
        let mut st = SupportState::new(d0);
        for d in 0..14 {
            st.observe_listening(Day(d0.0 + d));
        }
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, st.to_toml()).unwrap();
        let today = Day(d0.0 + THRESHOLD_SPAN_DAYS);

        let mut a = Asker::open(Some(path.clone()), today);
        assert_eq!(a.state().mention, Mention::Due);
        let playing = now_playing(&p(&[("state", "play")]), &[]);
        a.snapshot(&playing, 3, today);
        assert!(!a.should_mention(120, false), "never during playback");
        let stopped = now_playing(&p(&[("state", "stop")]), &[]);
        a.snapshot(&stopped, 0, today);
        assert!(!a.should_mention(30, false), "not in the first minute");
        assert!(!a.should_mention(120, true), "not over a focused text field");
        assert!(a.should_mention(120, false));
        a.retire(today);
        assert!(!a.should_mention(120, false));

        let mut b = Asker::open(Some(path.clone()), today);
        b.snapshot(&stopped, 0, today);
        assert!(!b.should_mention(120, false), "retired in another app");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn due_at(tag: &str) -> (PathBuf, PathBuf, Day) {
        let dir = tmp(tag);
        let path = dir.join("hypodj/support.toml");
        let d0 = Day(20_000);
        let mut st = SupportState::new(d0);
        for d in 0..14 {
            st.observe_listening(Day(d0.0 + d));
        }
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, st.to_toml()).unwrap();
        (dir, path, Day(d0.0 + THRESHOLD_SPAN_DAYS))
    }

    /// A daemon restart answers stopped and empty until its resume restores the
    /// deck. The rest must hold for the settle window, on the caller's clock
    /// (`open_secs`), before the mention may show; any play, or a lost
    /// connection, starts the window again.
    #[test]
    fn a_resume_is_never_a_resting_moment() {
        use hypodj_client::support::RESUME_SETTLE_SECS as SETTLE;
        let (dir, path, today) = due_at("resume");
        let stopped = now_playing(&p(&[("state", "stop")]), &[]);
        let playing = now_playing(&p(&[("state", "play")]), &[]);
        let mut a = Asker::open(Some(path.clone()), today);
        // Long open, playing, then the daemon restarts: lost, then back stopped.
        a.snapshot(&playing, 2, today);
        assert!(!a.should_mention(600, false));
        a.lost();
        assert!(!a.should_mention(601, false), "no snapshot yet");
        a.snapshot(&stopped, 0, today);
        for t in 602..602 + SETTLE {
            assert!(!a.should_mention(t, false), "shown {}s into a resume", t - 602);
        }
        // The resume lands: the deck plays again, so the window starts over.
        a.snapshot(&playing, 2, today);
        assert!(!a.should_mention(700, false));
        a.snapshot(&stopped, 0, today);
        assert!(!a.should_mention(800, false));
        assert!(!a.should_mention(800 + SETTLE - 1, false));
        assert!(a.should_mention(800 + SETTLE, false), "a rest that held is a rest");
        // A lost connection mid-window starts it over too.
        let mut b = Asker::open(Some(path.clone()), today);
        b.snapshot(&stopped, 0, today);
        assert!(!b.should_mention(100, false));
        b.lost();
        b.snapshot(&stopped, 0, today);
        assert!(!b.should_mention(100 + SETTLE, false), "the window restarted at the reconnect");
        assert!(b.should_mention(100 + 2 * SETTLE, false));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_day_is_written_once_and_supporter_round_trips() {
        let dir = tmp("days");
        let path = dir.join("support.toml");
        let today = Day(20_100);
        let mut a = Asker::open(Some(path.clone()), today);
        let playing = now_playing(&p(&[("state", "play")]), &[]);
        a.snapshot(&playing, 1, today);
        a.snapshot(&playing, 1, today);
        assert_eq!(support::load(&path).unwrap().listened_days, 1);
        a.mark_supporter(today);
        assert!(support::load(&path).unwrap().supporter.is_some());
        a.forget_supporter(today);
        assert!(!a.is_supporter());
        assert_eq!(support::load(&path).unwrap().supporter, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The window draft carries the context line and the person's words, the
    /// journal only when ticked, and nothing about the server.
    #[test]
    fn draft_is_context_plus_words_and_never_the_server() {
        let ctx = Context {
            version: "0.31.0".into(),
            front_end: "djg".into(),
            daemon: Some("0.24.0".into()),
            os: "NixOS".into(),
            layout: Some("920x760".into()),
        };
        assert_eq!(draft_text(&ctx, "  \n ", false, &[]), None);
        let journal = vec!["played Secret Track".to_string()];
        let t = draft_text(&ctx, "the fade was abrupt", false, &journal).unwrap();
        assert!(t.starts_with("hypodj 0.31.0 · djg · daemon 0.24.0"), "{t}");
        assert!(t.ends_with("the fade was abrupt"), "{t}");
        assert!(!t.contains("Secret Track"));
        let t = draft_text(&ctx, "x", true, &journal).unwrap();
        assert!(t.contains("- played Secret Track"), "{t}");
        for u in [feedback::mailto_url(&t), feedback::issue_url(&t)] {
            assert!(!u.contains("navidrome") && !u.contains("4533") && !u.contains("6600"), "{u}");
        }
    }
    fn due_file(tag: &str) -> (PathBuf, PathBuf, Day) {
        let dir = tmp(tag);
        let path = dir.join("hypodj/support.toml");
        let d0 = Day(20_000);
        let mut st = SupportState::new(d0);
        for d in 0..14 { st.observe_listening(Day(d0.0 + d)); }
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, st.to_toml()).unwrap();
        (dir, path, Day(d0.0 + THRESHOLD_SPAN_DAYS))
    }
    #[test]
    fn brk_two_open_apps_show_mention_twice() {
        let (dir, path, today) = due_file("brk-twice");
        let mut a = Asker::open(Some(path.clone()), today);
        let mut b = Asker::open(Some(path.clone()), today);
        let stopped = now_playing(&p(&[("state", "stop")]), &[]);
        a.snapshot(&stopped, 0, today);
        b.snapshot(&stopped, 0, today);
        // The rest begins in both apps (it must hold RESUME_SETTLE_SECS).
        assert!(!a.should_mention(0, false) && !b.should_mention(0, false));
        assert!(a.should_mention(120, false));
        a.retire(today);
        assert_eq!(support::load(&path).unwrap().mention, Mention::Retired);
        let shows = b.should_mention(120, false);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!shows, "second open app shows the retired mention again");
    }
    #[test]
    fn brk_stale_app_erases_supporter() {
        let (dir, path, today) = due_file("brk-sup");
        let mut a = Asker::open(Some(path.clone()), today);
        let mut b = Asker::open(Some(path.clone()), today);
        a.mark_supporter(today);
        assert!(support::load(&path).unwrap().supporter.is_some());
        let playing = now_playing(&p(&[("state", "play")]), &[]);
        b.snapshot(&playing, 1, today);
        let sup = support::load(&path).unwrap().supporter;
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(sup.is_some(), "a writer that never saw the supporter erased it");
    }
    #[test]
    fn brk_unknown_state_counts_as_resting() {
        let unknown = now_playing(&p(&[]), &[]);
        assert!(!stopped_and_done(&unknown, 0), "no status is treated as stopped-and-done");
    }
    #[test]
    fn brk_stopped_with_queued_rows_counts_as_done() {
        let stop = now_playing(&p(&[("state", "stop")]), &[]);
        assert!(!stopped_and_done(&stop, 5), "5 rows queued yet treated as nothing queued");
    }
    #[test]
    fn rev_stopped_with_unplayed_rows_is_not_done() {
        let stop_fresh = now_playing(&p(&[("state", "stop")]), &[]);
        assert!(!stopped_and_done(&stop_fresh, 3), "stopped, 3 rows queued, none ever played");
    }

    /// A corrupt or partial file never nags: unreadable counts as retired, and
    /// the next write does not turn it into a fresh (later due) record.
    #[test]
    fn corrupt_file_never_shows_the_mention() {
        let stopped = now_playing(&p(&[("state", "stop")]), &[]);
        let playing = now_playing(&p(&[("state", "play")]), &[]);
        for (i, junk) in ["\u{0}\u{1}garbage", "first_seen = \"2024-01-01\"\nmention = \"du", "listened_days = 99\n", ""]
            .iter()
            .enumerate()
        {
            let (dir, path, today) = due_file(&format!("corrupt{i}"));
            std::fs::write(&path, junk).unwrap();
            let mut a = Asker::open(Some(path.clone()), today);
            for d in 0..40 {
                a.snapshot(&playing, 1, Day(today.0 + d));
            }
            a.snapshot(&stopped, 0, Day(today.0 + 40));
            a.should_mention(0, false); // the rest begins, so 120 is a settled rest
            let shows = a.should_mention(120, false);
            std::fs::remove_dir_all(&dir).unwrap();
            assert!(!shows, "corrupt file {i:?} brought the mention");
        }
    }

    /// Retired stays retired when the clock goes backwards, in this app and in a
    /// fresh one.
    #[test]
    fn clock_going_backwards_never_resurrects() {
        let (dir, path, today) = due_file("backwards");
        let stopped = now_playing(&p(&[("state", "stop")]), &[]);
        let playing = now_playing(&p(&[("state", "play")]), &[]);
        let mut a = Asker::open(Some(path.clone()), today);
        a.retire(today);
        for back in [Day(today.0 - 1), Day(today.0 - 30), Day(0)] {
            a.snapshot(&playing, 1, back);
            a.snapshot(&stopped, 0, back);
            let mut b = Asker::open(Some(path.clone()), back);
            b.snapshot(&stopped, 0, back);
            a.should_mention(0, false); // the rest begins, so 120 is a settled rest
            b.should_mention(0, false);
            assert!(!a.should_mention(120, false) && !b.should_mention(120, false), "{back:?}");
        }
        assert_eq!(support::load(&path).unwrap().mention, Mention::Retired);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// An attached journal line cannot carry the server URL, a host:port or an
    /// absolute library path.
    #[test]
    fn attached_journal_is_scrubbed_of_server_and_paths() {
        let ctx = Context {
            version: "0.31.0".into(),
            front_end: "djq".into(),
            daemon: None,
            os: "NixOS".into(),
            layout: None,
        };
        let journal = vec![
            "fetch failed https://navidrome.example.org:4533/rest/stream?id=1 (timeout) at 12:30".to_string(),
            "played /srv/music/Artist/Album/01 Secret.flac from navidrome.lan:4533".to_string(),
            "queued \"~/Music/x.flac\"".to_string(),
        ];
        let t = draft_text(&ctx, "x", true, &journal).unwrap();
        for leak in ["https", "navidrome", "4533", "/srv/music", "Secret.flac", "~/Music"] {
            assert!(!t.contains(leak), "{leak} leaked: {t}");
        }
        assert!(t.contains("fetch failed [redacted] (timeout) at 12:30"), "{t}");
    }
}
