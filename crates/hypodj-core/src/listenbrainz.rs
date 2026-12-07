//! The ListenBrainz Labs similarity client: the key-free "people who play X also
//! play Y" signal that replaces Last.fm behind the similar walk
//! (docs/design/similar-source.md, [`crate::similar`] rung 3).
//!
//! Two endpoints, both public and unauthenticated:
//! - `similar-recordings/json?recording_mbids=<mbid>` - recordings, by recording MBID;
//! - `similar-artists/json?artist_mbids=<mbid>` - artists, by artist MBID.
//!
//! What this sends is ONE MusicBrainz id per ask and a generic User-Agent naming
//! hypodj (no account, no email, no listening history). What keeps it polite and
//! fast offline:
//! - a per-seed CACHE under the state dir with a TTL, so a seed is asked once a week
//!   at most (a stale entry is still served when the network fails);
//! - a RATE gate: at least [`MIN_INTERVAL`] between requests;
//! - an OFFLINE gate: a transport failure closes the client for [`OFFLINE_BACKOFF`],
//!   during which every uncached ask returns at once instead of waiting on a timeout.
//!
//! Time is tokio's (`tokio::time::Instant`, fake under `start_paused`) for the gates
//! and [`crate::clock::civil_now`] for the persisted cache stamps, so every rule is
//! tested on a fake clock.

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::time::Instant;

/// The recording-similarity model. One of the server's permitted enum values
/// (a wrong one is a 400); chosen for the widest window of listening data.
pub const RECORDING_ALGORITHM: &str =
    "session_based_days_9000_session_300_contribution_5_threshold_15_limit_50_skip_30";
/// The artist-similarity model (the one probed in docs/design/similar-source.md).
pub const ARTIST_ALGORITHM: &str =
    "session_based_days_7500_session_300_contribution_5_threshold_10_limit_100_filter_True_skip_30";
pub const BASE: &str = "https://labs.api.listenbrainz.org";
/// How long a cached answer is fresh. Similarity data is rebuilt rarely upstream.
pub const CACHE_TTL: Duration = Duration::from_secs(7 * 24 * 3600);
/// The least time between two requests.
pub const MIN_INTERVAL: Duration = Duration::from_secs(1);
/// After a transport failure, uncached asks fail fast for this long.
pub const OFFLINE_BACKOFF: Duration = Duration::from_secs(5 * 60);
/// After a 429/503, wait this long unless the server says otherwise.
pub const THROTTLE_BACKOFF: Duration = Duration::from_secs(60);
/// One request's whole budget. The walk is interactive; a slow answer is no answer.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(4);

/// Generic, identifies the software only.
pub fn user_agent() -> String {
    format!("hypodj/{} (+https://github.com/FamiliarTools/hypodj)", env!("CARGO_PKG_VERSION"))
}

/// One similar recording.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LbRecording {
    pub mbid: String,
    pub title: String,
    pub artist: String,
}

/// One similar artist.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LbArtist {
    pub mbid: String,
    pub name: String,
}

#[derive(Deserialize)]
struct WireRecording {
    recording_mbid: Option<String>,
    recording_name: Option<String>,
    artist_credit_name: Option<String>,
}

#[derive(Deserialize)]
struct WireArtist {
    artist_mbid: Option<String>,
    name: Option<String>,
}

/// Parse a `similar-recordings` body (a JSON array, best first). Rows missing a
/// title or artist are dropped; a non-array is `None`.
pub fn parse_recordings(body: &str) -> Option<Vec<LbRecording>> {
    let rows: Vec<WireRecording> = serde_json::from_str(body).ok()?;
    Some(
        rows.into_iter()
            .filter_map(|r| {
                let title = r.recording_name.filter(|t| !t.trim().is_empty())?;
                let artist = r.artist_credit_name.filter(|a| !a.trim().is_empty())?;
                Some(LbRecording { mbid: r.recording_mbid.unwrap_or_default(), title, artist })
            })
            .collect(),
    )
}

/// Parse a `similar-artists` body (a JSON array, best first).
pub fn parse_artists(body: &str) -> Option<Vec<LbArtist>> {
    let rows: Vec<WireArtist> = serde_json::from_str(body).ok()?;
    Some(
        rows.into_iter()
            .filter_map(|r| {
                let name = r.name.filter(|n| !n.trim().is_empty())?;
                Some(LbArtist { mbid: r.artist_mbid.unwrap_or_default(), name })
            })
            .collect(),
    )
}

