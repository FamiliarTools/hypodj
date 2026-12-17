//! `djc setup`: first-run onboarding, the CLI front over `hypodj-setup`.
//!
//! An agent's path and a person's path are the same function. With the required
//! flags present it never prompts: without `--yes` it validates, tests the server
//! and prints the plan (changing nothing, exit 0 when armable); with `--yes` it
//! applies. Only when stdin is a terminal AND a required answer is missing does it
//! ask, and then it also asks before writing.
//!
//! Exit codes (stable; `hypodj_setup::ErrorCode::exit_code` is the table):
//! 0 ok, 1 internal, 2 usage or invalid input, 3 config exists, 4 secret store,
//! 5 write failed, 6 no config (--check), 7 password unresolved (--check),
//! 8 local failure (the HTTP client cannot start here), 10 unreachable, 11 TLS, 12 auth failed, 13 not Subsonic, 14 too old,
//! 15 token auth unsupported, 16 other server error.

use std::io::{BufRead, Write};
use std::path::PathBuf;

use hypodj_client::config::{self, Env};
use hypodj_setup::{plan, ErrorCode, Password, SecretBackend, SetupRequest, StoreChoice, SCHEMA};
use hypodj_style::{Ansi, Spoken};

pub const HELP: &str = "\
djc setup - connect hypodj to your OpenSubsonic server (Navidrome, Gonic, ...)

USAGE:
  djc setup                         ask for what is missing (on a terminal)
  djc setup --url URL --user NAME --password-stdin [--yes]
  djc setup --check                 test the connection of the config on disk

  Without --yes it only shows the plan (what file, which secret store, whether
  the server answered) and changes nothing.

OPTIONS:
  --url URL             the server's base address, e.g. https://music.example.com
  --user NAME           the username on that server
  --password-stdin      read the password from the first line of stdin
  --password-env VAR    read the password from environment variable VAR
                        (the password is never accepted as an argument)
  --store auto|keyring|file
                        where the password goes (default auto: the OS keyring,
                        else a 0600 file next to the config, and it says so)
  --config PATH         default $XDG_CONFIG_HOME/hypodj/config.toml
                        (on macOS ~/.config/hypodj/config.toml; macOS ignores XDG_CONFIG_HOME)
  --mpd-bind ADDR       the daemon's MPD listener (default 127.0.0.1:6600,
                        or HYPODJ_HOST/HYPODJ_PORT then MPD_HOST/MPD_PORT when
                        those resolve to a loopback address other than the default)
  --replace             overwrite an existing config
  --offline             write the config even if the server does not answer
                        now (it is still tested, and a server that answers and
                        refuses still stops setup); the daemon starts without
                        its server and connects when it is back
  --yes                 apply the plan
  --json                one JSON object (schema hypodj.setup.v1), no colour
  --check               re-run the connection test against the config

EXIT CODES:
  0 ok   2 usage or invalid input   3 config exists   4 secret store
  5 write failed   6 no config   7 password unresolved   8 local failure
  10 unreachable   11 TLS   12 auth failed   13 not Subsonic   14 too old
  15 token sign-in unsupported   16 other server error
";

/// Everything the front touches outside itself, injected so the parity tests drive
/// the very same function with a fake terminal and an in-memory keyring.
pub struct Io<'a> {
    pub env: &'a dyn Fn(&str) -> Option<String>,
    pub stdin: &'a mut dyn BufRead,
    /// Is stdin an interactive terminal (may we ask)?
    pub interactive: bool,
    pub out: &'a mut dyn Write,
    pub err: &'a mut dyn Write,
    pub keyring: &'a dyn SecretBackend,
    pub ansi: Ansi,
    /// Read a password without echo (the real one turns echo off on the tty).
    pub read_secret: &'a mut dyn FnMut(&mut dyn BufRead) -> Option<String>,
}

