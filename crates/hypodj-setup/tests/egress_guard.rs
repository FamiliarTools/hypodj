//! THE EGRESS GUARD: a new outbound path cannot land without being catalogued.
//!
//! What this test ENFORCES, over the CODE (comments and string contents are masked
//! out) of every `.rs` file under `crates/*/src`, `crates/*/tests`, `crates/*/benches`
//! and `crates/*/examples`, and every `crates/*/build.rs`, and over every
//! `Cargo.toml` and `Cargo.lock`.
//! Names are resolved WITHIN ONE FILE through its `use` statements (plain,
//! renamed, grouped, glob `::*`, and a crate rename `use reqwest as rq;`) and its
//! `type Name = path;` aliases (chains included):
//!
//! - every process spawn, `Command::new(..)` from `std::process` or `tokio::process`
//!   in any spelling (`Command::new`, `process::Command::new`,
//!   `std::process::Command::new`, a renamed import such as `use std::process::Command
//!   as Proc;` then `Proc::new`, inside a grouped `use`, `type Proc =
//!   std::process::Command;`): one whose program is NOT a
//!   string literal (held in a variable, read from config or the environment, the
//!   trash door's `argv[0]`), one that runs a shell (`sh -c`), and one that names a
//!   networked tool (`claude`, `songrec`, `ssh`, `curl`, `xdg-open`, ...) must be in
//!   [`ALLOWED`] with its file, its exact count, a catalogue id or `local` / `test`,
//!   and a one-line reason. A literal program not on [`LOCAL_TOOLS`] counts as
//!   unknown and must be listed too;
//! - every reqwest client construction (`Client::new`, `Client::builder`,
//!   `Client::default`, `ClientBuilder::new`, `reqwest::get`) whether written as a
//!   full path or through an import (`use reqwest::Client;`, `use
//!   reqwest::blocking::Client;`, `use reqwest::{self, Client as Http};`, `use reqwest
//!   as rq;`, `use reqwest::blocking;` then `blocking::Client::new`, `use
//!   reqwest::*;` or `use reqwest::blocking::*;` then `Client::builder`) or a `type`
//!   alias (`type Http = reqwest::Client;` then `Http::new`);
//! - every code reference to another HTTP, socket or RPC client crate
//!   ([`NET_CRATES`]: `ureq::`, `hyper::`, `tonic::`, ...);
//! - every socket site: `TcpStream::connect` (and `connect_timeout`),
//!   `TcpListener::bind`, `UdpSocket`, `TcpSocket::`, `socket2::`, anything from
//!   `tokio::net::`, also through renamed imports, every DNS lookup
//!   (`lookup_host`, `to_socket_addrs`), and raw `libc` sockets and exec;
//! - every crate whose `Cargo.toml` names a [`NET_CRATES`] dependency (any section,
//!   renamed with `package = ...` or not) is in [`DEP_ALLOWED`], and the set of
//!   workspace crates that reach one through `Cargo.lock` (directly or through
//!   another dependency) is exactly [`REACHES_NET`];
//! - a file listed for a third-party catalogue path calls that path's gate, and
//!   every third-party path's gate is called somewhere.
//!
//! So adding a client, a spawn, a socket, a dependency, or one more of any of them in
//! a listed file fails here until docs/design/egress.md, the catalogue and the gate
//! agree.
//!
//! What it CANNOT see (the network-namespace proof `scripts/egress-live-proof` is
//! the second line of defence for these): whether a listed bind or connect really
//! stays on loopback (that is the reason text, checked by review), a name that
//! comes from ANOTHER file (a `pub use` re-export or a `type` alias defined in
//! another module, used as `crate::net::Http::new()`, or `Self::new()` inside an
//! impl on such a type), a crate renamed in `Cargo.toml` (`http = { package =
//! "reqwest" }` then `http::Client::new()`: the dependency check sees the edge, the
//! code scan does not see the call), a macro that expands to a spawn or a client,
//! `Command::new` passed as a function rather than called, a URL
//! handed to mpv or ffmpeg, by a person or by the code,
//! what a spawned tool itself does once started, code loaded at run time (a
//! dynamic library, an mpv script, a model), and what a dependency does inside
//! itself beyond the crates named in [`NET_CRATES`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// The lists

/// Crates that open network connections on their own. A direct dependency on one
/// must be in [`DEP_ALLOWED`]; reaching one through `Cargo.lock` must be in
/// [`REACHES_NET`]; a code reference to one (`name::`) must be in [`ALLOWED`].
/// HTTP, RPC, mail and ssh clients, and the server, database, message-queue and
/// FTP crates that open sockets themselves.
/// `opensubsonic` is an OpenSubsonic HTTP client. D-Bus (`zbus`) is local IPC and is
/// not listed: it is the session bus, never a host.
const NET_CRATES: &[&str] = &[
    "reqwest",
    "ureq",
    "hyper",
    "hyper-util",
    "isahc",
    "surf",
    "attohttpc",
    "curl",
    "curl-sys",
    "minreq",
    "http-req",
    "awc",
    "tungstenite",
    "tokio-tungstenite",
    "async-tungstenite",
    "websocket",
    "h2",
    "h3",
    "quinn",
    "tonic",
    "socket2",
    "hickory-resolver",
    "trust-dns-resolver",
    "libp2p",
    "lettre",
    "ssh2",
    "russh",
    "hf-hub",
    "opensubsonic",
    // Servers, databases, message queues and FTP: they open sockets themselves.
    "tiny_http",
    "rouille",
    "axum",
    "warp",
    "actix-web",
    "redis",
    "postgres",
    "tokio-postgres",
    "mysql",
    "rumqttc",
    "async-nats",
    "suppaftp",
];

/// Literal programs that work on this machine only. A literal spawn of anything
/// else (a networked tool, a shell, an unknown name) must be in [`ALLOWED`].
const LOCAL_TOOLS: &[&str] = &[
    "ffmpeg",
    "ffprobe",
    "pw-record",
    "kill",
    "false",
    "gnome-terminal",
    "kgx",
    "xdg-terminal-exec",
    "systemctl",
    "launchctl",
    "/nonexistent/hypodj-worker",
];

/// Fixed patterns, matched in code at an identifier boundary.
const RAW: &[&str] = &[
    "lookup_host",
    "to_socket_addrs",
    "TcpSocket::",
    "libc::socket",
    "libc::connect",
    "libc::exec",
    "libc::posix_spawn",
    "libc::system",
    "unistd::exec",
];

struct Allowed {
    file: &'static str,
    /// What [`sites`] reports: `spawn computed`, `spawn "<name>"`, `reqwest
    /// Client::builder`, `TcpStream::connect`, `uses hyper`, ...
    key: &'static str,
    count: usize,
    /// A catalogue id, or `local` (this machine: loopback, a local tool), or `test`.
    path: &'static str,
    /// Gate calls the file must contain (for third-party paths).
    gates: &'static [&'static str],
    /// One line: why this is the class it says.
    why: &'static str,
}

const fn a(
    file: &'static str,
    key: &'static str,
    count: usize,
    path: &'static str,
    gates: &'static [&'static str],
    why: &'static str,
) -> Allowed {
    Allowed { file, key, count, path, gates, why }
}

