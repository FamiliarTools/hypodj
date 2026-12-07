//! The connection test: is there a Subsonic server at this URL, and does it let
//! this login in?
//!
//! Three requests, each bounded in time:
//!
//! 1. `ping.view` with salted-token auth (`t = md5(password + salt)`, the scheme the
//!    daemon itself signs in with, so a pass here means the daemon will pass too);
//! 2. `getOpenSubsonicExtensions.view`, only to REPORT what the server offers
//!    (including `apiKeyAuthentication`); a plain Subsonic server answering an error
//!    here is fine;
//! 3. `getMusicFolders.view`, one cheap authenticated call that proves the login can
//!    actually read the library, not only ping.
//!
//! This module speaks a handful of JSON fields by hand on purpose: the daemon's
//! `subsonic.rs` stays the only place that touches the `opensubsonic` wire types,
//! and setup must never link the daemon (libmpv).
//!
//! The request URL carries the token and salt, so no error text from the HTTP stack
//! is ever shown with its URL (`without_url`).

use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

use crate::error::{ErrorCode, SetupError};
use crate::secret::Password;

/// The Subsonic API version this client claims (`v`). 1.16.1 is what OpenSubsonic
/// servers expect; token auth exists since 1.13.0.
pub const API_VERSION: &str = "1.16.1";
/// The oldest server API that supports token authentication.
pub const MIN_SERVER_API: (u32, u32, u32) = (1, 13, 0);

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// What the server said about itself, for the plan and `--check`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectionReport {
    /// The server software (`type`, OpenSubsonic only), e.g. "navidrome".
    pub server_type: Option<String>,
    /// The server software version (`serverVersion`, OpenSubsonic only).
    pub server_version: Option<String>,
    /// The Subsonic API version the server speaks (`version`).
    pub api_version: String,
    /// Whether the server advertises OpenSubsonic.
    pub open_subsonic: bool,
    /// Whether the server advertises the `apiKeyAuthentication` extension. Reported
    /// only: hypodj signs in with the password (salted token), see Known limits.
    pub api_key_auth: bool,
    /// How many music folders this login can see.
    pub music_folders: usize,
}

impl ConnectionReport {
    /// "Navidrome 0.53.3, Subsonic API 1.16.1, OpenSubsonic" style summary.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        match (&self.server_type, &self.server_version) {
            (Some(t), Some(v)) => parts.push(format!("{} {v}", title(t))),
            (Some(t), None) => parts.push(title(t)),
            _ => {}
        }
        parts.push(format!("Subsonic API {}", self.api_version));
        if self.open_subsonic {
            parts.push("OpenSubsonic".into());
        }
        parts.join(", ")
    }
}

