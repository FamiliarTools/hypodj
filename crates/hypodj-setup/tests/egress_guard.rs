//! THE EGRESS GUARD: a new outbound path cannot land without being catalogued.
//!
//! Scans every `crates/*/src/**/*.rs` for the ways this codebase opens a connection
//! or hands one to another program (an HTTP client, a raw socket, `claude`, `songrec`,
//! `xdg-open`, ...). Each (file, pattern) found must be in [`ALLOWED`] with its exact
//! count and the catalogue path it belongs to (`hypodj_setup::egress::CATALOGUE`), or
//! be marked `local` / `test`. A file that serves a third-party path must also call
//! the gate for it. So adding a client, a spawn or a second construction in a listed
//! file fails here until docs/design/egress.md, the catalogue and the gate agree.
//!
//! The source-scanning pattern follows `recognize.rs`'s own guard tests.

use std::path::{Path, PathBuf};

/// The constructions that make (or delegate) an outbound connection.
const PATTERNS: &[&str] = &[
    "reqwest::Client::builder",
    "reqwest::Client::new",
    "reqwest::blocking::Client",
    "reqwest::get",
    "reqwest::blocking::get",
    "hyper::Client",
    "ureq::",
    "isahc::",
    "TcpStream::connect",
    "UdpSocket",
    "Command::new(\"claude\")",
    "Command::new(\"songrec\")",
    "Command::new(\"curl\")",
    "Command::new(\"wget\")",
    "Command::new(\"yt-dlp\")",
    "Command::new(\"xdg-open\")",
    "Command::new(\"open\")",
];

struct Allowed {
    file: &'static str,
    pattern: &'static str,
    count: usize,
    /// A catalogue id, or `local` (loopback / the MPD socket), or `test`.
    path: &'static str,
    /// Gate calls the file must contain (for third-party paths).
    gates: &'static [&'static str],
}

