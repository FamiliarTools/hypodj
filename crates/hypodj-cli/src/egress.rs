//! `djc egress`: what HypoDJ may send off this machine, and the switches.
//!
//! The CLI front over `hypodj_setup::egress`. Every word comes from the core; this
//! file only parses flags, picks text or JSON, and maps outcomes to exit codes.
//!
//! Echo before arm: `enable` without `--yes` prints what would leave, to whom and
//! when, changes nothing and exits 3. `disable` needs no `--yes` (reducing egress
//! never needs a confirmation) and still echoes. Nothing here ever prompts.
//!
//! Exit codes (stable): 0 ok, 2 usage (unknown option or id, a path that is never
//! switched), 3 not armed (`enable` without `--yes`), 4 the consent file could not
//! be read or written, 5 the switch was saved but the running daemon reads a
//! different consent file, 6 the switch was saved but the running daemon still
//! decides otherwise (a setting it started with, such as `HYPODJ_SIMILAR_OFF`,
//! wins). After a switch, `--json` carries a `daemon` object: `verdict` (agrees,
//! no-daemon, not-daemon, elsewhere, refuses), the daemon's `on`/`source`/`state`
//! for the path, its consent `file`, and the `notes` text mode prints.

use std::io::Write;

use hypodj_client::config::{self, Env};
use hypodj_client::mpd::MpdConn;
use hypodj_setup::egress::{self, Status, SwitchError};
use hypodj_style::Ansi;

pub const HELP: &str = "\
djc egress - what HypoDJ may send off this machine

USAGE:
  djc egress [status] [--json]   every path: class, on or off, why, where it goes
  djc egress enable <id> [--yes] [--json]
                                 show what would leave, to whom and when; with
                                 --yes, turn it on
  djc egress disable <id> [--json]
                                 turn it off (no --yes needed)

  Your music server is never switched here: it is the product. Nor is the NAS
  trash door (trash-door): ssh to the host in [acquire.door], only on remove or
  restore; its row says whether the running daemon has it configured. Paths you
  direct yourself (a stream you add, a URL you paste, a link you open) are
  listed but not switched. Every third-party path is off until you turn it on:
    listenbrainz      similar picks from ListenBrainz
    identify          name what a stream plays (audio fingerprint to Shazam)
    claude            the Claude Code planner for plain-words asks
    stations          station suggestions (Radio Browser, NTS, MusicBrainz)
    station-identity  station names and pictures (NTS, station homepages)

  With a running daemon, status is the daemon's own view (it includes opt-ins
  from its environment and config); otherwise it is the consent file alone. A
  switch applies to a running daemon at once.

OPTIONS:
  --yes         arm an enable (without it nothing changes)
  --json        one JSON object, schema hypodj.egress.v1, no colour
  --host <h>    daemon host for status (default as for every djc verb)
  --port <p>    daemon port for status

FILES:
  $HYPODJ_EGRESS_DIR/egress.toml, else egress.toml next to the default
  config.toml ($XDG_CONFIG_HOME/hypodj, else ~/.config/hypodj)

EXIT CODES:
  0 ok   2 usage   3 not armed (enable without --yes)   4 consent file unreadable
  or not writable   5 saved, but the running daemon reads a different consent file
  6 saved, but the running daemon still decides otherwise (a setting it started
  with, such as HYPODJ_SIMILAR_OFF, wins)

  After a switch, --json has a daemon object: verdict (agrees, no-daemon,
  not-daemon, elsewhere, refuses), the daemon's on/source/state for the path,
  its consent file, and the notes the text mode prints.
";

pub const EXIT_OK: i32 = 0;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_NOT_ARMED: i32 = 3;
pub const EXIT_FILE: i32 = 4;
pub const EXIT_DAEMON_ELSEWHERE: i32 = 5;
pub const EXIT_DAEMON_REFUSES: i32 = 6;

/// The surface name written into the consent file.
pub const SURFACE: &str = egress::BY_DJC;

#[derive(Debug, Default, PartialEq)]
struct Flags {
    verb: Option<String>,
    id: Option<String>,
    yes: bool,
    json: bool,
    help: bool,
    host: Option<String>,
    port: Option<u16>,
}

