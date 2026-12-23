//! dj-gui's half of support and feedback. Design: `docs/design/support-and-feedback.md`.
//!
//! The decision is NOT made here. The state machine, the copy and the draft are
//! hypodj-client's (`support`, `feedback`); the folding of what a front end sees into
//! "show the one mention now?" is `hypodj_app::support::Asker`, the same object djg and
//! djq use, so the three front ends cannot disagree on when to ask or forget a retire
//! another one wrote. This module only feeds the Asker what the TUI already holds
//! (the snapshot, how long it has been open, whether a text input has focus) and puts
//! its answer on [`TuiState::mention`]. Every input that changes with time (`today`,
//! `open_secs`) is an argument; only the render loop reads a clock.

use std::path::PathBuf;

use hypodj_app::support::{stopped_and_done, Asker};
use hypodj_client::support::{self, Day};

use crate::state::TuiState;

pub struct SupportUi {
    asker: Asker,
    path: Option<PathBuf>,
    /// This run already showed the mention. The file says so too (retired on show);
    /// this only spares the re-read on every later tick.
    shown: bool,
}

impl SupportUi {
    /// Record the client run (creates the file with `first_seen` on a first run).
    /// `None` keeps everything in memory (no HOME and no XDG_STATE_HOME).
    pub fn open(path: Option<PathBuf>, today: Day) -> SupportUi {
        SupportUi { asker: Asker::open(path.clone(), today), path, shown: false }
    }

    /// The real per-user file (`$XDG_STATE_HOME/hypodj/support.toml`).
    pub fn open_default(today: Day) -> SupportUi {
        let path = support::state_path(&hypodj_client::config::Env { get: &|k| std::env::var(k).ok() });
        SupportUi::open(path, today)
    }

    /// Fold the current snapshot. Counts a listening day, keeps `state.supporter` in
    /// step with the file, and raises the one mention when the shared rule says so -
    /// retiring it on disk in the same motion, so a crash, a quit or a second front
    /// end can never show it again. A mention on screen is withdrawn the moment the
    /// resting moment ends (music started from elsewhere): it is never shown while
    /// something plays.
    pub fn fold(&mut self, state: &mut TuiState, today: Day, open_secs: u64) {
        if !state.connected {
            // A snapshot from a dead socket is not a resting moment, and what the
            // daemon says when it is back is likely a resume: start the window over.
            state.mention = false;
            self.asker.lost();
            return;
        }
        self.asker.snapshot(&state.now, state.queue.len(), today);
        state.supporter = match self.path.as_deref().and_then(support::load) {
            Some(disk) => disk.supporter.is_some(),
            None => self.asker.is_supporter(),
        };
        if state.mention {
            if !stopped_and_done(&state.now, state.queue.len()) {
                state.mention = false;
            }
            return;
        }
        if self.shown {
            return;
        }
        if self.asker.should_mention(open_secs, state.input_focused()) {
            self.asker.retire(today);
            self.shown = true;
            state.mention = true;
        }
    }

    /// `d` on the Support page: say (or forget) "I support it".
    pub fn set_supporter(&mut self, state: &mut TuiState, yes: bool, today: Day) {
        if yes {
            self.asker.mark_supporter(today);
        } else {
            self.asker.forget_supporter(today);
        }
        state.supporter = self.asker.is_supporter();
        state.mention = false;
    }
}

