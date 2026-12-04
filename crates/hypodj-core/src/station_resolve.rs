//! Resolve a URL someone pasted into a sentence to a playable radio station, and
//! the ONE fetch primitive every such probe goes through ([`pinned_get`]).
//!
//! # Why a pinned fetch
//!
//! The daemon runs on the listener's laptop, next to `127.0.0.1:6600`, gpud and
//! everything else on loopback and the tailnet. A pasted URL is untrusted input,
//! and so is every URL derived from it (a redirect target, a `.pls` entry, an HLS
//! variant, a link scraped from a page). A NAME check alone would let a public name
//! that resolves to `127.0.0.1` (or re-resolves there between check and connect)
//! reach those services. So [`pinned_get`] resolves the host ONCE, refuses unless
//! EVERY answer is a global unicast address ([`is_global`]), and connects to the
//! checked address itself (reqwest `resolve(host, addr)`, so TLS SNI and `Host`
//! keep the name). Redirects are never followed by reqwest: each hop is re-entered
//! here from the top, at most [`MAX_HOPS`]. Proxy variables are ignored.
//!
//! What is SAVED is still the name-based URL; mpv re-resolves it at play time, the
//! pre-existing trust of any saved station. This closes the daemon-side probe, not
//! playback.
//!
//! # The ladder (first hit wins)
//!
//! 1. Site templates ([`SITES`]): BBC Sounds live pages map to the stable BBC HLS
//!    master; the name comes from the BBC networks API.
//! 2. The URL is itself a stream: `audio/*` without a length, ICY headers, a live
//!    HLS playlist, or a `.pls` / `.m3u` whose first entry is one.
//! 3. An HTML page (only when the sentence says radio / station / stream): a
//!    stream link on the same registrable domain.
//! 4. Nothing: say so. No guess is saved.
//!
//! Every parser here is pure and tested against captured fixtures; the unit tests
//! never touch the network.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use url::Url;

/// Redirect hops [`pinned_get`] follows by hand before giving up.
pub const MAX_HOPS: usize = 3;
/// DNS + TCP/TLS connect budget for one hop.
const CONNECT_BUDGET: Duration = Duration::from_secs(3);
/// From request sent to response headers.
const HEADERS_BUDGET: Duration = Duration::from_secs(5);
/// Reading the body. A live stream never ends, so running out of this budget with
/// bytes in hand is a normal stop, not an error.
const BODY_BUDGET: Duration = Duration::from_secs(3);
/// The probe read cap for an unknown URL (doc 3.2 step 3).
pub const PROBE_BYTES: usize = 64 * 1024;
/// Audio that must arrive for a stream to count as playing (doc 3.5).
pub const AUDIO_BYTES: usize = 16 * 1024;

/// Why a fetch or a resolution did not produce a station. Each renders as the one
/// plain line the listener sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError {
    /// The name (or literal) is, or resolves to, a non-global address.
    Local(String),
    /// Not a URL this fetches: scheme, userinfo, port, or unparseable.
    BadUrl(String),
    /// The network said no (DNS failure, connect error, HTTP error status).
    Net(String),
    /// Reached, but nothing there is a live stream.
    NotFound(String),
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ResolveError::Local(h) => write!(f, "refused: {h} resolves to a local address"),
            ResolveError::BadUrl(why) => write!(f, "refused: {why}"),
            ResolveError::Net(why) => write!(f, "could not reach it: {why}"),
            ResolveError::NotFound(why) => {
                write!(f, "no station found: {why} (try: stations suggest)")
            }
        }
    }
}

// ── the address predicate ──────────────────────────────────────────────────────

/// PURE. Is `ip` a global unicast address a probe may connect to? IPv4-mapped
/// (`::ffff:a.b.c.d`), IPv4-compatible and NAT64 (`64:ff9b::/96`) forms are
/// unmapped and judged as the IPv4 address they carry.
pub fn is_global(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_global_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_global_v4(v4);
            }
            let s = v6.segments();
            // NAT64 well-known prefix 64:ff9b::/96 and the local-use 64:ff9b:1::/48.
            if s[0] == 0x64 && s[1] == 0xff9b {
                let v4 = Ipv4Addr::new((s[6] >> 8) as u8, s[6] as u8, (s[7] >> 8) as u8, s[7] as u8);
                return s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0 && is_global_v4(v4);
            }
            // Deprecated IPv4-compatible ::a.b.c.d (also covers :: and ::1).
            if s[..6].iter().all(|&x| x == 0) {
                return false;
            }
            is_global_v6(v6)
        }
    }
}

