//! The first-run pane: what HypoDJ shows when there is no daemon to talk to AND no
//! config for one to read. Three fields and a store choice, then the same
//! echo-before-write summary `djc setup` prints, then the same apply, all from
//! `hypodj-setup`; this file is only the chrome. After a successful apply it waits
//! for the daemon to come up on the usual address and hands over to the jukebox.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use ratatui::Frame;

use hypodj_setup::plan::{self, Plan};
use hypodj_setup::{Applied, Password, SecretBackend, SetupError, SetupRequest, StoreChoice};
use hypodj_style::{Role, Spoken, State, TermBg};

pub use hypodj_setup::{daemon_up, first_run_target};

const URL: usize = 0;
const USER: usize = 1;
const PASS: usize = 2;
const STORE: usize = 3;

pub enum Phase {
    Editing { said: Option<Spoken> },
    Testing { rx: Receiver<Result<Plan, SetupError>> },
    Echo(Box<Plan>),
    /// The yes was given: storing the password and writing the config off the
    /// render thread (a keyring write may wait on an unlock prompt).
    Applying { rx: Receiver<Result<Applied, SetupError>> },
    /// Applied; waiting for the daemon to answer.
    Applied { done: Box<Applied>, last_poll: Option<Instant> },
    /// The daemon answered: the caller hands over to the jukebox.
    Connected,
}

pub enum Outcome {
    Stay,
    Quit,
    /// Setup dismissed: open the ordinary (disconnected) jukebox instead. Setup is
    /// an offer, never a gate, so a misjudged first run costs one key.
    Skip,
}

pub struct SetupPane {
    pub fields: [String; 3],
    pub store: StoreChoice,
    pub focus: usize,
    pub config_path: PathBuf,
    pub phase: Phase,
    pub keyring: Arc<dyn SecretBackend>,
    pub host: String,
    pub port: u16,
    pub bg: TermBg,
    pub truecolor: bool,
    /// Esc on the fields: the person chose the jukebox over setup.
    pub skipped: bool,
}

impl SetupPane {
    pub fn new(config_path: PathBuf, keyring: Arc<dyn SecretBackend>, host: &str, port: u16) -> Self {
        Self {
            fields: Default::default(),
            store: StoreChoice::Auto,
            focus: URL,
            config_path,
            phase: Phase::Editing { said: None },
            keyring,
            host: host.to_string(),
            port,
            bg: TermBg::dark_default(),
            truecolor: false,
            skipped: false,
        }
    }

    /// Waiting on the connection test (a front-end settle loop polls this).
    pub fn busy(&self) -> bool {
        matches!(self.phase, Phase::Testing { .. } | Phase::Applying { .. })
    }

    /// Is the password field the one keys go to now?
    pub fn typing_password(&self) -> bool {
        matches!(self.phase, Phase::Editing { .. }) && self.focus == PASS
    }

    pub fn connected(&self) -> bool {
        matches!(self.phase, Phase::Connected)
    }

    fn request(&self) -> SetupRequest {
        SetupRequest {
            url: self.fields[URL].clone(),
            username: self.fields[USER].clone(),
            password: Password::new(self.fields[PASS].clone()),
            store: self.store,
            config_path: self.config_path.clone(),
            mpd_bind: hypodj_setup::mpd_bind_for_front(&self.host, self.port),
            replace: false,
            offline: false,
        }
    }