fn parse(args: &[String]) -> Result<Flags, String> {
    let mut f = Flags::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        let mut val = |flag: &str| -> Result<String, String> {
            inline.clone().or_else(|| it.next().cloned()).ok_or(format!("{flag} needs a value"))
        };
        match name {
            "--yes" | "-y" => f.yes = true,
            "--json" => f.json = true,
            "-h" | "--help" => f.help = true,
            "--host" => f.host = Some(val("--host")?),
            "--port" => {
                let v = val("--port")?;
                f.port = Some(v.parse().map_err(|_| format!("bad port: {v}"))?);
            }
            o if o.starts_with('-') => return Err(format!("unknown egress option \"{o}\" (djc egress --help lists them)")),
            w if f.verb.is_none() => f.verb = Some(w.to_string()),
            w if f.id.is_none() => f.id = Some(w.to_string()),
            w => return Err(format!("unexpected word \"{w}\" (djc egress --help)")),
        }
    }
    Ok(f)
}

/// What the front needs from outside itself, injected so the parity test drives the
/// same function.
pub struct Io<'a> {
    pub out: &'a mut dyn Write,
    pub ansi: Ansi,
    /// The running daemon's `egress` pairs, when one answers.
    pub daemon: &'a dyn Fn() -> Option<Vec<(String, String)>>,
    /// The consent file this front reads and writes.
    pub gatekeeper: egress::Gatekeeper,
    /// A pinned timestamp for what this front writes (tests); `None` is the clock.
    pub now: Option<String>,
}

/// The real entry point.
pub fn main(args: &[String]) -> i32 {
    let flags = parse(args).ok();
    let (host, port) = {
        let env = Env { get: &|k| std::env::var(k).ok() };
        let (h, p) = flags.as_ref().map(|f| (f.host.clone(), f.port)).unwrap_or((None, None));
        config::resolve(h, p, &env)
    };
    let daemon = move || -> Option<Vec<(String, String)>> {
        let mut c = MpdConn::connect(&host, port).ok()?;
        c.command("egress").ok()
    };
    let mut stdout = std::io::stdout();
    let ansi = {
        let no = std::env::var("NO_COLOR").ok();
        let ct = std::env::var("COLORTERM").ok();
        Ansi::from_env(std::io::IsTerminal::is_terminal(&std::io::stdout()), no.as_deref(), ct.as_deref())
    };
    let mut io = Io { out: &mut stdout, ansi, daemon: &daemon, gatekeeper: egress::Gatekeeper::from_env(), now: None };
    run(args, &mut io)
}

/// `djc egress ...` against injected outside world. Returns the exit code.
pub fn run(args: &[String], io: &mut Io) -> i32 {
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return usage(io, &e),
    };
    if f.help {
        let _ = write!(io.out, "{HELP}");
        return EXIT_OK;
    }
    match f.verb.as_deref() {
        None | Some("status") | Some("list") => {
            if f.id.is_some() {
                return usage(io, "status takes no id");
            }
            status(io, f.json)
        }
        Some(v @ ("enable" | "disable" | "on" | "off")) => {
            let enable = matches!(v, "enable" | "on");
            let Some(id) = f.id.as_deref() else {
                return usage(io, &format!("{v} needs a path id (djc egress lists them)"));
            };
            switch(io, id, enable, f.yes, f.json)
        }
        Some(other) => usage(io, &format!("unknown egress verb \"{other}\" (status, enable, disable)")),
    }
}

fn usage(io: &mut Io, why: &str) -> i32 {
    let _ = writeln!(io.out, "djc egress: {why}");
    EXIT_USAGE
}

/// The status this front shows: the daemon's when it answers, else the file's.
pub fn current_status(io: &Io) -> Status {
    egress::status_preferring((io.daemon)(), &io.gatekeeper)
}

fn status(io: &mut Io, json: bool) -> i32 {
    let st = current_status(io);
    if json {
        let _ = writeln!(io.out, "{}", st.to_json());
    } else {
        let spoken = hypodj_style::Spoken::new(hypodj_style::State::Note, st.lines());
        let _ = writeln!(io.out, "{}", io.ansi.render(&spoken));
    }
    if st.error.is_some() {
        EXIT_FILE
    } else {
        EXIT_OK
    }
}