const ALLOWED: &[Allowed] = &[
    // ---- Third-party, gated.
    a("crates/hypodj-core/src/listenbrainz.rs", "reqwest Client::builder", 1, "listenbrainz", &["egress::LISTENBRAINZ"],
        "the similar-picks client for labs.api.listenbrainz.org"),
    a("crates/hypodj-core/src/recognize.rs", "spawn \"songrec\"", 1, "identify", &["egress::IDENTIFY"],
        "songrec sends the fingerprint to Shazam"),
    a("crates/hypodj-nl/src/cc.rs", "spawn \"claude\"", 2, "claude", &["egress::CLAUDE"],
        "the plan call and the local --version presence probe"),
    a("crates/hypodj-core/src/handler.rs", "reqwest Client::builder", 4, "stations",
        &["egress::STATIONS", "egress::STATION_IDENTITY", "egress::IDENTIFY", "egress::LISTENBRAINZ"],
        "remote covers, station identity, discovery and the stream probes, each behind its gate"),
    a("crates/hypodj-core/src/handler.rs", "reqwest Client::new", 4, "station-identity",
        &["egress::STATIONS", "egress::STATION_IDENTITY"],
        "three are the builders' fallbacks, one is a test's independent client"),
    // ---- Your server.
    a("crates/hypodj-core/src/subsonic.rs", "reqwest Client::builder", 1, "server", &[], "the OpenSubsonic client"),
    a("crates/hypodj-core/src/subsonic.rs", "uses opensubsonic", 19, "server", &[], "the wire types of your server, the one file that touches them"),
    a("crates/hypodj-core/src/fuzzy.rs", "uses opensubsonic", 1, "server", &[], "names an album-list order for a call through subsonic.rs"),
    a("crates/hypodj-core/src/handler.rs", "uses opensubsonic", 1, "server", &[], "imports the album-list order for calls through subsonic.rs"),
    a("crates/hypodj-daemon/src/bin/probe.rs", "uses opensubsonic", 1, "server", &[], "the probe bin against your server"),
    a("crates/hypodj-daemon/src/bin/play_probe.rs", "uses opensubsonic", 1, "server", &[], "the play probe bin against your server"),
    a("crates/hypodj-core/src/store.rs", "reqwest Client::builder", 1, "server", &[], "offline store downloads from your server"),
    a("crates/hypodj-core/src/store.rs", "reqwest Client::new", 1, "server", &[], "the builder's fallback"),
    a("crates/hypodj-setup/src/probe.rs", "reqwest Client::builder", 1, "server", &[], "djc setup's connection test against the server you typed"),
    a("crates/hypodj-core/src/trash.rs", "spawn computed", 1, "trash-door",
        &[], "ssh (or [acquire.door] program) to the host in [acquire.door] ssh, only on remove or restore"),
    // ---- User-directed.
    a("crates/hypodj-core/src/station_resolve.rs", "reqwest Client::builder", 1, "pasted-url", &[], "follows the URL you pasted"),
    a("crates/hypodj-core/src/station_resolve.rs", "lookup_host", 1, "pasted-url", &[],
        "resolves the host you pasted to refuse private addresses before connecting"),
    a("crates/hypodj-core/src/station_resolve.rs", "tokio::net", 1, "pasted-url", &[], "the same lookup, written as tokio::net::lookup_host"),
    a("crates/hypodj-daemon/src/bin/mir.rs", "reqwest Client::builder", 1, "mir-pull", &[], "hypodj-mir --from <url>, run by hand"),
    a("crates/hypodj-app/src/support.rs", "spawn \"xdg-open\"", 1, "links", &[], "hands a link you chose to your browser"),
    a("crates/hypodj-cli/src/support.rs", "spawn \"xdg-open\"", 1, "links", &[], "hands a link you chose to your browser"),
    // ---- Local: loopback sockets.
    a("crates/hypodj-client/src/mpd.rs", "TcpStream::connect", 1, "local", &[], "the MPD socket (default 127.0.0.1:6600)"),
    a("crates/hypodj-client/src/mpd.rs", "TcpListener::bind", 1, "test", &[], "a loopback fake MPD server"),
    a("crates/hypodj-client/src/mpd.rs", "to_socket_addrs", 1, "local", &[], "resolves the configured MPD host"),
    a("crates/hypodj-client/src/viz.rs", "TcpStream::connect", 1, "local", &[], "the daemon's visualiser side channel"),
    a("crates/hypodj-client/src/viz.rs", "TcpListener::bind", 1, "test", &[], "a loopback fake side channel"),
    a("crates/hypodj-client/src/viz.rs", "to_socket_addrs", 1, "local", &[], "resolves the configured MPD host for the side channel"),
    a("crates/hypodj-client/src/art.rs", "TcpStream::connect", 1, "local", &[], "the daemon's cover side channel"),
    a("crates/hypodj-cli/src/service.rs", "TcpStream::connect", 1, "local", &[], "is the daemon up on its MPD port"),
    a("crates/hypodj-cli/src/service.rs", "to_socket_addrs", 1, "local", &[], "resolves the configured MPD host for the up check"),
    a("crates/hypodj-cli/src/stations.rs", "TcpListener::bind", 1, "test", &[], "a loopback fake daemon"),
    a("crates/hypodj-setup/src/lib.rs", "TcpStream::connect", 1, "local", &[], "is the daemon up on its MPD port"),
    a("crates/hypodj-setup/src/lib.rs", "to_socket_addrs", 1, "local", &[], "resolves the configured MPD host for the up check"),
    a("crates/hypodj-core/src/mpd.rs", "TcpListener::bind", 1, "local", &[], "the MPD listener, bound where the config says (default loopback)"),
    a("crates/hypodj-core/src/mpd.rs", "tokio::net", 2, "local", &[], "the MPD listener's socket types"),
    a("crates/hypodj-core/src/viz.rs", "TcpListener::bind", 2, "local", &[], "the visualiser and cover side channels, next to the MPD listener"),
    a("crates/hypodj-core/src/viz.rs", "tokio::net", 7, "local", &[], "the side channels' listener type; six are tests connecting to it on loopback"),
    a("crates/hypodj-core/src/viz.rs", "TcpStream::connect", 5, "test", &[], "tests connect to the loopback listener"),
    a("crates/hypodj-core/src/handler.rs", "TcpListener::bind", 5, "test", &[], "loopback fakes of remote servers"),
    a("crates/hypodj-core/src/handler.rs", "tokio::net", 1, "test", &[], "a loopback fake's listener"),
    a("crates/hypodj-core/src/executor.rs", "TcpListener::bind", 1, "test", &[], "a loopback fake"),
    a("crates/hypodj-core/src/tts.rs", "tokio::net", 3, "local", &[], "the voice line's gpud client: a Unix socket on this machine (and a fake gpud's listener in its tests)"),
    a("crates/hypodj-core/src/player.rs", "TcpListener::bind", 4, "test", &[], "loopback stream fakes, one over TLS, one that stalls"),
    a("crates/hypodj-core/src/store.rs", "TcpListener::bind", 1, "test", &[], "a loopback fake server"),
    a("crates/hypodj-core/src/store.rs", "tokio::net", 1, "test", &[], "the same loopback fake"),
    a("crates/hypodj-core/src/subsonic.rs", "TcpListener::bind", 1, "test", &[], "a loopback fake server"),
    a("crates/hypodj-core/src/subsonic.rs", "tokio::net", 1, "test", &[], "the same loopback fake"),
    a("crates/hypodj-core/src/transition_witness.rs", "TcpListener::bind", 1, "test", &[], "a loopback fake stream"),
    a("crates/hypodj-daemon/src/bin/mir.rs", "TcpListener::bind", 1, "test", &[], "a loopback fake listing host"),
    a("crates/hypodj-app/src/worker.rs", "TcpListener::bind", 1, "test", &[], "a loopback fake daemon"),
    a("crates/hypodj-tui/src/main.rs", "TcpListener::bind", 2, "test", &[], "loopback fake daemons"),
    a("crates/hypodj-tui/src/worker.rs", "TcpListener::bind", 1, "test", &[], "a loopback fake daemon"),
    a("crates/hypodj-setup/src/testing.rs", "TcpListener::bind", 1, "test", &[], "the loopback test Navidrome helpers"),
    a("crates/hypodj-setup/src/testing.rs", "TcpStream::connect", 1, "test", &[], "waits for the loopback test server"),
    a("crates/hypodj-setup/src/testing.rs", "reqwest Client::builder", 1, "test", &[], "talks to the loopback test server"),
    a("crates/hypodj-core/src/station_identity.rs", "reqwest Client::builder", 1, "station-identity",
        &["egress::STATION_IDENTITY"],
        "an #[ignore] live test of the NTS mixtapes catalogue; it passes the station-identity gate \
         (from an explicit HYPODJ_EGRESS_DIR, never the person's own file) and skips when it is off"),
    // ---- Local: spawns whose program is computed, or a shell.
    a("crates/hypodj-core/src/mpris.rs", "spawn computed", 1, "local", &[],
        "the [mpris] raise_command you wrote, run with no argument from HypoDJ"),
    a("crates/hypodj-core/src/player.rs", "spawn computed", 3, "test", &[], "a live test resolves and runs the local ffmpeg and ffprobe"),
    a("crates/hypodj-core/src/recognize.rs", "spawn computed", 1, "test", &[], "is a local ffmpeg/ffprobe present"),
    a("crates/hypodj-core/src/handler.rs", "spawn computed", 1, "test", &[], "is a local ffmpeg/ffprobe present"),
    a("crates/hypodj-cli/src/service.rs", "spawn computed", 1, "local", &[], "systemctl or launchctl (a path the tests substitute)"),
    a("crates/hypodj-cli/src/bin/dj.rs", "spawn computed", 1, "local", &[], "execs dj-gui next to dj"),
    a("crates/hypodj-search/src/main.rs", "spawn computed", 1, "local", &[], "the terminal named by HYPODJ_TERMINAL, to open dj-gui"),
    a("crates/hypodj-sense/src/video.rs", "spawn computed", 1, "local", &[], "ffmpeg (DJ_SENSE_FFMPEG) on a local video file"),
    a("crates/hypodj-daemon/src/bin/mir.rs", "spawn computed", 2, "local", &[], "the feature extractor and its python on a local audio file"),
    a("crates/hypodj-daemon/src/bin/mir/guard.rs", "spawn computed", 3, "test", &[], "re-runs the test binary as a worker"),
    a("crates/hypodj-daemon/src/bin/mir/guard.rs", "spawn \"sh\"", 2, "test", &[], "signal and orphan tests"),
    // git and cargo can reach the network (clone, fetch, downloading crates), so
    // they are not local by name: each call site is listed on its own.
    a("crates/hypodj-build-info/src/lib.rs", "spawn \"git\"", 1, "local", &[],
        "git describe on the local checkout for the build info"),
    a("crates/hypodj-nl/src/lib.rs", "spawn \"cargo\"", 1, "test", &[],
        "cargo tree --offline --locked over the local workspace in a test: never fetches the index"),
    // ---- Integration tests (crates/*/tests).
    a("crates/hypodj-cli/tests/broken_pipe.rs", "spawn computed", 1, "test", &[], "runs the built djc and dj binaries into a closed pipe"),
    a("crates/hypodj-mcp/tests/stdio.rs", "spawn computed", 1, "test", &[], "runs the built dj-mcp binary against a loopback fake daemon"),
    a("crates/hypodj-mcp/tests/stdio.rs", "TcpListener::bind", 3, "test", &[], "loopback fake daemons on 127.0.0.1"),
    a("crates/hypodj-sense/tests/synthetic.rs", "spawn computed", 2, "test", &[], "ffmpeg (DJ_SENSE_FFMPEG) writes and probes a local synthetic video"),
    a("crates/hypodj-cli/src/support.rs", "spawn \"sh\"", 1, "local", &[], "opens the feedback draft in your $EDITOR"),
    a("crates/hypodj-tui/src/main.rs", "spawn \"sh\"", 1, "local", &[], "opens the feedback draft in your $EDITOR"),
    a("crates/hypodj-tui/src/pump.rs", "spawn \"sh\"", 2, "local", &[], "the exec step of a pump script you wrote"),
];

