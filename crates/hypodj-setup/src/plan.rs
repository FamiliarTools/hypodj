//! Validate, plan, apply, check: the onboarding domain every front shares.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use hypodj_style::{Spoken, State};
use serde::Serialize;

use crate::error::{ErrorCode, SetupError};
use crate::paths::password_file_for;
use crate::probe::{test_connection, ConnectionReport};
use crate::secret::{keyring_account, resolve_password, write_private, Password, SecretBackend, SecretRef, KEYRING_SERVICE};
use crate::{CLIENT_NAME, DEFAULT_MPD_BIND, SCHEMA};

/// Where the person asked for the password to go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreChoice {
    /// The OS keyring when one is reachable, else a 0600 file (and the plan says so).
    #[default]
    Auto,
    /// The OS keyring, or refuse.
    Keyring,
    /// A 0600 file next to the config.
    File,
}

impl StoreChoice {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "keyring" => Some(Self::Keyring),
            "file" => Some(Self::File),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Keyring => "keyring",
            Self::File => "file",
        }
    }
    /// The next choice, for a front that cycles through them with one key.
    pub fn next(self) -> Self {
        match self {
            Self::Auto => Self::Keyring,
            Self::Keyring => Self::File,
            Self::File => Self::Auto,
        }
    }
}

/// Everything a front collected. Fronts differ only in HOW they collect it.
#[derive(Debug, Clone)]
pub struct SetupRequest {
    pub url: String,
    pub username: String,
    pub password: Password,
    pub store: StoreChoice,
    pub config_path: PathBuf,
    /// `None` = [`DEFAULT_MPD_BIND`].
    pub mpd_bind: Option<String>,
    pub replace: bool,
}

/// The secret store the plan settled on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StorePlan {
    Keyring { label: String, service: String, account: String },
    File { path: PathBuf, reason: Option<String> },
}

/// The echo: what setup WOULD do. Building one writes nothing.
#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    pub config_path: PathBuf,
    pub config_exists: bool,
    pub replace: bool,
    pub url: String,
    /// Set when the URL was completed or trimmed from what was typed.
    pub url_note: Option<String>,
    pub username: String,
    pub mpd_bind: String,
    /// Set when the MPD bind is reachable from other machines.
    pub mpd_note: Option<String>,
    pub store: StorePlan,
    /// The file store's file already exists and is setup's own: the replaced
    /// config's password file, or a leftover next to a missing config (apply
    /// wrote the password then failed to write the config). Apply overwrites it
    /// and the echo says so. Any other existing file there is a blocker: setup
    /// never replaces a file it did not write.
    pub replaces_secret_file: bool,
    /// The replaced config's password file, when the new config no longer uses it.
    pub stale_secret: Option<StaleSecret>,
    pub connection: Option<ConnectionReport>,
    /// The first reason this plan cannot be applied. `None` = armable.
    pub blocker: Option<SetupError>,
    /// The exact config.toml that apply writes.
    pub config_text: String,
}

/// A password file the replaced config named and the new one does not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StaleSecret {
    pub path: PathBuf,
    /// Apply deletes it: setup wrote the old config (its header says so) and the
    /// file sits next to it. Otherwise it is left in place and the plan says so.
    pub remove: bool,
}

/// What apply did.
#[derive(Debug, Clone, Serialize)]
pub struct Applied {
    pub plan: Plan,
    /// What became of the stale password file, as a sentence (None when none).
    pub stale_note: Option<String>,
}

/// The first line of every config setup writes: the proof it wrote one.
const HEADER: &str = "# HypoDJ daemon configuration, written by HypoDJ setup.";

/// `--check`: the connection test against the config already on disk.
#[derive(Debug, Clone, Serialize)]
pub struct CheckReport {
    pub config_path: PathBuf,
    pub url: Option<String>,
    pub username: Option<String>,
    /// Where the password came from: "password", "password_file" or "keyring".
    pub password_from: Option<&'static str>,
    pub connection: Option<ConnectionReport>,
    pub error: Option<SetupError>,
}

fn invalid(msg: impl Into<String>) -> SetupError {
    SetupError::new(ErrorCode::InvalidInput, msg)
}

/// Turn what was typed into a base URL, completing it where the intent is plain
/// (a bare host gets `https://`; a pasted web-UI or API address is cut back to the
/// server root) and saying so. Anything else malformed is refused.
pub fn normalize_url(raw: &str) -> Result<(String, Option<String>), SetupError> {
    let typed = raw.trim();
    if typed.is_empty() {
        return Err(invalid("the server address is empty; give the address you open in a browser, such as https://music.example.com"));
    }
    let mut notes = Vec::new();
    let with_scheme = if typed.contains("://") {
        typed.to_string()
    } else {
        notes.push("assumed https://");
        format!("https://{typed}")
    };
    let mut u = url::Url::parse(&with_scheme)
        .map_err(|e| invalid(format!("\"{typed}\" is not a web address ({e}); give one such as https://music.example.com")))?;
    if u.scheme() != "http" && u.scheme() != "https" {
        return Err(invalid(format!("the server address must start with http:// or https://, not {}://", u.scheme())));
    }
    if u.host_str().is_none_or(str::is_empty) {
        return Err(invalid(format!("\"{typed}\" has no host name")));
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err(invalid("put the username and password in their own fields, not in the server address"));
    }
    // A pasted Navidrome web-UI address (/app/#/album/...) or a Subsonic API address
    // (/rest/ping.view?...) names the server unambiguously: cut back to its root.
    let segs: Vec<String> = u.path_segments().map(|s| s.map(str::to_string).collect()).unwrap_or_default();
    if let Some(i) = segs.iter().position(|s| s == "app" || s == "rest") {
        let base = segs[..i].join("/");
        u.set_path(&base);
        u.set_query(None);
        u.set_fragment(None);
        notes.push("cut back to the server's base address");
    }
    if u.query().is_some() || u.fragment().is_some() {
        return Err(invalid(format!("\"{typed}\" carries a ?query or #fragment; give the server's base address")));
    }
    let s = u.as_str().trim_end_matches('/').to_string();
    let note = (!notes.is_empty()).then(|| format!("{} from \"{typed}\"", notes.join(" and ")));
    Ok((s, note))
}