fn switch(io: &mut Io, id: &str, enable: bool, yes: bool, json: bool) -> i32 {
    let p = match egress::switchable(id) {
        Ok(p) => p,
        Err(e) => {
            if json {
                let _ = writeln!(io.out, "{}", switch_json(id, enable, false, false, &[], Some(&e.sentence())));
            } else {
                let _ = writeln!(io.out, "djc egress: {}", e.sentence());
            }
            return EXIT_USAGE;
        }
    };
    let echo = egress::echo(p, enable);
    // ECHO BEFORE ARM: turning on without --yes changes nothing.
    if enable && !yes {
        let hint = egress::not_armed_line(p.id);
        if json {
            let mut lines = echo.lines.clone();
            lines.push(hint);
            let _ = writeln!(io.out, "{}", switch_json(p.id, enable, false, false, &lines, None));
        } else {
            let _ = writeln!(io.out, "{}", io.ansi.render(&echo));
            let note = hypodj_style::Spoken::new(hypodj_style::State::Note, vec![hint]);
            let _ = writeln!(io.out, "{}", io.ansi.render(&note));
        }
        return EXIT_NOT_ARMED;
    }
    let file = match io.gatekeeper.file.clone() {
        Some(f) => f,
        None => {
            let e = SwitchError::Io("no config directory (set HOME or HYPODJ_EGRESS_DIR)".into());
            let _ = writeln!(io.out, "djc egress: {}", e.sentence());
            return EXIT_FILE;
        }
    };
    let at = io.now.clone().unwrap_or_else(egress::now_rfc3339);
    match egress::switch_at_time(&file, p.id, enable, SURFACE, &at) {
        Ok(done) => {
            let armed = egress::armed(p, done.enabled);
            // The running daemon must read the file just written and agree, or the
            // switch does not reach it: the shared check says so, and the exit code
            // and the JSON carry it so an agent cannot miss it.
            let daemon = (io.daemon)().and_then(|p| Status::from_pairs(&p));
            let check = egress::check_daemon(daemon.as_ref(), io.gatekeeper.file.as_deref(), p.id, done.enabled);
            let code = match check.verdict {
                egress::Verdict::Elsewhere => EXIT_DAEMON_ELSEWHERE,
                egress::Verdict::Refuses => EXIT_DAEMON_REFUSES,
                _ => EXIT_OK,
            };
            if json {
                let mut lines = echo.lines.clone();
                lines.extend(armed.lines.iter().cloned());
                let mut j = switch_json(p.id, enable, true, done.changed, &lines, None);
                j["daemon"] = check.to_json();
                let _ = writeln!(io.out, "{j}");
            } else {
                let _ = writeln!(io.out, "{}", io.ansi.render(&echo));
                let _ = writeln!(io.out, "{}", io.ansi.render(&armed));
                if !check.notes.is_empty() {
                    let note = hypodj_style::Spoken::new(hypodj_style::State::Note, check.notes.clone());
                    let _ = writeln!(io.out, "{}", io.ansi.render(&note));
                }
            }
            code
        }
        Err(e) => {
            if json {
                let _ = writeln!(io.out, "{}", switch_json(p.id, enable, false, false, &echo.lines, Some(&e.sentence())));
            } else {
                let _ = writeln!(io.out, "djc egress: {}", e.sentence());
            }
            EXIT_FILE
        }
    }
}