fn is_global_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || o[0] == 0 // "this network" 0/8
        || (o[0] == 100 && (o[1] & 0xc0) == 64) // CGNAT 100.64/10 (the tailnet)
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // IETF protocol assignments 192.0.0/24
        || (o[0] == 198 && (o[1] & 0xfe) == 18) // benchmarking 198.18/15
        || o[0] >= 240) // reserved 240/4
}

fn is_global_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_multicast()
        || (s[0] & 0xfe00) == 0xfc00 // unique local fc00::/7
        || (s[0] & 0xffc0) == 0xfe80 // link-local fe80::/10
        || (s[0] & 0xffc0) == 0xfec0 // site-local fec0::/10 (deprecated)
        || (s[0] == 0x2001 && s[1] == 0x0db8) // documentation 2001:db8::/32
        || (s[0] & 0xfff0) == 0x3ff0 // documentation 3fff::/20
        || (s[0] == 0x0100 && s[1] == 0 && s[2] == 0 && s[3] == 0)) // discard 100::/64
}

// ── the pinned fetch ───────────────────────────────────────────────────────────

/// What one [`pinned_get`] brought back. `url` is the final hop's URL.
#[derive(Debug, Clone, Default)]
pub struct Fetched {
    pub url: Option<Url>,
    pub status: u16,
    pub content_type: Option<String>,
    pub content_length: Option<u64>,
    /// `icy-name`, when the server is an ICY (Shoutcast / Icecast) source.
    pub icy_name: Option<String>,
    /// Any `icy-*` header was present.
    pub icy: bool,
    /// `icy-br`, kbit/s.
    pub icy_br: Option<String>,
    pub body: Vec<u8>,
}

/// PURE. Step 1 of the fetch: http(s) only, no userinfo, a host. The port rule is
/// [`check_port`], applied after the address so a local target is named as such.
pub fn check_url(url: &Url) -> Result<(), ResolveError> {
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(ResolveError::BadUrl(format!("{} is not an http(s) url", url.scheme())));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ResolveError::BadUrl("a url carrying credentials".into()));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(ResolveError::BadUrl("a url without a host".into()));
    }
    Ok(())
}

/// PURE. Port 80 / 443 or none.
pub fn check_port(url: &Url) -> Result<u16, ResolveError> {
    match url.port() {
        None => Ok(url.port_or_known_default().unwrap_or(80)),
        Some(p @ (80 | 443)) => Ok(p),
        Some(p) => Err(ResolveError::BadUrl(format!("port {p} (only 80 and 443 are fetched)"))),
    }
}

/// PURE. Step 3: one denied answer rejects the whole name; no answer is a DNS failure.
pub fn vet_addresses(host: &str, addrs: &[IpAddr]) -> Result<IpAddr, ResolveError> {
    if addrs.is_empty() {
        return Err(ResolveError::Net(format!("{host} does not resolve")));
    }
    if addrs.iter().any(|a| !is_global(*a)) {
        return Err(ResolveError::Local(host.to_string()));
    }
    Ok(addrs[0])
}

/// Resolve `url`'s host ONCE and vet every answer.
async fn resolve_host(url: &Url) -> Result<IpAddr, ResolveError> {
    let host = url.host_str().unwrap_or_default().to_string();
    let addrs: Vec<IpAddr> = match url.host() {
        Some(url::Host::Ipv4(v4)) => vec![IpAddr::V4(v4)],
        Some(url::Host::Ipv6(v6)) => vec![IpAddr::V6(v6)],
        _ => {
            let port = url.port_or_known_default().unwrap_or(80);
            match tokio::time::timeout(CONNECT_BUDGET, tokio::net::lookup_host((host.as_str(), port))).await {
                Ok(Ok(it)) => it.map(|sa| sa.ip()).collect(),
                Ok(Err(e)) => return Err(ResolveError::Net(format!("{host}: {e}"))),
                Err(_) => return Err(ResolveError::Net(format!("{host}: dns timed out"))),
            }
        }
    };
    vet_addresses(&host, &addrs)
}