#[derive(Debug, Default, PartialEq)]
struct Flags {
    url: Option<String>,
    user: Option<String>,
    password_stdin: bool,
    password_env: Option<String>,
    store: StoreChoice,
    config: Option<PathBuf>,
    mpd_bind: Option<String>,
    json: bool,
    yes: bool,
    replace: bool,
    offline: bool,
    check: bool,
    help: bool,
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
            "--url" => f.url = Some(val("--url")?),
            "--user" | "--username" => f.user = Some(val("--user")?),
            "--password-stdin" => f.password_stdin = true,
            "--password-env" => f.password_env = Some(val("--password-env")?),
            "--password" | "-p" => {
                return Err("the password is never taken as an argument (it would land in shell history and the process list); use --password-stdin or --password-env VAR".into())
            }
            "--store" => {
                let v = val("--store")?;
                f.store = StoreChoice::parse(&v).ok_or(format!("--store must be auto, keyring or file, not \"{v}\""))?;
            }
            "--config" => f.config = Some(PathBuf::from(val("--config")?)),
            "--mpd-bind" => f.mpd_bind = Some(val("--mpd-bind")?),
            "--json" => f.json = true,
            "--yes" | "-y" => f.yes = true,
            "--replace" => f.replace = true,
            "--offline" => f.offline = true,
            "--check" => f.check = true,
            "-h" | "--help" => f.help = true,
            other => return Err(format!("unknown setup option \"{other}\" (djc setup --help lists them)")),
        }
    }
    if f.password_stdin && f.password_env.is_some() {
        return Err("give the password one way: --password-stdin or --password-env, not both".into());
    }
    Ok(f)
}

/// Strip ONE trailing line ending: `printf 'pw\n' | djc setup --password-stdin`
/// and `printf pw | ...` mean the same password; inner spaces are kept.
fn chomp(mut s: String) -> String {
    if s.ends_with('\n') {
        s.pop();
        if s.ends_with('\r') {
            s.pop();
        }
    }
    s
}

fn usage_error(io: &mut Io, json: bool, msg: &str) -> i32 {
    let code = ErrorCode::InvalidInput;
    if json {
        let j = serde_json::json!({
            "schema": SCHEMA, "mode": "usage", "armed": false,
            "error": { "code": code.as_str(), "exit": code.exit_code(), "message": msg },
        });
        let _ = writeln!(io.out, "{j}");
    } else {
        let _ = writeln!(io.err, "djc setup: {msg}");
    }
    code.exit_code()
}

fn show(io: &mut Io, spoken: &Spoken) {
    let _ = writeln!(io.out, "{}", io.ansi.render(spoken));
}

fn ask(io: &mut Io, label: &str) -> Option<String> {
    let _ = write!(io.out, "{label}: ");
    let _ = io.out.flush();
    let mut s = String::new();
    match io.stdin.read_line(&mut s) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(chomp(s)).filter(|s| !s.trim().is_empty()),
    }
}