/// Direct dependencies on a [`NET_CRATES`] crate: (manifest, dependency, why).
const DEP_ALLOWED: &[(&str, &str, &str)] = &[
    ("crates/hypodj-core/Cargo.toml", "reqwest", "your server, the offline store, and the gated third-party paths"),
    ("crates/hypodj-core/Cargo.toml", "opensubsonic", "the wire types of your server"),
    ("crates/hypodj-daemon/Cargo.toml", "reqwest", "hypodj-mir --from, a user-directed pull"),
    ("crates/hypodj-daemon/Cargo.toml", "opensubsonic", "the probe bins against your server"),
    ("crates/hypodj-setup/Cargo.toml", "reqwest", "djc setup's connection test against your server"),
    ("Cargo.toml", "opensubsonic", "the workspace pin of the server client"),
];

/// Workspace crates that reach a [`NET_CRATES`] crate through `Cargo.lock` (their
/// own dependency or one of their dependencies'), and why.
const REACHES_NET: &[(&str, &str)] = &[
    ("hypodj-core", "depends on reqwest and opensubsonic itself"),
    ("hypodj-daemon", "depends on reqwest and opensubsonic, and on hypodj-core"),
    ("hypodj-setup", "depends on reqwest (djc setup's connection test)"),
    ("hypodj-cli", "through hypodj-setup and hypodj-core"),
    ("hypodj-app", "through hypodj-setup"),
    ("dj-gui", "through hypodj-setup, hypodj-cli and hypodj-core"),
    ("hypodj-gtk", "through hypodj-app and hypodj-setup"),
    ("hypodj-qt", "through hypodj-app and hypodj-setup"),
    ("hypodj-nl", "through hypodj-core"),
    ("hypodj-search", "tokio's own socket2 (the search provider runs on tokio); it talks only to the session bus and the daemon on loopback"),
];

// ---------------------------------------------------------------------------
// The scanner (pure: text in, sites out)