fn title(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// Parse "1.16.1" (or "1.16") into a comparable triple.
pub fn parse_api_version(v: &str) -> Option<(u32, u32, u32)> {
    let mut it = v.trim().split('.').map(|p| p.parse::<u32>().ok());
    let a = it.next()??;
    let b = it.next().flatten().unwrap_or(0);
    let c = it.next().flatten().unwrap_or(0);
    Some((a, b, c))
}

fn salt() -> String {
    let mut b = [0u8; 8];
    // A failed OS RNG is vanishingly rare; fall back to the clock rather than fail
    // setup, since the salt only has to differ between requests, not be secret.
    if getrandom::fill(&mut b).is_err() {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        b = (n as u64).to_le_bytes();
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// `md5(password + salt)` as lowercase hex: the Subsonic token.
pub fn token(password: &str, salt: &str) -> String {
    use md5::{Digest, Md5};
    let d = Md5::digest(format!("{password}{salt}").as_bytes());
    d.iter().map(|x| format!("{x:02x}")).collect()
}

/// Walk an error's source chain into one lowercase string (for classifying TLS).
fn chain(e: &(dyn std::error::Error + 'static)) -> String {
    let mut s = e.to_string();
    let mut cur = e.source();
    while let Some(c) = cur {
        s.push_str(": ");
        s.push_str(&c.to_string());
        cur = c.source();
    }
    s
}

fn looks_like_tls(detail: &str) -> bool {
    let d = detail.to_ascii_lowercase();
    ["certificate", "tls", "handshake", "invalidcontenttype", "corruptmessage", "unknownissuer", "ssl"]
        .iter()
        .any(|k| d.contains(k))
}

/// The HTTP client would not start: a problem on THIS machine, never a bad
/// certificate on the server, so it gets its own local code (not `Tls`).
fn client_unavailable(detail: &str) -> SetupError {
    SetupError::new(ErrorCode::LocalFailure, format!("this machine cannot start the HTTPS client for the connection test ({detail})"))
}

/// Run the connection test. `url` must already be validated (http/https, no
/// trailing slash). Blocking; call it off a UI thread.
pub fn test_connection(url: &str, username: &str, password: &Password) -> Result<ConnectionReport, SetupError> {
    let http = reqwest::blocking::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        // A redirect would carry the token to wherever it points; a Subsonic API
        // root does not redirect, so refuse rather than follow.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| client_unavailable(&chain(&e)))?;

    let call = |endpoint: &str| -> Result<(u16, String), SetupError> {
        let s = salt();
        let t = token(password.expose(), &s);
        let target = url::Url::parse_with_params(
            &format!("{url}/rest/{endpoint}"),
            &[
                ("u", username),
                ("t", t.as_str()),
                ("s", s.as_str()),
                ("v", API_VERSION),
                ("c", crate::CLIENT_NAME),
                ("f", "json"),
            ],
        )
        .map_err(|e| SetupError::new(ErrorCode::InvalidInput, format!("{url} is not a usable address ({e})")))?;
        let resp = http
            .get(target)
            .send()
            .map_err(|e| transport_error(url, e))?;
        let status = resp.status().as_u16();
        let body = resp.text().map_err(|e| transport_error(url, e))?;
        Ok((status, body))
    };

    let (status, body) = call("ping.view")?;
    let ping = subsonic_body(url, status, &body)?;
    let api_version = ping.get("version").and_then(Value::as_str).unwrap_or("").to_string();
    check_status(url, &ping, &api_version)?;
    if let Some(v) = parse_api_version(&api_version) {
        if v < MIN_SERVER_API {
            return Err(too_old(url, &api_version));
        }
    }
    let open_subsonic = ping.get("openSubsonic").and_then(Value::as_bool).unwrap_or(false);
    let server_type = ping.get("type").and_then(Value::as_str).map(str::to_string);
    let server_version = ping.get("serverVersion").and_then(Value::as_str).map(str::to_string);

    // Extensions: reported, never required.
    let api_key_auth = match call("getOpenSubsonicExtensions.view") {
        Ok((st, b)) => subsonic_body(url, st, &b)
            .ok()
            .and_then(|v| v.get("openSubsonicExtensions").cloned())
            .and_then(|v| v.as_array().cloned())
            .map(|exts| exts.iter().any(|e| e.get("name").and_then(Value::as_str) == Some("apiKeyAuthentication")))
            .unwrap_or(false),
        Err(_) => false,
    };

    let (status, body) = call("getMusicFolders.view")?;
    let folders = subsonic_body(url, status, &body)?;
    check_status(url, &folders, &api_version)?;
    let music_folders = folders
        .get("musicFolders")
        .and_then(|m| m.get("musicFolder"))
        .map(|f| match f {
            Value::Array(a) => a.len(),
            Value::Object(_) => 1,
            _ => 0,
        })
        .unwrap_or(0);

    Ok(ConnectionReport { server_type, server_version, api_version, open_subsonic, api_key_auth, music_folders })
}

fn transport_error(url: &str, e: reqwest::Error) -> SetupError {
    let e = e.without_url();
    let detail = chain(&e);
    if looks_like_tls(&detail) {
        SetupError::new(
            ErrorCode::Tls,
            format!(
                "{url} answered, but the secure connection failed ({detail}). Check the certificate is valid for this name, or use http:// for a server on your own network"
            ),
        )
    } else if e.is_timeout() {
        SetupError::new(
            ErrorCode::Unreachable,
            format!("{url} did not answer within {} seconds. Check the address and that the server is running", REQUEST_TIMEOUT.as_secs()),
        )
    } else {
        SetupError::new(
            ErrorCode::Unreachable,
            format!("could not reach {url} ({detail}). Check the address and that the server is running"),
        )
    }
}

/// The `subsonic-response` object, or a not-Subsonic refusal.
fn subsonic_body(url: &str, status: u16, body: &str) -> Result<serde_json::Map<String, Value>, SetupError> {
    let not = || {
        SetupError::new(
            ErrorCode::NotSubsonic,
            format!(
                "{url} answered (HTTP {status}), but not as a Subsonic server. Use the server's base address, the one you open in a browser, without /rest or /app"
            ),
        )
    };
    let v: Value = serde_json::from_str(body).map_err(|_| not())?;
    v.get("subsonic-response").and_then(Value::as_object).cloned().ok_or_else(not)
}

fn too_old(url: &str, v: &str) -> SetupError {
    SetupError::new(
        ErrorCode::TooOld,
        format!("{url} speaks Subsonic API {v}; hypodj needs 1.13.0 or newer, which signs in without sending the password"),
    )
}

/// Map a `status: "failed"` response to its refusal.
fn check_status(url: &str, r: &serde_json::Map<String, Value>, api_version: &str) -> Result<(), SetupError> {
    if r.get("status").and_then(Value::as_str) == Some("ok") {
        return Ok(());
    }
    let err = r.get("error");
    let code = err.and_then(|e| e.get("code")).and_then(Value::as_i64).unwrap_or(0);
    let msg = err.and_then(|e| e.get("message")).and_then(Value::as_str).unwrap_or("no message");
    Err(match code {
        40 => SetupError::new(
            ErrorCode::AuthFailed,
            format!("{url} refused the username or password. Check both and try again"),
        ),
        30 => too_old(url, if api_version.is_empty() { "older than 1.13.0" } else { api_version }),
        41..=44 => SetupError::new(
            ErrorCode::AuthUnsupported,
            format!(
                "{url} does not accept salted-token sign-in for this account (Subsonic error {code}: {msg}). hypodj signs in with a password token only; an account backed by LDAP or an API key cannot be used yet"
            ),
        ),
        _ => SetupError::new(ErrorCode::ServerError, format!("{url} answered with Subsonic error {code}: {msg}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{FakeServer, Mode};

    #[test]
    fn a_client_that_will_not_start_is_local_not_tls() {
        let e = client_unavailable("no native root certificates");
        assert_eq!(e.code, ErrorCode::LocalFailure);
        assert_eq!(e.code.exit_code(), 8);
        assert_ne!(e.code, ErrorCode::Tls);
        assert!(e.message.contains("this machine"), "{}", e.message);
    }

    #[test]
    fn token_is_md5_of_password_then_salt() {
        // The worked example from the Subsonic API documentation.
        assert_eq!(token("sesame", "c19b2d"), "26719a1196d2a940705a59634eb18eab");
    }

    #[test]
    fn api_versions_compare_numerically() {
        assert!(parse_api_version("1.9.0").unwrap() < MIN_SERVER_API);
        assert!(parse_api_version("1.16").unwrap() > MIN_SERVER_API);
        assert_eq!(parse_api_version("x"), None);
    }

    /// `None` where the HTTP client cannot start (the certless Nix sandbox).
    fn run(mode: Mode, pw: &str) -> Option<Result<ConnectionReport, SetupError>> {
        let srv = FakeServer::start(mode, "alice", "right")?;
        Some(test_connection(&srv.url(), "alice", &Password::new(pw)))
    }

    #[test]
    fn a_good_login_reports_the_server() {
        let Some(r) = run(Mode::Navidrome, "right") else { return };
        let r = r.unwrap();
        assert_eq!(r.describe(), "Navidrome 0.53.3, Subsonic API 1.16.1, OpenSubsonic");
        assert!(r.api_key_auth);
        assert_eq!(r.music_folders, 2);
    }

    #[test]
    fn each_failure_has_its_own_code() {
        if !crate::testing::http_client_available() {
            return;
        }
        let run = |m, p| run(m, p).unwrap();
        assert_eq!(run(Mode::Navidrome, "wrong").unwrap_err().code, ErrorCode::AuthFailed);
        assert_eq!(run(Mode::Html, "right").unwrap_err().code, ErrorCode::NotSubsonic);
        assert_eq!(run(Mode::Old, "right").unwrap_err().code, ErrorCode::TooOld);
        assert_eq!(run(Mode::NoToken, "right").unwrap_err().code, ErrorCode::AuthUnsupported);
        // Port 1 on loopback: nothing listens, an instant local refusal.
        let e = test_connection("http://127.0.0.1:1", "alice", &Password::new("x")).unwrap_err();
        assert_eq!(e.code, ErrorCode::Unreachable);
        assert!(e.message.starts_with("could not reach http://127.0.0.1:1"), "{}", e.message);
    }

    #[test]
    fn https_against_a_plain_http_server_is_a_tls_failure_and_never_shows_the_token() {
        let Some(srv) = FakeServer::start(Mode::Navidrome, "alice", "right") else { return };
        let url = srv.url().replace("http://", "https://");
        let e = test_connection(&url, "alice", &Password::new("right")).unwrap_err();
        assert_eq!(e.code, ErrorCode::Tls, "{}", e.message);
        assert!(!e.message.contains("t="), "{}", e.message);
        assert!(!e.message.contains("right"), "{}", e.message);
    }

    #[test]
    fn plain_subsonic_without_open_subsonic_still_passes() {
        let Some(r) = run(Mode::PlainSubsonic, "right") else { return };
        let r = r.unwrap();
        assert_eq!(r.describe(), "Subsonic API 1.15.0");
        assert!(!r.api_key_auth);
        assert_eq!(r.music_folders, 1);
    }
}
