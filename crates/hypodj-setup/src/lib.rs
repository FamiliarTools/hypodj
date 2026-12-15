//! First-run onboarding to an OpenSubsonic server: the one core every front calls.
//!
//! Ports and adapters. This crate owns the DOMAIN of setup - what a valid answer is,
//! what will be written where, whether the server answers, where the password lives,
//! and every sentence a refusal is made of. A front (djc, dj-gui, djg, djq) owns only
//! the chrome: how it asks, and how it paints the [`hypodj_style::Spoken`] it is handed.
//! So the musical outcome is the same file, the same keyring entry and the same words
//! whichever surface a person (or an agent) used.
//!
//! The flow is echo before write (setup keeps its echo and `--yes`; playback
//! requests announce instead, docs/design/announce-then-act.md section 2):
//!
//! 1. [`plan::prepare`] validates the answers, checks what is already on disk, decides
//!    the secret store, and runs the connection test. It writes NOTHING.
//! 2. The front shows [`plan::Plan::spoken`] and waits for a yes.
//! 3. [`plan::apply`] stores the password, then writes the config, and says what it did.
//!
//! [`plan::check`] re-runs the connection test against an existing config, and
//! [`secret::resolve_password`] is the one function the daemon calls at startup.

pub mod error;
pub mod egress;
pub mod firstrun;
pub mod paths;
pub mod plan;
pub mod probe;
pub mod secret;
#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub use error::{ErrorCode, SetupError};
pub use plan::{apply, check, prepare, Applied, CheckReport, Plan, SetupRequest, StoreChoice};
pub use secret::{OsKeyring, Password, SecretBackend};

/// The `schema` field of every `--json` object this crate renders. Bumped only when
/// a field changes meaning or disappears; adding a field keeps it.
pub const SCHEMA: &str = "hypodj.setup.v1";

/// The client name written into a fresh config and sent as the Subsonic `c` param
/// during the connection test, so the server's log names the same client the daemon
/// will be.
pub const CLIENT_NAME: &str = "hypodj";

/// The MPD listener a fresh config binds: the standard MPD port, which every HypoDJ
/// client looks for first.
pub const DEFAULT_MPD_BIND: &str = "127.0.0.1:6600";

/// The MPD bind a front should write so the daemon listens where that front will
/// wait. `None` means "the default" (`DEFAULT_MPD_BIND`): every front already
/// waits on the address `hypodj_client::config::resolve` gave it (flags, then
/// `HYPODJ_HOST`/`HYPODJ_PORT`, then `MPD_HOST`/`MPD_PORT`, then 127.0.0.1:6600).
/// When that address is loopback and is not the default, pass it so the written
/// config and the wait cannot disagree. A non-loopback address is left alone:
/// setup's default bind stays local, and the plan does not silently open the
/// socket on another machine.
pub fn mpd_bind_for_front(host: &str, port: u16) -> Option<String> {
    use std::net::{IpAddr, SocketAddr};
    if let Ok(ip) = host.parse::<IpAddr>() {
        let addr = SocketAddr::new(ip, port);
        let bind = addr.to_string();
        if bind == DEFAULT_MPD_BIND {
            return None;
        }
        return addr.ip().is_loopback().then_some(bind);
    }
    let bind = format!("{host}:{port}");
    if bind == DEFAULT_MPD_BIND {
        return None;
    }
    host.eq_ignore_ascii_case("localhost").then_some(bind)
}

/// Is a daemon answering at `host:port`? A short connect, nothing sent.
pub fn daemon_up(host: &str, port: u16) -> bool {
    use std::net::{TcpStream, ToSocketAddrs};
    (host, port)
        .to_socket_addrs()
        .ok()
        .and_then(|mut a| a.next())
        .is_some_and(|a| TcpStream::connect_timeout(&a, std::time::Duration::from_millis(300)).is_ok())
}

/// When a front should open on first-run setup, the config path it would write:
/// no daemon answering at `host:port` AND no config the daemon or an installed
/// service could be reading ([`firstrun::decide`]: the default path, the Nix
/// module's runtime config, `./hypodj.toml`, and the path every installed hypodj
/// unit or launchd agent names). A config that exists while the daemon is down is
/// a different problem (stopped, restarting, failing), which a setup screen must
/// not paper over; when the rule cannot tell, it is not a first run and the front
/// opens the ordinary disconnected jukebox. Every front uses this one rule.
pub fn first_run_target(host: &str, port: u16) -> Option<std::path::PathBuf> {
    if daemon_up(host, port) {
        return None;
    }
    let env = |k: &str| std::env::var(k).ok();
    firstrun::decide(&firstrun::Host {
        env: &env,
        cwd: std::env::current_dir().ok(),
        root: std::path::PathBuf::from("/"),
        macos: cfg!(target_os = "macos"),
    })
    .ok()
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mpd_bind_for_front_is_none_at_the_default_and_some_on_another_loopback() {
        assert_eq!(mpd_bind_for_front("127.0.0.1", 6600), None);
        assert_eq!(mpd_bind_for_front("127.0.0.1", 6720), Some("127.0.0.1:6720".into()));
        assert_eq!(mpd_bind_for_front("127.0.0.1", 1), Some("127.0.0.1:1".into()));
        assert_eq!(mpd_bind_for_front("::1", 6720), Some("[::1]:6720".into()));
        assert_eq!(mpd_bind_for_front("localhost", 6720), Some("localhost:6720".into()));
        assert_eq!(mpd_bind_for_front("192.168.1.5", 6600), None);
        assert_eq!(mpd_bind_for_front("example.invalid", 6720), None);
    }
}