/// Run `djc setup <args>`; returns the process exit code.
pub fn run(args: &[String], io: &mut Io) -> i32 {
    let json_asked = args.iter().any(|a| a == "--json");
    let f = match parse(args) {
        Ok(f) => f,
        Err(e) => return usage_error(io, json_asked, &e),
    };
    if f.help {
        let _ = write!(io.out, "{HELP}");
        return 0;
    }
    let config_path = match f.config.clone().or_else(|| hypodj_setup::paths::default_config_path(io.env)) {
        Some(p) => p,
        None => return usage_error(io, f.json, "cannot tell where the config goes (neither XDG_CONFIG_HOME nor HOME is set); pass --config PATH"),
    };

    if f.check {
        let rep = plan::check(&config_path, io.keyring);
        if f.json {
            let _ = writeln!(io.out, "{}", rep.json());
        } else {
            show(io, &rep.spoken());
        }
        return rep.exit_code();
    }

    // Flags first; ask only for what is missing, only on a terminal, never under --json.
    let may_ask = io.interactive && !f.json && !f.password_stdin;
    let mut asked = false;
    let url = match f.url.clone() {
        Some(u) => u,
        None if may_ask => {
            asked = true;
            match ask(io, "Server address (e.g. https://music.example.com)") {
                Some(u) => u,
                None => return usage_error(io, false, "no server address given"),
            }
        }
        None => return usage_error(io, f.json, "--url is required (no terminal to ask on)"),
    };
    let user = match f.user.clone() {
        Some(u) => u,
        None if may_ask => {
            asked = true;
            match ask(io, "Username") {
                Some(u) => u,
                None => return usage_error(io, false, "no username given"),
            }
        }
        None => return usage_error(io, f.json, "--user is required (no terminal to ask on)"),
    };
    let password = if let Some(var) = &f.password_env {
        match (io.env)(var) {
            Some(p) if !p.is_empty() => p,
            _ => return usage_error(io, f.json, &format!("the environment variable {var} is not set or is empty")),
        }
    } else if f.password_stdin {
        let mut s = String::new();
        if io.stdin.read_line(&mut s).is_err() {
            return usage_error(io, f.json, "could not read the password from stdin");
        }
        chomp(s)
    } else if may_ask {
        asked = true;
        let _ = write!(io.out, "Password (not shown): ");
        let _ = io.out.flush();
        let p = (io.read_secret)(io.stdin).map(chomp).unwrap_or_default();
        let _ = writeln!(io.out);
        p
    } else {
        return usage_error(io, f.json, "the password is required: --password-stdin or --password-env VAR (no terminal to ask on)");
    };

    let req = SetupRequest {
        url,
        username: user,
        password: Password::new(password),
        store: f.store,
        config_path,
        mpd_bind: f.mpd_bind.clone().or_else(|| {
            let env = Env { get: &|k| (io.env)(k) };
            let (host, port) = config::resolve(None, None, &env);
            hypodj_setup::mpd_bind_for_front(&host, port)
        }),
        replace: f.replace,
        offline: f.offline,
    };
    if !f.json {
        let _ = writeln!(io.out, "Testing the connection to the server...");
    }
    let p = match plan::prepare(&req, io.keyring) {
        Ok(p) => p,
        Err(e) => {
            if f.json {
                let _ = writeln!(io.out, "{}", plan::refused_json(&req, &e));
            } else {
                show(io, &e.spoken());
            }
            return e.code.exit_code();
        }
    };
    if let Some(b) = &p.blocker {
        if f.json {
            let _ = writeln!(io.out, "{}", p.json("plan", false));
        } else {
            show(io, &p.spoken());
        }
        return b.code.exit_code();
    }

    // Arm: --yes, or (only when we were asking anyway) an explicit yes on the terminal.
    let go = if f.yes {
        true
    } else if asked {
        show(io, &p.spoken());
        let q = hypodj_client::spoken::confirm_question("write this?");
        let _ = write!(io.out, "{} ", io.ansi.render(&q));
        let _ = io.out.flush();
        let mut a = String::new();
        let _ = io.stdin.read_line(&mut a);
        matches!(a.trim().to_lowercase().as_str(), "y" | "yes")
    } else {
        if f.json {
            let _ = writeln!(io.out, "{}", p.json("plan", false));
        } else {
            show(io, &p.spoken());
            let _ = writeln!(io.out, "Run again with --yes to apply.");
        }
        return 0;
    };
    if !go {
        let _ = writeln!(io.out, "Nothing was written.");
        return 0;
    }
    match plan::apply(&p, io.keyring) {
        Ok(done) => {
            if f.json {
                let _ = writeln!(io.out, "{}", done.json());
            } else {
                show(io, &done.spoken());
            }
            0
        }
        Err(e) => {
            if f.json {
                let _ = writeln!(io.out, "{}", p.failed_json(&e));
            } else {
                show(io, &plan::apply_failed_spoken(&e));
            }
            e.code.exit_code()
        }
    }
}


/// Read one line from the terminal with echo off. Falls back to an echoed read
/// when stdin is not a terminal (the prompt path only runs on one anyway).
fn read_secret_tty(stdin: &mut dyn BufRead) -> Option<String> {
    #[cfg(unix)]
    {
        // SAFETY: plain termios calls on fd 0 with a zeroed, then filled, struct.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut t) == 0 {
                let saved = t;
                t.c_lflag &= !libc::ECHO;
                t.c_lflag |= libc::ECHONL;
                libc::tcsetattr(0, libc::TCSANOW, &t);
                let mut s = String::new();
                let r = stdin.read_line(&mut s);
                libc::tcsetattr(0, libc::TCSANOW, &saved);
                return r.ok().filter(|n| *n > 0).map(|_| s);
            }
        }
    }
    let mut s = String::new();
    stdin.read_line(&mut s).ok().filter(|n| *n > 0).map(|_| s)
}