/// One byte per byte of `text`: true where it is code, false inside a comment or a
/// string, char or byte literal (whose delimiters count as code, so a literal's
/// opening quote can be found at a code position).
fn code_mask(text: &str) -> Vec<bool> {
    let b = text.as_bytes();
    let mut m = vec![true; b.len()];
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                m[i] = false;
                i += 1;
            }
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            let mut depth = 0usize;
            loop {
                if i >= b.len() {
                    break;
                }
                if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    m[i] = false;
                    m[i + 1] = false;
                    i += 2;
                } else if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    m[i] = false;
                    m[i + 1] = false;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    m[i] = false;
                    i += 1;
                }
            }
        } else if c == b'r' && !prev_ident(b, i) && matches!(b.get(i + 1), Some(b'"') | Some(b'#')) {
            // A raw string r"..." or r#"..."#.
            let mut j = i + 1;
            let mut hashes = 0;
            while b.get(j) == Some(&b'#') {
                hashes += 1;
                j += 1;
            }
            if b.get(j) != Some(&b'"') {
                i += 1;
                continue;
            }
            j += 1;
            let start = j;
            loop {
                if j >= b.len() {
                    break;
                }
                if b[j] == b'"' && (0..hashes).all(|k| b.get(j + 1 + k) == Some(&b'#')) {
                    break;
                }
                j += 1;
            }
            for x in m.iter_mut().take(j.min(b.len())).skip(start) {
                *x = false;
            }
            i = j + 1 + hashes;
        } else if c == b'"' {
            let mut j = i + 1;
            while j < b.len() && b[j] != b'"' {
                if b[j] == b'\\' {
                    m[j] = false;
                    j += 1;
                }
                if j < b.len() {
                    m[j] = false;
                }
                j += 1;
            }
            i = j + 1;
        } else if c == b'\'' {
            // A char literal ('x', '\n', '"'); a lifetime ('a) is code.
            if b.get(i + 1) == Some(&b'\\') {
                let mut j = i + 2;
                while j < b.len() && b[j] != b'\'' {
                    m[j] = false;
                    j += 1;
                }
                m[i + 1] = false;
                i = j + 1;
            } else if let Some(ch) = text[i + 1..].chars().next() {
                let after = i + 1 + ch.len_utf8();
                if b.get(after) == Some(&b'\'') {
                    for x in m.iter_mut().take(after).skip(i + 1) {
                        *x = false;
                    }
                    i = after + 1;
                } else {
                    i += 1;
                }
            } else {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    m
}

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

fn prev_ident(b: &[u8], i: usize) -> bool {
    i > 0 && is_ident(b[i - 1])
}

/// The code with every comment and literal content blanked to spaces (same byte
/// offsets as `text`).
fn code_only(text: &str) -> String {
    let m = code_mask(text);
    text.bytes().zip(m).map(|(c, k)| if k || c == b'\n' { c as char } else { ' ' }).collect()
}

/// The byte spans of every `use ...;` statement in `code`.
fn use_spans(code: &str) -> Vec<(usize, usize)> {
    let b = code.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(off) = code[i..].find("use ") {
        let at = i + off;
        i = at + 4;
        if prev_ident(b, at) {
            continue;
        }
        let Some(end) = code[at..].find(';') else { break };
        out.push((at, at + end));
        i = at + end;
    }
    out
}

/// Every `use` in `code`, expanded to (full path, local name). `use a::{b, c::D as
/// E}` yields `a::b` / `b` and `a::c::D` / `E`; `self` names the prefix.
fn uses(code: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (s, e) in use_spans(code) {
        let body: String = code[s + 4..e].split_whitespace().collect::<Vec<_>>().join(" ");
        expand_use("", body.trim().trim_start_matches("::"), &mut out);
    }
    out
}

fn expand_use(prefix: &str, tree: &str, out: &mut Vec<(String, String)>) {
    let tree = tree.trim();
    if tree.is_empty() {
        return;
    }
    if let Some(open) = tree.find('{') {
        let head = tree[..open].trim().trim_end_matches("::");
        let inner = &tree[open + 1..tree.rfind('}').unwrap_or(tree.len())];
        let base = join(prefix, head);
        let mut depth = 0;
        let mut start = 0;
        for (k, ch) in inner.char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => depth -= 1,
                ',' if depth == 0 => {
                    expand_use(&base, &inner[start..k], out);
                    start = k + 1;
                }
                _ => {}
            }
        }
        expand_use(&base, &inner[start..], out);
        return;
    }
    let (path, alias) = match tree.split_once(" as ") {
        Some((p, a)) => (p.trim(), Some(a.trim())),
        None => (tree, None),
    };
    if path == "self" {
        let last = prefix.rsplit("::").next().unwrap_or(prefix).to_string();
        out.push((prefix.to_string(), alias.map(str::to_string).unwrap_or(last)));
        return;
    }
    let full = join(prefix, path);
    let last = full.rsplit("::").next().unwrap_or(&full).to_string();
    out.push((full, alias.map(str::to_string).unwrap_or(last)));
}

fn join(a: &str, b: &str) -> String {
    match (a.is_empty(), b.is_empty()) {
        (true, _) => b.to_string(),
        (_, true) => a.to_string(),
        _ => format!("{a}::{b}"),
    }
}

/// The path written right before byte `at` (`a::b::` before `Client::new`), as
/// segments, read back over identifiers and `::`.
fn path_before(code: &str, at: usize) -> Vec<String> {
    let b = code.as_bytes();
    let mut segs = Vec::new();
    let mut j = at;
    while j >= 2 && &b[j - 2..j] == b"::" {
        let end = j - 2;
        let mut s = end;
        while s > 0 && is_ident(b[s - 1]) {
            s -= 1;
        }
        if s == end {
            break;
        }
        segs.push(code[s..end].to_string());
        j = s;
    }
    segs.reverse();
    segs
}

/// Every full path `written` (segments then `name`) may stand for, through the
/// file's `use` map: the first segment (or the bare name) may be an imported
/// alias, a `type` alias, or a name a glob import (`use reqwest::*;`) brings in.
/// The literal path itself is always a candidate.
fn resolve(uses: &[(String, String)], written: &[String], name: &str) -> Vec<String> {
    let mut segs: Vec<String> = written.to_vec();
    segs.push(name.to_string());
    let first = segs[0].clone();
    let rest: Vec<String> = segs.into_iter().skip(1).collect();
    let with = |head: String| std::iter::once(head).chain(rest.iter().cloned()).collect::<Vec<_>>().join("::");
    // A name may have several candidates (an alias of a glob-imported name).
    let mut out: Vec<String> = uses.iter().filter(|(_, local)| *local == first).map(|(full, _)| with(full.clone())).collect();
    if out.is_empty() {
        out.push(with(first.clone()));
        for (full, local) in uses {
            if local == "*" {
                if let Some(prefix) = full.strip_suffix("::*") {
                    out.push(with(format!("{prefix}::{first}")));
                }
            }
        }
    }
    out
}

