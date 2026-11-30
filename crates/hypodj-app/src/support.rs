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

/// The player is stopped and nothing is left to play: the queue is empty, or the
/// last row has played. Paused is not a resting moment; it waits for the person.
pub fn stopped_and_done(now: &NowPlaying, queue_len: usize) -> bool {
    let stopped = matches!(now.state.as_deref(), Some("stop") | None);
    stopped && (queue_len == 0 || now.song.is_none_or(|s| s + 1 >= queue_len))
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
}

impl Asker {
    /// Record the client run (creates the file with `first_seen` on a first run).
    pub fn open(path: Option<PathBuf>, today: Day) -> Asker {
        let state = match &path {
            Some(p) => support::update(p, today, |s| s.advance(today))
                .unwrap_or_else(|_| support::load(p).unwrap_or_else(|| SupportState::new(today))),
            None => SupportState::new(today),
        };
        Asker { path, state, counted: None, resting: false }
    }

    /// The real per-user file (`$XDG_STATE_HOME/hypodj/support.toml`).
    pub fn open_default(today: Day) -> Asker {
        let path = support::state_path(&Env { get: &|k| std::env::var(k).ok() });
        Asker::open(path, today)
    }

    fn write(&mut self, today: Day, f: impl FnOnce(&mut SupportState)) {
        match &self.path {
            Some(p) => {
                let mut mine = self.state.clone();
                f(&mut mine);
                // A failed write keeps the in-memory answer: the person still
                // sees their choice honoured for this run.
                self.state = support::update(p, today, |s| *s = mine.clone()).unwrap_or(mine);
            }
            None => f(&mut self.state),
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
    }

    /// Show the one mention now? Pure over what the app told us.
    pub fn should_mention(&self, open_secs: u64, input_focused: bool) -> bool {
        support::should_mention(
            &self.state,
            Moment { stopped_and_done: self.resting, resuming: false, open_secs, input_focused },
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
/// and the journal only when they ticked the box. `None` when they wrote nothing.
pub fn draft_text(ctx: &Context, body: &str, attach_journal: bool, journal: &[String]) -> Option<String> {
    let body = body.trim();
    if body.is_empty() {
        return None;
    }
    let edited = Edited { text: format!("{}\n\n{body}", ctx.line()), attach_journal };
    Some(feedback::final_text(&edited, journal))
}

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
        assert!(stopped_and_done(&stop_end, 3));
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
}