fn validate_bind(raw: Option<&str>) -> Result<(String, Option<String>), SetupError> {
    let b = raw.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(DEFAULT_MPD_BIND);
    let addr: SocketAddr = b
        .parse()
        .map_err(|_| invalid(format!("the MPD address \"{b}\" is not an address and port such as 127.0.0.1:6600")))?;
    let note = (!addr.ip().is_loopback()).then(|| {
        "other machines can reach this MPD socket, and it has no password".to_string()
    });
    Ok((b.to_string(), note))
}

/// The one-line summary of an existing config, for the refusal sentence.
fn describe_existing(path: &Path) -> String {
    let parsed = std::fs::read_to_string(path).ok().and_then(|s| s.parse::<toml::Table>().ok());
    let server = parsed.as_ref().and_then(|t| t.get("server")).and_then(|s| s.as_table());
    let get = |k: &str| server.and_then(|s| s.get(k)).and_then(|v| v.as_str()).map(str::to_string);
    match (get("username"), get("url")) {
        (Some(u), Some(url)) => format!("for {u} on {url}"),
        (None, Some(url)) => format!("for {url}"),
        _ => "that is not a readable hypodj config".into(),
    }
}

/// The `password_file` the config at `path` names, resolved as the daemon resolves
/// it (relative to the config's directory). `None` when it names none.
fn existing_password_file(path: &Path) -> Option<PathBuf> {
    let t = std::fs::read_to_string(path).ok()?.parse::<toml::Table>().ok()?;
    let f = PathBuf::from(t.get("server")?.as_table()?.get("password_file")?.as_str()?);
    Some(if f.is_absolute() { f } else { path.parent().unwrap_or(Path::new("/")).join(f) })
}