fn switch_json(id: &str, enable: bool, armed: bool, changed: bool, lines: &[String], error: Option<&str>) -> serde_json::Value {
    serde_json::json!({
        "schema": egress::SCHEMA,
        "action": if enable { "enable" } else { "disable" },
        "id": id,
        "armed": armed,
        "changed": changed,
        "lines": lines,
        "error": error,
        // Filled after a switch landed (`egress::check_daemon`); null otherwise.
        "daemon": serde_json::Value::Null,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("djc-egress-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.join(egress::FILE)
    }

    fn drive(file: &std::path::Path, args: &[&str]) -> (i32, String) {
        let mut out = Vec::new();
        let none = || None;
        let code = {
            let mut io = Io { out: &mut out, ansi: Ansi::off(), daemon: &none, gatekeeper: egress::Gatekeeper::at(file), now: None };
            run(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>(), &mut io)
        };
        (code, String::from_utf8(out).unwrap())
    }

    #[test]
    fn the_plain_listing_shows_claudes_terms_under_its_row() {
        let f = tmp("terms");
        let (_, out) = drive(&f, &[]);
        let lines: Vec<&str> = out.lines().collect();
        let at = lines.iter().position(|l| l.starts_with("claude ")).expect("a claude row");
        assert_eq!(lines[at + 1].trim(), egress::CLAUDE_TERMS, "{out}");
        // Already on, it still shows them.
        let (code, _) = drive(&f, &["enable", "claude", "--yes"]);
        assert_eq!(code, 0);
        let (_, out) = drive(&f, &[]);
        assert!(out.contains(egress::CLAUDE_TERMS), "{out}");
    }

    #[test]
    fn enable_without_yes_echoes_and_changes_nothing() {
        let f = tmp("noyes");
        let (code, out) = drive(&f, &["enable", "listenbrainz"]);
        assert_eq!(code, EXIT_NOT_ARMED);
        assert!(out.contains("What leaves:"), "{out}");
        assert!(out.contains("djc egress enable listenbrainz --yes"), "{out}");
        assert!(!f.exists(), "nothing may be written without --yes");
        let (code, out) = drive(&f, &["enable", "listenbrainz", "--yes"]);
        assert_eq!(code, EXIT_OK, "{out}");
        assert!(out.contains("is on"), "{out}");
        assert!(egress::gate_at(Some(&f), "listenbrainz").is_ok());
        let (code, out) = drive(&f, &["disable", "listenbrainz"]);
        assert_eq!(code, EXIT_OK);
        assert!(out.contains("Turn off") && out.contains("is off"), "{out}");
        assert!(egress::gate_at(Some(&f), "listenbrainz").is_err());
    }

    #[test]
    fn usage_errors_are_exit_2() {
        let f = tmp("usage");
        assert_eq!(drive(&f, &["enable"]).0, EXIT_USAGE);
        assert_eq!(drive(&f, &["enable", "nope", "--yes"]).0, EXIT_USAGE);
        assert_eq!(drive(&f, &["enable", "server", "--yes"]).0, EXIT_USAGE);
        assert_eq!(drive(&f, &["--frobnicate"]).0, EXIT_USAGE);
        assert_eq!(drive(&f, &["dance"]).0, EXIT_USAGE);
        assert!(!f.exists());
    }

    #[test]
    fn status_json_has_the_schema_and_every_path() {
        let f = tmp("json");
        let (code, out) = drive(&f, &["--json"]);
        assert_eq!(code, EXIT_OK);
        let j: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
        assert_eq!(j["schema"], egress::SCHEMA);
        assert_eq!(j["origin"], "file");
        assert_eq!(j["paths"].as_array().unwrap().len(), egress::CATALOGUE.len());
        let paths = j["paths"].as_array().unwrap();
        assert!(paths.iter().filter(|p| p["id"] != egress::TRASH_DOOR).all(|p| p["on"] == !p["gated"].as_bool().unwrap()));
        // The trash door needs the daemon's config; without a daemon it is unknown, not on.
        let door = paths.iter().find(|p| p["id"] == egress::TRASH_DOOR).unwrap();
        assert_eq!((door["on"].as_bool(), door["source"].as_str()), (Some(false), Some("unknown")));
    }

    #[test]
    fn a_running_daemon_view_is_preferred() {
        let f = tmp("daemon");
        let mut legacy = egress::Legacy::default();
        legacy.on.insert(egress::IDENTIFY, egress::Source::Config);
        let pairs = egress::status_at(Some(&f), &legacy, "daemon").to_pairs();
        let mut out = Vec::new();
        let daemon = move || Some(pairs.clone());
        {
            let mut io = Io { out: &mut out, ansi: Ansi::off(), daemon: &daemon, gatekeeper: egress::Gatekeeper::at(&f), now: None };
            assert_eq!(run(&[], &mut io), EXIT_OK);
        }
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("on (from config)"), "{out}");
    }

    #[test]
    fn a_daemon_on_another_file_is_exit_5() {
        let f = tmp("elsewhere");
        let other = tmp("elsewhere-daemon");
        let pairs = egress::status_at(Some(&other), &egress::Legacy::default(), "daemon").to_pairs();
        let daemon = move || Some(pairs.clone());
        let mut out = Vec::new();
        let code = {
            let mut io = Io { out: &mut out, ansi: Ansi::off(), daemon: &daemon, gatekeeper: egress::Gatekeeper::at(&f), now: None };
            run(&["enable".into(), "claude".into(), "--yes".into()], &mut io)
        };
        assert_eq!(code, EXIT_OK, "claude runs in the client: the daemon's file does not matter");
        let mut out = Vec::new();
        let code = {
            let mut io = Io { out: &mut out, ansi: Ansi::off(), daemon: &daemon, gatekeeper: egress::Gatekeeper::at(&f), now: None };
            run(&["enable".into(), "listenbrainz".into(), "--yes".into()], &mut io)
        };
        assert_eq!(code, EXIT_DAEMON_ELSEWHERE);
        assert!(String::from_utf8(out).unwrap().contains("does not reach it"));
        assert!(egress::gate_at(Some(&f), "listenbrainz").is_ok(), "the switch itself was saved");
    }

    /// The JSON carries the daemon's own view after a switch, for both mismatches.
    fn switch_json_against(daemon_file: &std::path::Path, ours: &std::path::Path, legacy: egress::Legacy) -> (i32, serde_json::Value) {
        let daemon_file = daemon_file.to_path_buf();
        let daemon = move || Some(egress::status_at(Some(&daemon_file), &legacy, "daemon").to_pairs());
        let mut out = Vec::new();
        let code = {
            let mut io = Io { out: &mut out, ansi: Ansi::off(), daemon: &daemon, gatekeeper: egress::Gatekeeper::at(ours), now: None };
            run(&["enable".into(), "listenbrainz".into(), "--yes".into(), "--json".into()], &mut io)
        };
        (code, serde_json::from_str(String::from_utf8(out).unwrap().trim()).unwrap())
    }

    #[test]
    fn json_carries_the_daemon_for_elsewhere_and_refuses() {
        let f = tmp("json-elsewhere");
        let other = tmp("json-elsewhere-daemon");
        let (code, j) = switch_json_against(&other, &f, egress::Legacy::default());
        assert_eq!(code, EXIT_DAEMON_ELSEWHERE);
        assert_eq!(j["armed"], true);
        assert_eq!(j["daemon"]["verdict"], "elsewhere");
        assert_eq!(j["daemon"]["on"], false);
        assert_eq!(j["daemon"]["file"], other.display().to_string());
        assert!(j["daemon"]["notes"][0].as_str().unwrap().contains("does not reach it"));

        let f = tmp("json-refuses");
        let mut off = egress::Legacy::default();
        off.off.insert(egress::LISTENBRAINZ, egress::Source::Environment);
        let (code, j) = switch_json_against(&f, &f, off);
        assert_eq!(code, EXIT_DAEMON_REFUSES);
        assert_eq!(j["daemon"]["verdict"], "refuses");
        assert_eq!(j["daemon"]["on"], false);
        assert_eq!(j["daemon"]["source"], "environment");
        assert!(j["daemon"]["notes"][0].as_str().unwrap().contains("still reports listenbrainz off"));

        let f = tmp("json-agrees");
        let (code, j) = switch_json_against(&f, &f, egress::Legacy::default());
        assert_eq!((code, j["daemon"]["verdict"].as_str()), (EXIT_OK, Some("agrees")));
        assert_eq!(j["daemon"]["notes"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn unreadable_file_is_exit_4() {
        let f = tmp("bad");
        std::fs::write(&f, "not = = toml").unwrap();
        assert_eq!(drive(&f, &[]).0, EXIT_FILE);
        assert_eq!(drive(&f, &["enable", "claude", "--yes"]).0, EXIT_FILE);
    }
}
