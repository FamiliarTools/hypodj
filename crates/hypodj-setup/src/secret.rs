//! Where the password lives, and how the daemon gets it back.
//!
//! Two stores, chosen at setup and recorded in the config:
//!
//! - the OS keyring (`password_source = "keyring"`): Secret Service on Linux, the
//!   login Keychain on macOS, under service [`KEYRING_SERVICE`] and the account
//!   [`keyring_account`] derives from the username and server URL;
//! - a 0600 file next to the config (`password_file = "..."`), the fallback for a
//!   machine with no keyring (a headless box, no Secret Service on the bus).
//!
//! A plain `password = "..."` in the config keeps working unchanged and is checked
//! FIRST: the Nix module renders exactly that into a 0600 runtime file.

use std::io::Write;
use std::path::{Path, PathBuf};

/// The keyring service every hypodj password is filed under. Stable: changing it
/// would orphan every stored password.
pub const KEYRING_SERVICE: &str = "hypodj";

/// The keyring account for one server login: `<username>@<server url>`, with the
/// URL as written in the config minus any trailing slash. Stable for the same
/// reason as [`KEYRING_SERVICE`]; it names the login, so two servers (or two users
/// on one server) never overwrite each other's entry.
pub fn keyring_account(username: &str, url: &str) -> String {
    format!("{username}@{}", url.trim_end_matches('/'))
}

/// A password in memory. `Debug` never prints it, so a stray `{:?}` in a log or a
/// test failure cannot leak it.
#[derive(Clone, PartialEq, Eq)]
pub struct Password(String);

impl Password {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Debug for Password {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Password(<redacted>)")
    }
}

/// A keyring. The real one is [`OsKeyring`]; tests use [`MemKeyring`] so no test
/// ever touches the user's keyring. Errors are already the human sentence.
pub trait SecretBackend: Send + Sync {
    /// What to call this store in a sentence ("the OS keyring (Secret Service)").
    fn label(&self) -> String;
    /// Is the store reachable and usable right now? Reads (and discards) the entry
    /// for `account`; never writes.
    fn probe(&self, account: &str) -> Result<(), String>;
    fn get(&self, account: &str) -> Result<Option<Password>, String>;
    fn set(&self, account: &str, password: &Password) -> Result<(), String>;
    /// Remove the entry; an entry that is not there is not an error.
    fn delete(&self, account: &str) -> Result<(), String>;
}

/// The operating system's keyring through the `keyring` crate.
///
/// Every call runs on a fresh thread: the Linux backend drives zbus through a
/// blocking facade that builds its own runtime, which panics if called from inside
/// a tokio runtime - and the daemon resolves its password from inside one.
#[derive(Debug, Default, Clone, Copy)]
pub struct OsKeyring;

impl OsKeyring {
    fn on_thread<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
        std::thread::spawn(f).join().map_err(|_| "the keyring backend panicked".to_string())
    }

    fn entry(account: &str) -> Result<keyring::Entry, String> {
        keyring::Entry::new(KEYRING_SERVICE, account).map_err(|e| describe(&e))
    }
}

/// One sentence for a keyring error. `NoStorageAccess` is the locked or
/// unreachable case, which is what a systemd user service started before login
/// unlock usually hits.
fn describe(e: &keyring::Error) -> String {
    match e {
        keyring::Error::NoStorageAccess(inner) => {
            format!("the keyring is locked or refused access ({inner})")
        }
        keyring::Error::PlatformFailure(inner) => {
            format!("no keyring service is reachable ({inner})")
        }
        other => other.to_string(),
    }
}

impl SecretBackend for OsKeyring {
    fn label(&self) -> String {
        if cfg!(target_os = "macos") {
            "the macOS Keychain".into()
        } else {
            "the OS keyring (Secret Service)".into()
        }
    }

    fn probe(&self, account: &str) -> Result<(), String> {
        let account = account.to_string();
        Self::on_thread(move || match Self::entry(&account)?.get_password() {
            Ok(_) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(describe(&e)),
        })?
    }