fn toml_str(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

/// The config.toml setup writes. Deterministic (no date), so it is golden-tested.
/// Compatible with `packaging/config.toml.example`: the same `[server]` and `[mpd]`
/// keys, with the plain `password` replaced by where the password lives.
pub fn render_config(url: &str, username: &str, store: &StorePlan, mpd_bind: &str) -> String {
    // Comment text must stay on its comment line, whatever a path contains.
    let c = |s: &str| s.chars().map(|ch| if ch.is_control() { '?' } else { ch }).collect::<String>();
    let (where_, key) = match store {
        StorePlan::Keyring { label, service, account } => (
            format!("# The password is not in this file: it is in {},\n# service \"{}\", account \"{}\".", c(label), c(service), c(account)),
            "password_source = \"keyring\"".to_string(),
        ),
        StorePlan::File { path, .. } => (
            format!("# The password is not in this file: it is in {} (mode 0600).", c(&path.display().to_string())),
            format!("password_file = {}", toml_str(&path.display().to_string())),
        ),
    };
    format!(
        "{HEADER}\n\
         {where_}\n\
         # Rerun `djc setup --replace` to change server, user or password;\n\
         # `djc setup --check` tests the connection again.\n\
         \n\
         [server]\n\
         url = {url}\n\
         username = {user}\n\
         {key}\n\
         client_name = {client}\n\
         \n\
         [mpd]\n\
         # The MPD-protocol listener. djc, dj, dj-gui and any MPD client connect here.\n\
         bind = {bind}\n",
        url = toml_str(url),
        user = toml_str(username),
        client = toml_str(CLIENT_NAME),
        bind = toml_str(mpd_bind),
    )
}

/// Build the echo. Validates, looks at the disk, decides the store and runs the
/// connection test; writes nothing. A malformed answer is an `Err` (there is no
/// plan to show); every other reason not to arm is the plan's `blocker`.
pub fn prepare(req: &SetupRequest, keyring: &dyn SecretBackend) -> Result<Plan, SetupError> {
    let (url, url_note) = normalize_url(&req.url)?;
    let username = req.username.trim().to_string();
    if username.is_empty() {
        return Err(invalid("the username is empty"));
    }
    if username.chars().any(char::is_control) {
        return Err(invalid("the username contains a control character"));
    }
    if req.password.is_empty() {
        return Err(invalid("the password is empty"));
    }
    let (mpd_bind, mpd_note) = validate_bind(req.mpd_bind.as_deref())?;
    let config_path = crate::paths::absolute(&req.config_path);

    let config_exists = config_path.exists();
    let mut blocker = (config_exists && !req.replace).then(|| {
        SetupError::new(
            ErrorCode::ConfigExists,
            format!(
                "a config already exists at {} ({}); setup does not overwrite it unless asked to replace it (djc setup --replace)",
                config_path.display(),
                describe_existing(&config_path)
            ),
        )
    });

    let account = keyring_account(&username, &url);
    let keyring_plan = || StorePlan::Keyring { label: keyring.label(), service: KEYRING_SERVICE.into(), account: account.clone() };
    let file_path = password_file_for(&config_path);
    let store = match req.store {
        StoreChoice::File => StorePlan::File { path: file_path, reason: None },
        StoreChoice::Keyring => match keyring.probe(&account) {
            Ok(()) => keyring_plan(),
            Err(why) => {
                blocker.get_or_insert_with(|| {
                    SetupError::new(
                        ErrorCode::SecretStore,
                        format!("{} cannot hold the password: {why}. Choose the file store (--store file) to keep it in a 0600 file next to the config", keyring.label()),
                    )
                });
                keyring_plan()
            }
        },
        StoreChoice::Auto => match keyring.probe(&account) {
            Ok(()) => keyring_plan(),
            Err(why) => StorePlan::File { path: file_path, reason: Some(format!("no usable OS keyring: {why}")) },
        },
    };

    // Never replace a file setup did not write: the file store's file may only be
    // overwritten when it is the password file of the config being replaced.
    let old_secret = (config_exists && req.replace).then(|| existing_password_file(&config_path)).flatten();
    let mut replaces_secret_file = false;
    if let StorePlan::File { path, .. } = &store {
        if path.symlink_metadata().is_ok() {
            if old_secret.as_deref() == Some(path.as_path()) {
                replaces_secret_file = true;
            } else if !config_exists {
                // A previous apply stored the password, then failed to write the
                // config. The file sits at the name setup itself would write, next
                // to a config that is not there, so it is setup's own.
                replaces_secret_file = true;
            } else {
                blocker.get_or_insert_with(|| {
                    SetupError::new(
                        ErrorCode::SecretStore,
                        format!(
                            "{} already exists and is not the password file of a config being replaced; setup never overwrites a file it did not write. Move it away, or keep the password in the OS keyring (--store keyring)",
                            path.display()
                        ),
                    )
                });
            }
        }
    }

    let new_file = match &store {
        StorePlan::File { path, .. } => Some(path.as_path()),
        StorePlan::Keyring { .. } => None,
    };
    let stale_secret = old_secret
        .filter(|old| Some(old.as_path()) != new_file && old.symlink_metadata().is_ok())
        .map(|old| {
            let ours = std::fs::read_to_string(&config_path).is_ok_and(|t| t.starts_with(HEADER));
            let beside = old.parent() == config_path.parent();
            StaleSecret { remove: ours && beside, path: old }
        });

    let connection = match test_connection(&url, &username, &req.password) {
        Ok(r) => Some(r),
        Err(e) => {
            // A local refusal (config exists) outranks the server's answer: it is
            // the one the person must act on first, and it does not change on retry.
            blocker.get_or_insert(e);
            None
        }
    };

    let config_text = render_config(&url, &username, &store, &mpd_bind);
    Ok(Plan {
        config_path,
        config_exists,
        replace: req.replace,
        url,
        url_note,
        username,
        mpd_bind,
        mpd_note,
        store,
        replaces_secret_file,
        stale_secret,
        connection,
        blocker,
        config_text,
    })
}

impl Plan {
    pub fn armable(&self) -> bool {
        self.blocker.is_none()
    }

    fn store_line(&self) -> String {
        match &self.store {
            StorePlan::Keyring { label, service, account } => {
                format!("keep the password in {label}, service \"{service}\", account \"{account}\"")
            }
            StorePlan::File { path, reason } => {
                let what = if self.replaces_secret_file { "replacing the old config's password file, " } else { "" };
                match reason {
                    Some(r) => format!("keep the password in {} ({what}mode 0600), because there is {r}", path.display()),
                    None => format!("keep the password in {} ({what}mode 0600)", path.display()),
                }
            }
        }
    }

    /// The facts of the plan, one per line, the same on every surface.
    pub fn fact_lines(&self) -> Vec<String> {
        let mut l = Vec::new();
        match &self.connection {
            Some(c) => l.push(format!(
                "sign in to {} as {}: it answered as {}, {} music folder{}",
                self.url,
                self.username,
                c.describe(),
                c.music_folders,
                if c.music_folders == 1 { "" } else { "s" }
            )),
            None => l.push(format!("sign in to {} as {}", self.url, self.username)),
        }
        if let Some(n) = &self.url_note {
            l.push(format!("  ({n})"));
        }
        l.push(format!(
            "write {} ({}, mode 0600)",
            self.config_path.display(),
            if self.config_exists { "replacing the one there" } else { "new" }
        ));
        l.push(self.store_line());
        if let Some(st) = &self.stale_secret {
            l.push(if st.remove {
                format!("remove {}, the old config's password file, which nothing will read", st.path.display())
            } else {
                format!("leave {} in place (setup did not write it); nothing will read it", st.path.display())
            });
        }
        l.push(format!("serve MPD on {}", self.mpd_bind));
        if let Some(n) = &self.mpd_note {
            l.push(format!("  ({n})"));
        }
        l
    }

    /// What a front shows before the yes. Echo when armable; Refused with the
    /// blocker sentence first when not.
    pub fn spoken(&self) -> Spoken {
        match &self.blocker {
            None => {
                let mut lines = vec!["Nothing is written yet. Setup will:".to_string()];
                lines.extend(self.fact_lines().into_iter().map(|f| format!("  {f}")));
                Spoken::new(State::Echo, lines)
            }
            Some(b) => b.spoken(),
        }
    }

    pub fn json(&self, mode: &str, applied: bool) -> serde_json::Value {
        let spoken = if applied { applied_spoken(self) } else { self.spoken() };
        serde_json::json!({
            "schema": SCHEMA,
            "mode": mode,
            "armed": applied,
            "armable": self.armable(),
            "config_path": self.config_path,
            "config_exists": self.config_exists,
            "replace": self.replace,
            "server": { "url": self.url, "username": self.username },
            "url_note": self.url_note,
            "mpd_bind": self.mpd_bind,
            "mpd_note": self.mpd_note,
            "secret_store": self.store,
            "replaces_secret_file": self.replaces_secret_file,
            "stale_secret": self.stale_secret,
            "connection": self.connection,
            "error": self.blocker.as_ref().map(error_json),
            "lines": spoken.lines,
        })
    }
}

/// The `--json` plan object for a request `prepare` refused outright (a malformed
/// answer: there is no plan). The same field set as [`Plan::json`], with null where
/// no value was settled, so an agent meets one shape for `mode: "plan"`.
pub fn refused_json(req: &SetupRequest, e: &SetupError) -> serde_json::Value {
    let config_path = crate::paths::absolute(&req.config_path);
    serde_json::json!({
        "schema": SCHEMA,
        "mode": "plan",
        "armed": false,
        "armable": false,
        "config_exists": config_path.exists(),
        "config_path": config_path,
        "replace": req.replace,
        "server": { "url": null, "username": null },
        "url_note": null,
        "mpd_bind": null,
        "mpd_note": null,
        "secret_store": null,
        "replaces_secret_file": false,
        "stale_secret": null,
        "connection": null,
        "error": error_json(e),
        "lines": e.spoken().lines,
    })
}

fn error_json(e: &SetupError) -> serde_json::Value {
    serde_json::json!({ "code": e.code.as_str(), "exit": e.code.exit_code(), "message": e.message })
}


/// How to start the daemon on this platform, for the line after a successful apply.
/// `djc service install` writes and starts the user service the first time; it
/// leaves a service that already runs alone when only the config changed, so that
/// case gets its own restart line. The launchd label is `djc service`'s.
pub fn start_hint(config_path: &Path) -> Vec<String> {
    let restart = if cfg!(target_os = "macos") {
        "launchctl kickstart -k gui/$(id -u)/tech.familiartools.HypoDJ"
    } else {
        "systemctl --user restart hypodj.service"
    };
    vec![
        "Next: start hypodj with it.".into(),
        "  first time, as your user service: djc service install --yes".into(),
        format!("  already running: {restart}"),
        format!("  or by hand: hypodj {}", config_path.display()),
    ]
}

fn applied_spoken(plan: &Plan) -> Spoken {
    let mut lines = vec![format!("Wrote {} (mode 0600).", plan.config_path.display())];
    lines.push(match &plan.store {
        StorePlan::Keyring { label, service, account } => {
            format!("Stored the password in {label}, service \"{service}\", account \"{account}\".")
        }
        StorePlan::File { path, reason } => match reason {
            Some(r) => format!("Stored the password in {} (mode 0600), because there is {r}.", path.display()),
            None => format!("Stored the password in {} (mode 0600).", path.display()),
        },
    });
    lines.extend(start_hint(&plan.config_path));
    Spoken::new(State::Live, lines)
}

impl Applied {
    pub fn spoken(&self) -> Spoken {
        let mut s = applied_spoken(&self.plan);
        if let Some(n) = &self.stale_note {
            // After what was stored, before the start hint.
            s.lines.insert(2, n.clone());
        }
        s
    }
    pub fn json(&self) -> serde_json::Value {
        let mut j = self.plan.json("apply", true);
        j["lines"] = serde_json::json!(self.spoken().lines);
        j
    }
}

/// Do what the plan echoed, exactly: the password first (so a config never points
/// at a secret that is not there), then the config. A plan with a blocker is
/// refused; the store is never switched behind the echo's back (an `auto` plan that
/// said keyring and finds it gone refuses rather than falling back to a file).
pub fn apply(plan: &Plan, password: &Password, keyring: &dyn SecretBackend) -> Result<Applied, SetupError> {
    if let Some(b) = &plan.blocker {
        return Err(b.clone());
    }
    // The disk may have changed between the echo and the yes.
    if plan.config_path.exists() && !plan.replace {
        return Err(SetupError::new(
            ErrorCode::ConfigExists,
            format!(
                "a config appeared at {} after the plan was made; setup does not overwrite it unless asked to replace it (djc setup --replace)",
                plan.config_path.display()
            ),
        ));
    }
    if let StorePlan::File { path, .. } = &plan.store {
        if !plan.replaces_secret_file && path.symlink_metadata().is_ok() {
            return Err(SetupError::new(
                ErrorCode::SecretStore,
                format!(
                    "{} appeared after the plan was made; setup never overwrites a file it did not write. Nothing was written",
                    path.display()
                ),
            ));
        }
    }
    match &plan.store {
        StorePlan::Keyring { label, account, .. } => keyring.set(account, password).map_err(|why| {
            SetupError::new(ErrorCode::SecretStore, format!("{label} did not take the password: {why}. Nothing else was written"))
        })?,
        StorePlan::File { path, .. } => write_private(path, password.expose().as_bytes()).map_err(|e| {
            SetupError::new(ErrorCode::SecretStore, format!("cannot write the password file {} ({e}). Nothing else was written", path.display()))
        })?,
    }
    write_private(&plan.config_path, plan.config_text.as_bytes()).map_err(|e| {
        // The password was stored first. If this was a new file (not a replace of
        // setup's own), remove it so a later run is not locked out by a leftover.
        if let StorePlan::File { path, .. } = &plan.store {
            if !plan.replaces_secret_file {
                let _ = std::fs::remove_file(path);
            }
        }
        SetupError::new(
            ErrorCode::WriteFailed,
            format!("stored the password but cannot write {} ({e})", plan.config_path.display()),
        )
    })?;
    let stale_note = plan.stale_secret.as_ref().map(|st| {
        if !st.remove {
            return format!("Left {} in place: setup did not write it, and nothing reads it now.", st.path.display());
        }
        match std::fs::remove_file(&st.path) {
            Ok(()) => format!("Removed {}, the old config's password file.", st.path.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => format!("{} was already gone.", st.path.display()),
            Err(e) => format!("Could not remove {} ({e}); nothing reads it now, so delete it yourself.", st.path.display()),
        }
    });
    Ok(Applied { plan: plan.clone(), stale_note })
}

/// Re-run the connection test against the config at `config_path`, resolving the
/// password exactly as the daemon does.
pub fn check(config_path: &Path, keyring: &dyn SecretBackend) -> CheckReport {
    let config_path = crate::paths::absolute(config_path);
    let mut rep = CheckReport { config_path: config_path.clone(), url: None, username: None, password_from: None, connection: None, error: None };
    let raw = match std::fs::read_to_string(&config_path) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            rep.error = Some(SetupError::new(ErrorCode::NoConfig, format!("there is no config at {}; run djc setup to write one", config_path.display())));
            return rep;
        }
        Err(e) => {
            rep.error = Some(SetupError::new(ErrorCode::NoConfig, format!("cannot read {} ({e})", config_path.display())));
            return rep;
        }
    };
    let table: toml::Table = match raw.parse() {
        Ok(t) => t,
        Err(e) => {
            rep.error = Some(SetupError::new(ErrorCode::InvalidInput, format!("{} is not valid TOML ({})", config_path.display(), e.message())));
            return rep;
        }
    };
    let server = table.get("server").and_then(|s| s.as_table());
    let get = |k: &str| server.and_then(|s| s.get(k)).and_then(|v| v.as_str());
    let (Some(url), Some(user)) = (get("url"), get("username")) else {
        rep.error = Some(SetupError::new(ErrorCode::InvalidInput, format!("{} has no [server] url and username", config_path.display())));
        return rep;
    };
    rep.url = Some(url.to_string());
    rep.username = Some(user.to_string());
    let pw_file = get("password_file").map(PathBuf::from);
    let r = SecretRef {
        url,
        username: user,
        password: get("password"),
        password_file: pw_file.as_deref(),
        password_source: get("password_source"),
        config_dir: config_path.parent().unwrap_or(Path::new("/")),
    };
    rep.password_from = Some(if r.password.is_some_and(|p| !p.is_empty()) {
        "password"
    } else if r.password_file.is_some() {
        "password_file"
    } else {
        "keyring"
    });
    let pw = match resolve_password(&r, keyring) {
        Ok(p) => p,
        Err(why) => {
            rep.error = Some(SetupError::new(ErrorCode::PasswordUnresolved, why));
            return rep;
        }
    };
    let url = url.trim_end_matches('/');
    match test_connection(url, user, &pw) {
        Ok(c) => rep.connection = Some(c),
        Err(e) => rep.error = Some(e),
    }
    rep
}