    /// Run the connection test off the render thread.
    fn submit(&mut self) {
        let req = self.request();
        let kr = self.keyring.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(plan::prepare(&req, kr.as_ref()));
        });
        self.phase = Phase::Testing { rx };
    }

    /// Advance anything asynchronous: the test result, the daemon poll.
    pub fn tick(&mut self) {
        match &mut self.phase {
            Phase::Testing { rx } => match rx.try_recv() {
                Ok(Ok(p)) => self.phase = Phase::Echo(Box::new(p)),
                Ok(Err(e)) => {
                    self.phase = Phase::Editing { said: Some(e.spoken()) };
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.phase = Phase::Editing {
                        said: Some(Spoken::new(State::Refused, vec!["The connection test stopped unexpectedly.".into()])),
                    };
                }
            },
            Phase::Applying { rx } => match rx.try_recv() {
                Ok(Ok(done)) => self.phase = Phase::Applied { done: Box::new(done), last_poll: None },
                Ok(Err(e)) => self.phase = Phase::Editing { said: Some(plan::apply_failed_spoken(&e)) },
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.phase = Phase::Editing {
                        said: Some(Spoken::new(State::Refused, vec!["Writing the config stopped unexpectedly.".into()])),
                    };
                }
            },
            Phase::Applied { last_poll, .. } => {
                if last_poll.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
                    *last_poll = Some(Instant::now());
                    if daemon_up(&self.host, self.port) {
                        self.phase = Phase::Connected;
                    }
                }
            }
            _ => {}
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Outcome {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            return Outcome::Quit;
        }
        match &self.phase {
            Phase::Editing { .. } => self.edit_key(key),
            Phase::Testing { .. } => {
                if key.code == KeyCode::Esc {
                    // Back to the fields, as Esc does on a refusal: the test is
                    // cancelled (its result is dropped) and the answers are kept.
                    self.phase = Phase::Editing { said: None };
                    return Outcome::Stay;
                }
                Outcome::Stay
            }
            Phase::Connected => {
                if key.code == KeyCode::Esc {
                    self.skipped = true;
                    return Outcome::Skip;
                }
                Outcome::Stay
            }
            Phase::Echo(p) => {
                let armable = p.armable();
                match key.code {
                    KeyCode::Char('y') | KeyCode::Char('Y') if armable => {
                        // The plan carries the password it tested; apply stores that one.
                        let p = (**p).clone();
                        let kr = self.keyring.clone();
                        let (tx, rx) = mpsc::channel();
                        std::thread::spawn(move || {
                            let _ = tx.send(plan::apply(&p, kr.as_ref()));
                        });
                        self.phase = Phase::Applying { rx };
                        Outcome::Stay
                    }
                    KeyCode::Char('q') => Outcome::Quit,
                    // n, Esc, or any key after a refusal: back to the fields, kept.
                    _ => {
                        self.phase = Phase::Editing { said: None };
                        Outcome::Stay
                    }
                }
            }
            // Half a write must not be cut off by a stray key: only Ctrl-C leaves.
            Phase::Applying { .. } => Outcome::Stay,
            Phase::Applied { .. } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => Outcome::Quit,
                _ => Outcome::Stay,
            },
        }
    }

    fn edit_key(&mut self, key: KeyEvent) -> Outcome {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => {
                self.skipped = true;
                return Outcome::Skip;
            }
            KeyCode::Tab | KeyCode::Down => self.focus = (self.focus + 1) % 4,
            KeyCode::BackTab | KeyCode::Up => self.focus = (self.focus + 3) % 4,
            KeyCode::Enter => {
                if self.fields.iter().all(|f| !f.trim().is_empty()) {
                    self.submit();
                } else {
                    // Enter on a field moves on to the first empty one.
                    self.focus = self.fields.iter().position(|f| f.trim().is_empty()).unwrap_or(STORE);
                }
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') if self.focus == STORE => {
                self.store = self.store.next();
            }
            KeyCode::Backspace if self.focus < STORE => {
                self.fields[self.focus].pop();
            }
            KeyCode::Char('u') if ctrl && self.focus < STORE => self.fields[self.focus].clear(),
            KeyCode::Char(c) if !ctrl && self.focus < STORE => self.fields[self.focus].push(c),
            _ => {}
        }
        if let Phase::Editing { said } = &mut self.phase {
            // Typing after a refusal clears it: the sentence was about the old answer.
            if !matches!(key.code, KeyCode::Enter) {
                *said = None;
            }
        }
        Outcome::Stay
    }

    pub fn render(&self, f: &mut Frame) {
        let area = f.area();
        let w = area.width.min(96);
        let x = area.x + (area.width - w) / 2;
        let outer = Rect { x, y: area.y, width: w, height: area.height };
        let quiet = hypodj_style::ratatui::style_for(Role::InkQuiet, self.bg, self.truecolor);
        let ink = hypodj_style::ratatui::style_for(Role::InkPrimary, self.bg, self.truecolor);
        let ember = hypodj_style::ratatui::style_for(Role::Ember, self.bg, self.truecolor);
        let rule = hypodj_style::ratatui::style_for(Role::Rule, self.bg, self.truecolor);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(rule)
            .title(Span::styled(" HypoDJ - connect your music server ", ink.add_modifier(Modifier::BOLD)));
        let inner = block.inner(outer);
        f.render_widget(block, outer);

        let mut lines: Vec<Line> = vec![
            Line::from(Span::styled(
                "No hypodj daemon is answering and there is no config yet. Give your OpenSubsonic \
                 server (Navidrome, Gonic, ...); nothing is written until you say yes.",
                quiet,
            )),
            Line::default(),
        ];
        let labels = ["Server  ", "User    ", "Password", "Keep in "];
        let editing = matches!(self.phase, Phase::Editing { .. });
        for (i, label) in labels.iter().enumerate() {
            let value = match i {
                PASS => "*".repeat(self.fields[PASS].chars().count()),
                STORE => match self.store {
                    StoreChoice::Auto => "auto (the OS keyring, else a 0600 file)".into(),
                    StoreChoice::Keyring => "the OS keyring".into(),
                    StoreChoice::File => "a 0600 file next to the config".into(),
                },
                _ => self.fields[i].clone(),
            };
            let focused = editing && self.focus == i;
            let marker = if focused { "> " } else { "  " };
            let mut spans = vec![
                Span::styled(marker, ember),
                Span::styled(format!("{label}  "), quiet),
                Span::styled(value, if focused { ink.add_modifier(Modifier::UNDERLINED) } else { ink }),
            ];
            if focused && i < STORE {
                spans.push(Span::styled("_", ember));
            }
            if focused && i == STORE {
                spans.push(Span::styled("  (space to change)", quiet));
            }
            lines.push(Line::from(spans));
        }
        lines.push(Line::from(Span::styled(format!("  config    {}", self.config_path.display()), quiet)));
        lines.push(Line::default());

        let push_spoken = |lines: &mut Vec<Line>, s: &Spoken| {
            lines.extend(hypodj_style::ratatui::render(s, self.bg, self.truecolor));
        };
        match &self.phase {
            Phase::Editing { said } => {
                if let Some(s) = said {
                    push_spoken(&mut lines, s);
                    lines.push(Line::default());
                }
                lines.push(Line::from(Span::styled(
                    "Tab next field   Enter test the connection   Esc skip setup, open HypoDJ   Ctrl-C quit",
                    quiet,
                )));
            }
            Phase::Testing { .. } => {
                lines.push(Line::from(Span::styled("Testing the connection to the server...", quiet)));
            }
            Phase::Applying { .. } => {
                lines.push(Line::from(Span::styled(
                    "Storing the password and writing the config (the keyring may ask to be unlocked)...",
                    quiet,
                )));
            }
            Phase::Echo(p) => {
                push_spoken(&mut lines, &p.spoken());
                lines.push(Line::default());
                let hint = if p.armable() { "y write this   n change it   q quit" } else { "any key: change the answers   q quit" };
                lines.push(Line::from(Span::styled(hint, quiet)));
            }
            Phase::Applied { done, .. } => {
                push_spoken(&mut lines, &done.spoken());
                lines.push(Line::default());
                lines.push(Line::from(Span::styled(
                    format!("Waiting for hypodj on {}:{}; HypoDJ opens when it answers.   q quit", self.host, self.port),
                    quiet,
                )));
            }
            Phase::Connected => {
                lines.push(Line::from(Span::styled("Connected.", ember)));
            }
        }
        let [body] = Layout::vertical([Constraint::Min(1)]).areas(inner);
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), body);
    }
}