    fn get(&self, account: &str) -> Result<Option<Password>, String> {
        let account = account.to_string();
        Self::on_thread(move || match Self::entry(&account)?.get_password() {
            Ok(p) => Ok(Some(Password::new(p))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(describe(&e)),
        })?
    }

    fn set(&self, account: &str, password: &Password) -> Result<(), String> {
        let account = account.to_string();
        let pw = password.clone();
        Self::on_thread(move || {
            let entry = Self::entry(&account)?;
            entry.set_password(pw.expose()).map_err(|e| describe(&e))?;
            // Read it back: a store that accepted the write but cannot return it
            // (a keyring that locks again at once) must not be reported as done.
            match entry.get_password() {
                Ok(back) if back == pw.expose() => Ok(()),
                Ok(_) => Err("the keyring returned a different password than was stored".into()),
                Err(e) => Err(format!("the keyring accepted the password but cannot read it back: {}", describe(&e))),
            }
        })?
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        let account = account.to_string();
        Self::on_thread(move || match Self::entry(&account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(describe(&e)),
        })?
    }
}

/// An in-memory keyring for tests and the parity harness. `unavailable` makes it
/// behave like a machine with no Secret Service.
#[derive(Debug, Default)]
pub struct MemKeyring {
    pub entries: std::sync::Mutex<std::collections::BTreeMap<String, String>>,
    pub unavailable: Option<String>,
}

impl MemKeyring {
    pub fn unavailable(why: &str) -> Self {
        Self { unavailable: Some(why.into()), ..Default::default() }
    }
    /// The stored value, for assertions.
    pub fn stored(&self, account: &str) -> Option<String> {
        self.entries.lock().unwrap().get(account).cloned()
    }
}

impl SecretBackend for MemKeyring {
    fn label(&self) -> String {
        "the OS keyring (Secret Service)".into()
    }
    fn probe(&self, _account: &str) -> Result<(), String> {
        match &self.unavailable {
            Some(w) => Err(w.clone()),
            None => Ok(()),
        }
    }
    fn get(&self, account: &str) -> Result<Option<Password>, String> {
        self.probe(account)?;
        Ok(self.entries.lock().unwrap().get(account).cloned().map(Password::new))
    }
    fn set(&self, account: &str, password: &Password) -> Result<(), String> {
        self.probe(account)?;
        self.entries.lock().unwrap().insert(account.into(), password.expose().into());
        Ok(())
    }
    fn delete(&self, account: &str) -> Result<(), String> {
        self.probe(account)?;
        self.entries.lock().unwrap().remove(account);
        Ok(())
    }
}

/// Create `dir` (and parents) with mode 0700 when it does not exist yet. An
/// existing directory is left as it is: it may be shared, and the files written
/// into it carry their own 0600.
pub fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(dir)
}

