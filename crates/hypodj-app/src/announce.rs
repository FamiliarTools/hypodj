//! The announcement row both desktop apps show (design section 8): every
//! announcement, its own and other connections', newest first, each with its
//! sentence and a live countdown, a Cancel and a Go now, then the terminal line
//! once it settles. A thin wrapper over the one [`Board`] in
//! `hypodj_client::announce`, so djg, djq and dj-gui stack, tick and settle the
//! same way and every word is the shared formatter's.

use std::time::{Duration, Instant};

use hypodj_client::announce::{Announcement, Board};

/// How often the row re-reads `nl status` while something counts down. The idle
/// `announce` wake is the fast path; this catches a settle the wake missed.
pub const POLL: Duration = Duration::from_secs(1);

/// One line of the row, ready to draw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: String,
    /// The sentence and countdown while live, the terminal line once settled.
    pub line: String,
    /// The steps, where the row has room.
    pub detail: Vec<String>,
    /// Still counting down: Cancel and Go now apply.
    pub live: bool,
    /// The newest live one.
    pub newest: bool,
}

/// What a desktop app keeps for its announcement row.
#[derive(Debug, Clone, Default)]
pub struct Strip {
    board: Board,
    polled: Option<Instant>,
}

impl Strip {
    /// Fold records: `own` when they answer this app's own request, `full` when
    /// they are a whole `nl status` listing.
    pub fn absorb(&mut self, recs: Vec<Announcement>, own: bool, full: bool, now: Instant) {
        if full {
            self.board.sync(recs, now);
        } else {
            self.board.absorb(recs, now, own);
        }
    }

    /// Per UI tick: let settled lines go after their linger, and say whether it is
    /// time to re-read `nl status` (something counts down, and a [`POLL`] passed).
    pub fn tick(&mut self, now: Instant) -> bool {
        self.board.prune(now);
        let live = self.board.items().iter().any(|s| s.a.is_live() || s.a.state == "acting");
        if live && self.polled.is_none_or(|t| now.saturating_duration_since(t) >= POLL) {
            self.polled = Some(now);
            return true;
        }
        false
    }

    /// The rows to draw now, newest first.
    pub fn rows(&self, now: Instant) -> Vec<Row> {
        let newest = self.board.newest_live().map(|s| s.a.id.clone());
        self.board
            .items()
            .iter()
            .map(|s| Row {
                id: s.a.id.clone(),
                line: s.line(now),
                detail: s.detail(),
                live: s.a.is_live(),
                newest: newest.as_deref() == Some(s.a.id.as_str()),
            })
            .collect()
    }

    /// The newest announcement still counting down.
    pub fn newest_live(&self) -> Option<String> {
        self.board.newest_live().map(|s| s.a.id.clone())
    }

    pub fn is_empty(&self) -> bool {
        self.board.is_empty()
    }

    /// The connection dropped: forget, the next `nl status` refills.
    pub fn clear(&mut self) {
        self.board.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(id: &str, state: &str) -> Announcement {
        Announcement {
            id: id.into(),
            state: state.into(),
            kind: "queue".into(),
            say: "clear the whole queue".into(),
            at: "2026-12-15T21:04:13Z".into(),
            in_secs: 5,
            ..Default::default()
        }
    }

    #[test]
    fn the_row_stacks_ticks_and_settles() {
        let t0 = Instant::now();
        let mut s = Strip::default();
        assert!(!s.tick(t0), "nothing to poll for");
        s.absorb(vec![rec("nl-a1", "announced")], true, false, t0);
        s.absorb(vec![rec("nl-b2", "announced")], false, false, t0);
        let rows = s.rows(t0 + Duration::from_millis(1500));
        assert_eq!(rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["nl-b2", "nl-a1"], "newest first");
        assert!(rows[0].newest && !rows[1].newest);
        assert!(rows[0].line.starts_with("clear the whole queue, in 4 s, at "), "{}", rows[0].line);
        assert!(s.tick(t0), "something counts down: poll");
        assert!(!s.tick(t0 + Duration::from_millis(500)), "at most once a second");
        // A newer one does not cancel the older: both stay until each settles.
        s.absorb(vec![rec("nl-b2", "cancelled"), rec("nl-a1", "announced")], false, true, t0);
        assert_eq!(s.newest_live().as_deref(), Some("nl-a1"));
        let rows = s.rows(t0);
        assert!(rows.iter().any(|r| r.id == "nl-b2" && !r.live && r.line.starts_with("cancelled")));
        s.tick(t0 + hypodj_client::announce::LINGER);
        assert_eq!(s.rows(t0).len(), 1);
    }
}