/// The keys a string types, for the tests.
#[cfg(test)]
fn type_keys(s: &str) -> Vec<KeyEvent> {
    s.chars().map(|c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)).collect()
}

/// The config path a test pane writes into a temp dir.
#[cfg(test)]
fn under(dir: &std::path::Path) -> PathBuf {
    dir.join("hypodj").join("config.toml")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use hypodj_setup::secret::MemKeyring;
    use hypodj_setup::testing::{FakeServer, Mode};

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    fn settle(p: &mut SetupPane) {
        let t = Instant::now();
        while p.busy() && t.elapsed() < Duration::from_secs(20) {
            p.tick();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("djgui-setup-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// Fill the pane through keys only, the way a person (or the pump) does.
    pub(crate) fn fill(p: &mut SetupPane, url: &str, user: &str, pw: &str) {
        for k in type_keys(url) {
            p.handle_key(k);
        }
        p.handle_key(key(KeyCode::Tab));
        for k in type_keys(user) {
            p.handle_key(k);
        }
        p.handle_key(key(KeyCode::Tab));
        for k in type_keys(pw) {
            p.handle_key(k);
        }
        p.handle_key(key(KeyCode::Enter));
        settle(p);
    }

    fn frame(p: &SetupPane) -> String {
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        t.draw(|f| p.render(f)).unwrap();
        let buf = t.backend().buffer().clone();
        (0..30).map(|y| (0..100).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>() + "\n").collect()
    }

    /// `djc setup --yes` with flags, driven in-process with no terminal.
    fn via_djc(url: &str, cfg: &Path, store: &str, kr: &MemKeyring) -> (i32, String) {
        // The pane under test waits on 127.0.0.1:1; djc must be told the same
        // bind, or the two configs would disagree on [mpd] while agreeing on
        // everything the person typed.
        let args: Vec<String> = [
            "--url", url, "--user", "alice", "--password-stdin", "--store", store,
            "--config", cfg.to_str().unwrap(), "--mpd-bind", "127.0.0.1:1", "--yes",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let mut input = std::io::Cursor::new(b"right\n".to_vec());
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut rs = |_: &mut dyn std::io::BufRead| -> Option<String> { panic!("must not prompt") };
        let mut io = hypodj_cli::setup::Io {
            env: &|_| None,
            stdin: &mut input,
            interactive: false,
            out: &mut out,
            err: &mut err,
            keyring: kr,
            ansi: hypodj_style::Ansi::off(),
            read_secret: &mut rs,
        };
        let code = hypodj_cli::setup::run(&args, &mut io);
        (code, String::from_utf8(out).unwrap())
    }

    /// PARITY: the CLI path and the TUI path, given the same answers, write the
    /// same config and the same secret, and speak the same refusal.
    #[test]
    fn djc_and_dj_gui_write_the_same_config_and_the_same_secret() {
        let Some(srv) = FakeServer::start(Mode::Navidrome, "alice", "right") else { return };
        for (store, choice) in [("keyring", StoreChoice::Keyring), ("file", StoreChoice::File)] {
            let (a, b) = (tmp(&format!("par-cli-{store}")), tmp(&format!("par-tui-{store}")));
            let (kr_a, kr_b) = (MemKeyring::default(), Arc::new(MemKeyring::default()));
            let (code, out) = via_djc(&srv.url(), &under(&a), store, &kr_a);
            assert_eq!(code, 0, "{out}");

            // dj-gui through the very path `dj-gui --pump` runs: a key script,
            // parsed by the pump's parser and driven by its setup driver.
            let mut p = SetupPane::new(under(&b), kr_b.clone(), "127.0.0.1", 1);
            p.store = choice;
            let script = format!("type {}\nkey Tab\ntype alice\nkey Tab\ntype right\nkey Enter\nkey y\n", srv.url());
            let steps = crate::pump::parse_script(&script).unwrap();
            let frames = tmp(&format!("par-pump-{store}"));
            std::fs::create_dir_all(&frames).unwrap();
            let mut log = std::fs::File::create(frames.join("steps.jsonl")).unwrap();
            let (used, quit) = crate::pump::pump_setup(&mut p, &steps, &frames, &mut log, Instant::now()).unwrap();
            assert_eq!((used, quit), (steps.len(), false), "{store}");
            settle(&mut p);
            assert!(matches!(p.phase, Phase::Applied { .. }), "{store}");
            let log = std::fs::read_to_string(frames.join("steps.jsonl")).unwrap();
            assert!(!log.contains("right"), "{store}: the typed password is never in the step log");
            assert!(log.contains("the password, not recorded"), "{store}: {log}");
            let _ = std::fs::remove_dir_all(&frames);

            let norm = |d: &Path| std::fs::read_to_string(under(d)).unwrap().replace(d.to_str().unwrap(), "<DIR>");
            assert_eq!(norm(&a), norm(&b), "{store}: the same config");
            let account = format!("alice@{}", srv.url());
            assert_eq!(kr_a.stored(&account), kr_b.stored(&account), "{store}: the same keyring entry");
            if store == "file" {
                let pw = |d: &Path| std::fs::read(d.join("hypodj/config.password")).unwrap();
                assert_eq!(pw(&a), pw(&b));
                assert_eq!(kr_a.stored(&account), None);
            } else {
                assert_eq!(kr_a.stored(&account).as_deref(), Some("right"));
            }
            let _ = std::fs::remove_dir_all(&a);
            let _ = std::fs::remove_dir_all(&b);
        }

        // The same refusal sentence on both.
        let d = tmp("par-refuse");
        let kr = Arc::new(MemKeyring::default());
        let args: Vec<String> = ["--url", &srv.url(), "--user", "alice", "--password-env", "PW", "--config", under(&d).to_str().unwrap()]
            .iter().map(|s| s.to_string()).collect();
        let mut input = std::io::Cursor::new(Vec::new());
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut rs = |_: &mut dyn std::io::BufRead| -> Option<String> { None };
        let mut io = hypodj_cli::setup::Io {
            env: &|k| (k == "PW").then(|| "wrong".to_string()),
            stdin: &mut input, interactive: false, out: &mut out, err: &mut err,
            keyring: kr.as_ref(), ansi: hypodj_style::Ansi::off(), read_secret: &mut rs,
        };
        assert_eq!(hypodj_cli::setup::run(&args, &mut io), 12);
        let cli = String::from_utf8(out).unwrap();
        let mut p = SetupPane::new(under(&d), kr, "127.0.0.1", 1);
        fill(&mut p, &srv.url(), "alice", "wrong");
        let Phase::Echo(plan) = &p.phase else { panic!() };
        for line in plan.spoken().lines {
            assert!(cli.contains(&line), "the CLI said {cli:?}, the pane says {line:?}");
        }
    }

    #[test]
    fn a_wrong_password_is_refused_in_the_same_words_and_the_fields_are_kept() {
        let Some(srv) = FakeServer::start(Mode::Navidrome, "alice", "right") else { return };
        let d = tmp("wrong");
        let kr: Arc<MemKeyring> = Arc::new(MemKeyring::default());
        let mut p = SetupPane::new(under(&d), kr.clone(), "127.0.0.1", 1);
        fill(&mut p, &srv.url(), "alice", "zq-not-it-77");
        let Phase::Echo(plan) = &p.phase else { panic!("expected the echo") };
        assert!(!plan.armable());
        let shown = frame(&p);
        assert!(shown.contains("refused the username or password"), "{shown}");
        assert!(!shown.contains("zq-not-it-77"), "the password is never drawn: {shown}");
        // y does nothing on a refusal; any other key goes back with the answers kept.
        p.handle_key(key(KeyCode::Char('y')));
        assert!(matches!(p.phase, Phase::Editing { .. }));
        assert_eq!(p.fields[USER], "alice");
        assert!(!d.exists());
    }

    #[test]
    fn echo_then_yes_writes_and_then_waits_for_the_daemon() {
        let Some(srv) = FakeServer::start(Mode::Navidrome, "alice", "right") else { return };
        let d = tmp("yes");
        let kr: Arc<MemKeyring> = Arc::new(MemKeyring::default());
        let mut p = SetupPane::new(under(&d), kr.clone(), "127.0.0.1", 1);
        fill(&mut p, &srv.url(), "alice", "right");
        let shown = frame(&p);
        assert!(shown.contains("Nothing is written yet. Setup will:"), "{shown}");
        assert!(!d.exists());
        p.handle_key(key(KeyCode::Char('y')));
        settle(&mut p);
        assert!(matches!(p.phase, Phase::Applied { .. }));
        assert!(under(&d).exists());
        let shown = frame(&p);
        assert!(shown.contains("Waiting for hypodj on 127.0.0.1:1"), "{shown}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn esc_dismisses_setup_into_the_jukebox_and_ctrl_c_quits() {
        let d = tmp("skip");
        let mut p = SetupPane::new(under(&d), Arc::new(MemKeyring::default()), "127.0.0.1", 1);
        p.handle_key(key(KeyCode::Char('x')));
        assert!(matches!(p.handle_key(key(KeyCode::Esc)), Outcome::Skip));
        assert!(p.skipped);
        assert!(frame(&p).contains("Esc skip setup, open HypoDJ"));
        let mut p = SetupPane::new(under(&d), Arc::new(MemKeyring::default()), "127.0.0.1", 1);
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert!(matches!(p.handle_key(ctrl_c), Outcome::Quit));
        assert!(!p.skipped);
        assert!(!d.exists(), "nothing written either way");
    }

    #[test]
    fn esc_during_the_connection_test_returns_to_the_fields() {
        let d = tmp("esc-test");
        let mut p = SetupPane::new(under(&d), Arc::new(MemKeyring::default()), "127.0.0.1", 1);
        let (tx, rx) = mpsc::channel();
        p.phase = Phase::Testing { rx };
        assert!(matches!(p.handle_key(key(KeyCode::Esc)), Outcome::Stay));
        assert!(matches!(p.phase, Phase::Editing { .. }));
        assert!(!p.skipped);
        drop(tx);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A keyring that holds `set` until the test lets it go: an unlock prompt.
    struct SlowKeyring {
        inner: MemKeyring,
        gate: std::sync::Mutex<Receiver<()>>,
    }
    impl SecretBackend for SlowKeyring {
        fn label(&self) -> String {
            self.inner.label()
        }
        fn probe(&self, a: &str) -> Result<(), String> {
            self.inner.probe(a)
        }
        fn get(&self, a: &str) -> Result<Option<Password>, String> {
            self.inner.get(a)
        }
        fn set(&self, a: &str, p: &Password) -> Result<(), String> {
            let _ = self.gate.lock().unwrap().recv();
            self.inner.set(a, p)
        }
        fn delete(&self, a: &str) -> Result<(), String> {
            self.inner.delete(a)
        }
    }

    #[test]
    fn yes_applies_off_the_render_thread_while_the_keyring_waits() {
        let Some(srv) = FakeServer::start(Mode::Navidrome, "alice", "right") else { return };
        let d = tmp("slow");
        let (open, gate) = mpsc::channel();
        let kr = Arc::new(SlowKeyring { inner: MemKeyring::default(), gate: std::sync::Mutex::new(gate) });
        let mut p = SetupPane::new(under(&d), kr.clone(), "127.0.0.1", 1);
        p.store = StoreChoice::Keyring;
        fill(&mut p, &srv.url(), "alice", "right");
        // y returns at once although the keyring has not answered.
        p.handle_key(key(KeyCode::Char('y')));
        assert!(matches!(p.phase, Phase::Applying { .. }));
        assert!(p.busy());
        assert!(frame(&p).contains("Storing the password"), "the pane still draws");
        p.handle_key(key(KeyCode::Esc));
        assert!(matches!(p.phase, Phase::Applying { .. }), "a stray key does not cut the write off");
        open.send(()).unwrap();
        settle(&mut p);
        assert!(matches!(p.phase, Phase::Applied { .. }));
        assert!(under(&d).exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
