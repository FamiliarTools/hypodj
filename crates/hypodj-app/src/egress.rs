//! The egress page of djg and djq: what may leave the machine, and the switches.
//!
//! Toolkit-free and display-free, so both shells click through the same state and
//! the tests here drive it without a window. Every word is `hypodj_setup::egress`'s:
//! this file only decides what the page shows after a click. Turning a path ON shows
//! the core's echo and waits for [`Page::confirm`]; turning one OFF applies at once
//! (reducing egress never needs a confirmation) and still shows the echo.

use hypodj_setup::egress::{self, Gatekeeper, Status};

/// The running daemon's `egress` reply, when one answers.
pub type DaemonView = Box<dyn Fn() -> Option<Vec<(String, String)>> + Send + Sync>;

/// Ask the daemon at `host:port` for its own view. `None` when nothing answers.
pub fn daemon_view(host: String, port: u16) -> DaemonView {
    Box::new(move || {
        let mut c = hypodj_client::mpd::MpdConn::connect(&host, port).ok()?;
        c.command("egress").ok()
    })
}

/// One row of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowView {
    pub id: String,
    pub name: String,
    /// The core's one line for this row ([`egress::row_line`]).
    pub line: String,
    /// The core's terms for this row, when the catalogue gives it terms
    /// ([`egress::terms_line`]); a listing shows it under the row.
    pub terms: Option<String>,
    pub on: bool,
    /// Only a gated (third-party) row has a switch.
    pub switchable: bool,
}

/// The echo waiting for a yes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    pub id: String,
    pub lines: Vec<String>,
}

pub struct Page {
    gk: Gatekeeper,
    by: &'static str,
    daemon: DaemonView,
    pub status: Status,
    /// An enable echo waiting for [`Page::confirm`] or [`Page::cancel`].
    pub pending: Option<Pending>,
    /// What the last switch said (echo and armed lines, or the error sentence).
    pub said: Vec<String>,
}

impl Page {
    /// Open the page: `by` is the surface name written into the consent file
    /// ([`egress::BY_DJG`] or [`egress::BY_DJQ`]).
    pub fn open(gk: Gatekeeper, by: &'static str, daemon: DaemonView) -> Page {
        let status = egress::status_preferring(daemon(), &gk);
        Page { gk, by, daemon, status, pending: None, said: Vec::new() }
    }

    /// Re-read the daemon's view (or the file).
    pub fn refresh(&mut self) {
        self.status = egress::status_preferring((self.daemon)(), &self.gk);
    }