/// GET `url` through the address-pinned path, reading at most `max_bytes` of body.
/// Redirects are re-entered from the top (parse, resolve, vet) at most
/// [`MAX_HOPS`] times. Never holds any lock; every wait is bounded.
pub async fn pinned_get(url: &str, max_bytes: usize) -> Result<Fetched, ResolveError> {
    let mut url = Url::parse(url).map_err(|e| ResolveError::BadUrl(format!("not a url ({e})")))?;
    for _hop in 0..=MAX_HOPS {
        check_url(&url)?;
        let ip = resolve_host(&url).await?;
        let port = check_port(&url)?;
        let host = url.host_str().unwrap_or_default().to_string();
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .resolve(&host, SocketAddr::new(ip, port))
            .connect_timeout(CONNECT_BUDGET)
            .user_agent(concat!("hypodj/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| ResolveError::Net(e.to_string()))?;
        let send = client.get(url.clone()).header("Icy-MetaData", "1").send();
        let mut resp = match tokio::time::timeout(HEADERS_BUDGET, send).await {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => return Err(ResolveError::Net(format!("{host}: {e}"))),
            Err(_) => return Err(ResolveError::Net(format!("{host}: timed out"))),
        };
        let status = resp.status().as_u16();
        if resp.status().is_redirection() {
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| ResolveError::Net(format!("{host}: redirect without a location")))?;
            url = url.join(loc).map_err(|e| ResolveError::BadUrl(format!("redirect to a bad url ({e})")))?;
            continue;
        }
        if !resp.status().is_success() {
            return Err(ResolveError::Net(format!("{host}: http {status}")));
        }
        let h = resp.headers();
        let get = |k: &str| h.get(k).and_then(|v| v.to_str().ok()).map(str::to_string);
        let mut out = Fetched {
            url: Some(url.clone()),
            status,
            content_type: get("content-type"),
            content_length: get("content-length").and_then(|v| v.parse().ok()),
            icy_name: get("icy-name").filter(|n| !n.trim().is_empty()),
            icy: h.keys().any(|k| k.as_str().starts_with("icy-")),
            icy_br: get("icy-br"),
            body: Vec::new(),
        };
        let deadline = tokio::time::Instant::now() + BODY_BUDGET;
        while out.body.len() < max_bytes {
            match tokio::time::timeout_at(deadline, resp.chunk()).await {
                Ok(Ok(Some(c))) => {
                    let room = max_bytes - out.body.len();
                    out.body.extend_from_slice(&c[..c.len().min(room)]);
                }
                Ok(Ok(None)) | Err(_) => break,
                Ok(Err(e)) if out.body.is_empty() => {
                    return Err(ResolveError::Net(format!("{host}: {e}")))
                }
                Ok(Err(_)) => break,
            }
        }
        return Ok(out);
    }
    Err(ResolveError::Net(format!("more than {MAX_HOPS} redirects")))
}

// ── pure parsers ───────────────────────────────────────────────────────────────

/// One embedded site template. Adding a site is one row.
pub struct SiteTemplate {
    /// Exact host (a `www.` prefix is ignored when matching).
    pub host: &'static str,
    /// Path prefix; the next path segment is the service id.
    pub path_prefix: &'static str,
    /// Stream URL with `{id}`.
    pub stream: &'static str,
    /// JSON endpoint with `{id}` whose `long_title` names the station.
    pub name_api: &'static str,
}

/// The template table (doc 3.5 rung 1). The stable BBC master, never the
/// `akamaized.net/pool_<n>` URL it points at; the `nonuk` 96k variant is what
/// the BBC serves outside the UK.
pub const SITES: &[SiteTemplate] = &[SiteTemplate {
    host: "bbc.co.uk",
    path_prefix: "/sounds/play/live/",
    stream: "https://a.files.bbci.co.uk/ms6/live/3441A116-B12E-4D2F-ACA8-C1984642FA4B/audio/simulcast/hls/nonuk/pc_hd_abr_v2/ak/{id}.m3u8",
    name_api: "https://rms.api.bbc.co.uk/v2/networks/{id}",
}];

/// PURE. The matching template and the service id it captured.
pub fn match_site(url: &Url) -> Option<(&'static SiteTemplate, String)> {
    let host = url.host_str()?.trim_start_matches("www.");
    SITES.iter().find_map(|t| {
        if host != t.host {
            return None;
        }
        let rest = url.path().strip_prefix(t.path_prefix)?;
        let id = rest.split('/').next().unwrap_or_default();
        let ok = !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        ok.then(|| (t, id.to_string()))
    })
}

/// PURE. `long_title` out of a BBC networks API document.
pub fn rms_long_title(json: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    v.get("long_title")?.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

/// A parsed HLS playlist.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Hls {
    /// `(uri, bandwidth, codecs)` for each `#EXT-X-STREAM-INF` (a master playlist).
    pub variants: Vec<(String, Option<u64>, Option<String>)>,
    /// Media segment URIs (a media playlist).
    pub segments: Vec<String>,
    /// `#EXT-X-ENDLIST` present: a finite recording, not a live stream.
    pub endlist: bool,
}

/// PURE. Parse an HLS playlist; `None` when the text is not one.
pub fn parse_hls(text: &str) -> Option<Hls> {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    if lines.next()? != "#EXTM3U" || !text.contains("#EXT-X-") {
        return None;
    }
    let mut out = Hls::default();
    let mut pending: Option<(Option<u64>, Option<String>)> = None;
    for l in lines {
        if let Some(attrs) = l.strip_prefix("#EXT-X-STREAM-INF:") {
            pending = Some((hls_attr(attrs, "BANDWIDTH").and_then(|b| b.parse().ok()), hls_attr(attrs, "CODECS")));
        } else if l == "#EXT-X-ENDLIST" {
            out.endlist = true;
        } else if !l.starts_with('#') {
            match pending.take() {
                Some((bw, codecs)) => out.variants.push((l.to_string(), bw, codecs)),
                None => out.segments.push(l.to_string()),
            }
        }
    }
    Some(out)
}

fn hls_attr(attrs: &str, key: &str) -> Option<String> {
    // Attribute lists are comma separated, but a quoted value may hold commas.
    let mut rest = attrs;
    while !rest.is_empty() {
        let (k, after) = rest.split_once('=')?;
        let (val, next) = if let Some(q) = after.strip_prefix('"') {
            let end = q.find('"')?;
            (&q[..end], q[end + 1..].trim_start_matches(','))
        } else {
            match after.split_once(',') {
                Some((v, n)) => (v, n),
                None => (after, ""),
            }
        };
        if k.trim() == key {
            return Some(val.to_string());
        }
        rest = next;
    }
    None
}

/// PURE. Entries of a `.pls` (`FileN=`, in N order) with `Title1` if present.
pub fn parse_pls(text: &str) -> (Vec<String>, Option<String>) {
    let mut files: Vec<(u32, String)> = Vec::new();
    let mut title = None;
    for l in text.lines().map(str::trim) {
        let Some((k, v)) = l.split_once('=') else { continue };
        let k = k.trim().to_ascii_lowercase();
        if let Some(n) = k.strip_prefix("file").and_then(|n| n.parse().ok()) {
            files.push((n, v.trim().to_string()));
        } else if k == "title1" && !v.trim().is_empty() {
            title = Some(v.trim().to_string());
        }
    }
    files.sort_by_key(|(n, _)| *n);
    (files.into_iter().map(|(_, f)| f).collect(), title)
}

/// PURE. Entries of a plain `.m3u` (every non-comment line).
pub fn parse_m3u(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect()
}

/// PURE. The registrable domain, approximated: the last two labels, or three when
/// the second-level label is a short public suffix (`co.uk`, `com.au`). Good
/// enough to keep a page scan on the page's own site; it never widens a fetch,
/// because every derived URL still goes through [`pinned_get`].
pub fn registrable_domain(host: &str) -> String {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 {
        return host;
    }
    let n = labels.len();
    let sld = labels[n - 2];
    let take = if n >= 3 && labels[n - 1].len() == 2 && matches!(sld, "co" | "com" | "org" | "net" | "ac" | "gov" | "edu" | "or" | "ne")
    {
        3
    } else {
        2
    };
    labels[n - take..].join(".")
}

const STREAM_EXTS: &[&str] = &[".m3u8", ".aac", ".mp3", ".pls", ".m3u", ".ogg", ".opus"];

/// PURE. Stream candidates in an HTML page, in page order: `og:audio`, then
/// `<audio src>` / `<source src>`, then literal stream URLs. Only those on `base`'s
/// registrable domain survive; relative links resolve against `base`.
pub fn scan_html(base: &Url, html: &str) -> Vec<Url> {
    let lower = html.to_ascii_lowercase();
    let mut raw: Vec<String> = Vec::new();
    // og:audio / og:audio:url / og:audio:secure_url meta content.
    for (i, _) in lower.match_indices("og:audio") {
        let tag_end = lower[i..].find('>').map(|e| i + e).unwrap_or(lower.len());
        let tag_start = lower[..i].rfind('<').unwrap_or(0);
        if let Some(v) = attr_value(&html[tag_start..tag_end], &lower[tag_start..tag_end], "content") {
            raw.push(v);
        }
    }
    for tag in ["<audio", "<source"] {
        for (i, _) in lower.match_indices(tag) {
            let tag_end = lower[i..].find('>').map(|e| i + e).unwrap_or(lower.len());
            if let Some(v) = attr_value(&html[i..tag_end], &lower[i..tag_end], "src") {
                raw.push(v);
            }
        }
    }
    for (i, _) in lower.match_indices("http") {
        let tail = &html[i..];
        let end = tail
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '\\' | ')'))
            .unwrap_or(tail.len());
        let cand = &tail[..end];
        let path = cand.split(['?', '#']).next().unwrap_or(cand).to_ascii_lowercase();
        if STREAM_EXTS.iter().any(|e| path.ends_with(e)) {
            raw.push(cand.to_string());
        }
    }
    let site = base.host_str().map(registrable_domain);
    let mut out: Vec<Url> = Vec::new();
    for r in raw {
        let Ok(u) = base.join(&r.replace("&amp;", "&")) else { continue };
        if !matches!(u.scheme(), "http" | "https") {
            continue;
        }
        if u.host_str().map(registrable_domain) != site {
            continue;
        }
        if !out.contains(&u) {
            out.push(u);
        }
    }
    out
}