/// The process entry: real env, real stdin/stdout, the OS keyring.
pub fn main(args: &[String]) -> i32 {
    let stdin = std::io::stdin();
    let interactive = std::io::IsTerminal::is_terminal(&stdin);
    let json = args.iter().any(|a| a == "--json");
    let no = std::env::var("NO_COLOR").ok();
    let ct = std::env::var("COLORTERM").ok();
    let ansi = if json {
        Ansi::off()
    } else {
        Ansi::from_env(std::io::IsTerminal::is_terminal(&std::io::stdout()), no.as_deref(), ct.as_deref())
    };
    let mut lock = stdin.lock();
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();
    let mut rs = read_secret_tty;
    let mut io = Io {
        env: &|k| std::env::var(k).ok(),
        stdin: &mut lock,
        interactive,
        out: &mut out,
        err: &mut err,
        keyring: &hypodj_setup::OsKeyring,
        ansi,
        read_secret: &mut rs,
    };
    run(args, &mut io)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hypodj_setup::secret::MemKeyring;
    use hypodj_setup::testing::{FakeServer, Mode};

    /// Setup writes the config where `djc service`'s unit or agent reads it: one
    /// rule, `hypodj_setup::paths::config_path_for`, which service can adopt.
    #[test]
    fn setup_and_djc_service_agree_on_the_config_path() {
        use crate::service::{config_path, Platform};
        let envs: [&[(&str, &str)]; 2] = [&[("HOME", "/home/u")], &[("HOME", "/home/u"), ("XDG_CONFIG_HOME", "/x/cfg")]];
        for pairs in envs {
            let get = |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string());
            for (p, macos) in [(Platform::Systemd, false), (Platform::Launchd, true)] {
                assert_eq!(
                    config_path(p, &get).ok(),
                    hypodj_setup::paths::config_path_for(macos, &get),
                    "{p:?} with {pairs:?}"
                );
            }
        }
    }

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    /// Drive `run` like a script would: no terminal, `stdin` as given.
    pub(crate) fn drive(args: &[String], stdin: &str, env: &[(&str, &str)], kr: &MemKeyring) -> (i32, String, String) {
        let mut input = std::io::Cursor::new(stdin.as_bytes().to_vec());
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let env: Vec<(String, String)> = env.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        let lookup = move |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let mut rs = |_: &mut dyn BufRead| -> Option<String> { panic!("must not prompt") };
        let mut io = Io {
            env: &lookup,
            stdin: &mut input,
            interactive: false,
            out: &mut out,
            err: &mut err,
            keyring: kr,
            ansi: Ansi::off(),
            read_secret: &mut rs,
        };
        let code = run(args, &mut io);
        (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("djc-setup-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn the_password_is_never_an_argument() {
        let (code, _, err) = drive(&v(&["--url", "x", "--user", "a", "--password", "pw"]), "", &[], &MemKeyring::default());
        assert_eq!(code, 2);
        assert!(err.contains("never taken as an argument"), "{err}");
        assert!(parse(&v(&["--password=pw"])).is_err());
    }

    #[test]
    fn missing_flags_without_a_terminal_fail_with_usage_and_never_prompt() {
        let kr = MemKeyring::default();
        let (code, out, _) = drive(&v(&["--json", "--user", "a"]), "", &[("HOME", "/nonexistent")], &kr);
        assert_eq!(code, 2);
        let j: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
        assert_eq!(j["schema"], "hypodj.setup.v1");
        assert_eq!(j["error"]["code"], "invalid_input");
    }

    #[test]
    fn plan_then_yes_with_json_and_password_env() {
        let Some(srv) = FakeServer::start(Mode::Navidrome, "alice", "right") else { return };
        let d = tmp("flow");
        let kr = MemKeyring::default();
        let cfg = d.join("hypodj/config.toml");
        let base = v(&["--url", &srv.url(), "--user", "alice", "--password-env", "PW", "--config", cfg.to_str().unwrap(), "--json"]);
        let env = [("PW", "right")];

        let (code, out, _) = drive(&base, "", &env, &kr);
        assert_eq!(code, 0, "{out}");
        let j: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
        assert_eq!(j["armed"], false);
        assert_eq!(j["armable"], true);
        assert_eq!(j["mode"], "plan");
        assert!(!cfg.exists(), "a plan without --yes changes nothing");

        let mut yes = base.clone();
        yes.push("--yes".into());
        let (code, out, _) = drive(&yes, "", &env, &kr);
        assert_eq!(code, 0, "{out}");
        let j: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
        assert_eq!(j["armed"], true);
        assert_eq!(j["secret_store"]["kind"], "keyring");
        assert!(cfg.exists());

        // Again: refused, exit 3, and the sentence names what is there.
        let (code, out, _) = drive(&yes, "", &env, &kr);
        assert_eq!(code, 3, "{out}");
        assert!(out.contains("config_exists"));

        // --check passes against what was written.
        let (code, out, _) = drive(&v(&["--check", "--config", cfg.to_str().unwrap()]), "", &[], &kr);
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("alice signs in to"), "{out}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// An unreachable server refuses `--yes` with exit 10; `--offline` writes the
    /// config anyway and says the sign-in was not tested.
    #[test]
    fn offline_writes_a_config_for_a_server_that_does_not_answer() {
        if !hypodj_setup::testing::http_client_available() {
            return;
        }
        let d = tmp("offline");
        let kr = MemKeyring::default();
        let cfg = d.join("hypodj/config.toml");
        let mut args = v(&["--url", "http://127.0.0.1:1", "--user", "alice", "--password-env", "PW", "--config", cfg.to_str().unwrap(), "--yes"]);
        let (code, out, _) = drive(&args, "", &[("PW", "right")], &kr);
        assert_eq!(code, 10, "{out}");
        assert!(!cfg.exists());
        args.push("--offline".into());
        let (code, out, _) = drive(&args, "", &[("PW", "right")], &kr);
        assert_eq!(code, 0, "{out}");
        assert!(cfg.exists());
        assert!(out.contains("not tested, the server did not answer"), "{out}");
        assert!(out.contains("djc setup --check"), "{out}");
        assert!(HELP.contains("--offline"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn password_stdin_strips_one_newline_and_a_wrong_password_exits_12() {
        let Some(srv) = FakeServer::start(Mode::Navidrome, "alice", "right") else { return };
        let d = tmp("stdin");
        let cfg = d.join("config.toml");
        let args = v(&["--url", &srv.url(), "--user", "alice", "--password-stdin", "--config", cfg.to_str().unwrap()]);
        let (code, out, _) = drive(&args, "right\n", &[], &MemKeyring::default());
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("Nothing is written yet"), "{out}");
        assert!(out.contains("Run again with --yes"), "{out}");
        let (code, out, _) = drive(&args, "wrong\n", &[], &MemKeyring::default());
        assert_eq!(code, 12, "{out}");
        assert!(out.contains("refused the username or password"), "{out}");
        assert!(!d.exists());
    }

    #[test]
    fn a_malformed_answer_with_json_is_a_full_plan_object() {
        let d = tmp("badurl");
        let cfg = d.join("config.toml");
        let args = v(&["--url", "ftp://nope", "--user", "alice", "--password-env", "PW", "--config", cfg.to_str().unwrap(), "--json"]);
        let (code, out, _) = drive(&args, "", &[("PW", "right")], &MemKeyring::default());
        assert_eq!(code, 2, "{out}");
        let j: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
        assert_eq!(j["mode"], "plan");
        for k in ["config_path", "config_exists", "server", "secret_store", "connection", "lines"] {
            assert!(j.get(k).is_some(), "missing {k}: {j}");
        }
        assert_eq!(j["config_path"], cfg.to_str().unwrap());
        assert!(j["lines"][0].as_str().unwrap().contains("http:// or https://"), "{j}");
        assert!(!d.exists());
    }

    #[test]
    fn the_mpd_bind_follows_mpd_port_when_it_is_loopback_and_not_the_default() {
        let Some(srv) = FakeServer::start(Mode::Navidrome, "alice", "right") else { return };
        let d = tmp("mpdport");
        let cfg = d.join("config.toml");
        let args = v(&[
            "--url",
            &srv.url(),
            "--user",
            "alice",
            "--password-env",
            "PW",
            "--config",
            cfg.to_str().unwrap(),
            "--json",
        ]);
        let env = [("PW", "right"), ("MPD_HOST", "127.0.0.1"), ("MPD_PORT", "6720")];
        let (code, out, _) = drive(&args, "", &env, &MemKeyring::default());
        assert_eq!(code, 0, "{out}");
        let j: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
        assert_eq!(j["mpd_bind"], "127.0.0.1:6720", "{j}");
        let _ = std::fs::remove_dir_all(&d);
    }
}