/// Write `bytes` to `path` with mode 0600, atomically: a temp file in the same
/// directory, created 0600 from the start (never widened then narrowed), synced,
/// then renamed over the target. A crash leaves either the old file or the new one.
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    ensure_private_dir(dir)?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("hypodj");
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let res = (|| {
        let mut f = opts.open(&tmp)?;
        // `mode` is masked by umask only towards fewer bits, but an existing temp
        // from a crashed run keeps its old mode: set it explicitly.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// Read a password file: the whole file minus ONE trailing line ending, so a file
/// written by `echo` and one written by setup (no newline) mean the same password.
pub fn read_password_file(path: &Path) -> std::io::Result<Password> {
    let raw = std::fs::read_to_string(path)?;
    let s = raw.strip_suffix('\n').map(|s| s.strip_suffix('\r').unwrap_or(s)).unwrap_or(&raw);
    Ok(Password::new(s))
}

/// The password-bearing part of a `[server]` block, as the daemon parsed it.
#[derive(Debug, Clone, Copy)]
pub struct SecretRef<'a> {
    pub url: &'a str,
    pub username: &'a str,
    /// A plain `password` in the config (the compatible path).
    pub password: Option<&'a str>,
    pub password_file: Option<&'a Path>,
    pub password_source: Option<&'a str>,
    /// The directory a relative `password_file` is resolved against: the config's.
    pub config_dir: &'a Path,
}

/// Resolve the password the daemon signs in with. Order, first present wins:
///
/// 1. `password` (plain, unchanged behaviour for every existing config);
/// 2. `password_file` (relative paths are relative to the config's directory);
/// 3. `password_source = "keyring"`.
///
/// Every failure is one sentence that says what to do next.
pub fn resolve_password(r: &SecretRef<'_>, keyring: &dyn SecretBackend) -> Result<Password, String> {
    if let Some(p) = r.password.filter(|p| !p.is_empty()) {
        return Ok(Password::new(p));
    }
    if let Some(f) = r.password_file {
        let path: PathBuf = if f.is_absolute() { f.to_path_buf() } else { r.config_dir.join(f) };
        return match read_password_file(&path) {
            Ok(p) if p.is_empty() => Err(format!(
                "the password file {} is empty; rerun `djc setup --replace` or write the password into it",
                path.display()
            )),
            Ok(p) => Ok(p),
            Err(e) => Err(format!(
                "cannot read the password file {} ({e}); rerun `djc setup --replace` or fix the path in password_file",
                path.display()
            )),
        };
    }
    match r.password_source {
        Some("keyring") => {
            let account = keyring_account(r.username, r.url);
            match keyring.get(&account) {
                Ok(Some(p)) => Ok(p),
                Ok(None) => Err(format!(
                    "{} has no hypodj password for {account} (service \"{KEYRING_SERVICE}\"); rerun `djc setup --replace` to store it",
                    keyring.label()
                )),
                Err(why) => Err(format!(
                    "cannot read the hypodj password from {}: {why}. Under a service started at boot this usually means the keyring is not unlocked yet: unlock it and restart hypodj, or rerun `djc setup --replace --store file` to keep the password in a 0600 file",
                    keyring.label()
                )),
            }
        }
        Some(other) => Err(format!(
            "password_source = \"{other}\" is not a store hypodj knows; the only value is \"keyring\""
        )),
        None => Err(
            "the [server] block has no password: set password_source = \"keyring\", password_file, or password (run `djc setup` to write one)"
                .into(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hypodj-setup-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn r<'a>(dir: &'a Path) -> SecretRef<'a> {
        SecretRef {
            url: "https://m.example/",
            username: "alice",
            password: None,
            password_file: None,
            password_source: None,
            config_dir: dir,
        }
    }

    #[test]
    fn account_names_the_login_and_ignores_a_trailing_slash() {
        assert_eq!(keyring_account("alice", "https://m.example/"), "alice@https://m.example");
        assert_eq!(keyring_account("alice", "https://m.example"), "alice@https://m.example");
    }

    #[test]
    fn debug_never_prints_the_password() {
        assert_eq!(format!("{:?}", Password::new("hunter2")), "Password(<redacted>)");
    }

    #[test]
    fn resolution_order_is_plain_then_file_then_keyring() {
        let d = tmpdir("order");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("pw"), "from-file\n").unwrap();
        let kr = MemKeyring::default();
        kr.set("alice@https://m.example", &Password::new("from-keyring")).unwrap();

        let all = SecretRef {
            password: Some("plain"),
            password_file: Some(Path::new("pw")),
            password_source: Some("keyring"),
            ..r(&d)
        };
        assert_eq!(resolve_password(&all, &kr).unwrap().expose(), "plain");
        let file_and_kr = SecretRef { password: None, ..all };
        assert_eq!(resolve_password(&file_and_kr, &kr).unwrap().expose(), "from-file");
        let kr_only = SecretRef { password_file: None, ..file_and_kr };
        assert_eq!(resolve_password(&kr_only, &kr).unwrap().expose(), "from-keyring");
        // An EMPTY plain password is absent, not a password (the Nix module never
        // renders one, and an empty string signs in as nobody).
        let empty_plain = SecretRef { password: Some(""), ..kr_only };
        assert_eq!(resolve_password(&empty_plain, &kr).unwrap().expose(), "from-keyring");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn plain_password_needs_no_keyring_at_all() {
        let d = tmpdir("plain");
        let kr = MemKeyring::unavailable("no bus");
        let plain = SecretRef { password: Some("s3cr3t"), ..r(&d) };
        assert_eq!(resolve_password(&plain, &kr).unwrap().expose(), "s3cr3t");
    }

    #[test]
    fn refusals_say_what_is_wrong_and_what_to_do() {
        let d = tmpdir("refuse");
        let kr = MemKeyring::default();
        let none = r(&d);
        assert!(resolve_password(&none, &kr).unwrap_err().contains("has no password"));

        let missing = SecretRef { password_source: Some("keyring"), ..r(&d) };
        let e = resolve_password(&missing, &kr).unwrap_err();
        assert!(e.contains("has no hypodj password for alice@https://m.example"), "{e}");
        assert!(e.contains("djc setup --replace"), "{e}");

        let locked = MemKeyring::unavailable("the keyring is locked or refused access (x)");
        let e = resolve_password(&missing, &locked).unwrap_err();
        assert!(e.contains("locked"), "{e}");
        assert!(e.contains("--store file"), "{e}");

        let bad = SecretRef { password_source: Some("vault"), ..r(&d) };
        assert!(resolve_password(&bad, &kr).unwrap_err().contains("\"vault\""));

        let nofile = SecretRef { password_file: Some(Path::new("/nonexistent/pw")), ..r(&d) };
        assert!(resolve_password(&nofile, &kr).unwrap_err().contains("cannot read the password file /nonexistent/pw"));
    }

    #[test]
    fn password_file_strips_one_line_ending_only() {
        let d = tmpdir("strip");
        std::fs::create_dir_all(&d).unwrap();
        for (raw, want) in [("a\n", "a"), ("a\r\n", "a"), ("a", "a"), ("a \n\n", "a \n"), (" a", " a")] {
            std::fs::write(d.join("pw"), raw).unwrap();
            assert_eq!(read_password_file(&d.join("pw")).unwrap().expose(), want, "{raw:?}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn private_writes_are_0600_in_a_0700_directory() {
        use std::os::unix::fs::PermissionsExt;
        let d = tmpdir("perm");
        let f = d.join("sub").join("password");
        write_private(&f, b"x").unwrap();
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(f.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        // Overwriting an existing, looser file still lands 0600.
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_private(&f, b"y").unwrap();
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read(&f).unwrap(), b"y");
        // No temp file is left behind.
        assert_eq!(std::fs::read_dir(f.parent().unwrap()).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The REAL OS keyring, round-tripped. Ignored by default and refuses to run
/// outside `scripts/private-keyring` (which sets HYPODJ_PRIVATE_KEYRING=1 inside a
/// throwaway D-Bus session with a throwaway gnome-keyring), so it can never touch
/// the user's keyring:
///
/// `scripts/private-keyring <test-binary> --ignored os_keyring`
#[cfg(test)]
mod os_keyring_tests {
    use super::*;

    fn private() -> bool {
        std::env::var("HYPODJ_PRIVATE_KEYRING").as_deref() == Ok("1")
    }

    #[test]
    #[ignore = "needs scripts/private-keyring"]
    fn os_keyring_round_trip_in_a_private_session() {
        assert!(private(), "refusing: run under scripts/private-keyring only");
        let account = "alice@http://127.0.0.1:9";
        if std::env::var("HYPODJ_KEYRING").as_deref() == Ok("none") {
            // No Secret Service on the private bus: the probe says so, in words.
            let why = OsKeyring.probe(account).unwrap_err();
            assert!(!why.is_empty());
            eprintln!("no-keyring probe said: {why}");
            return;
        }
        OsKeyring.probe(account).unwrap();
        assert_eq!(OsKeyring.get(account).unwrap(), None);
        OsKeyring.set(account, &Password::new("throwaway-value")).unwrap();
        assert_eq!(OsKeyring.get(account).unwrap().unwrap().expose(), "throwaway-value");
        // And the daemon's resolution reads the same entry back.
        let dir = std::env::temp_dir();
        let r = SecretRef {
            url: "http://127.0.0.1:9/",
            username: "alice",
            password: None,
            password_file: None,
            password_source: Some("keyring"),
            config_dir: &dir,
        };
        assert_eq!(resolve_password(&r, &OsKeyring).unwrap().expose(), "throwaway-value");
    }

    /// Also from inside a tokio runtime, as the daemon calls it.
    #[test]
    #[ignore = "needs scripts/private-keyring"]
    fn os_keyring_works_from_inside_a_tokio_runtime() {
        assert!(private(), "refusing: run under scripts/private-keyring only");
        if std::env::var("HYPODJ_KEYRING").as_deref() == Ok("none") {
            return;
        }
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        rt.block_on(async {
            OsKeyring.set("bob@http://127.0.0.1:9", &Password::new("v2")).unwrap();
            assert_eq!(OsKeyring.get("bob@http://127.0.0.1:9").unwrap().unwrap().expose(), "v2");
        });
    }
}