fn attr_value(tag: &str, lower: &str, name: &str) -> Option<String> {
    let mut from = 0;
    while let Some(p) = lower[from..].find(name) {
        let at = from + p;
        from = at + name.len();
        let before_ok = at == 0 || lower.as_bytes()[at - 1].is_ascii_whitespace();
        let rest = lower[from..].trim_start();
        if !before_ok || !rest.starts_with('=') {
            continue;
        }
        let off = tag.len() - rest.len() + 1;
        let v = tag[off..].trim_start();
        let (q, body) = match v.chars().next()? {
            c @ ('"' | '\'') => (Some(c), &v[1..]),
            _ => (None, v),
        };
        let end = match q {
            Some(c) => body.find(c)?,
            None => body.find(|c: char| c.is_whitespace() || c == '>').unwrap_or(body.len()),
        };
        return Some(body[..end].to_string());
    }
    None
}

/// What a probed body turned out to be.
#[derive(Debug, Clone, PartialEq)]
pub enum Probed {
    /// Continuous audio (no length, or ICY).
    Audio,
    /// An HLS playlist.
    Hls(Hls),
    /// A `.pls` / `.m3u` playlist: its entries and a title if it has one.
    List(Vec<String>, Option<String>),
    /// A web page.
    Html,
    /// Something finite (a file with a length, a recording) or unrecognised.
    Other,
}

