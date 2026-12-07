//! `djc service install|status|uninstall`: run the HypoDJ daemon as a per-user
//! service without Nix - a systemd user unit on Linux, a launchd agent on macOS.
//! On Nix the home-manager / NixOS module remains the way; this verb refuses to
//! touch the unit that module writes.
//!
//! Intercepted BEFORE `route()` like `stations`: the arguments are flags and a
//! PATH (`--daemon`), so the argv boundaries are kept verbatim, and route knows no
//! such verb (left to the fallthrough it would reach the NL translator).
//!
//! ECHO BEFORE ARM. Without `--yes`, `install` and `uninstall` print exactly what
//! they would write, remove and run, change nothing, and exit 0 with
//! `"armed": false`. With `--yes` they do it. `status` is read-only.
//!
//! NEVER CLOBBER. Every file this verb writes carries [`MARKER`]. A service file
//! without it (the home-manager symlink into /nix/store, a packaged unit, a hand
//! written plist) is FOREIGN: install and uninstall refuse with a sentence and
//! [`EXIT_FOREIGN`], and there is no flag that overrides that. A unit of the same
//! name already loaded from another path (a packaged /usr/lib/systemd/user unit,
//! the NixOS module) is foreign too, because ours would shadow it.
//!
//! JSON (`--json`): one object per call, every key always present (null when it
//! does not apply), so a consumer can rely on the shape:
//!
//! ```text
//! schema        "hypodj.service.v1"
//! action        "install" | "status" | "uninstall", or null for a usage error
//!               that named none
//! platform      "systemd" | "launchd" | null (unsupported)
//! ok            bool, true when exit is 0
//! exit          the process exit code (see below)
//! error         null | "usage" | "refused-foreign" | "unsupported-platform"
//!               | "activation-failed" | "daemon-not-found" | "io"
//! message       the human sentence
//! armed         bool for install/uninstall (false = plan only), null for status
//! changed       bool for install/uninstall, null for status
//! unit          "hypodj.service" | "tech.familiartools.HypoDJ"
//! path          the unit / plist path this verb owns
//! installed     bool, the file exists at path
//! owned         bool, it carries the djc marker; null when not installed
//! enabled       bool | null (unknown: the service manager did not answer)
//! active        bool | null
//! pid           int | null
//! daemon        the daemon binary (from the installed file, else the resolved one)
//! config        the config file the service reads
//! config_exists bool
//! host, port    the MPD address status probes
//! port_answers  bool for status (an MPD greeting came back), null otherwise
//! steps         [{"mkdir": path} | {"write": path, "content": text}
//!                | {"run": [argv]} | {"wait_gone": target} | {"remove": path}],
//!               in order: planned when unarmed, done when armed (a failed run
//!               or wait is the last step listed). `wait_gone` polls
//!               `launchctl print <target>` until the job is gone, up to
//!               [`WAIT_GONE`], because `bootout` returns before it is.
//! ```
//!
//! Exit codes: 0 ok (status is 0 whenever it could look, installed or not),
//! 1 io error, 2 usage, 3 refused-foreign, 4 unsupported-platform,
//! 5 activation-failed, 6 daemon-not-found.
//!
//! Every service-manager call goes through [`Runner`], so tests use a fake. For
//! an end-to-end test of the real binary, `HYPODJ_SYSTEMCTL` / `HYPODJ_LAUNCHCTL`
//! name the program to run instead of `systemctl` / `launchctl`, and
//! `HYPODJ_SERVICE_PLATFORM=systemd|launchd` picks the platform.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

pub const SCHEMA: &str = "hypodj.service.v1";
/// The line that marks a file as written by `djc service install`.
pub const MARKER: &str = "djc-service-marker";
pub const UNIT_NAME: &str = "hypodj.service";
/// The launchd label, shared with the packaged installer (`packaging/macos`).
pub const LABEL: &str = "tech.familiartools.HypoDJ";
/// The label early test builds used (djc and the packaging both). On the default
/// case-insensitive APFS its plist is the same file as [`LABEL`]'s. djc boots it
/// out and removes its plist only when that plist is one djc wrote.
pub const OLD_LABEL: &str = "tech.familiartools.hypodj";
/// How long `wait_gone` waits for a booted-out job to leave launchd.
pub const WAIT_GONE: Duration = Duration::from_secs(10);
const WAIT_TICK: Duration = Duration::from_millis(200);

/// The canonical templates (repo `service/`); packaging can consume the same files.
pub const UNIT_TEMPLATE: &str = include_str!("../../../service/hypodj.service");
pub const PLIST_TEMPLATE: &str = include_str!("../../../service/tech.familiartools.HypoDJ.plist");

pub const EXIT_OK: i32 = 0;
pub const EXIT_IO: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_FOREIGN: i32 = 3;
pub const EXIT_UNSUPPORTED: i32 = 4;
pub const EXIT_ACTIVATION: i32 = 5;
pub const EXIT_NO_DAEMON: i32 = 6;

pub const USAGE: &str = "\
usage:
  djc service install [--yes] [--no-start] [--daemon <path>] [--json]
                          run the daemon as your user service (systemd user unit
                           on Linux, launchd agent on macOS). Without --yes it
                           prints what it would write and run and changes nothing
  djc service status [--json]
                          installed or not, whose file it is, enabled, running,
                           pid, the daemon binary, and whether the port answers
  djc service uninstall [--yes] [--json]
                          stop, disable and remove the service this verb wrote;
                           already absent is success

  --yes            do it (without it: show the plan only)
  --no-start       install and enable, but do not start it now
  --daemon <path>  the hypodj binary (default: the one next to djc, else PATH)
  --json           one JSON object (schema hypodj.service.v1)

It never overwrites or removes a service file it did not write (for example the
one the Nix home-manager module installs); on Nix, keep using the module.
Exit codes: 0 ok, 1 io error, 2 usage, 3 refused (not ours), 4 unsupported
platform, 5 the service manager failed, 6 daemon binary not found.
";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Systemd,
    Launchd,
}