/// Today from the wall clock. Only the render loop calls this.
pub fn today() -> Day {
    hypodj_app::support::today()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use hypodj_client::model::{now_playing, parse_queue};
    use hypodj_client::support::{Mention, SupportState, THRESHOLD_SPAN_DAYS};

    use crate::state::{Intent, Panel};

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("dj-gui-support-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d.join("hypodj/support.toml")
    }

    /// A person past the threshold: 14 listening days over 21.
    fn due(tag: &str) -> (PathBuf, Day) {
        let path = tmp(tag);
        let d0 = Day(20_000);
        let mut st = SupportState::new(d0);
        for d in 0..14 {
            st.observe_listening(Day(d0.0 + d));
        }
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, st.to_toml()).unwrap();
        (path, Day(d0.0 + THRESHOLD_SPAN_DAYS))
    }

    fn cleanup(path: &std::path::Path) {
        let _ = std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
    }

    fn kv(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn deck(state: &str, rows: usize) -> TuiState {
        let mut s = TuiState::new();
        let pairs: Vec<(String, String)> = (0..rows)
            .flat_map(|i| kv(&[("file", &format!("song/{i}")), ("Title", &format!("t{i}")), ("Pos", &i.to_string())]))
            .collect();
        let queue = parse_queue(&pairs);
        assert_eq!(queue.len(), rows);
        s.apply_snapshot(now_playing(&kv(&[("state", state)]), &[]), queue);
        s
    }

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    #[test]
    fn never_shown_while_rows_remain_or_music_plays() {
        let (path, today) = due("rows");
        let mut ui = SupportUi::open(Some(path.clone()), today);
        for (st, rows) in [("stop", 3), ("play", 0), ("play", 2), ("pause", 0)] {
            let mut s = deck(st, rows);
            ui.fold(&mut s, today, 600);
            assert!(!s.mention, "shown while {st} with {rows} rows");
        }
        // Not in the first minute, and not over a focused input.
        let mut s = deck("stop", 0);
        ui.fold(&mut s, today, 59);
        assert!(!s.mention, "shown in the first minute");
        s.mode = crate::state::Mode::Command;
        ui.fold(&mut s, today, 600);
        assert!(!s.mention, "shown over the command line");
        assert_eq!(support::load(&path).unwrap().mention, Mention::Due, "nothing retired yet");
        cleanup(&path);
    }

    #[test]
    fn shown_once_retired_on_show_and_any_key_clears_it() {
        let (path, today) = due("once");
        let mut ui = SupportUi::open(Some(path.clone()), today);
        let mut s = deck("stop", 0);
        ui.fold(&mut s, today, 1); // the rest begins (it must hold RESUME_SETTLE_SECS)
        ui.fold(&mut s, today, 61);
        assert!(s.mention, "a due person at a resting moment sees it");
        assert_eq!(support::load(&path).unwrap().mention, Mention::Retired, "retired the moment it shows");
        // Any key does its normal job and the line is gone.
        assert_eq!(s.handle_key(key('?')), None);
        assert!(!s.mention && s.help_open, "the key still did its job");
        s.help_open = false;
        // Later ticks in the same run never bring it back.
        for t in 62..200 {
            ui.fold(&mut s, today, t);
            assert!(!s.mention);
        }
        cleanup(&path);
    }

    #[test]
    fn f_and_s_on_the_mention_are_its_own_actions() {
        let (path, today) = due("keys");
        let mut ui = SupportUi::open(Some(path.clone()), today);
        let mut s = deck("stop", 0);
        ui.fold(&mut s, today, 1); // the rest begins (it must hold RESUME_SETTLE_SECS)
        ui.fold(&mut s, today, 61);
        assert_eq!(s.handle_key(key('f')), Some(Intent::Feedback));
        assert!(!s.mention);
        s.mention = true;
        assert_eq!(s.handle_key(key('s')), None);
        assert!(s.heard_open && s.panel == Panel::Support);
        assert!(s.heard_lines.iter().any(|l| l.contains("EUR 4 a month")));
        // Without the mention, `s` is star again, never the Support page.
        let mut s = deck("stop", 0);
        assert!(!matches!(s.handle_key(key('s')), Some(Intent::Feedback)));
        assert!(!s.heard_open);
        cleanup(&path);
    }

    #[test]
    fn a_mention_on_screen_is_withdrawn_when_music_starts() {
        let (path, today) = due("withdraw");
        let mut ui = SupportUi::open(Some(path.clone()), today);
        let mut s = deck("stop", 0);
        ui.fold(&mut s, today, 1); // the rest begins (it must hold RESUME_SETTLE_SECS)
        ui.fold(&mut s, today, 61);
        assert!(s.mention);
        s.apply_snapshot(now_playing(&kv(&[("state", "play")]), &[]), Vec::new());
        ui.fold(&mut s, today, 62);
        assert!(!s.mention, "never shown while something plays");
        cleanup(&path);
    }

    /// Retired stays retired: a fresh run (the next dj-gui, or djg) never shows it,
    /// whatever days pass, and neither does a clock that goes backwards.
    #[test]
    fn retired_never_returns() {
        let (path, today) = due("retired");
        let mut ui = SupportUi::open(Some(path.clone()), today);
        let mut s = deck("stop", 0);
        ui.fold(&mut s, today, 1); // the rest begins (it must hold RESUME_SETTLE_SECS)
        ui.fold(&mut s, today, 61);
        assert!(s.mention);
        for day in [today.0 + 1, today.0 + 400, today.0 - 30, 0] {
            let mut next = SupportUi::open(Some(path.clone()), Day(day));
            let mut s = deck("play", 1);
            next.fold(&mut s, Day(day), 600);
            let mut s = deck("stop", 0);
            next.fold(&mut s, Day(day), 600);
            assert!(!s.mention, "came back on day {day}");
        }
        assert_eq!(support::load(&path).unwrap().mention, Mention::Retired);
        cleanup(&path);
    }

    /// A corrupt or partial file never nags, however long the person listens after.
    #[test]
    fn corrupt_file_never_nags() {
        for (i, junk) in ["\u{0}\u{1}garbage", "first_seen = \"2024-01-01\"\nmention = \"du", "listened_days = 99\n", ""]
            .iter()
            .enumerate()
        {
            let (path, today) = due(&format!("corrupt{i}"));
            std::fs::write(&path, junk).unwrap();
            let mut ui = SupportUi::open(Some(path.clone()), today);
            for d in 0..40 {
                let mut s = deck("play", 1);
                ui.fold(&mut s, Day(today.0 + d), 600);
            }
            let mut s = deck("stop", 0);
            ui.fold(&mut s, Day(today.0 + 40), 600);
            cleanup(&path);
            assert!(!s.mention, "corrupt file {i} brought the mention");
        }
    }

    #[test]
    fn every_support_line_fits_its_renderer() {
        // The status-line slot is one unwrapped row: the mention and the choosers
        // must fit an 80-column terminal. The Support page panel wraps, so every row
        // must fit its inner width on an 80-column terminal (76) to stay one row.
        use hypodj_client::support::copy;
        for l in [copy::MENTION, copy::SEND_CHOOSER, copy::COPY_CHOOSER] {
            assert!(l.chars().count() <= 80, "{l}");
        }
        for supporter in [false, true] {
            let mut s = deck("stop", 0);
            s.supporter = supporter;
            s.open_support();
            for l in &s.heard_lines {
                assert!(l.chars().count() <= 76, "{l}");
            }
        }
    }

    #[test]
    fn a_supporter_is_never_asked_and_sees_thanks() {
        let (path, today) = due("supporter");
        let mut ui = SupportUi::open(Some(path.clone()), today);
        let mut s = deck("stop", 0);
        ui.set_supporter(&mut s, true, today);
        ui.fold(&mut s, today, 600);
        assert!(!s.mention && s.supporter);
        s.open_support();
        assert!(s.heard_lines[0].contains("Thank you"), "{:?}", s.heard_lines);
        assert!(!s.heard_lines.iter().any(|l| l.contains("EUR 4")));
        assert_eq!(s.handle_key(key('d')), Some(Intent::Supporter(false)));
        ui.set_supporter(&mut s, false, today);
        assert!(!s.supporter);
        assert_eq!(support::load(&path).unwrap().supporter, None);
        cleanup(&path);
    }

    #[test]
    fn the_draft_panel_hands_over_exactly_its_text_or_discards() {
        let mut s = TuiState::new();
        s.open_draft("hypodj 0.31.0 · dj-gui\n\nthe fade was abrupt".into());
        assert!(s.heard_open && s.panel == Panel::Feedback);
        match s.handle_key(key('g')) {
            Some(Intent::OpenUrl(u)) => {
                assert!(u.starts_with("https://github.com/FamiliarTools/hypodj/issues/new?"), "{u}");
                assert!(u.contains("the%20fade%20was%20abrupt"), "{u}");
            }
            other => panic!("{other:?}"),
        }
        assert!(!s.heard_open && s.draft.is_none());
        s.open_draft("x".into());
        assert!(matches!(s.handle_key(key('m')), Some(Intent::OpenUrl(u)) if u.starts_with("mailto:")));
        s.open_draft("x".into());
        assert_eq!(s.handle_key(key('z')), None);
        assert!(!s.heard_open && s.draft.is_none(), "anything else discards");
    }

    #[test]
    fn with_no_editor_the_input_line_is_the_draft() {
        let mut s = TuiState::new();
        s.open_feedback_line();
        assert!(s.input_focused(), "typing a draft is a focused text input");
        for c in "the fade was abrupt".chars() {
            assert_eq!(s.handle_key(key(c)), None, "a draft key is text, never a binding");
        }
        assert_eq!(
            s.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Some(Intent::FeedbackLine("the fade was abrupt".into()))
        );
        assert!(!s.feedback_line && s.mode == crate::state::Mode::Normal && s.input.is_empty());
        // Esc discards, and the next `:` line is a command line again.
        s.open_feedback_line();
        s.handle_key(key('x'));
        s.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!s.feedback_line && s.input.is_empty());
        s.handle_key(key(':'));
        for c in "feedback".chars() {
            s.handle_key(key(c));
        }
        assert_eq!(s.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)), Some(Intent::Feedback));
    }

    #[test]
    fn c_copies_the_full_draft_only_when_the_link_is_cut() {
        use hypodj_client::support::copy;
        let mut s = TuiState::new();
        s.open_draft("short".into());
        assert!(!s.heard_lines.iter().any(|l| l == copy::COPY_CHOOSER));
        assert_eq!(s.handle_key(key('c')), None, "nothing to copy: the link carries it all");
        let long = "every word of it ".repeat(800);
        s.open_draft(long.clone());
        assert!(s.heard_lines.iter().any(|l| l == copy::COPY_CHOOSER));
        assert_eq!(s.handle_key(key('c')), Some(Intent::CopyDraft(long.clone())));
        assert!(s.heard_open && s.draft.as_deref() == Some(long.as_str()), "copy keeps the draft open");
        assert!(matches!(s.handle_key(key('g')), Some(Intent::OpenUrl(_))));
    }

    #[test]
    fn support_is_reachable_from_help_the_key_and_the_line() {
        let mut s = TuiState::new();
        s.handle_key(key('?'));
        s.handle_key(key('S'));
        assert!(s.heard_open && s.panel == Panel::Support && !s.help_open);
        s.handle_key(key('S'));
        assert!(!s.heard_open, "its own letter closes it");
        s.handle_key(key(':'));
        for c in "support".chars() {
            s.handle_key(key(c));
        }
        s.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(s.heard_open && s.panel == Panel::Support);
        assert_eq!(s.handle_key(key('o')), Some(Intent::OpenUrl("https://hypodj.familiartools.tech/#get".into())));
        s.handle_key(key(':'));
        for c in "feedback".chars() {
            s.handle_key(key(c));
        }
        assert_eq!(s.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)), Some(Intent::Feedback));
    }
}