/// PURE. Classify a fetched body (doc 3.2 step 3).
pub fn classify(f: &Fetched) -> Probed {
    let ct = f.content_type.as_deref().unwrap_or("").to_ascii_lowercase();
    let path = f.url.as_ref().map(|u| u.path().to_ascii_lowercase()).unwrap_or_default();
    let text = std::str::from_utf8(&f.body).ok();
    if ct.contains("mpegurl") || path.ends_with(".m3u8") || text.is_some_and(|t| t.trim_start().starts_with("#EXTM3U")) {
        if let Some(h) = text.and_then(parse_hls) {
            return Probed::Hls(h);
        }
        if let Some(t) = text {
            let e = parse_m3u(t);
            if !e.is_empty() {
                return Probed::List(e, None);
            }
        }
    }
    if ct.contains("scpls") || path.ends_with(".pls") {
        if let Some(t) = text {
            let (e, title) = parse_pls(t);
            if !e.is_empty() {
                return Probed::List(e, title);
            }
        }
    }
    if ct.starts_with("audio/") || ct == "application/ogg" || f.icy {
        if f.icy || f.content_length.is_none() {
            return Probed::Audio;
        }
        return Probed::Other;
    }
    if ct.starts_with("text/html") || ct.starts_with("application/xhtml") {
        return Probed::Html;
    }
    if path.ends_with(".m3u") {
        if let Some(t) = text {
            let e = parse_m3u(t);
            if !e.is_empty() {
                return Probed::List(e, None);
            }
        }
    }
    Probed::Other
}

/// PURE. A short codec word from a content type or an HLS `CODECS` value.
fn codec_word(s: &str) -> Option<&'static str> {
    let s = s.to_ascii_lowercase();
    if s.contains("mp4a") || s.contains("aac") {
        Some("AAC")
    } else if s.contains("mpeg") || s.contains("mp3") {
        Some("MP3")
    } else if s.contains("opus") {
        Some("Opus")
    } else if s.contains("ogg") || s.contains("vorbis") {
        Some("Ogg")
    } else if s.contains("flac") {
        Some("FLAC")
    } else {
        None
    }
}

// ── the ladder ─────────────────────────────────────────────────────────────────

/// A station ready to echo and save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    /// The URL to save (name-based, stable).
    pub stream_url: String,
    pub name: String,
    /// What the probe saw, for the echo: `HLS, AAC 101k`.
    pub describe: String,
}

