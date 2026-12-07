//! A tiny in-process Subsonic server on 127.0.0.1, for tests only (feature
//! `testing`). It checks the salted token for real, so a test that passes against
//! it has exercised the same auth math a real server does. It is NOT a stand-in for
//! the live proof against a real Navidrome.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// What the fake answers as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// OpenSubsonic Navidrome 0.53.3, API 1.16.1, two folders, API key extension.
    Navidrome,
    /// Plain Subsonic 1.15.0, no OpenSubsonic, one folder (a JSON object, not array).
    PlainSubsonic,
    /// API 1.9.0, older than token auth.
    Old,
    /// Refuses token auth (error 41), like an LDAP-backed account.
    NoToken,
    /// An ordinary web page.
    Html,
}

/// Can reqwest's blocking client be built on this machine?
pub fn http_client_available() -> bool {
    reqwest::blocking::Client::builder().build().is_ok()
}

pub struct FakeServer {
    port: u16,
    stop: Arc<AtomicBool>,
}

impl FakeServer {
    /// Start the fake, or `None` where this machine cannot build the HTTP client
    /// at all: the Nix check sandbox has no CA certificates, and reqwest's rustls
    /// builder refuses to start without them even for a plain-http URL. A test that
    /// needs the server skips there (`let Some(srv) = .. else { return }`), exactly
    /// like `handler_with_null_player`; the devshell and the live proof run it.
    pub fn start(mode: Mode, user: &str, password: &str) -> Option<Self> {
        if !http_client_available() {
            eprintln!("skipping: no CA certificates here, the HTTP client cannot start");
            return None;
        }
        Some(Self::start_unchecked(mode, user, password))
    }

    fn start_unchecked(mode: Mode, user: &str, password: &str) -> Self {
        let l = TcpListener::bind("127.0.0.1:0").expect("bind fake server");
        let port = l.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let (user, password, st) = (user.to_string(), password.to_string(), stop.clone());
        std::thread::spawn(move || {
            for s in l.incoming() {
                if st.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(s) = s {
                    let _ = serve(s, mode, &user, &password);
                }
            }
        });
        Self { port, stop }
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the accept loop so the thread ends.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

fn query(target: &str) -> Vec<(String, String)> {
    let q = target.split_once('?').map(|(_, q)| q).unwrap_or("");
    url::form_urlencoded::parse(q.as_bytes()).into_owned().collect()
}

fn serve(s: TcpStream, mode: Mode, user: &str, password: &str) -> std::io::Result<()> {
    let mut r = BufReader::new(s.try_clone()?);
    let mut line = String::new();
    r.read_line(&mut line)?;
    // Drain the headers.
    loop {
        let mut h = String::new();
        if r.read_line(&mut h)? == 0 || h == "\r\n" || h == "\n" {
            break;
        }
    }
    let target = line.split_whitespace().nth(1).unwrap_or("/").to_string();
    let path = target.split('?').next().unwrap_or("");
    let q = query(&target);
    let get = |k: &str| q.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or_default();

    let (ctype, body) = if mode == Mode::Html {
        ("text/html", "<html><body>hello</body></html>".to_string())
    } else {
        let (ver, extra) = match mode {
            Mode::Navidrome => ("1.16.1", r#","type":"navidrome","serverVersion":"0.53.3","openSubsonic":true"#),
            Mode::Old => ("1.9.0", ""),
            _ => ("1.15.0", ""),
        };
        let ok_auth = get("u") == user && get("t") == crate::probe::token(password, &get("s"));
        let fail = |code: u32, msg: &str| {
            format!(r#"{{"subsonic-response":{{"status":"failed","version":"{ver}"{extra},"error":{{"code":{code},"message":"{msg}"}}}}}}"#)
        };
        let ok = |payload: &str| format!(r#"{{"subsonic-response":{{"status":"ok","version":"{ver}"{extra}{payload}}}}}"#);
        let body = if path.ends_with("/getOpenSubsonicExtensions.view") {
            if mode == Mode::Navidrome {
                ok(r#","openSubsonicExtensions":[{"name":"apiKeyAuthentication","versions":[1]},{"name":"songLyrics","versions":[1]}]"#)
            } else {
                fail(0, "not implemented")
            }
        } else if mode == Mode::NoToken {
            fail(41, "Token authentication not supported for LDAP users")
        } else if !ok_auth {
            fail(40, "Wrong username or password")
        } else if path.ends_with("/ping.view") {
            ok("")
        } else if path.ends_with("/getMusicFolders.view") {
            if mode == Mode::Navidrome {
                ok(r#","musicFolders":{"musicFolder":[{"id":1,"name":"Music"},{"id":2,"name":"Live"}]}"#)
            } else {
                ok(r#","musicFolders":{"musicFolder":{"id":1,"name":"Music"}}"#)
            }
        } else {
            fail(70, "not found")
        };
        ("application/json", body)
    };
    let mut w = s;
    write!(
        w,
        "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    w.flush()
}