/// A MusicBrainz id is a UUID. Checked before it reaches a URL or a cache file name,
/// so a tag value can neither inject a query nor walk out of the cache directory.
pub fn is_mbid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// The one spelling of an MBID: validated, then lowercased, so `ABC..` and `abc..`
/// are one seed (one URL, one cache file).
fn canonical_mbid(s: &str) -> Result<String, LbError> {
    if is_mbid(s) {
        Ok(s.to_ascii_lowercase())
    } else {
        Err(LbError::BadId)
    }
}

/// Why an ask produced nothing.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LbError {
    #[error("not a MusicBrainz id")]
    BadId,
    #[error("offline (a recent request failed; retrying later)")]
    Offline,
    #[error("rate limited by ListenBrainz")]
    Throttled,
    #[error("request failed: {0}")]
    Transport(String),
    #[error("ListenBrainz answered HTTP {0}")]
    Status(u16),
    #[error("unparseable ListenBrainz answer")]
    Parse,
}

/// The one network call, behind a trait so the gates are tested without a network.
#[allow(async_fn_in_trait)]
pub trait Fetch: Send + Sync {
    /// GET `url`; `Ok((status, body))` for any HTTP answer, `Err` for a transport failure.
    async fn get(&self, url: &str) -> Result<(u16, String), String>;
}

/// The real fetcher.
pub struct Http(reqwest::Client, hypodj_setup::egress::Gatekeeper);

impl Http {
    /// The real fetcher, gated by `egress` (docs/design/egress.md).
    pub fn new(egress: hypodj_setup::egress::Gatekeeper) -> Self {
        let c = reqwest::Client::builder()
            .user_agent(user_agent())
            .timeout(REQUEST_TIMEOUT)
            .connect_timeout(REQUEST_TIMEOUT)
            // The endpoint is fixed and answers directly: never follow a redirect
            // (to another host or otherwise) and never speak plain HTTP.
            .redirect(reqwest::redirect::Policy::none())
            .https_only(true)
            .build()
            .unwrap_or_default();
        Http(c, egress)
    }
}

/// The most of an answer that is ever held in memory. A similar list is a few tens
/// of KB; anything past this is refused, not truncated into unparseable JSON.
pub const MAX_BODY_BYTES: usize = 2 << 20;

impl Fetch for Http {
    async fn get(&self, url: &str) -> Result<(u16, String), String> {
        // THE EGRESS GATE (docs/design/egress.md): no connection unless turned on.
        self.1.gate(hypodj_setup::egress::LISTENBRAINZ).map_err(|r| r.sentence)?;
        let mut r = self.0.get(url).send().await.map_err(|e| e.without_url().to_string())?;
        let status = r.status().as_u16();
        if r.content_length().is_some_and(|n| n > MAX_BODY_BYTES as u64) {
            return Err("answer too large".into());
        }
        // Streamed with a hard cap: the body is never read whole before the check.
        let mut body: Vec<u8> = Vec::new();
        while let Some(chunk) = r.chunk().await.map_err(|e| e.without_url().to_string())? {
            if body.len() + chunk.len() > MAX_BODY_BYTES {
                return Err("answer too large".into());
            }
            body.extend_from_slice(&chunk);
        }
        Ok((status, String::from_utf8_lossy(&body).into_owned()))
    }
}

#[derive(Serialize, Deserialize)]
struct CacheFile {
    /// Unix seconds (civil) the answer was fetched.
    fetched: i64,
    /// The raw answer body, re-parsed on read (one parser for wire and cache).
    body: String,
}

#[derive(Default)]
struct Gate {
    next_allowed: Option<Instant>,
    closed_until: Option<Instant>,
}

/// Where an answer came from (evidence for `why`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Network,
    Cache,
    StaleCache,
}

/// The client. Cheap to share behind an `Arc`.
pub struct ListenBrainz<F: Fetch = Http> {
    fetch: F,
    base: String,
    cache_dir: Option<PathBuf>,
    gate: tokio::sync::Mutex<Gate>,
}