/// Every `type Name = path;` in `code`, as (full path, local name), the path
/// resolved through `uses` (and through earlier aliases, so a chain resolves).
fn type_aliases(code: &str, uses: &[(String, String)]) -> Vec<(String, String)> {
    let b = code.as_bytes();
    let mut known: Vec<(String, String)> = uses.to_vec();
    let mut out = Vec::new();
    for at in find_all(code, "type ") {
        let Some(end) = code[at..].find(';') else { continue };
        let stmt = &code[at + 5..at + end];
        let Some((lhs, rhs)) = stmt.split_once('=') else { continue };
        let name: String = lhs.trim().chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        let path = rhs.trim().trim_start_matches("::");
        let simple = !name.is_empty() && !path.is_empty() && path.split("::").all(|s| !s.is_empty() && s.bytes().all(is_ident));
        if !simple || prev_ident(b, at) {
            continue;
        }
        let mut segs: Vec<String> = path.split("::").map(str::to_string).collect();
        let last = segs.pop().unwrap();
        for full in resolve(&known, &segs, &last) {
            known.push((full.clone(), name.clone()));
            out.push((full, name.clone()));
        }
    }
    out
}

/// Every code occurrence of `needle` at an identifier boundary (not preceded by an
/// identifier character), as byte offsets.
fn find_all(code: &str, needle: &str) -> Vec<usize> {
    let b = code.as_bytes();
    code.match_indices(needle).map(|(i, _)| i).filter(|&i| !prev_ident(b, i)).collect()
}

/// Local names that stand for type `full` (`std::process::Command`) in a file: the
/// last segment, plus every alias a `use` gives it.
fn local_names(uses: &[(String, String)], fulls: &[&str]) -> BTreeSet<String> {
    let mut n: BTreeSet<String> = fulls.iter().map(|f| f.rsplit("::").next().unwrap().to_string()).collect();
    for (full, local) in uses {
        if fulls.contains(&full.as_str()) {
            n.insert(local.clone());
        }
    }
    n
}

/// The guard's findings for one file's text: key to count.
fn sites(text: &str) -> BTreeMap<String, usize> {
    let code = code_only(text);
    let mut uses = uses(&code);
    let aliases = type_aliases(&code, &uses);
    uses.extend(aliases);
    let mut out: BTreeMap<String, usize> = BTreeMap::new();
    let mut add = |k: String| *out.entry(k).or_default() += 1;

    // Spawns.
    for name in local_names(&uses, &["std::process::Command", "tokio::process::Command"]) {
        for at in find_all(&code, &format!("{name}::new(")) {
            let arg_at = at + name.len() + "::new(".len();
            let rest = text[arg_at..].trim_start();
            let lit = rest
                .strip_prefix('"')
                .and_then(|r| r.split_once('"'))
                .map(|(v, after)| (v, after.trim_start().starts_with(')')));
            match lit {
                Some((v, true)) if LOCAL_TOOLS.contains(&v) => {}
                Some((v, true)) => add(format!("spawn \"{v}\"")),
                _ => add("spawn computed".to_string()),
            }
        }
    }

    // reqwest clients, through any import.
    let reqwest_types = ["reqwest::Client", "reqwest::blocking::Client", "reqwest::ClientBuilder", "reqwest::blocking::ClientBuilder"];
    let crate_alias: Vec<String> = uses
        .iter()
        .filter(|(full, local)| full == "reqwest" && local != "reqwest")
        .map(|(_, l)| l.clone())
        .collect();
    let canon = |full: String| -> String {
        let mut f = full;
        for al in &crate_alias {
            if let Some(r) = f.strip_prefix(&format!("{al}::")) {
                f = format!("reqwest::{r}");
            }
        }
        f
    };
    let mut typenames = local_names(&uses, &reqwest_types);
    typenames.insert("Client".into());
    typenames.insert("ClientBuilder".into());
    for t in &typenames {
        for method in ["new(", "builder(", "default("] {
            for at in find_all(&code, &format!("{t}::{method}")) {
                let fulls: Vec<String> = resolve(&uses, &path_before(&code, at), t).into_iter().map(&canon).collect();
                if let Some(full) = fulls.into_iter().find(|f| reqwest_types.contains(&f.as_str())) {
                    let ty = if full.ends_with("ClientBuilder") { "ClientBuilder" } else { "Client" };
                    let m = method.trim_end_matches('(');
                    add(format!("reqwest {ty}::{m}"));
                }
            }
        }
    }
    for at in find_all(&code, "get(") {
        // A method call (`map.get(k)`, `client\n    .get(url)`) is not the free function.
        if code[..at].trim_end().ends_with('.') {
            continue;
        }
        let fulls: Vec<String> = resolve(&uses, &path_before(&code, at), "get").into_iter().map(&canon).collect();
        if fulls.iter().any(|f| f == "reqwest::get" || f == "reqwest::blocking::get") {
            add("reqwest::get".into());
        }
    }

    // Other client crates: any code reference.
    for c in NET_CRATES.iter().filter(|c| **c != "reqwest") {
        let ident = c.replace('-', "_");
        let n = find_all(&code, &format!("{ident}::")).len();
        for _ in 0..n {
            add(format!("uses {c}"));
        }
    }

    // Sockets, through any import.
    for (fulls, method, key) in [
        (&["std::net::TcpStream", "tokio::net::TcpStream"][..], "connect", "TcpStream::connect"),
        (&["std::net::TcpListener", "tokio::net::TcpListener"][..], "bind", "TcpListener::bind"),
    ] {
        for name in local_names(&uses, fulls) {
            for _ in find_all(&code, &format!("{name}::{method}")) {
                add(key.to_string());
            }
        }
    }
    for name in local_names(&uses, &["std::net::UdpSocket", "tokio::net::UdpSocket"]) {
        for _ in find_all(&code, &name) {
            add("UdpSocket".into());
        }
    }
    // tokio::net: each item a `use` imports from it (grouped or not), and each path
    // written out in the body.
    let spans = use_spans(&code);
    for (full, _) in &uses {
        if full == "tokio::net" || full.starts_with("tokio::net::") {
            add("tokio::net".into());
        }
    }
    for at in find_all(&code, "tokio::net::") {
        if !spans.iter().any(|(s, e)| (*s..*e).contains(&at)) {
            add("tokio::net".into());
        }
    }
    for r in RAW {
        for _ in find_all(&code, r) {
            add(r.to_string());
        }
    }
    out
}