/// Prove an HLS URL is live and playing: the playlist parses (following the first
/// variant of a master), it has no `ENDLIST`, and its first segment yields bytes.
async fn probe_hls(url: &Url, hls: Hls) -> Result<String, ResolveError> {
    let (media_url, media, bw, codecs) = if let Some((v, bw, codecs)) = hls.variants.first().cloned() {
        let vu = url.join(&v).map_err(|e| ResolveError::NotFound(format!("bad variant ({e})")))?;
        let f = pinned_get(vu.as_str(), PROBE_BYTES).await?;
        let base = f.url.clone().unwrap_or(vu);
        let m = std::str::from_utf8(&f.body)
            .ok()
            .and_then(parse_hls)
            .ok_or_else(|| ResolveError::NotFound("the variant playlist did not parse".into()))?;
        (base, m, bw, codecs)
    } else {
        (url.clone(), hls, None, None)
    };
    if media.endlist {
        return Err(ResolveError::NotFound("that is a recording, not a live stream".into()));
    }
    let seg = media
        .segments
        .first()
        .ok_or_else(|| ResolveError::NotFound("the playlist has no segments".into()))?;
    let su = media_url.join(seg).map_err(|e| ResolveError::NotFound(format!("bad segment ({e})")))?;
    let f = pinned_get(su.as_str(), AUDIO_BYTES).await?;
    if f.body.is_empty() {
        return Err(ResolveError::NotFound("no audio arrived".into()));
    }
    let mut d = String::from("HLS");
    if let Some(c) = codecs.as_deref().and_then(codec_word) {
        d.push_str(&format!(", {c}"));
    }
    if let Some(bw) = bw {
        d.push_str(&format!(" {}k", bw / 1000));
    }
    Ok(d)
}

/// The URL is itself a stream (rung 2), possibly behind one playlist hop.
/// `Ok(None)` = reachable but not a stream (an HTML page or a file).
async fn as_stream(url: &str, depth: u8) -> Result<Option<(Resolved, Probed)>, ResolveError> {
    let f = pinned_get(url, PROBE_BYTES).await?;
    let final_url = f.url.clone().ok_or_else(|| ResolveError::Net("no url".into()))?;
    let host = final_url.host_str().unwrap_or_default().to_string();
    let p = classify(&f);
    match p.clone() {
        Probed::Audio => {
            if f.body.is_empty() {
                return Err(ResolveError::NotFound("no audio arrived".into()));
            }
            let mut d = f.content_type.as_deref().and_then(codec_word).unwrap_or("audio").to_string();
            if let Some(br) = &f.icy_br {
                d.push_str(&format!(" {}k", br.trim()));
            }
            let name = f.icy_name.clone().unwrap_or(host);
            Ok(Some((Resolved { stream_url: url.to_string(), name, describe: d }, p)))
        }
        Probed::Hls(h) => {
            let d = probe_hls(&final_url, h).await?;
            Ok(Some((Resolved { stream_url: url.to_string(), name: host, describe: d }, p)))
        }
        Probed::List(entries, title) => {
            if depth > 0 {
                return Err(ResolveError::NotFound("a playlist inside a playlist".into()));
            }
            let first = entries.first().ok_or_else(|| ResolveError::NotFound("an empty playlist".into()))?;
            let entry = final_url.join(first).map_err(|e| ResolveError::NotFound(format!("bad entry ({e})")))?;
            match Box::pin(as_stream(entry.as_str(), depth + 1)).await? {
                Some((mut r, _)) => {
                    if let Some(t) = title {
                        r.name = t;
                    }
                    Ok(Some((r, p)))
                }
                None => Err(ResolveError::NotFound("the playlist's first entry is not a stream".into())),
            }
        }
        Probed::Html | Probed::Other => Ok(None),
    }
}