    /// The heading.
    pub fn title(&self) -> &'static str {
        egress::TITLE
    }

    /// The core's status lines, exactly.
    pub fn lines(&self) -> Vec<String> {
        self.status.lines()
    }

    /// The core's lines above the rows (headline, unreadable-file line).
    pub fn head_lines(&self) -> Vec<String> {
        self.status.head_lines()
    }

    pub fn rows(&self) -> Vec<RowView> {
        self.status
            .rows
            .iter()
            .map(|r| RowView {
                id: r.id.clone(),
                name: r.name.clone(),
                line: egress::row_line(r),
                terms: egress::terms_line(r).map(|t| t.trim_start().to_string()),
                on: r.on,
                switchable: r.gated,
            })
            .collect()
    }

    /// A switch was flipped. ON: show the echo, write nothing. OFF: write now and
    /// say the echo plus the armed line.
    pub fn toggle(&mut self, id: &str, on: bool) {
        self.said.clear();
        self.pending = None;
        let p = match egress::switchable(id) {
            Ok(p) => p,
            Err(e) => {
                self.said = vec![e.sentence()];
                return;
            }
        };
        if on {
            self.pending = Some(Pending { id: p.id.to_string(), lines: egress::echo(p, true).lines });
            return;
        }
        let mut said = egress::echo(p, false).lines;
        said.extend(self.write(p.id, false));
        self.said = said;
        self.refresh();
        self.check(p.id, false);
    }

    /// The yes under an enable echo: write it, say the armed line.
    pub fn confirm(&mut self) {
        let Some(p) = self.pending.take() else { return };
        self.said = self.write(&p.id, true);
        self.refresh();
        self.check(&p.id, true);
    }

    /// After a switch: the shared daemon check's notes (the same words djc and
    /// dj-gui show), when the running daemon does not agree.
    fn check(&mut self, id: &str, enabled: bool) {
        let c = egress::check_daemon(Some(&self.status), self.gk.file.as_deref(), id, enabled);
        self.said.extend(c.notes);
    }

    /// The no under an enable echo: nothing changes.
    pub fn cancel(&mut self) {
        self.pending = None;
        self.said.clear();
    }

    fn write(&self, id: &str, on: bool) -> Vec<String> {
        let res = match &self.gk.file {
            Some(f) => egress::switch_at(f, id, on, self.by),
            None => Err(egress::SwitchError::Io("no config directory (set HOME or HYPODJ_EGRESS_DIR)".into())),
        };
        match res {
            Ok(done) => egress::armed(done.path, done.enabled).lines,
            Err(e) => vec![e.sentence()],
        }
    }

    /// The page as one JSON object (djq's QML reads this).
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "title": self.title(),
            "lines": self.lines(),
            "head": self.head_lines(),
            "rows": self.rows().iter().map(|r| serde_json::json!({
                "id": r.id, "name": r.name, "line": r.line, "terms": r.terms, "on": r.on, "switchable": r.switchable,
            })).collect::<Vec<_>>(),
            "pending": self.pending.as_ref().map(|p| serde_json::json!({"id": p.id, "lines": p.lines})),
            "said": self.said,
            "choiceOn": egress::CHOICE_ON,
            "choiceOff": egress::CHOICE_OFF,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("hypodj-app-egress-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d.join(egress::FILE)
    }

    fn page(file: &std::path::Path, by: &'static str) -> Page {
        Page::open(Gatekeeper::at(file), by, Box::new(|| None))
    }

    #[test]
    fn a_fresh_dir_lists_every_gated_path_off_in_the_cores_words() {
        let f = tmp("fresh");
        let p = page(&f, egress::BY_DJG);
        assert_eq!(p.lines(), egress::status_at(Some(&f), &egress::Legacy::default(), "file").lines());
        let gated: Vec<String> = p.rows().into_iter().filter(|r| r.switchable).map(|r| r.id).collect();
        assert_eq!(gated, egress::gated_ids().collect::<Vec<_>>());
        assert!(p.rows().iter().filter(|r| r.id != egress::TRASH_DOOR).all(|r| r.on != r.switchable));
        // The trash door needs the daemon's config: without a daemon it is neither
        // on nor switchable, and its line says so in the core's words.
        let door = p.rows().into_iter().find(|r| r.id == egress::TRASH_DOOR).unwrap();
        assert!(!door.on && !door.switchable && door.line.contains("unknown without the daemon"), "{}", door.line);
        assert_eq!(p.title(), egress::TITLE);
    }

    #[test]
    fn a_row_with_terms_carries_them_for_the_list() {
        let f = tmp("terms");
        let p = page(&f, egress::BY_DJQ);
        for r in p.rows() {
            let want = (r.id == egress::CLAUDE).then(|| egress::CLAUDE_TERMS.to_string());
            assert_eq!(r.terms, want, "{}", r.id);
        }
        let j = p.to_json();
        let claude = j["rows"].as_array().unwrap().iter().find(|r| r["id"] == egress::CLAUDE).unwrap();
        assert_eq!(claude["terms"], egress::CLAUDE_TERMS);
        assert_eq!(j["head"].as_array().unwrap().len(), p.head_lines().len());
    }

    #[test]
    fn enable_without_the_yes_changes_nothing_and_shows_the_echo() {
        for by in [egress::BY_DJG, egress::BY_DJQ] {
            let f = tmp(by);
            let mut p = page(&f, by);
            p.toggle("identify", true);
            let echo = egress::echo(egress::info("identify").unwrap(), true).lines;
            assert_eq!(p.pending.as_ref().unwrap().lines, echo);
            assert!(!f.exists(), "nothing may be written before the yes");
            p.cancel();
            assert!(!f.exists() && p.pending.is_none());
            p.toggle("identify", true);
            p.confirm();
            let c = egress::load(&f).unwrap();
            assert!(c.entries["identify"].enabled);
            assert_eq!(c.entries["identify"].by, by);
            assert_eq!(p.said, egress::armed(egress::info("identify").unwrap(), true).lines);
            assert!(p.rows().iter().find(|r| r.id == "identify").unwrap().on);
        }
    }

    #[test]
    fn disable_applies_at_once_and_says_the_echo() {
        let f = tmp("off");
        let mut p = page(&f, egress::BY_DJQ);
        p.toggle("claude", true);
        p.confirm();
        p.toggle("claude", false);
        let info = egress::info("claude").unwrap();
        let mut want = egress::echo(info, false).lines;
        want.extend(egress::armed(info, false).lines);
        assert_eq!(p.said, want);
        assert!(!egress::load(&f).unwrap().entries["claude"].enabled);
    }

    #[test]
    fn a_path_that_is_never_switched_says_why() {
        let f = tmp("server");
        let mut p = page(&f, egress::BY_DJG);
        p.toggle("server", true);
        assert!(p.pending.is_none());
        assert_eq!(p.said, vec![egress::switchable("server").unwrap_err().sentence()]);
        assert!(!f.exists());
    }

    #[test]
    fn the_daemon_view_is_preferred() {
        let f = tmp("daemon");
        let mut legacy = egress::Legacy::default();
        legacy.on.insert(egress::IDENTIFY, egress::Source::Config);
        let pairs = egress::status_at(Some(&f), &legacy, "daemon").to_pairs();
        let p = Page::open(Gatekeeper::at(&f), egress::BY_DJG, Box::new(move || Some(pairs.clone())));
        assert_eq!(p.status.origin, "daemon");
        assert!(p.rows().iter().find(|r| r.id == "identify").unwrap().on);
        let j = p.to_json();
        assert_eq!(j["choiceOn"], egress::CHOICE_ON);
    }
}