impl Platform {
    fn name(self) -> &'static str {
        match self {
            Platform::Systemd => "systemd",
            Platform::Launchd => "launchd",
        }
    }
    fn unit(self) -> &'static str {
        match self {
            Platform::Systemd => UNIT_NAME,
            Platform::Launchd => LABEL,
        }
    }
}

/// The platform this build manages, or the override, or `None` (unsupported).
pub fn platform(get: &dyn Fn(&str) -> Option<String>) -> Option<Platform> {
    match get("HYPODJ_SERVICE_PLATFORM").as_deref() {
        Some("systemd") => return Some(Platform::Systemd),
        Some("launchd") => return Some(Platform::Launchd),
        _ => {}
    }
    if cfg!(target_os = "linux") {
        Some(Platform::Systemd)
    } else if cfg!(target_os = "macos") {
        Some(Platform::Launchd)
    } else {
        None
    }
}

/// One finished command.
#[derive(Debug, Clone, Default)]
pub struct CmdOut {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// The seam over the service manager: run one argv, report how it ended.
pub trait Runner {
    fn run(&mut self, argv: &[String]) -> Result<CmdOut, String>;
    /// Wait between polls; the fake does not.
    fn sleep(&mut self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// The real runner. `argv[0]` is `systemctl` / `launchctl`, swapped for
/// `HYPODJ_SYSTEMCTL` / `HYPODJ_LAUNCHCTL` when set.
pub struct ProcessRunner {
    pub systemctl: String,
    pub launchctl: String,
}

impl Runner for ProcessRunner {
    fn run(&mut self, argv: &[String]) -> Result<CmdOut, String> {
        let prog = match argv[0].as_str() {
            "systemctl" => self.systemctl.as_str(),
            "launchctl" => self.launchctl.as_str(),
            p => p,
        };
        let out = std::process::Command::new(prog)
            .args(&argv[1..])
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("could not run {prog}: {e}"))?;
        Ok(CmdOut {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

/// Everything the verb reads from the world besides the service manager.
pub struct Ctx<'a> {
    pub get: &'a dyn Fn(&str) -> Option<String>,
    pub platform: Platform,
    /// The user id launchd domains are named after (`gui/<uid>`).
    pub uid: u32,
    /// The directory of the running djc as the user invoked it (see [`exe_dir`]).
    pub exe_dir: Option<PathBuf>,
    pub cwd: PathBuf,
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Opts {
    pub action: String,
    pub yes: bool,
    pub json: bool,
    pub no_start: bool,
    pub daemon: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub help: bool,
}

/// Parse the words after `service`.
#[cfg(test)]
pub fn parse(words: &[String]) -> Result<Opts, String> {
    let mut o = Opts::default();
    parse_into(words, &mut o).map(|()| o)
}

/// [`parse`] into `o`, which keeps what was parsed before an error (the action,
/// for the usage report).
fn parse_into(words: &[String], o: &mut Opts) -> Result<(), String> {
    let mut it = words.iter();
    while let Some(w) = it.next() {
        if let Some(v) = w.strip_prefix("--daemon=") {
            o.daemon = Some(v.to_string());
            continue;
        }
        if let Some(v) = w.strip_prefix("--host=") {
            o.host = Some(v.to_string());
            continue;
        }
        if let Some(v) = w.strip_prefix("--port=") {
            o.port = Some(v.parse().map_err(|_| format!("bad port: {v}"))?);
            continue;
        }
        match w.as_str() {
            "--yes" | "-y" => o.yes = true,
            "--json" => o.json = true,
            "--no-start" => o.no_start = true,
            "-h" | "--help" => o.help = true,
            "--daemon" => o.daemon = Some(it.next().ok_or("--daemon needs a path")?.clone()),
            "--host" => o.host = Some(it.next().ok_or("--host needs a value")?.clone()),
            "--port" => {
                let v = it.next().ok_or("--port needs a value")?;
                o.port = Some(v.parse().map_err(|_| format!("bad port: {v}"))?);
            }
            "install" | "status" | "uninstall" if o.action.is_empty() => o.action = w.clone(),
            other => return Err(format!("unknown service argument: {other}")),
        }
    }
    if o.help {
        return Ok(());
    }
    if o.action.is_empty() {
        return Err("service needs install, status or uninstall".into());
    }
    if o.action != "install" && (o.no_start || o.daemon.is_some()) {
        return Err(format!("--no-start and --daemon belong to install, not {}", o.action));
    }
    if o.action == "status" && o.yes {
        return Err("status changes nothing, so it takes no --yes".into());
    }
    Ok(())
}

/// One step of a plan, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// Create a directory (and its parents) the service needs before it starts.
    Mkdir(PathBuf),
    Write { path: PathBuf, content: String },
    Run(Vec<String>),
    /// Poll `launchctl print <target>` until it fails (the job is gone), up to
    /// [`WAIT_GONE`]: `bootout` returns before the job has left, and a
    /// `bootstrap` too soon fails.
    WaitGone(String),
    Remove(PathBuf),
}

impl Step {
    fn json(&self) -> Value {
        match self {
            Step::Write { path, content } => json!({"write": path.display().to_string(), "content": content}),
            Step::Mkdir(p) => json!({"mkdir": p.display().to_string()}),
            Step::Run(argv) => json!({ "run": argv }),
            Step::WaitGone(t) => json!({ "wait_gone": t }),
            Step::Remove(p) => json!({"remove": p.display().to_string()}),
        }
    }
    fn human(&self) -> String {
        match self {
            Step::Write { path, content } => {
                let body: String = content.lines().map(|l| format!("      {l}\n")).collect();
                format!("  write {}:\n{body}", path.display())
            }
            Step::Mkdir(p) => format!("  mkdir {}\n", p.display()),
            Step::Run(argv) => format!("  run   {}\n", argv.join(" ")),
            Step::WaitGone(t) => {
                format!("  wait  until {t} is gone (up to {} s)\n", WAIT_GONE.as_secs())
            }
            Step::Remove(p) => format!("  remove {}\n", p.display()),
        }
    }
}

/// The result of one call: the JSON object and the human text are both views of it.
#[derive(Debug, Clone)]
pub struct Report {
    pub action: String,
    pub platform: Option<Platform>,
    pub exit: i32,
    pub error: Option<&'static str>,
    pub message: String,
    pub armed: Option<bool>,
    pub changed: Option<bool>,
    pub path: Option<PathBuf>,
    pub installed: bool,
    pub owned: Option<bool>,
    pub enabled: Option<bool>,
    pub active: Option<bool>,
    pub pid: Option<u32>,
    pub daemon: Option<String>,
    pub config: Option<PathBuf>,
    pub config_exists: bool,
    pub host: String,
    pub port: u16,
    pub port_answers: Option<bool>,
    pub steps: Vec<Step>,
}

impl Report {
    fn new(action: &str, platform: Option<Platform>, host: &str, port: u16) -> Self {
        Report {
            action: action.into(),
            platform,
            exit: EXIT_OK,
            error: None,
            message: String::new(),
            armed: None,
            changed: None,
            path: None,
            installed: false,
            owned: None,
            enabled: None,
            active: None,
            pid: None,
            daemon: None,
            config: None,
            config_exists: false,
            host: host.into(),
            port,
            port_answers: None,
            steps: Vec::new(),
        }
    }

    fn fail(mut self, exit: i32, error: &'static str, message: String) -> Self {
        self.exit = exit;
        self.error = Some(error);
        self.message = message;
        self
    }

    pub fn json(&self) -> Value {
        let p = |x: &Option<PathBuf>| x.as_ref().map(|p| p.display().to_string());
        json!({
            "schema": SCHEMA,
            "action": (!self.action.is_empty()).then_some(&self.action),
            "platform": self.platform.map(Platform::name),
            "ok": self.exit == EXIT_OK,
            "exit": self.exit,
            "error": self.error,
            "message": self.message,
            "armed": self.armed,
            "changed": self.changed,
            "unit": self.platform.map(Platform::unit),
            "path": p(&self.path),
            "installed": self.installed,
            "owned": self.owned,
            "enabled": self.enabled,
            "active": self.active,
            "pid": self.pid,
            "daemon": self.daemon,
            "config": p(&self.config),
            "config_exists": self.config_exists,
            "host": self.host,
            "port": self.port,
            "port_answers": self.port_answers,
            "steps": self.steps.iter().map(Step::json).collect::<Vec<_>>(),
        })
    }

    pub fn human(&self) -> String {
        let mut s = String::new();
        if self.action == "status" && self.error.is_none() {
            let yn = |b: Option<bool>| match b {
                Some(true) => "yes",
                Some(false) => "no",
                None => "unknown",
            };
            let path = self.path.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
            s.push_str(&format!(
                "service:   {} ({})\n",
                self.platform.map(Platform::unit).unwrap_or("-"),
                self.platform.map(Platform::name).unwrap_or("-")
            ));
            if self.installed {
                let whose = if self.owned == Some(true) {
                    "written by djc"
                } else {
                    "NOT written by djc - djc leaves it alone"
                };
                s.push_str(&format!("installed: yes, {path} ({whose})\n"));
            } else {
                s.push_str(&format!("installed: no ({path})\n"));
            }
            s.push_str(&format!("enabled:   {}\n", yn(self.enabled)));
            let running = match (self.active, self.pid) {
                (Some(true), Some(pid)) => format!("yes, pid {pid}"),
                (a, _) => yn(a).to_string(),
            };
            s.push_str(&format!("running:   {running}\n"));
            if let Some(d) = &self.daemon {
                s.push_str(&format!("daemon:    {d}\n"));
            }
            if let Some(c) = &self.config {
                let note = if self.config_exists { "" } else { " (missing: the daemon cannot start without it)" };
                s.push_str(&format!("config:    {}{note}\n", c.display()));
            }
            s.push_str(&format!(
                "port:      {}:{} {}\n",
                self.host,
                self.port,
                if self.port_answers == Some(true) { "answers" } else { "does not answer" }
            ));
            return s;
        }
        if self.armed == Some(false) && self.error.is_none() && !self.steps.is_empty() {
            s.push_str(&format!("djc service {} would:\n", self.action));
            for st in &self.steps {
                s.push_str(&st.human());
            }
            s.push_str(&self.message);
            s.push('\n');
            return s;
        }
        if self.armed == Some(true) && !self.steps.is_empty() {
            s.push_str("done:\n");
            for st in &self.steps {
                s.push_str(&match st {
                    Step::Write { path, .. } => format!("  wrote {}\n", path.display()),
                    other => other.human(),
                });
            }
        }
        s.push_str(&self.message);
        s.push('\n');
        s
    }
}

// ---------------------------------------------------------------- paths

fn nonempty(get: &dyn Fn(&str) -> Option<String>, k: &str) -> Option<String> {
    get(k).filter(|v| !v.is_empty())
}

fn home(get: &dyn Fn(&str) -> Option<String>) -> Result<PathBuf, String> {
    nonempty(get, "HOME").map(PathBuf::from).ok_or_else(|| "HOME is not set".to_string())
}

/// `$XDG_CONFIG_HOME`, else `$HOME/.config` (what systemd's `%E` is for a user).
fn xdg_config(get: &dyn Fn(&str) -> Option<String>) -> Result<PathBuf, String> {
    match nonempty(get, "XDG_CONFIG_HOME") {
        Some(x) => Ok(PathBuf::from(x)),
        None => Ok(home(get)?.join(".config")),
    }
}

/// The file this verb owns.
pub fn service_path(p: Platform, get: &dyn Fn(&str) -> Option<String>) -> Result<PathBuf, String> {
    Ok(match p {
        Platform::Systemd => xdg_config(get)?.join("systemd/user").join(UNIT_NAME),
        Platform::Launchd => home(get)?.join("Library/LaunchAgents").join(format!("{LABEL}.plist")),
    })
}

/// The config file the service reads: `%E/hypodj/config.toml` on Linux,
/// `~/.config/hypodj/config.toml` on macOS.
pub fn config_path(p: Platform, get: &dyn Fn(&str) -> Option<String>) -> Result<PathBuf, String> {
    Ok(match p {
        Platform::Systemd => xdg_config(get)?.join("hypodj/config.toml"),
        Platform::Launchd => home(get)?.join(".config/hypodj/config.toml"),
    })
}

pub fn log_path(get: &dyn Fn(&str) -> Option<String>) -> Result<PathBuf, String> {
    Ok(home(get)?.join("Library/Logs/hypodj.log"))
}

/// The daemon's state directory on macOS, handed over as `$STATE_DIRECTORY` (what
/// systemd's `StateDirectory=` provides on Linux). Without it the daemon has no
/// state path, so resume, the offline store, the heard ledger and the rest of
/// what persists are all off.
pub fn state_path(get: &dyn Fn(&str) -> Option<String>) -> Result<PathBuf, String> {
    Ok(home(get)?.join("Library/Application Support/hypodj"))
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Where the running djc lives, AS THE USER INVOKED IT: argv[0]'s directory when
/// it has one, else the PATH entry that holds it, else the resolved executable.
/// Not the symlink-resolved path first, because on Homebrew that is a versioned
/// Cellar directory which the next upgrade deletes, while the PATH directory
/// (/opt/homebrew/bin) keeps pointing at the current daemon.
pub fn exe_dir(argv0: &str, path_var: Option<&str>, cwd: &Path) -> Option<PathBuf> {
    if argv0.contains('/') {
        let p = cwd.join(argv0);
        return p.parent().map(Path::to_path_buf);
    }
    if let Some(found) = which(argv0, path_var, cwd) {
        return found.parent().map(Path::to_path_buf);
    }
    std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf))
}

fn which(name: &str, path_var: Option<&str>, cwd: &Path) -> Option<PathBuf> {
    path_var?
        .split(':')
        .filter(|d| !d.is_empty())
        .map(|d| cwd.join(d).join(name))
        .find(|p| is_executable(p))
}

/// Resolve the daemon binary: `--daemon`, else `hypodj` next to djc, else PATH.
/// The result is absolute but NOT symlink-resolved (see [`exe_dir`]).
pub fn resolve_daemon(
    flag: Option<&str>,
    exe_dir: Option<&Path>,
    path_var: Option<&str>,
    cwd: &Path,
) -> Result<PathBuf, String> {
    if let Some(f) = flag {
        let p = cwd.join(f);
        return if is_executable(&p) {
            Ok(p)
        } else {
            Err(format!("--daemon {f} is not an executable file"))
        };
    }
    if let Some(d) = exe_dir {
        let p = d.join("hypodj");
        if is_executable(&p) {
            return Ok(p);
        }
    }
    which("hypodj", path_var, cwd).ok_or_else(|| {
        "found no hypodj daemon next to djc or on PATH; name it with --daemon <path>".to_string()
    })
}

// ---------------------------------------------------------------- rendering

/// The program of a systemd command line: `%` doubled (specifiers apply
/// everywhere), and quoted when it holds whitespace, a quote or a backslash.
/// `$` is left alone: systemd expands `$VAR` only in the ARGUMENTS, never in the
/// program path, where `$$` would stay literal and name a file that does not
/// exist (`systemd-analyze verify`, systemd 260: `bin$HOME/hypodj` verifies,
/// `bin$$HOME/hypodj` is "not executable"). Only the program is filled in here.
fn systemd_program(s: &str) -> String {
    let s = s.replace('%', "%%");
    if s.chars().any(|c| c.is_whitespace() || c == '"' || c == '\\' || c == '\'') {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        s
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The systemd user unit for `daemon`, marked as djc's.
pub fn render_unit(daemon: &Path) -> String {
    let body = UNIT_TEMPLATE.replace("@HYPODJ@", &systemd_program(&daemon.display().to_string()));
    format!(
        "# {MARKER}: written by `djc service install`; `djc service uninstall` removes it.\n{body}"
    )
}

/// The launchd agent plist, marked as djc's.
pub fn render_plist(daemon: &Path, config: &Path, state: &Path, log: &Path) -> String {
    let body = PLIST_TEMPLATE
        .replace("@STATE@", &xml_escape(&state.display().to_string()))
        .replace("@HYPODJ@", &xml_escape(&daemon.display().to_string()))
        .replace("@CONFIG@", &xml_escape(&config.display().to_string()))
        .replace("@LOG@", &xml_escape(&log.display().to_string()));
    let marker = format!(
        "<!-- {MARKER}: written by `djc service install`; `djc service uninstall` removes it. -->\n"
    );
    // After the XML declaration and DOCTYPE: nothing may precede `<?xml`.
    match body.find("<plist") {
        Some(i) => format!("{}{marker}{}", &body[..i], &body[i..]),
        None => format!("{marker}{body}"),
    }
}

/// The daemon binary a rendered file runs, read back out of it.
pub fn daemon_in(p: Platform, content: &str) -> Option<String> {
    match p {
        Platform::Systemd => {
            let line = content.lines().find_map(|l| l.strip_prefix("ExecStart="))?;
            let line = line.trim_start_matches(['-', '@', '+', '!', ':']);
            let arg = if let Some(rest) = line.strip_prefix('"') {
                let mut out = String::new();
                let mut chars = rest.chars();
                while let Some(c) = chars.next() {
                    match c {
                        '\\' => out.extend(chars.next()),
                        '"' => break,
                        c => out.push(c),
                    }
                }
                out
            } else {
                line.split_whitespace().next()?.to_string()
            };
            Some(arg.replace("%%", "%"))
        }
        Platform::Launchd => {
            let after = content.split("<key>ProgramArguments</key>").nth(1)?;
            let s = after.split("<string>").nth(1)?.split("</string>").next()?;
            Some(
                s.replace("&quot;", "\"").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&"),
            )
        }
    }
}

// ---------------------------------------------------------------- inspection

/// What sits at the service path.
#[derive(Debug, Clone, PartialEq)]
pub enum Existing {
    Absent,
    Owned(String),
    /// Present without the marker (or a symlink, or unreadable).
    Foreign,
}

pub fn inspect(path: &Path) -> Existing {
    match std::fs::symlink_metadata(path) {
        Err(_) => Existing::Absent,
        Ok(m) if m.file_type().is_symlink() || !m.is_file() => Existing::Foreign,
        Ok(_) => match std::fs::read_to_string(path) {
            Ok(c) if c.contains(MARKER) => Existing::Owned(c),
            _ => Existing::Foreign,
        },
    }
}

/// What the service manager says. `None` fields: it did not answer.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MgrState {
    /// The manager has the service loaded (launchd) / knows a unit file (systemd).
    pub loaded: Option<bool>,
    /// The file the manager loaded it from, when it says.
    pub source: Option<PathBuf>,
    pub enabled: Option<bool>,
    pub active: Option<bool>,
    pub pid: Option<u32>,
}

fn sv(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

fn systemctl(args: &[&str]) -> Vec<String> {
    let mut v = sv(&["systemctl", "--user"]);
    v.extend(sv(args));
    v
}

fn launchctl(args: &[&str]) -> Vec<String> {
    let mut v = sv(&["launchctl"]);
    v.extend(sv(args));
    v
}

/// Parse `systemctl show -p ...` output.
pub fn parse_systemd_show(out: &str) -> MgrState {
    let get = |k: &str| {
        out.lines()
            .find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('=')))
            .map(str::trim)
    };
    let loaded = get("LoadState").map(|s| s == "loaded");
    MgrState {
        loaded,
        source: get("FragmentPath").filter(|s| !s.is_empty()).map(PathBuf::from),
        enabled: get("UnitFileState").map(|s| s.starts_with("enabled")),
        active: get("ActiveState").map(|s| s == "active" || s == "reloading" || s == "activating"),
        pid: get("MainPID").and_then(|s| s.parse().ok()).filter(|p| *p != 0),
    }
}

/// Parse `launchctl print gui/<uid>/<label>` (exit 0 = loaded).
pub fn parse_launchd_print(out: &str) -> MgrState {
    let get = |k: &str| {
        out.lines().find_map(|l| {
            let l = l.trim();
            l.strip_prefix(k).and_then(|r| r.trim_start().strip_prefix('=')).map(str::trim)
        })
    };
    MgrState {
        loaded: Some(true),
        source: get("path").map(PathBuf::from),
        enabled: None,
        active: get("state").map(|s| s == "running"),
        pid: get("pid").and_then(|s| s.parse().ok()),
    }
}

/// Is `label` listed disabled in `launchctl print-disabled gui/<uid>`?
pub fn launchd_disabled(out: &str, label: &str) -> bool {
    let key = format!("\"{label}\"");
    out.lines().any(|l| {
        let l = l.trim();
        l.starts_with(&key) && (l.ends_with("disabled") || l.ends_with("true"))
    })
}

fn domain(uid: u32) -> String {
    format!("gui/{uid}")
}

fn target(uid: u32) -> String {
    target_of(uid, LABEL)
}

fn target_of(uid: u32, label: &str) -> String {
    format!("gui/{uid}/{label}")
}

/// Is `label` loaded in the user's launchd domain? `None`: launchctl did not run.
fn launchd_loaded(r: &mut dyn Runner, uid: u32, label: &str) -> Option<bool> {
    r.run(&launchctl(&["print", &target_of(uid, label)])).ok().map(|o| o.code == 0)
}

/// The early lowercase-label agent djc may clean up: its plist, when that is a
/// different file from ours (a case-sensitive volume) and djc wrote it, and
/// whether its job is loaded. On a case-insensitive volume the two names are
/// one file, which [`inspect`] of our own path already judged. A foreign old
/// plist is left alone, and so is its job.
struct OldAgent {
    /// The distinct old plist to remove.
    remove: Option<PathBuf>,
    /// The old job is loaded and is ours to boot out.
    loaded: bool,
}

fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
        _ => false,
    }
}

fn old_agent(ctx: &Ctx, r: &mut dyn Runner, ours: &Path, existing: &Existing) -> OldAgent {
    let Ok(home) = home(ctx.get) else {
        return OldAgent { remove: None, loaded: false };
    };
    let old = home.join("Library/LaunchAgents").join(format!("{OLD_LABEL}.plist"));
    let (mine, remove) = if same_file(&old, ours) {
        (matches!(existing, Existing::Owned(_)), None)
    } else {
        match inspect(&old) {
            Existing::Owned(_) => (true, Some(old)),
            _ => (false, None),
        }
    };
    let loaded = mine && launchd_loaded(r, ctx.uid, OLD_LABEL) == Some(true);
    OldAgent { remove, loaded }
}

pub fn query(ctx: &Ctx, r: &mut dyn Runner, path: &Path) -> MgrState {
    match ctx.platform {
        Platform::Systemd => {
            let argv = systemctl(&[
                "show",
                UNIT_NAME,
                "--property=LoadState,UnitFileState,ActiveState,MainPID,FragmentPath",
            ]);
            match r.run(&argv) {
                Ok(o) if o.code == 0 => parse_systemd_show(&o.stdout),
                _ => MgrState::default(),
            }
        }
        Platform::Launchd => {
            let mut st = match r.run(&launchctl(&["print", &target(ctx.uid)])) {
                Ok(o) if o.code == 0 => parse_launchd_print(&o.stdout),
                Ok(_) => MgrState { loaded: Some(false), active: Some(false), ..Default::default() },
                Err(_) => MgrState::default(),
            };
            let disabled = match r.run(&launchctl(&["print-disabled", &domain(ctx.uid)])) {
                Ok(o) if o.code == 0 => Some(launchd_disabled(&o.stdout, LABEL)),
                _ => None,
            };
            st.enabled = match (st.loaded, disabled) {
                (_, Some(true)) => Some(false),
                (Some(true), _) => Some(true),
                (_, Some(false)) => Some(path.exists()),
                _ => None,
            };
            st
        }
    }
}

/// A unit of our name loaded from a file that is not ours to manage.
fn foreign_source(st: &MgrState, path: &Path) -> Option<PathBuf> {
    let src = st.source.as_ref()?;
    let same = src == path
        || std::fs::canonicalize(src).ok().zip(std::fs::canonicalize(path).ok()).is_some_and(|(a, b)| a == b);
    (!same).then(|| src.clone())
}

/// Does an MPD daemon greet on host:port within a second?
pub fn port_answers(host: &str, port: u16) -> bool {
    let Some(addr) = (host, port).to_socket_addrs().ok().and_then(|mut a| a.next()) else {
        return false;
    };
    let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_secs(1)) else {
        return false;
    };
    let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
    let mut buf = [0u8; 64];
    let n = s.read(&mut buf).unwrap_or(0);
    let ok = buf[..n].starts_with(b"OK MPD");
    let _ = s.write_all(b"close\n");
    ok
}

// ---------------------------------------------------------------- actions

fn foreign_sentence(p: Platform, at: &Path) -> String {
    let how = match p {
        Platform::Systemd => "manage it with systemctl --user, or through the Nix module that wrote it",
        Platform::Launchd => "manage it with launchctl, or with whatever installed it",
    };
    format!(
        "{} at {} was not written by djc, so djc will not replace or remove it; {how}.",
        p.unit(),
        at.display()
    )
}

/// Common prelude: the report skeleton with paths and the file state filled in.
fn base(action: &str, ctx: &Ctx) -> Result<(Report, PathBuf, Existing), Report> {
    let mut rep = Report::new(action, Some(ctx.platform), &ctx.host, ctx.port);
    let path = match service_path(ctx.platform, ctx.get) {
        Ok(p) => p,
        Err(e) => return Err(rep.fail(EXIT_IO, "io", format!("cannot place the service file: {e}"))),
    };
    let config = config_path(ctx.platform, ctx.get).ok();
    rep.config_exists = config.as_ref().is_some_and(|c| c.is_file());
    rep.config = config;
    rep.path = Some(path.clone());
    let existing = inspect(&path);
    rep.installed = existing != Existing::Absent;
    rep.owned = match &existing {
        Existing::Absent => None,
        Existing::Owned(_) => Some(true),
        Existing::Foreign => Some(false),
    };
    if let Existing::Owned(c) = &existing {
        rep.daemon = daemon_in(ctx.platform, c);
    }
    Ok((rep, path, existing))
}

fn fill_state(rep: &mut Report, st: &MgrState) {
    rep.enabled = st.enabled;
    rep.active = st.active;
    rep.pid = if st.active == Some(true) { st.pid } else { None };
}

pub fn status(ctx: &Ctx, r: &mut dyn Runner) -> Report {
    let (mut rep, path, existing) = match base("status", ctx) {
        Ok(x) => x,
        Err(rep) => return rep,
    };
    let st = query(ctx, r, &path);
    fill_state(&mut rep, &st);
    if existing == Existing::Foreign {
        if let Ok(c) = std::fs::read_to_string(&path) {
            rep.daemon = daemon_in(ctx.platform, &c);
        }
    }
    rep.port_answers = Some(port_answers(&ctx.host, ctx.port));
    rep.message = match (&existing, foreign_source(&st, &path)) {
        (Existing::Absent, Some(src)) => format!(
            "not installed by djc, but {} is loaded from {}",
            ctx.platform.unit(),
            src.display()
        ),
        (Existing::Absent, None) => "not installed".into(),
        (Existing::Owned(_), _) => "installed by djc".into(),
        (Existing::Foreign, _) => format!("installed, but not by djc: {}", path.display()),
    };
    rep
}

/// Execute `steps` in order, recording each into the report as it is done.
fn execute(rep: &mut Report, steps: Vec<Step>, r: &mut dyn Runner) -> Result<(), (i32, &'static str, String)> {
    for st in steps {
        match &st {
            Step::Write { path, content } => {
                let res = (|| {
                    if let Some(d) = path.parent() {
                        std::fs::create_dir_all(d)?;
                    }
                    let tmp = path.with_extension("djc-tmp");
                    std::fs::write(&tmp, content)?;
                    std::fs::rename(&tmp, path)
                })();
                if let Err(e) = res {
                    return Err((EXIT_IO, "io", format!("could not write {}: {e}", path.display())));
                }
            }
            Step::Mkdir(path) => {
                if let Err(e) = std::fs::create_dir_all(path) {
                    return Err((EXIT_IO, "io", format!("could not create {}: {e}", path.display())));
                }
            }
            Step::Remove(path) => {
                if let Err(e) = std::fs::remove_file(path) {
                    if e.kind() != std::io::ErrorKind::NotFound {
                        return Err((EXIT_IO, "io", format!("could not remove {}: {e}", path.display())));
                    }
                }
            }
            Step::WaitGone(t) => {
                let argv = launchctl(&["print", t]);
                let mut waited = Duration::ZERO;
                loop {
                    match r.run(&argv) {
                        Ok(o) if o.code == 0 && waited < WAIT_GONE => {
                            r.sleep(WAIT_TICK);
                            waited += WAIT_TICK;
                        }
                        Ok(o) if o.code == 0 => {
                            rep.steps.push(st.clone());
                            return Err((
                                EXIT_ACTIVATION,
                                "activation-failed",
                                format!("{t} was still loaded {} s after bootout", WAIT_GONE.as_secs()),
                            ));
                        }
                        _ => break,
                    }
                }
            }
            Step::Run(argv) => {
                let out = r.run(argv);
                rep.steps.push(st.clone());
                match out {
                    Ok(o) if o.code == 0 => continue,
                    Ok(o) => {
                        let why = o.stderr.trim();
                        return Err((
                            EXIT_ACTIVATION,
                            "activation-failed",
                            format!("`{}` failed (exit {}): {why}", argv.join(" "), o.code),
                        ));
                    }
                    Err(e) => return Err((EXIT_ACTIVATION, "activation-failed", e)),
                }
            }
        }
        rep.steps.push(st);
    }
    Ok(())
}

pub fn install(ctx: &Ctx, r: &mut dyn Runner, opts: &Opts) -> Report {
    let (mut rep, path, existing) = match base("install", ctx) {
        Ok(x) => x,
        Err(rep) => return rep,
    };
    rep.armed = Some(opts.yes);
    rep.changed = Some(false);
    if existing == Existing::Foreign {
        let m = foreign_sentence(ctx.platform, &path);
        return rep.fail(EXIT_FOREIGN, "refused-foreign", m);
    }
    let daemon = match resolve_daemon(
        opts.daemon.as_deref(),
        ctx.exe_dir.as_deref(),
        (ctx.get)("PATH").as_deref(),
        &ctx.cwd,
    ) {
        Ok(d) => d,
        Err(e) => return rep.fail(EXIT_NO_DAEMON, "daemon-not-found", e),
    };
    rep.daemon = Some(daemon.display().to_string());
    let st = query(ctx, r, &path);
    fill_state(&mut rep, &st);
    if let Some(src) = foreign_source(&st, &path) {
        let m = foreign_sentence(ctx.platform, &src);
        return rep.fail(EXIT_FOREIGN, "refused-foreign", m);
    }
    let content = match ctx.platform {
        Platform::Systemd => render_unit(&daemon),
        Platform::Launchd => {
            let (Ok(cfg), Ok(state), Ok(log)) =
                (config_path(ctx.platform, ctx.get), state_path(ctx.get), log_path(ctx.get))
            else {
                return rep.fail(EXIT_IO, "io", "HOME is not set".into());
            };
            render_plist(&daemon, &cfg, &state, &log)
        }
    };
    let file_changes = existing != Existing::Owned(content.clone());
    let start = !opts.no_start;
    let running = st.active == Some(true);
    let mut steps = Vec::new();
    if ctx.platform == Platform::Launchd {
        // launchd creates neither the state directory nor the log's directory.
        for d in [state_path(ctx.get), log_path(ctx.get).map(|l| l.with_file_name(""))] {
            match d {
                Ok(d) if !d.is_dir() => steps.push(Step::Mkdir(d.components().collect())),
                _ => {}
            }
        }
    }
    if file_changes {
        steps.push(Step::Write { path: path.clone(), content });
    }
    let old = match ctx.platform {
        Platform::Launchd => old_agent(ctx, r, &path, &existing),
        Platform::Systemd => OldAgent { remove: None, loaded: false },
    };
    match ctx.platform {
        Platform::Systemd => {
            if file_changes {
                steps.push(Step::Run(systemctl(&["daemon-reload"])));
            }
            if st.enabled != Some(true) || (start && !running) {
                let mut a = vec!["enable"];
                if start {
                    a.push("--now");
                }
                a.push(UNIT_NAME);
                steps.push(Step::Run(systemctl(&a)));
            }
            if start && running && file_changes {
                steps.push(Step::Run(systemctl(&["restart", UNIT_NAME])));
            }
        }
        Platform::Launchd => {
            let mut loaded = st.loaded == Some(true);
            // With --no-start nothing running is stopped: the new plist takes
            // effect at the next login.
            if start {
                if old.loaded {
                    steps.push(Step::Run(launchctl(&["bootout", &target_of(ctx.uid, OLD_LABEL)])));
                    steps.push(Step::WaitGone(target_of(ctx.uid, OLD_LABEL)));
                }
                if loaded && file_changes {
                    steps.push(Step::Run(launchctl(&["bootout", &target(ctx.uid)])));
                    steps.push(Step::WaitGone(target(ctx.uid)));
                    loaded = false;
                }
            }
            if let Some(p) = &old.remove {
                steps.push(Step::Remove(p.clone()));
            }
            if st.enabled != Some(true) {
                steps.push(Step::Run(launchctl(&["enable", &target(ctx.uid)])));
            }
            if start {
                if !loaded {
                    let p = path.display().to_string();
                    steps.push(Step::Run(launchctl(&["bootstrap", &domain(ctx.uid), &p])));
                }
                if !running || file_changes {
                    steps.push(Step::Run(launchctl(&["kickstart", &target(ctx.uid)])));
                }
            }
        }
    }
    let changed = !steps.is_empty();
    let config_note = match &rep.config {
        Some(c) if !rep.config_exists => format!(
            " Note: {} does not exist yet; the daemon will not start until it does.",
            c.display()
        ),
        _ => String::new(),
    };
    if !changed {
        rep.message = format!("already installed{}; nothing to do.{config_note}", if start { " and running" } else { "" });
        return rep;
    }
    if !opts.yes {
        rep.steps = steps;
        rep.message = format!("Nothing was changed. Run it again with --yes to do it.{config_note}");
        return rep;
    }
    rep.changed = Some(true);
    if let Err((code, err, msg)) = execute(&mut rep, steps, r) {
        // Something may already have happened; say so via `changed` and the steps.
        rep.changed = Some(!rep.steps.is_empty());
        return rep.fail(code, err, msg);
    }
    rep.installed = true;
    rep.owned = Some(true);
    let after = query(ctx, r, &path);
    fill_state(&mut rep, &after);
    let pending = ctx.platform == Platform::Launchd && file_changes && running;
    rep.message = if !start && pending {
        format!(
            "installed and enabled; the running daemon keeps its old definition until your next login.{config_note}"
        )
    } else if !start {
        format!("installed and enabled; it starts at your next login.{config_note}")
    } else if rep.config_exists {
        "installed and started.".into()
    } else {
        // The manager accepted the start, but the daemon exits without its config.
        format!("installed and enabled.{config_note}")
    };
    rep
}

pub fn uninstall(ctx: &Ctx, r: &mut dyn Runner, opts: &Opts) -> Report {
    let (mut rep, path, existing) = match base("uninstall", ctx) {
        Ok(x) => x,
        Err(rep) => return rep,
    };
    rep.armed = Some(opts.yes);
    rep.changed = Some(false);
    match existing {
        Existing::Foreign => {
            let m = foreign_sentence(ctx.platform, &path);
            return rep.fail(EXIT_FOREIGN, "refused-foreign", m);
        }
        Existing::Absent => {
            rep.message = "not installed; nothing to do.".into();
            return rep;
        }
        Existing::Owned(_) => {}
    }
    let st = query(ctx, r, &path);
    fill_state(&mut rep, &st);
    let steps = match ctx.platform {
        Platform::Systemd => vec![
            Step::Run(systemctl(&["disable", "--now", UNIT_NAME])),
            Step::Remove(path.clone()),
            Step::Run(systemctl(&["daemon-reload"])),
        ],
        Platform::Launchd => {
            let old = old_agent(ctx, r, &path, &existing);
            let mut v = Vec::new();
            if old.loaded {
                v.push(Step::Run(launchctl(&["bootout", &target_of(ctx.uid, OLD_LABEL)])));
            }
            if st.loaded == Some(true) {
                v.push(Step::Run(launchctl(&["bootout", &target(ctx.uid)])));
            }
            v.push(Step::Remove(path.clone()));
            v.extend(old.remove.map(Step::Remove));
            v
        }
    };
    if !opts.yes {
        rep.steps = steps;
        rep.message = "Nothing was changed. Run it again with --yes to do it.".into();
        return rep;
    }
    rep.changed = Some(true);
    if let Err((code, err, msg)) = execute(&mut rep, steps, r) {
        rep.changed = Some(!rep.steps.is_empty());
        return rep.fail(code, err, msg);
    }
    rep.installed = false;
    rep.owned = None;
    rep.enabled = Some(false);
    rep.active = Some(false);
    rep.pid = None;
    rep.message = match ctx.platform {
        Platform::Systemd => "stopped, disabled and removed.".into(),
        Platform::Launchd => "stopped and removed.".into(),
    };
    rep
}

/// Dispatch one parsed call on a supported platform, or say why not.
pub fn dispatch(ctx: Option<&Ctx>, r: &mut dyn Runner, opts: &Opts, host: &str, port: u16) -> Report {
    let Some(ctx) = ctx else {
        return Report::new(&opts.action, None, host, port).fail(
            EXIT_UNSUPPORTED,
            "unsupported-platform",
            format!(
                "djc service manages a systemd user unit on Linux or a launchd agent on macOS; \
                 this is {}, so nothing was done.",
                std::env::consts::OS
            ),
        );
    };
    match opts.action.as_str() {
        "install" => install(ctx, r, opts),
        "uninstall" => uninstall(ctx, r, opts),
        _ => status(ctx, r),
    }
}

/// [`parse`], or the usage report: its action is the one parsed before the error,
/// else none (`null` in JSON), never a stray word such as a `--daemon` path.
pub fn parse_or_report(words: &[String]) -> Result<Opts, Report> {
    let mut o = Opts::default();
    match parse_into(words, &mut o) {
        Ok(()) => Ok(o),
        Err(e) => Err(Report::new(&o.action, None, "", 0).fail(EXIT_USAGE, "usage", e)),
    }
}

/// Run `djc service ...` for real. Returns the exit code.
pub fn run(words: &[String], host: Option<String>, port: Option<u16>) -> i32 {
    let json_wanted = words.iter().any(|w| w == "--json");
    let opts = match parse_or_report(words) {
        Ok(o) if o.help => {
            print!("{USAGE}");
            return EXIT_OK;
        }
        Ok(o) => o,
        Err(rep) => {
            if json_wanted {
                println!("{}", rep.json());
            } else {
                eprintln!("djc: {}\n{USAGE}", rep.message);
            }
            return EXIT_USAGE;
        }
    };
    let get = |k: &str| std::env::var(k).ok();
    let env = hypodj_client::config::Env { get: &get };
    let (host, port) =
        hypodj_client::config::resolve(opts.host.clone().or(host), opts.port.or(port), &env);
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    let argv0 = std::env::args().next().unwrap_or_default();
    let ctx = platform(&get).map(|p| Ctx {
        get: &get,
        platform: p,
        // SAFETY: getuid has no preconditions and cannot fail.
        uid: unsafe { libc::getuid() },
        exe_dir: exe_dir(&argv0, get("PATH").as_deref(), &cwd),
        cwd: cwd.clone(),
        host: host.clone(),
        port,
    });
    let mut runner = ProcessRunner {
        systemctl: nonempty(&get, "HYPODJ_SYSTEMCTL").unwrap_or_else(|| "systemctl".into()),
        launchctl: nonempty(&get, "HYPODJ_LAUNCHCTL").unwrap_or_else(|| "launchctl".into()),
    };
    let rep = dispatch(ctx.as_ref(), &mut runner, &opts, &host, port);
    if opts.json {
        println!("{}", rep.json());
    } else if rep.exit == EXIT_OK {
        print!("{}", rep.human());
    } else {
        // Done steps first (stdout), then the refusal or failure sentence (stderr).
        let mut h = rep.clone();
        h.message.clear();
        let done = h.human();
        if !done.trim().is_empty() {
            print!("{done}");
        }
        eprintln!("djc: {}", rep.message);
    }
    rep.exit
}

#[cfg(test)]
mod tests;