impl CheckReport {
    pub fn spoken(&self) -> Spoken {
        match (&self.error, &self.connection) {
            (None, Some(c)) => Spoken::new(
                State::Live,
                vec![format!(
                    "{} signs in to {}: it answered as {}, {} music folder{}.",
                    self.username.as_deref().unwrap_or("?"),
                    self.url.as_deref().unwrap_or("?"),
                    c.describe(),
                    c.music_folders,
                    if c.music_folders == 1 { "" } else { "s" }
                )],
            ),
            (Some(e), _) => Spoken::new(State::Refused, vec![e.sentence()]),
            (None, None) => Spoken::new(State::Refused, vec!["The check did not run.".into()]),
        }
    }

    pub fn exit_code(&self) -> i32 {
        self.error.as_ref().map(|e| e.code.exit_code()).unwrap_or(0)
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "schema": SCHEMA,
            "mode": "check",
            "ok": self.error.is_none(),
            "config_path": self.config_path,
            "server": { "url": self.url, "username": self.username },
            "password_from": self.password_from,
            "connection": self.connection,
            "error": self.error.as_ref().map(error_json),
            "lines": self.spoken().lines,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secret::MemKeyring;
    use crate::testing::{FakeServer, Mode};

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hypodj-plan-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn req(url: &str, dir: &Path, store: StoreChoice) -> SetupRequest {
        SetupRequest {
            url: url.into(),
            username: "alice".into(),
            password: Password::new("right"),
            store,
            config_path: dir.join("hypodj").join("config.toml"),
            mpd_bind: None,
            replace: false,
        }
    }

    #[test]
    fn url_completion_is_said_and_garbage_is_refused() {
        assert_eq!(normalize_url("https://m.example/").unwrap(), ("https://m.example".into(), None));
        let (u, n) = normalize_url("m.example").unwrap();
        assert_eq!(u, "https://m.example");
        assert_eq!(n.unwrap(), "assumed https:// from \"m.example\"");
        let (u, n) = normalize_url("https://m.example/navidrome/app/#/album/1").unwrap();
        assert_eq!(u, "https://m.example/navidrome");
        assert!(n.unwrap().contains("cut back"));
        let (u, _) = normalize_url("http://10.0.0.2:4533/rest/ping.view?u=x").unwrap();
        assert_eq!(u, "http://10.0.0.2:4533");
        assert_eq!(normalize_url("ftp://m").unwrap_err().code, ErrorCode::InvalidInput);
        assert!(normalize_url("https://bob:pw@m").unwrap_err().message.contains("own fields"));
        assert!(normalize_url("https://m/?x=1").unwrap_err().message.contains("?query"));
        assert!(normalize_url("  ").unwrap_err().message.contains("empty"));
    }

    #[test]
    fn config_golden_keyring_and_file() {
        let kr = StorePlan::Keyring {
            label: "the OS keyring (Secret Service)".into(),
            service: "hypodj".into(),
            account: "alice@https://m.example".into(),
        };
        assert_eq!(
            render_config("https://m.example", "alice", &kr, "127.0.0.1:6600"),
            r#"# HypoDJ daemon configuration, written by HypoDJ setup.
# The password is not in this file: it is in the OS keyring (Secret Service),
# service "hypodj", account "alice@https://m.example".
# Rerun `djc setup --replace` to change server, user or password;
# `djc setup --check` tests the connection again.

[server]
url = "https://m.example"
username = "alice"
password_source = "keyring"
client_name = "hypodj"

[mpd]
# The MPD-protocol listener. djc, dj, dj-gui and any MPD client connect here.
bind = "127.0.0.1:6600"
"#
        );
        let f = StorePlan::File { path: "/home/a \"q\"\n[x]/.config/hypodj/password".into(), reason: None };
        let text = render_config("https://m.example", "al\"ice", &f, "127.0.0.1:6600");
        // Hostile characters survive as VALUES (however the TOML writer quotes them)
        // and never escape their comment line.
        let t: toml::Table = text.parse().unwrap();
        assert_eq!(t["server"]["username"].as_str(), Some("al\"ice"));
        assert_eq!(t["server"]["password_file"].as_str(), Some("/home/a \"q\"\n[x]/.config/hypodj/password"));
        assert!(t.get("x").is_none(), "{text}");
        assert!(t["server"].get("password").is_none(), "never a plain password");
    }

    #[test]
    fn plan_writes_nothing_and_apply_writes_config_and_keyring() {
        let Some(srv) = FakeServer::start(Mode::Navidrome, "alice", "right") else { return };
        let d = tmpdir("apply");
        let kr = MemKeyring::default();
        let r = req(&srv.url(), &d, StoreChoice::Auto);
        let plan = prepare(&r, &kr).unwrap();
        assert!(plan.armable(), "{:?}", plan.blocker);
        assert!(!d.exists(), "a plan must not create anything");
        assert!(kr.entries.lock().unwrap().is_empty());
        let s = plan.spoken();
        assert_eq!(s.state, State::Echo);
        assert_eq!(s.lines[0], "Nothing is written yet. Setup will:");
        assert!(s.lines[1].contains("Navidrome 0.53.3"), "{:?}", s.lines);

        let applied = apply(&plan, &r.password, &kr).unwrap();
        let account = format!("alice@{}", srv.url());
        assert_eq!(kr.stored(&account).as_deref(), Some("right"));
        let written = std::fs::read_to_string(&r.config_path).unwrap();
        assert_eq!(written, plan.config_text);
        assert!(!written.contains("right"), "the password never lands in the config");
        assert_eq!(applied.spoken().state, State::Live);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&r.config_path).unwrap().permissions().mode() & 0o777, 0o600);
        }

        // --check against what was written, resolving the password as the daemon does.
        let c = check(&r.config_path, &kr);
        assert_eq!(c.exit_code(), 0, "{:?}", c.error);
        assert_eq!(c.password_from, Some("keyring"));

        // A second run refuses to overwrite and names what is there.
        let again = prepare(&r, &kr).unwrap();
        let b = again.blocker.clone().unwrap();
        assert_eq!(b.code, ErrorCode::ConfigExists);
        assert!(b.message.contains(&format!("for alice on {}", srv.url())), "{}", b.message);
        assert!(b.message.contains("--replace"), "{}", b.message);
        assert_eq!(again.spoken().state, State::Refused);
        assert_eq!(apply(&again, &r.password, &kr).unwrap_err().code, ErrorCode::ConfigExists);
        // ...and replaces it when asked.
        let rep = prepare(&SetupRequest { replace: true, ..r.clone() }, &kr).unwrap();
        assert!(rep.armable());
        apply(&rep, &r.password, &kr).unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn auto_falls_back_to_a_0600_file_and_says_why() {
        let Some(srv) = FakeServer::start(Mode::Navidrome, "alice", "right") else { return };
        let d = tmpdir("file");
        let kr = MemKeyring::unavailable("no keyring service is reachable (no session bus)");
        let r = req(&srv.url(), &d, StoreChoice::Auto);
        let plan = prepare(&r, &kr).unwrap();
        assert!(plan.armable());
        let line = plan.spoken().lines.join("\n");
        assert!(line.contains("because there is no usable OS keyring: no keyring service is reachable"), "{line}");
        apply(&plan, &r.password, &kr).unwrap();
        let pw = d.join("hypodj").join("config.password");
        assert_eq!(std::fs::read_to_string(&pw).unwrap(), "right");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&pw).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(d.join("hypodj")).unwrap().permissions().mode() & 0o777, 0o700);
        }
        let c = check(&r.config_path, &kr);
        assert_eq!(c.password_from, Some("password_file"));
        assert_eq!(c.exit_code(), 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn forcing_the_keyring_without_one_refuses() {
        let Some(srv) = FakeServer::start(Mode::Navidrome, "alice", "right") else { return };
        let d = tmpdir("forced");
        let kr = MemKeyring::unavailable("the keyring is locked or refused access (x)");
        let plan = prepare(&req(&srv.url(), &d, StoreChoice::Keyring), &kr).unwrap();
        let b = plan.blocker.unwrap();
        assert_eq!(b.code, ErrorCode::SecretStore);
        assert!(b.message.contains("--store file"), "{}", b.message);
    }

    #[test]
    fn a_failed_sign_in_is_the_blocker_and_refusal_reads_as_a_sentence() {
        let Some(srv) = FakeServer::start(Mode::Navidrome, "alice", "right") else { return };
        let d = tmpdir("authfail");
        let kr = MemKeyring::default();
        let r = SetupRequest { password: Password::new("wrong"), ..req(&srv.url(), &d, StoreChoice::Auto) };
        let plan = prepare(&r, &kr).unwrap();
        assert_eq!(plan.blocker.as_ref().unwrap().code, ErrorCode::AuthFailed);
        let s = plan.spoken();
        assert_eq!(s.lines[0], format!("{} refused the username or password. Check both and try again.", srv.url()));
        assert_eq!(s.lines[1], "Nothing was written.");
        let j = plan.json("plan", false);
        assert_eq!(j["schema"], "hypodj.setup.v1");
        assert_eq!(j["armed"], false);
        assert_eq!(j["error"]["code"], "auth_failed");
        assert_eq!(j["error"]["exit"], 12);
        assert!(!j.to_string().contains("wrong"), "the password never reaches the JSON");
    }

    #[test]
    fn plan_json_shape_is_stable() {
        let Some(srv) = FakeServer::start(Mode::Navidrome, "alice", "right") else { return };
        let d = tmpdir("json");
        let plan = prepare(&req(&srv.url(), &d, StoreChoice::File), &MemKeyring::default()).unwrap();
        let j = plan.json("plan", false);
        let keys: Vec<&str> = j.as_object().unwrap().keys().map(String::as_str).collect();
        for k in [
            "schema", "mode", "armed", "armable", "config_path", "config_exists", "replace", "server",
            "url_note", "mpd_bind", "mpd_note", "secret_store", "replaces_secret_file", "stale_secret", "connection", "error", "lines",
        ] {
            assert!(keys.contains(&k), "missing {k}");
        }
        assert_eq!(j["secret_store"]["kind"], "file");
        assert_eq!(j["connection"]["server_type"], "navidrome");
        assert_eq!(j["armable"], true);
    }

    #[test]
    fn check_without_a_config_says_so() {
        let d = tmpdir("nocfg");
        let c = check(&d.join("config.toml"), &MemKeyring::default());
        assert_eq!(c.error.as_ref().unwrap().code, ErrorCode::NoConfig);
        assert_eq!(c.exit_code(), 6);
        assert!(c.spoken().lines[0].starts_with("There is no config at"));
    }

    #[test]
    fn bind_is_validated_and_an_open_bind_is_noted() {
        assert_eq!(validate_bind(None).unwrap(), ("127.0.0.1:6600".into(), None));
        assert!(validate_bind(Some("0.0.0.0:6600")).unwrap().1.unwrap().contains("no password"));
        assert_eq!(validate_bind(Some("localhost")).unwrap_err().code, ErrorCode::InvalidInput);
    }

    /// `djc setup --config ~/notes/hypodj.toml --store file --yes` must never
    /// replace a file it did not write: the secret is named after the config, and
    /// an existing file there blocks the plan unless the replaced config named it.
    #[test]
    fn the_file_store_never_replaces_a_file_it_did_not_write() {
        let Some(srv) = FakeServer::start(Mode::Navidrome, "alice", "right") else { return };
        let d = tmpdir("notes");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("password"), "my notes").unwrap();
        let kr = MemKeyring::default();
        let r = SetupRequest { config_path: d.join("hypodj.toml"), ..req(&srv.url(), &d, StoreChoice::File) };
        let plan = prepare(&r, &kr).unwrap();
        assert!(plan.armable(), "{:?}", plan.blocker);
        assert_eq!(plan.store, StorePlan::File { path: d.join("hypodj.password"), reason: None });
        apply(&plan, &r.password, &kr).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("password")).unwrap(), "my notes", "an unrelated file is untouched");

        // A stranger at the derived name blocks the plan, in a sentence naming it.
        let r2 = SetupRequest { config_path: d.join("other.toml"), ..r.clone() };
        std::fs::write(d.join("other.password"), "not ours").unwrap();
        let p2 = prepare(&r2, &kr).unwrap();
        let b = p2.blocker.clone().unwrap();
        assert_eq!(b.code, ErrorCode::SecretStore);
        assert!(b.message.contains("other.password") && b.message.contains("did not write"), "{}", b.message);
        assert_eq!(std::fs::read_to_string(d.join("other.password")).unwrap(), "not ours");

        // Replacing the config whose own password file it is: allowed, and said.
        let rep = prepare(&SetupRequest { replace: true, ..r.clone() }, &kr).unwrap();
        assert!(rep.armable(), "{:?}", rep.blocker);
        assert!(rep.replaces_secret_file);
        assert!(rep.spoken().lines.iter().any(|l| l.contains("replacing the old config's password file")), "{:?}", rep.spoken().lines);
        assert_eq!(rep.json("plan", false)["replaces_secret_file"], true);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// `--replace` from the file store to the keyring: the old plaintext file is
    /// named in the plan and removed on apply (setup wrote it); one setup did not
    /// write is named and left alone.
    #[test]
    fn replace_names_the_stale_password_file_and_removes_only_its_own() {
        let Some(srv) = FakeServer::start(Mode::Navidrome, "alice", "right") else { return };
        let d = tmpdir("stale");
        let kr = MemKeyring::default();
        let r = req(&srv.url(), &d, StoreChoice::File);
        apply(&prepare(&r, &kr).unwrap(), &r.password, &kr).unwrap();
        let old = d.join("hypodj").join("config.password");
        assert!(old.exists());

        let to_keyring = SetupRequest { store: StoreChoice::Keyring, replace: true, ..r.clone() };
        let plan = prepare(&to_keyring, &kr).unwrap();
        assert_eq!(plan.stale_secret, Some(StaleSecret { path: old.clone(), remove: true }));
        assert!(plan.spoken().lines.iter().any(|l| l.contains("the old config's password file, which nothing will read")));
        assert_eq!(plan.json("plan", false)["stale_secret"]["remove"], true);
        let done = apply(&plan, &r.password, &kr).unwrap();
        assert!(!old.exists(), "the stale plaintext secret is gone");
        assert!(done.spoken().lines.iter().any(|l| l.starts_with("Removed ")), "{:?}", done.spoken().lines);
        assert!(done.json()["lines"].to_string().contains("Removed "));

        // A hand-written config naming a file elsewhere: named, left in place.
        let mine = d.join("mine.secret");
        std::fs::write(&mine, "right").unwrap();
        std::fs::write(&r.config_path, format!("[server]\nurl = \"{}\"\nusername = \"alice\"\npassword_file = \"{}\"\n", srv.url(), mine.display())).unwrap();
        let plan = prepare(&to_keyring, &kr).unwrap();
        assert_eq!(plan.stale_secret, Some(StaleSecret { path: mine.clone(), remove: false }));
        let done = apply(&plan, &r.password, &kr).unwrap();
        assert!(mine.exists());
        assert!(done.spoken().lines.iter().any(|l| l.starts_with("Left ")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_refused_request_has_the_same_json_fields_as_a_plan() {
        let Some(srv) = FakeServer::start(Mode::Navidrome, "alice", "right") else { return };
        let d = tmpdir("refusedjson");
        let r = req(&srv.url(), &d, StoreChoice::Auto);
        let plan = prepare(&r, &MemKeyring::default()).unwrap().json("plan", false);
        let bad = SetupRequest { url: "ftp://nope".into(), ..r.clone() };
        let e = prepare(&bad, &MemKeyring::default()).unwrap_err();
        let j = refused_json(&bad, &e);
        let keys = |v: &serde_json::Value| {
            let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
            k.sort();
            k
        };
        assert_eq!(keys(&j), keys(&plan));
        assert_eq!(keys(&j["server"]), keys(&plan["server"]));
        assert_eq!(j["mode"], "plan");
        assert_eq!(j["error"]["code"], "invalid_input");
        assert_eq!(j["lines"], serde_json::json!(e.spoken().lines));
        assert!(j["config_path"].as_str().unwrap().ends_with("hypodj/config.toml"));
        assert!(!j.to_string().contains("right"), "the password never reaches the JSON");
    }

    #[test]
    fn a_leftover_password_file_beside_a_missing_config_is_setups_own() {
        let Some(srv) = FakeServer::start(Mode::Navidrome, "alice", "right") else { return };
        let d = tmpdir("leftover");
        let r = req(&srv.url(), &d, StoreChoice::File);
        let pw = crate::paths::password_file_for(&r.config_path);
        std::fs::create_dir_all(pw.parent().unwrap()).unwrap();
        std::fs::write(&pw, "old-leftover").unwrap();
        let plan = prepare(&r, &MemKeyring::default()).unwrap();
        assert!(plan.replaces_secret_file, "a leftover at setup's own name must be replaceable");
        assert!(plan.armable(), "{:?}", plan.blocker);
        apply(&plan, &r.password, &MemKeyring::default()).unwrap();
        assert!(r.config_path.exists());
        assert_eq!(std::fs::read_to_string(&pw).unwrap(), "right");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_failed_config_write_removes_the_password_file_apply_just_wrote() {
        use std::os::unix::fs::PermissionsExt;
        let d = tmpdir("rollback");
        let cfg_dir = d.join("cfg");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let config_path = cfg_dir.join("config.toml");
        let pw_path = d.join("config.password");
        let plan = Plan {
            config_path: config_path.clone(),
            config_exists: false,
            replace: false,
            url: "https://m.example".into(),
            url_note: None,
            username: "alice".into(),
            mpd_bind: "127.0.0.1:6600".into(),
            mpd_note: None,
            store: StorePlan::File { path: pw_path.clone(), reason: None },
            replaces_secret_file: false,
            stale_secret: None,
            connection: None,
            blocker: None,
            config_text: "dummy
".into(),
        };
        std::fs::set_permissions(&cfg_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let err = apply(&plan, &Password::new("right"), &MemKeyring::default()).unwrap_err();
        let _ = std::fs::set_permissions(&cfg_dir, std::fs::Permissions::from_mode(0o700));
        assert_eq!(err.code, ErrorCode::WriteFailed);
        assert!(!pw_path.exists(), "the password file apply just wrote must be removed");
        let _ = std::fs::remove_dir_all(&d);
    }
}