impl ListenBrainz<Http> {
    /// The production client; `cache_dir` is `<state_dir>/listenbrainz` (created on
    /// first write), `None` for no persistence.
    pub fn new(cache_dir: Option<PathBuf>, egress: hypodj_setup::egress::Gatekeeper) -> Self {
        Self::with_fetch(Http::new(egress), BASE.to_string(), cache_dir)
    }
}

impl<F: Fetch> ListenBrainz<F> {
    pub fn with_fetch(fetch: F, base: String, cache_dir: Option<PathBuf>) -> Self {
        ListenBrainz { fetch, base, cache_dir, gate: tokio::sync::Mutex::new(Gate::default()) }
    }

    pub async fn similar_recordings(&self, mbid: &str) -> Result<(Vec<LbRecording>, Origin), LbError> {
        let mbid = &canonical_mbid(mbid)?;
        let url = format!(
            "{}/similar-recordings/json?recording_mbids={mbid}&algorithm={RECORDING_ALGORITHM}",
            self.base
        );
        let (body, origin) = self.ask("recording", mbid, &url).await?;
        Ok((parse_recordings(&body).ok_or(LbError::Parse)?, origin))
    }

    pub async fn similar_artists(&self, mbid: &str) -> Result<(Vec<LbArtist>, Origin), LbError> {
        let mbid = &canonical_mbid(mbid)?;
        let url = format!(
            "{}/similar-artists/json?artist_mbids={mbid}&algorithm={ARTIST_ALGORITHM}",
            self.base
        );
        let (body, origin) = self.ask("artist", mbid, &url).await?;
        Ok((parse_artists(&body).ok_or(LbError::Parse)?, origin))
    }

    fn cache_path(&self, kind: &str, mbid: &str) -> Option<PathBuf> {
        self.cache_dir.as_ref().map(|d| d.join(format!("{kind}-{mbid}.json")))
    }

    async fn read_cache(&self, kind: &str, mbid: &str) -> Option<(String, bool)> {
        let path = self.cache_path(kind, mbid)?;
        let raw = tokio::fs::read_to_string(path).await.ok()?;
        let c: CacheFile = serde_json::from_str(&raw).ok()?;
        let age = crate::clock::civil_now().timestamp().saturating_sub(c.fetched);
        let fresh = age >= 0 && (age as u64) < CACHE_TTL.as_secs();
        Some((c.body, fresh))
    }

    async fn write_cache(&self, kind: &str, mbid: &str, body: &str) {
        let Some(path) = self.cache_path(kind, mbid) else { return };
        let c = CacheFile { fetched: crate::clock::civil_now().timestamp(), body: body.to_string() };
        let Ok(json) = serde_json::to_string(&c) else { return };
        let tmp = path.with_extension("json.tmp");
        if let Some(dir) = path.parent() {
            let _ = tokio::fs::create_dir_all(dir).await;
        }
        if tokio::fs::write(&tmp, json).await.is_ok() {
            let _ = tokio::fs::rename(&tmp, &path).await;
        }
    }