/// The guard's verdict on a set of files: what is wrong.
fn problems(src: &[(String, String)], allowed: &[Allowed]) -> Vec<String> {
    let mut problems = Vec::new();
    let found: Vec<(&str, BTreeMap<String, usize>)> = src.iter().map(|(f, t)| (f.as_str(), sites(t))).collect();
    for (file, s) in &found {
        for (key, n) in s {
            match allowed.iter().find(|a| a.file == *file && a.key == key) {
                None => problems.push(format!(
                    "{file}: {n} x `{key}` is not catalogued. Add the path to \
                     hypodj_setup::egress::CATALOGUE and docs/design/egress.md, gate it if it is \
                     third-party, and list it in ALLOWED here with its class and reason"
                )),
                Some(a) if a.count != *n => problems.push(format!(
                    "{file}: `{key}` appears {n} times, ALLOWED says {}. A new one needs the same \
                     review as a new file",
                    a.count
                )),
                Some(_) => {}
            }
        }
    }
    for a in allowed {
        let Some((_, s)) = found.iter().find(|(f, _)| *f == a.file) else {
            problems.push(format!("{}: listed in ALLOWED but missing", a.file));
            continue;
        };
        if !s.contains_key(a.key) {
            problems.push(format!("{}: listed for `{}` but no longer has it; drop the entry", a.file, a.key));
        }
        if a.why.trim().is_empty() {
            problems.push(format!("{}: `{}` needs a reason", a.file, a.key));
        }
        let known = ["local", "test"].contains(&a.path) || hypodj_setup::egress::info(a.path).is_some();
        if !known {
            problems.push(format!("{}: `{}` is not a catalogue id", a.file, a.path));
        }
        if hypodj_setup::egress::info(a.path).is_some_and(|p| p.gated()) && a.gates.is_empty() {
            problems.push(format!("{}: third-party path {} needs a gate", a.file, a.path));
        }
        // Code only: a comment that names a gate is not a call to it.
        let text = code_only(&src.iter().find(|(f, _)| f == a.file).unwrap().1);
        for g in a.gates {
            if !text.contains(g) {
                problems.push(format!("{}: serves a third-party path but never calls the gate `{g}`", a.file));
            }
        }
    }
    problems
}

/// Every dependency name a manifest declares, in any section, by the crate it is
/// (`package = "..."` wins over the key).
fn manifest_deps(text: &str) -> BTreeSet<String> {
    let v: toml::Value = toml::from_str(text).expect("a Cargo.toml that parses");
    let mut out = BTreeSet::new();
    let mut tables: Vec<&toml::Value> = Vec::new();
    for sec in ["dependencies", "dev-dependencies", "build-dependencies"] {
        tables.extend(v.get(sec));
        tables.extend(v.get("workspace").and_then(|w| w.get(sec)));
    }
    if let Some(t) = v.get("target").and_then(|t| t.as_table()) {
        for (_, cfg) in t {
            for sec in ["dependencies", "dev-dependencies", "build-dependencies"] {
                tables.extend(cfg.get(sec));
            }
        }
    }
    for t in tables.into_iter().filter_map(|t| t.as_table()) {
        for (k, d) in t {
            let name = d.get("package").and_then(|p| p.as_str()).unwrap_or(k);
            out.insert(name.to_string());
        }
    }
    out
}

fn dep_problems(manifests: &[(String, String)], allowed: &[(&str, &str, &str)]) -> Vec<String> {
    let mut p = Vec::new();
    let mut seen = BTreeSet::new();
    for (file, text) in manifests {
        for d in manifest_deps(text).into_iter().filter(|d| NET_CRATES.contains(&d.as_str())) {
            seen.insert((file.clone(), d.clone()));
            if !allowed.iter().any(|(f, n, _)| f == file && *n == d) {
                p.push(format!(
                    "{file} depends on `{d}`, a network client crate. Catalogue what it reaches \
                     (hypodj_setup::egress::CATALOGUE, docs/design/egress.md) and list it in DEP_ALLOWED"
                ));
            }
        }
    }
    for (f, n, _) in allowed {
        if !seen.contains(&(f.to_string(), n.to_string())) {
            p.push(format!("{f}: listed in DEP_ALLOWED for `{n}` but no longer depends on it; drop the entry"));
        }
    }
    p
}

/// Workspace members that reach a [`NET_CRATES`] crate through `Cargo.lock`.
fn reaching(lock: &str, members: &BTreeSet<String>) -> BTreeSet<String> {
    let v: toml::Value = toml::from_str(lock).expect("Cargo.lock parses");
    let mut graph: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for pkg in v.get("package").and_then(|p| p.as_array()).into_iter().flatten() {
        let name = pkg.get("name").and_then(|n| n.as_str()).unwrap_or_default().to_string();
        let deps = pkg
            .get("dependencies")
            .and_then(|d| d.as_array())
            .into_iter()
            .flatten()
            .filter_map(|d| d.as_str())
            .map(|d| d.split(' ').next().unwrap().to_string());
        graph.entry(name).or_default().extend(deps);
    }
    let mut out = BTreeSet::new();
    for m in members {
        let mut stack = vec![m.clone()];
        let mut seen = BTreeSet::new();
        while let Some(n) = stack.pop() {
            if !seen.insert(n.clone()) {
                continue;
            }
            if n != *m && NET_CRATES.contains(&n.as_str()) {
                out.insert(m.clone());
                break;
            }
            stack.extend(graph.get(&n).into_iter().flatten().cloned());
        }
    }
    out
}

// ---------------------------------------------------------------------------
// The tree

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf()
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

fn rel(p: &Path) -> String {
    p.strip_prefix(root()).unwrap().to_string_lossy().replace('\\', "/")
}

fn sources() -> Vec<(String, String)> {
    let mut files = Vec::new();
    for c in std::fs::read_dir(root().join("crates")).unwrap().flatten() {
        // The library and binaries, integration tests, benches and examples, and the
        // build script (which runs at build time, on the builder's network).
        for d in ["src", "tests", "benches", "examples"] {
            rust_files(&c.path().join(d), &mut files);
        }
        let build = c.path().join("build.rs");
        if build.is_file() {
            files.push(build);
        }
    }
    files.sort();
    files.into_iter().map(|p| (rel(&p), std::fs::read_to_string(&p).unwrap())).collect()
}

fn manifests() -> Vec<(String, String)> {
    let mut files = vec![root().join("Cargo.toml")];
    for c in std::fs::read_dir(root().join("crates")).unwrap().flatten() {
        let m = c.path().join("Cargo.toml");
        if m.is_file() {
            files.push(m);
        }
    }
    files.sort();
    files.into_iter().map(|p| (rel(&p), std::fs::read_to_string(&p).unwrap())).collect()
}

fn member_names() -> BTreeSet<String> {
    manifests()
        .iter()
        .filter_map(|(_, t)| toml::from_str::<toml::Value>(t).ok())
        .filter_map(|v| v.get("package").and_then(|p| p.get("name")).and_then(|n| n.as_str()).map(str::to_string))
        .collect()
}

#[test]
fn every_outbound_construction_is_catalogued_and_gated() {
    let src = sources();
    assert!(src.len() > 50, "the scan found too few files ({}); is the root right?", src.len());
    let problems = problems(&src, ALLOWED);
    assert!(problems.is_empty(), "egress guard:\n{}", problems.join("\n"));
}

#[test]
fn every_dependency_on_a_network_client_is_catalogued() {
    let m = manifests();
    assert!(m.len() > 10, "the scan found too few manifests ({})", m.len());
    let p = dep_problems(&m, DEP_ALLOWED);
    assert!(p.is_empty(), "egress guard:\n{}", p.join("\n"));
    let lock = std::fs::read_to_string(root().join("Cargo.lock")).unwrap();
    let got = reaching(&lock, &member_names());
    let want: BTreeSet<String> = REACHES_NET.iter().map(|(c, _)| c.to_string()).collect();
    assert_eq!(
        got, want,
        "the workspace crates that reach a network client crate through Cargo.lock changed: \
         a new crate or a new dependency edge needs its reason in REACHES_NET"
    );
}