const fn a(file: &'static str, pattern: &'static str, count: usize, path: &'static str, gates: &'static [&'static str]) -> Allowed {
    Allowed { file, pattern, count, path, gates }
}

const ALLOWED: &[Allowed] = &[
    // Third-party, gated.
    a("crates/hypodj-core/src/listenbrainz.rs", "reqwest::Client::builder", 1, "listenbrainz", &["egress::LISTENBRAINZ"]),
    a("crates/hypodj-core/src/recognize.rs", "Command::new(\"songrec\")", 1, "identify", &["egress::IDENTIFY"]),
    a("crates/hypodj-nl/src/cc.rs", "Command::new(\"claude\")", 2, "claude", &["egress::CLAUDE"]),
    // The handler's four clients: remote covers (identify, station-identity, stream-logo),
    // station identity (NTS), discovery (stations) and the stream probes (stations).
    // Three `Client::new` are the builders' fallbacks; one is a test's independent client.
    a("crates/hypodj-core/src/handler.rs", "reqwest::Client::builder", 4, "stations", &["egress::STATIONS", "egress::STATION_IDENTITY", "egress::IDENTIFY", "egress::LISTENBRAINZ"]),
    a("crates/hypodj-core/src/handler.rs", "reqwest::Client::new", 4, "station-identity", &["egress::STATIONS", "egress::STATION_IDENTITY"]),
    // Your server.
    a("crates/hypodj-core/src/subsonic.rs", "reqwest::Client::builder", 1, "server", &[]),
    a("crates/hypodj-core/src/subsonic.rs", "reqwest::Client::new", 2, "server", &[]),
    a("crates/hypodj-core/src/store.rs", "reqwest::Client::builder", 1, "server", &[]),
    a("crates/hypodj-core/src/store.rs", "reqwest::Client::new", 3, "server", &[]),
    a("crates/hypodj-setup/src/probe.rs", "reqwest::blocking::Client", 1, "server", &[]),
    // User-directed.
    a("crates/hypodj-core/src/station_resolve.rs", "reqwest::Client::builder", 1, "pasted-url", &[]),
    a("crates/hypodj-daemon/src/bin/mir.rs", "reqwest::Client::builder", 1, "mir-pull", &[]),
    a("crates/hypodj-app/src/support.rs", "Command::new(\"xdg-open\")", 1, "links", &[]),
    a("crates/hypodj-cli/src/support.rs", "Command::new(\"xdg-open\")", 1, "links", &[]),
    // Local: the MPD socket and its side channels, the daemon-up probe.
    a("crates/hypodj-client/src/mpd.rs", "TcpStream::connect", 1, "local", &[]),
    a("crates/hypodj-client/src/viz.rs", "TcpStream::connect", 1, "local", &[]),
    a("crates/hypodj-client/src/art.rs", "TcpStream::connect", 1, "local", &[]),
    a("crates/hypodj-cli/src/service.rs", "TcpStream::connect", 1, "local", &[]),
    a("crates/hypodj-setup/src/lib.rs", "TcpStream::connect", 1, "local", &[]),
    // Tests: loopback fakes and one ignored live test.
    a("crates/hypodj-core/src/viz.rs", "TcpStream::connect", 5, "test", &[]),
    a("crates/hypodj-setup/src/testing.rs", "TcpStream::connect", 1, "test", &[]),
    a("crates/hypodj-setup/src/testing.rs", "reqwest::blocking::Client", 1, "test", &[]),
    a("crates/hypodj-core/src/station_identity.rs", "reqwest::Client::builder", 1, "test", &[]),
];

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

fn sources() -> Vec<(String, String)> {
    let root = root();
    let mut files = Vec::new();
    for c in std::fs::read_dir(root.join("crates")).unwrap().flatten() {
        rust_files(&c.path().join("src"), &mut files);
    }
    files.sort();
    files
        .into_iter()
        .map(|p| {
            let rel = p.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
            (rel, std::fs::read_to_string(&p).unwrap())
        })
        .collect()
}

#[test]
fn every_outbound_construction_is_catalogued_and_gated() {
    let src = sources();
    assert!(src.len() > 50, "the scan found too few files ({}); is the root right?", src.len());
    let mut problems = Vec::new();
    for (file, text) in &src {
        for pat in PATTERNS {
            let n = text.matches(pat).count();
            if n == 0 {
                continue;
            }
            match ALLOWED.iter().find(|a| a.file == file && a.pattern == *pat) {
                None => problems.push(format!(
                    "{file}: {n} x `{pat}` is not catalogued. Add the path to \
                     hypodj_setup::egress::CATALOGUE and docs/design/egress.md, gate it if it is \
                     third-party, and list it in ALLOWED here"
                )),
                Some(a) if a.count != n => problems.push(format!(
                    "{file}: `{pat}` appears {n} times, ALLOWED says {}. A new construction needs \
                     the same review as a new file",
                    a.count
                )),
                Some(_) => {}
            }
        }
    }
    for a in ALLOWED {
        let Some((_, text)) = src.iter().find(|(f, _)| f == a.file) else {
            problems.push(format!("{}: listed in ALLOWED but missing", a.file));
            continue;
        };
        if text.matches(a.pattern).count() == 0 {
            problems.push(format!("{}: listed for `{}` but no longer has it; drop the entry", a.file, a.pattern));
        }
        let known = ["local", "test"].contains(&a.path) || hypodj_setup::egress::info(a.path).is_some();
        if !known {
            problems.push(format!("{}: `{}` is not a catalogue id", a.file, a.path));
        }
        if hypodj_setup::egress::info(a.path).is_some_and(|p| p.gated()) && a.gates.is_empty() {
            problems.push(format!("{}: third-party path {} needs a gate", a.file, a.path));
        }
        for g in a.gates {
            if !text.contains(g) {
                problems.push(format!("{}: serves a third-party path but never calls the gate `{g}`", a.file));
            }
        }
    }
    assert!(problems.is_empty(), "egress guard:\n{}", problems.join("\n"));
}

#[test]
fn every_third_party_path_is_gated_somewhere() {
    let src = sources();
    for p in hypodj_setup::egress::CATALOGUE.iter().filter(|p| p.gated()) {
        let konst = p.id.to_ascii_uppercase().replace('-', "_");
        let call = format!("egress::{konst}");
        let callers: Vec<&str> = src
            .iter()
            .filter(|(f, t)| !f.ends_with("hypodj-setup/src/egress.rs") && t.contains(&call))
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