    async fn ask(&self, kind: &str, mbid: &str, url: &str) -> Result<(String, Origin), LbError> {
        if !is_mbid(mbid) {
            return Err(LbError::BadId);
        }
        let cached = self.read_cache(kind, mbid).await;
        if let Some((body, true)) = &cached {
            return Ok((body.clone(), Origin::Cache));
        }
        let stale = cached.map(|(b, _)| b);
        let fallback = |e: LbError| match &stale {
            Some(b) => Ok((b.clone(), Origin::StaleCache)),
            None => Err(e),
        };
        // The gate is held across the request on purpose: it serialises requests,
        // which is what the rate rule means. A tokio mutex, never a std one.
        let mut g = self.gate.lock().await;
        // A concurrent ask for the same seed may have filled the cache while this
        // one waited for the gate: answer from it rather than ask twice.
        if let Some((body, true)) = self.read_cache(kind, mbid).await {
            return Ok((body, Origin::Cache));
        }
        let now = Instant::now();
        if g.closed_until.is_some_and(|t| now < t) {
            return fallback(LbError::Offline);
        }
        if let Some(t) = g.next_allowed {
            tokio::time::sleep_until(t).await;
        }
        g.next_allowed = Some(Instant::now() + MIN_INTERVAL);
        match self.fetch.get(url).await {
            Err(e) => {
                g.closed_until = Some(Instant::now() + OFFLINE_BACKOFF);
                fallback(LbError::Transport(e))
            }
            Ok((429 | 503, _)) => {
                g.closed_until = Some(Instant::now() + THROTTLE_BACKOFF);
                fallback(LbError::Throttled)
            }
            Ok((200, body)) => {
                if parse_recordings(&body).is_none() && parse_artists(&body).is_none() {
                    return fallback(LbError::Parse);
                }
                g.closed_until = None;
                // Written while still holding the gate, so a waiter re-checking the
                // cache above always sees it.
                self.write_cache(kind, mbid, &body).await;
                drop(g);
                Ok((body, Origin::Network))
            }
            Ok((s, _)) => fallback(LbError::Status(s)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    const RECS: &str = include_str!("../tests/fixtures/lb-similar-recordings-2026-11-30.json");
    const ARTISTS: &str = include_str!("../tests/fixtures/lb-similar-artists-2026-11-30.json");
    const SEED: &str = "b1a9c0e9-d987-4042-ae91-78d6a3267d69";

    #[test]
    fn parses_real_similar_recordings() {
        let r = parse_recordings(RECS).unwrap();
        assert_eq!(r.len(), 4);
        assert_eq!(r[0].title, "Stairway to Heaven");
        assert_eq!(r[0].artist, "Led Zeppelin");
        assert!(is_mbid(&r[0].mbid));
        assert_eq!(parse_recordings("[]").unwrap(), vec![]);
        assert!(parse_recordings("<html>").is_none());
    }

    #[test]
    fn parses_real_similar_artists() {
        let a = parse_artists(ARTISTS).unwrap();
        let names: Vec<&str> = a.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names[..3], ["Portishead", "Radiohead", "Air"]);
    }

    #[test]
    fn mbid_shape_is_checked() {
        assert!(is_mbid(SEED));
        assert!(!is_mbid("../../etc/passwd"));
        assert!(!is_mbid("b1a9c0e9-d987-4042-ae91-78d6a3267d6&x"));
        assert!(!is_mbid(""));
    }

    #[test]
    fn user_agent_names_only_the_software() {
        let ua = user_agent();
        assert!(ua.starts_with("hypodj/"));
        assert!(!ua.contains('@'));
    }

    /// Scripted fetcher: pops answers, records call instants.
    struct Script {
        answers: Mutex<Vec<Result<(u16, String), String>>>,
        calls: Mutex<Vec<Instant>>,
    }

    impl Script {
        fn new(mut a: Vec<Result<(u16, String), String>>) -> Self {
            a.reverse();
            Script { answers: Mutex::new(a), calls: Mutex::new(vec![]) }
        }
        fn calls(&self) -> usize {
            self.calls.lock().unwrap().len()
        }
    }

    impl Fetch for Script {
        async fn get(&self, _url: &str) -> Result<(u16, String), String> {
            self.calls.lock().unwrap().push(Instant::now());
            self.answers.lock().unwrap().pop().unwrap_or(Err("script exhausted".into()))
        }
    }

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hypodj-lb-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn ok(b: &str) -> Result<(u16, String), String> {
        Ok((200, b.to_string()))
    }

    #[tokio::test(start_paused = true)]
    async fn cache_serves_within_ttl_and_refetches_after() {
        let dir = tmpdir("ttl");
        let lb = ListenBrainz::with_fetch(Script::new(vec![ok(RECS), ok("[]")]), "x".into(), Some(dir.clone()));
        let (r, o) = lb.similar_recordings(SEED).await.unwrap();
        assert_eq!((r.len(), o), (4, Origin::Network));
        tokio::time::advance(CACHE_TTL - Duration::from_secs(60)).await;
        let (r, o) = lb.similar_recordings(SEED).await.unwrap();
        assert_eq!((r.len(), o), (4, Origin::Cache));
        assert_eq!(lb.fetch.calls(), 1);
        tokio::time::advance(Duration::from_secs(120)).await;
        let (r, o) = lb.similar_recordings(SEED).await.unwrap();
        assert_eq!((r.len(), o), (0, Origin::Network));
        assert_eq!(lb.fetch.calls(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(start_paused = true)]
    async fn requests_are_spaced_by_the_rate_gate() {
        let lb = ListenBrainz::with_fetch(Script::new(vec![ok("[]"), ok("[]"), ok("[]")]), "x".into(), None);
        let ids = [SEED, "8f6bd1e4-fbe1-4f50-aa9b-94c450ec0f11", "a74b1b7f-71a5-4011-9441-d0b5e4122711"];
        for id in ids {
            lb.similar_artists(id).await.unwrap();
        }
        let calls = lb.fetch.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 3);
        for w in calls.windows(2) {
            assert!(w[1] - w[0] >= MIN_INTERVAL, "requests closer than the rate gate");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_transport_failure_makes_later_asks_fail_fast_until_the_backoff_ends() {
        let lb = ListenBrainz::with_fetch(Script::new(vec![Err("dns".into()), ok("[]")]), "x".into(), None);
        assert!(matches!(lb.similar_artists(SEED).await, Err(LbError::Transport(_))));
        let t0 = Instant::now();
        assert_eq!(lb.similar_artists(SEED).await, Err(LbError::Offline));
        assert_eq!(Instant::now(), t0, "an offline ask never waits");
        assert_eq!(lb.fetch.calls(), 1);
        tokio::time::advance(OFFLINE_BACKOFF).await;
        assert!(lb.similar_artists(SEED).await.is_ok());
        assert_eq!(lb.fetch.calls(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_stale_cache_answers_when_the_network_does_not() {
        let dir = tmpdir("stale");
        let lb = ListenBrainz::with_fetch(
            Script::new(vec![ok(ARTISTS), Err("down".into()), Ok((429, String::new()))]),
            "x".into(),
            Some(dir.clone()),
        );
        lb.similar_artists(SEED).await.unwrap();
        tokio::time::advance(CACHE_TTL + Duration::from_secs(1)).await;
        let (a, o) = lb.similar_artists(SEED).await.unwrap();
        assert_eq!((a.len(), o), (5, Origin::StaleCache));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(start_paused = true)]
    async fn throttling_and_bad_ids_and_bad_bodies() {
        let lb = ListenBrainz::with_fetch(
            Script::new(vec![Ok((429, String::new())), ok("<html>"), Ok((500, String::new()))]),
            "x".into(),
            None,
        );
        assert_eq!(lb.similar_artists("nope").await, Err(LbError::BadId));
        assert_eq!(lb.fetch.calls(), 0, "a bad id never reaches the network");
        assert_eq!(lb.similar_artists(SEED).await, Err(LbError::Throttled));
        assert_eq!(lb.similar_artists(SEED).await, Err(LbError::Offline));
        tokio::time::advance(THROTTLE_BACKOFF).await;
        assert_eq!(lb.similar_artists(SEED).await, Err(LbError::Parse));
        assert_eq!(lb.similar_artists(SEED).await, Err(LbError::Status(500)));
    }

    // ADVERSARIAL: two concurrent asks for the same uncached seed.
    #[tokio::test(start_paused = true)]
    async fn adv_concurrent_same_seed_fetches_once() {
        let dir = tmpdir("adv-stampede");
        let lb = ListenBrainz::with_fetch(Script::new(vec![ok(RECS), ok(RECS)]), "x".into(), Some(dir.clone()));
        let (a, b) = tokio::join!(lb.similar_recordings(SEED), lb.similar_recordings(SEED));
        assert!(a.is_ok() && b.is_ok());
        let calls = lb.fetch.calls();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(calls, 1, "the same seed went to ListenBrainz {calls} times in one instant");
    }

    // ADVERSARIAL: the cache file name depends on hex case, so one MBID is two seeds.
    #[tokio::test(start_paused = true)]
    async fn adv_mbid_case_is_one_cache_entry() {
        let dir = tmpdir("adv-case");
        let lb = ListenBrainz::with_fetch(Script::new(vec![ok(RECS), ok(RECS)]), "x".into(), Some(dir.clone()));
        lb.similar_recordings(SEED).await.unwrap();
        let (_, o) = lb.similar_recordings(&SEED.to_ascii_uppercase()).await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(o, Origin::Cache, "uppercase spelling of the same MBID refetched");
    }
}