#[test]
fn every_third_party_path_is_gated_somewhere() {
    let src = sources();
    for p in hypodj_setup::egress::CATALOGUE.iter().filter(|p| p.gated()) {
        let konst = p.id.to_ascii_uppercase().replace('-', "_");
        let call = format!("egress::{konst}");
        let callers: Vec<&str> = src
            .iter()
            // Code only: a comment that names the gate is not a call to it.
            .filter(|(f, t)| !f.ends_with("hypodj-setup/src/egress.rs") && code_only(t).contains(&call))
            .map(|(f, _)| f.as_str())
            .collect();
        assert!(!callers.is_empty(), "{} is catalogued third-party but nothing calls its gate ({call})", p.id);
    }
}

#[test]
fn no_update_check_telemetry_or_crash_reporting_dependency() {
    let lock = std::fs::read_to_string(root().join("Cargo.lock")).unwrap();
    for bad in ["sentry", "self_update", "opentelemetry", "posthog", "bugsnag", "rollbar", "update-informer", "mixpanel"] {
        assert!(
            !lock.lines().any(|l| l == format!("name = \"{bad}\"")),
            "{bad} is in Cargo.lock: telemetry and update checks are not part of HypoDJ (docs/design/egress.md)"
        );
    }
}

// ---------------------------------------------------------------------------
// The guard against planted examples: each hole it claims to close, closed.

fn planted(text: &str) -> Vec<String> {
    problems(&[("crates/x/src/planted.rs".to_string(), text.to_string())], &[])
}

fn keys(text: &str) -> BTreeMap<String, usize> {
    sites(text)
}

#[test]
fn a_computed_program_is_seen_in_every_spelling() {
    for src in [
        "fn f(p: &str) { std::process::Command::new(p).spawn(); }",
        "fn f(p: &str) { tokio::process::Command::new(p).spawn(); }",
        "use std::process;\nfn f(p: &str) { process::Command::new(p).spawn(); }",
        "use std::process::Command;\nfn f(p: &str) { Command::new(p).spawn(); }",
        "use tokio::process::Command as Proc;\nfn f(p: &str) { Proc::new(p).spawn(); }",
        "use std::{io, process::{Command as Run, Stdio}};\nfn f(p: &str) { Run::new(p).stdin(Stdio::null()); }",
        "use std::process::*;\nfn f(p: &str) { Command::new(p).spawn(); }",
        "type Proc = tokio::process::Command;\nfn f(p: &str) { Proc::new(p).spawn(); }",
        "use std::process::Command;\ntype Proc = Command;\nfn f(p: &str) { Proc::new(p).spawn(); }",
        // The trash door's shape: the program read from config.
        "fn call(&self) { tokio::process::Command::new(&self.argv[0]).args(&self.argv[1..]); }",
        "fn call(c: &Cfg) { std::process::Command::new(c.program.clone().unwrap_or_else(|| \"ssh\".into())); }",
    ] {
        assert_eq!(keys(src).get("spawn computed"), Some(&1), "{src}");
        assert_eq!(planted(src).len(), 1, "{src}");
    }
}

#[test]
fn a_networked_or_unknown_literal_tool_and_a_shell_are_seen_and_a_local_tool_is_not() {
    assert_eq!(keys("fn f() { Command::new(\"ssh\"); }").get("spawn \"ssh\""), Some(&1));
    assert_eq!(keys("fn f() { Command::new(\"aria2c\"); }").get("spawn \"aria2c\""), Some(&1));
    assert_eq!(keys("fn f() { Command::new(\"sh\").arg(\"-c\").arg(x); }").get("spawn \"sh\""), Some(&1));
    assert!(keys("fn f() { Command::new(\"ffmpeg\").arg(\"-i\"); }").is_empty());
    // A type that merely ends in Command is not a spawn.
    assert!(keys("fn f() { MpdCommand::new(x); }").is_empty());
}

#[test]
fn a_comment_or_a_string_is_not_code() {
    assert!(keys("// Command::new(p) and reqwest::Client::new()\nfn f() {}").is_empty());
    assert!(keys("/* TcpStream::connect(x) */ fn f() {}").is_empty());
    assert!(keys("const S: &str = \"Command::new(p)\";").is_empty());
    assert!(keys("const S: &str = r#\"reqwest::Client::builder()\"#;").is_empty());
    assert!(keys("fn f() -> char { '\"' } // Command::new(p)").is_empty());
    // A real one after those is still seen.
    assert_eq!(keys("const Q: char = '\"';\nfn f(p: &str) { Command::new(p); }").get("spawn computed"), Some(&1));
}

#[test]
fn a_reqwest_client_is_seen_through_its_import() {
    for (src, key) in [
        ("fn f() { reqwest::Client::builder().build(); }", "reqwest Client::builder"),
        ("use reqwest::Client;\nfn f() { Client::builder().build(); }", "reqwest Client::builder"),
        ("use reqwest::Client;\nfn f() { Client::new(); }", "reqwest Client::new"),
        ("use reqwest::Client;\nfn f() -> Client { Client::default() }", "reqwest Client::default"),
        ("use reqwest::blocking::Client;\nfn f() { Client::builder(); }", "reqwest Client::builder"),
        ("use reqwest::blocking;\nfn f() { blocking::Client::new(); }", "reqwest Client::new"),
        ("use reqwest::{self, Client as Http};\nfn f() { Http::new(); }", "reqwest Client::new"),
        ("use reqwest as rq;\nfn f() { rq::Client::builder(); }", "reqwest Client::builder"),
        ("use reqwest::ClientBuilder;\nfn f() { ClientBuilder::new(); }", "reqwest ClientBuilder::new"),
        ("fn f() { reqwest::get(u); }", "reqwest::get"),
        ("use reqwest::blocking::get;\nfn f() { get(u); }", "reqwest::get"),
        // Glob imports.
        ("use reqwest::*;\nfn f() { Client::builder().build(); }", "reqwest Client::builder"),
        ("use reqwest::blocking::*;\nfn f() { Client::new(); }", "reqwest Client::new"),
        ("use reqwest::{blocking::*, Url};\nfn f() { Client::default(); }", "reqwest Client::default"),
        ("use reqwest::*;\nfn f() { blocking::Client::new(); }", "reqwest Client::new"),
        ("use reqwest::*;\nfn f() { get(u); }", "reqwest::get"),
        ("use reqwest as rq;\nuse rq::*;\nfn f() { Client::new(); }", "reqwest Client::new"),
        // Type aliases, also of an import, of a glob name, and chained.
        ("type Http = reqwest::Client;\nfn f() { Http::new(); }", "reqwest Client::new"),
        ("pub type Http = ::reqwest::blocking::Client;\nfn f() { Http::builder(); }", "reqwest Client::builder"),
        ("use reqwest::Client;\ntype Http = Client;\nfn f() { Http::default(); }", "reqwest Client::default"),
        ("use reqwest::*;\ntype Http = Client;\nfn f() { Http::new(); }", "reqwest Client::new"),
        ("type A = reqwest::Client;\ntype B = A;\nfn f() { B::builder(); }", "reqwest Client::builder"),
    ] {
        assert_eq!(keys(src).get(key), Some(&1), "{src}: {:?}", keys(src));
        assert!(!planted(src).is_empty(), "{src}");
    }
    // A `.get(` method call is not `reqwest::get`, even where that is imported.
    for src in [
        "use reqwest::*;\nfn f(m: &HashMap<u8, u8>) { m.get(&1); }",
        "use reqwest::blocking::get;\nfn f(v: &[u8]) { v.get(0); }",
        "use reqwest::*;\nfn f(c: &Client) { c\n    .get(u); }",
    ] {
        assert!(!keys(src).contains_key("reqwest::get"), "{src}: {:?}", keys(src));
    }
    // Another crate's Client is not reqwest's, through a glob or an alias either.
    assert!(keys("use opensub::Client;\nfn f() { Client::new(); }").is_empty());
    assert!(keys("use opensub::*;\nfn f() { Client::new(); }").is_empty());
    assert!(keys("type Http = opensub::Client;\nfn f() { Http::new(); }").is_empty());
    assert!(keys("fn f() { zbus::Client::new(); }").is_empty());
}