/// Walk the ladder for `url`. `page_scan` lets rung 3 run (the sentence said
/// radio / station / stream). The result is probed: something played.
pub async fn resolve(url: &Url, page_scan: bool) -> Result<Resolved, ResolveError> {
    check_url(url)?;
    if let Some((t, id)) = match_site(url) {
        let stream = t.stream.replace("{id}", &id);
        let f = pinned_get(&stream, PROBE_BYTES).await?;
        let base = f.url.clone().unwrap_or_else(|| Url::parse(&stream).expect("template url"));
        let hls = std::str::from_utf8(&f.body)
            .ok()
            .and_then(parse_hls)
            .ok_or_else(|| ResolveError::NotFound(format!("{id} is not a live BBC service")))?;
        let describe = probe_hls(&base, hls).await?;
        let name = match pinned_get(&t.name_api.replace("{id}", &id), PROBE_BYTES).await {
            Ok(f) => std::str::from_utf8(&f.body).ok().and_then(rms_long_title),
            Err(_) => None,
        }
        .unwrap_or_else(|| id.clone());
        return Ok(Resolved { stream_url: stream, name, describe });
    }
    if let Some((r, _)) = as_stream(url.as_str(), 0).await? {
        return Ok(r);
    }
    let host = url.host_str().unwrap_or_default().to_string();
    if !page_scan {
        return Err(ResolveError::BadUrl(format!("{host} is not a site I fetch from")));
    }
    let page = pinned_get(url.as_str(), PROBE_BYTES * 4).await?;
    let base = page.url.clone().unwrap_or_else(|| url.clone());
    let html = String::from_utf8_lossy(&page.body);
    for cand in scan_html(&base, &html).into_iter().take(3) {
        if let Ok(Some((mut r, _))) = as_stream(cand.as_str(), 0).await {
            if r.name == cand.host_str().unwrap_or_default() {
                r.name = host.clone();
            }
            return Ok(r);
        }
    }
    Err(ResolveError::NotFound(format!("no stream on {host}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RMS_1XTRA: &str = include_str!("../tests/fixtures/bbc-rms-bbc_1xtra-2026-12-04.json");
    const BBC_MASTER: &str = include_str!("../tests/fixtures/bbc-1xtra-master-2026-12-04.m3u8");
    const BBC_VARIANT: &str = include_str!("../tests/fixtures/bbc-1xtra-variant-2026-12-04.m3u8");

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn the_address_table() {
        let denied = [
            "127.0.0.1", "127.1.2.3", "::1", "0.0.0.0", "::", "10.0.0.1", "172.16.5.4", "192.168.1.1",
            "100.64.0.1", "100.127.255.254", "169.254.169.254", "fe80::1", "fc00::1", "fd12:3456::1",
            "224.0.0.1", "ff02::1", "255.255.255.255", "192.0.2.1", "198.51.100.7", "203.0.113.9",
            "2001:db8::1", "::ffff:127.0.0.1", "::ffff:10.0.0.1", "::ffff:100.100.1.1", "64:ff9b::7f00:1",
            "64:ff9b::a00:1", "::127.0.0.1", "198.18.0.1", "240.0.0.1", "0.1.2.3", "192.0.0.8",
        ];
        for d in denied {
            assert!(!is_global(ip(d)), "{d} must be denied");
        }
        let allowed = [
            "1.1.1.1", "8.8.8.8", "212.58.244.1", "100.128.0.1", "100.63.255.255", "172.32.0.1",
            "2a00:1450:4003::1", "2606:4700::1111", "::ffff:8.8.8.8", "64:ff9b::808:808",
        ];
        for a in allowed {
            assert!(is_global(ip(a)), "{a} must be allowed");
        }
    }

    #[test]
    fn one_bad_answer_rejects_the_whole_name() {
        let r = vet_addresses("mixed.example", &[ip("93.184.216.34"), ip("127.0.0.1")]);
        assert_eq!(r, Err(ResolveError::Local("mixed.example".into())));
        assert_eq!(r.unwrap_err().to_string(), "refused: mixed.example resolves to a local address");
        assert!(matches!(vet_addresses("nx.example", &[]), Err(ResolveError::Net(_))));
        assert_eq!(vet_addresses("ok.example", &[ip("93.184.216.34")]), Ok(ip("93.184.216.34")));
    }

    #[test]
    fn url_shape_rules() {
        let u = |s: &str| Url::parse(s).unwrap();
        assert!(check_url(&u("https://a.example/x")).is_ok());
        assert!(check_url(&u("ftp://a.example/x")).is_err());
        assert!(check_url(&u("file:///etc/passwd")).is_err());
        assert!(check_url(&u("http://me:pw@a.example/")).is_err());
        assert_eq!(check_port(&u("https://a.example/")), Ok(443));
        assert_eq!(check_port(&u("http://a.example:80/")), Ok(80));
        assert!(check_port(&u("http://a.example:6600/")).is_err());
    }

    #[tokio::test]
    async fn a_literal_local_address_is_refused_without_any_network() {
        for u in ["http://127.0.0.1/", "http://[::1]/", "http://[::ffff:127.0.0.1]/", "http://10.1.1.1:6600/"] {
            let e = pinned_get(u, 16).await.unwrap_err();
            assert!(matches!(e, ResolveError::Local(_)), "{u}: {e:?}");
        }
    }

    #[test]
    fn bbc_template_and_name() {
        let u = Url::parse("https://www.bbc.co.uk/sounds/play/live/bbc_1xtra").unwrap();
        let (t, id) = match_site(&u).expect("bbc live page");
        assert_eq!(id, "bbc_1xtra");
        assert_eq!(
            t.stream.replace("{id}", &id),
            "https://a.files.bbci.co.uk/ms6/live/3441A116-B12E-4D2F-ACA8-C1984642FA4B/audio/simulcast/hls/nonuk/pc_hd_abr_v2/ak/bbc_1xtra.m3u8"
        );
        assert!(match_site(&Url::parse("https://www.bbc.co.uk/sounds/play/m0012345").unwrap()).is_none());
        assert!(match_site(&Url::parse("https://evil.example/sounds/play/live/bbc_1xtra").unwrap()).is_none());
        assert_eq!(rms_long_title(RMS_1XTRA).as_deref(), Some("BBC Radio 1Xtra"));
        assert_eq!(rms_long_title("{}"), None);
    }

    #[test]
    fn hls_master_and_live_media() {
        let m = parse_hls(BBC_MASTER).expect("master");
        assert_eq!(m.variants.len(), 1);
        assert_eq!(m.variants[0].1, Some(101760));
        assert_eq!(m.variants[0].2.as_deref(), Some("mp4a.40.5"));
        assert!(m.variants[0].0.contains("bbc_1xtra-audio%3d96000"));
        let v = parse_hls(BBC_VARIANT).expect("media");
        assert!(!v.endlist, "live");
        assert_eq!(v.segments.first().map(String::as_str), Some("bbc_1xtra-audio=96000-280690315.ts"));
        assert!(parse_hls("#EXTM3U\n#EXTINF:-1,x\nhttp://a/b.mp3\n").is_none(), "plain m3u is not HLS");
        let vod = parse_hls("#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6,\na.ts\n#EXT-X-ENDLIST\n").unwrap();
        assert!(vod.endlist);
    }

    #[test]
    fn pls_and_m3u() {
        let (e, t) = parse_pls("[playlist]\nFile2=http://b/2\nFile1=http://a/1\nTitle1=Radio X\nNumberOfEntries=2\n");
        assert_eq!(e, vec!["http://a/1", "http://b/2"]);
        assert_eq!(t.as_deref(), Some("Radio X"));
        assert_eq!(parse_m3u("#EXTM3U\n#EXTINF:-1,X\nhttp://s/live.mp3\n\n"), vec!["http://s/live.mp3"]);
    }

    #[test]
    fn classify_bodies() {
        let f = |ct: Option<&str>, len: Option<u64>, icy: bool, path: &str, body: &str| Fetched {
            url: Some(Url::parse(&format!("https://s.example{path}")).unwrap()),
            content_type: ct.map(str::to_string),
            content_length: len,
            icy,
            body: body.as_bytes().to_vec(),
            ..Default::default()
        };
        assert_eq!(classify(&f(Some("audio/mpeg"), None, false, "/live", "ID3")), Probed::Audio);
        assert_eq!(classify(&f(Some("audio/mpeg"), Some(5_000_000), false, "/song.mp3", "ID3")), Probed::Other);
        assert_eq!(classify(&f(Some("audio/aacp"), Some(9), true, "/s", "x")), Probed::Audio, "ICY wins");
        assert!(matches!(classify(&f(Some("application/x-mpegurl"), None, false, "/m", BBC_MASTER)), Probed::Hls(_)));
        assert!(matches!(
            classify(&f(Some("audio/x-scpls"), None, false, "/l", "[playlist]\nFile1=http://a/1\n")),
            Probed::List(..)
        ));
        assert!(matches!(
            classify(&f(Some("text/plain"), None, false, "/x.m3u", "http://a/1\n")),
            Probed::List(..)
        ));
        assert_eq!(classify(&f(Some("text/html; charset=utf-8"), None, false, "/", "<html>")), Probed::Html);
    }

    #[test]
    fn page_scan_stays_on_the_same_site() {
        let base = Url::parse("https://www.radio.example.co.uk/listen").unwrap();
        let html = r#"<html><head><meta property="og:audio" content="https://stream.radio.example.co.uk/live.mp3"></head>
<body><audio src="/hls/live.m3u8"></audio>
<script>var s = "https://cdn.evil.example/steal.mp3"; var t='https://radio.example.co.uk/a.aac?x=1';</script>
<a href="https://radio.example.co.uk/about.html">x</a></body></html>"#;
        let got: Vec<String> = scan_html(&base, html).into_iter().map(|u| u.to_string()).collect();
        assert_eq!(
            got,
            vec![
                "https://stream.radio.example.co.uk/live.mp3",
                "https://www.radio.example.co.uk/hls/live.m3u8",
                "https://radio.example.co.uk/a.aac?x=1",
            ]
        );
        assert_eq!(registrable_domain("a.files.bbci.co.uk"), "bbci.co.uk");
        assert_eq!(registrable_domain("www.nts.live"), "nts.live");
    }

    #[test]
    fn errors_read_as_one_plain_line() {
        assert_eq!(ResolveError::Local("localtest.me".into()).to_string(), "refused: localtest.me resolves to a local address");
        assert!(ResolveError::NotFound("no stream on x".into()).to_string().contains("stations suggest"));
    }
}