#[test]
fn sockets_dns_and_other_client_crates_are_seen() {
    for (src, key) in [
        ("fn f() { std::net::TcpStream::connect(a); }", "TcpStream::connect"),
        ("use std::net::TcpStream as S;\nfn f() { S::connect_timeout(a, t); }", "TcpStream::connect"),
        ("fn f() { std::net::TcpListener::bind(\"0.0.0.0:1\"); }", "TcpListener::bind"),
        ("use tokio::net::TcpListener;\nasync fn f() { TcpListener::bind(a).await; }", "TcpListener::bind"),
        ("fn f() { let s = std::net::UdpSocket::bind(a); }", "UdpSocket"),
        ("async fn f() { tokio::net::TcpStream::connect(a).await; }", "tokio::net"),
        ("use tokio::{net::UnixStream, io};\nfn f() {}", "tokio::net"),
        ("async fn f() { tokio::net::lookup_host(h).await; }", "lookup_host"),
        ("use std::net::*;\nfn f() { TcpStream::connect(a); }", "TcpStream::connect"),
        ("type L = std::net::TcpListener;\nfn f() { L::bind(a); }", "TcpListener::bind"),
        ("fn f() { (h, 80).to_socket_addrs(); }", "to_socket_addrs"),
        ("fn f() { ureq::get(u).call(); }", "uses ureq"),
        ("use hyper_util::client::legacy::Client;\nfn f() {}", "uses hyper-util"),
        ("fn f() { unsafe { libc::socket(2, 1, 0) }; }", "libc::socket"),
        ("fn f() { unsafe { libc::execv(p, a) }; }", "libc::exec"),
    ] {
        assert!(keys(src).contains_key(key), "{src}: {:?}", keys(src));
        assert!(!planted(src).is_empty(), "{src}");
    }
}

#[test]
fn a_new_network_dependency_or_crate_fails_until_catalogued() {
    let m = |t: &str| vec![("crates/x/Cargo.toml".to_string(), t.to_string())];
    for t in [
        "[package]\nname = \"x\"\n[dependencies]\nureq = \"2\"\n",
        "[package]\nname = \"x\"\n[dependencies]\nhttp = { package = \"reqwest\", version = \"0.13\" }\n",
        "[package]\nname = \"x\"\n[dev-dependencies]\ntokio-tungstenite = \"0.2\"\n",
        "[package]\nname = \"x\"\n[target.'cfg(unix)'.dependencies]\nhyper = \"1\"\n",
        "[workspace.dependencies]\ntonic = \"0.12\"\n",
        "[package]\nname = \"x\"\n[dependencies]\naxum = \"0.8\"\n",
        "[package]\nname = \"x\"\n[dependencies]\ntokio-postgres = \"0.7\"\n",
        "[package]\nname = \"x\"\n[dependencies]\nmq = { package = \"rumqttc\", version = \"0.24\" }\n",
        "[package]\nname = \"x\"\n[dev-dependencies]\nsuppaftp = \"6\"\n",
    ] {
        assert_eq!(dep_problems(&m(t), &[]).len(), 1, "{t}");
    }
    assert!(dep_problems(&m("[package]\nname = \"x\"\n[dependencies]\nserde = \"1\"\n"), &[]).is_empty());
    // A crate that only reaches one through another dependency is seen in the lock.
    let lock = "version = 4\n\
        [[package]]\nname = \"x\"\nversion = \"0.1.0\"\ndependencies = [\"y\"]\n\
        [[package]]\nname = \"y\"\nversion = \"0.1.0\"\ndependencies = [\"hyper 1.0.0\"]\n\
        [[package]]\nname = \"hyper\"\nversion = \"1.0.0\"\n\
        [[package]]\nname = \"z\"\nversion = \"0.1.0\"\n";
    let members: BTreeSet<String> = ["x", "z"].iter().map(|s| s.to_string()).collect();
    assert_eq!(reaching(lock, &members), ["x".to_string()].into_iter().collect());
    // A server or database crate reached through another dependency is seen too.
    let lock = "version = 4\n\
        [[package]]\nname = \"x\"\nversion = \"0.1.0\"\ndependencies = [\"y\"]\n\
        [[package]]\nname = \"y\"\nversion = \"0.1.0\"\ndependencies = [\"redis 0.27.0\"]\n\
        [[package]]\nname = \"redis\"\nversion = \"0.27.0\"\n\
        [[package]]\nname = \"z\"\nversion = \"0.1.0\"\n";
    assert_eq!(reaching(lock, &members), ["x".to_string()].into_iter().collect());
    // And a code reference to one, under its crate ident.
    for (t, k) in [
        ("fn f() { let _ = actix_web::HttpServer::new(app); }", "uses actix-web"),
        ("fn f() { tiny_http::Server::http(a); }", "uses tiny_http"),
        ("async fn f() { async_nats::connect(u).await; }", "uses async-nats"),
    ] {
        assert_eq!(keys(t).get(k), Some(&1), "{t}");
    }
    // `tokio_postgres::` is one reference to tokio-postgres, not also one to postgres.
    let k = keys("async fn f() { tokio_postgres::connect(c, t).await; }");
    assert_eq!((k.get("uses tokio-postgres"), k.get("uses postgres")), (Some(&1), None));
}

#[test]
fn the_allow_list_must_match_counts_and_name_real_paths() {
    let src = vec![("crates/x/src/a.rs".to_string(), "fn f(p: &str) { Command::new(p); Command::new(p); }".to_string())];
    let one = [a("crates/x/src/a.rs", "spawn computed", 1, "local", &[], "x")];
    assert!(problems(&src, &one).iter().any(|p| p.contains("appears 2 times")));
    let bogus = [a("crates/x/src/a.rs", "spawn computed", 2, "nowhere", &[], "x")];
    assert!(problems(&src, &bogus).iter().any(|p| p.contains("not a catalogue id")));
    let ungated = [a("crates/x/src/a.rs", "spawn computed", 2, "claude", &[], "x")];
    assert!(problems(&src, &ungated).iter().any(|p| p.contains("needs a gate")));
    let ok = [a("crates/x/src/a.rs", "spawn computed", 2, "trash-door", &[], "x")];
    assert!(problems(&src, &ok).is_empty());
}
