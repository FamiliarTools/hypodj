//! Per-track-start STATION IDENTITY resolution (task lq54isr).
//!
//! The gap: a raw internet-radio [`crate::model::QueueEntry::Stream`] often has no
//! inherent name or cover - it plays fine but every surface (currentsong, the dj-gui
//! now-playing pane, the GNOME MPRIS widget) shows the raw URL and no art. Some
//! streams carry no ICY tags at all (the NTS mixtapes), so the sibling ICY overlay
//! (`jmrwr99`) and the on-demand songrec recognition (`f7vnd3i`) cannot name them.
//!
//! This module resolves a station/show IDENTITY (a display name + a cover image) for
//! such a stream from an OUTSIDE catalogue, keyed by the exact stream URL. It is one
//! of three INDEPENDENT writers into the qid-gated `State.station_identity` slot,
//! merged with the ICY (`stream_meta`) and recognized (`recognized_cover`) slots at
//! READ time - so there is no write race between them.
//!
//! The first (and, in slices P1-P3, only) provider is the NTS MIXTAPES catalogue:
//! `GET https://www.nts.live/api/v2/mixtapes` (no auth) returns every mixtape's
//! `audio_stream_endpoint`, `title`, and cover `media`. A playing URL is matched
//! against the endpoints by STRING EQUALITY (scheme-insensitive), never by parsing
//! the `mixtapeN` suffix - the alias-to-number map is non-sequential (the `poolside`
//! mixtape is `mixtape4`), so any arithmetic on the number would mis-identify.
//!
//! The catalogue is STATIC content, so the caller caches it long-TTL and the match
//! itself ([`match_nts_mixtape`]) is a PURE function over the fetched JSON + the URL,
//! unit-tested offline against a captured fixture.
//!
//! # Tier order (task r7ql64x P5)
//!
//! Every tier is a pure matcher here; the handler runs them off the playback spine and
//! MERGES the results field by field - a higher tier's name or image wins, a lower tier
//! only fills a field the higher ones left empty ([`merge`]):
//!
//! 1. CONFIG - a `[[stream]]` entry ([`match_config_stream`]): exact url, else the
//!    longest url prefix at a path boundary, else exact host. The user's own word, so
//!    it outranks everything, and it costs no network. A name AND a logo here short-
//!    circuit every remote tier.
//! 2. NTS - the live channel (`/api/v2/live`, re-resolved per show) or the mixtapes
//!    catalogue. Curated per-show name and art.
//! 3. NAVIDROME SAVED STATION - the `name` of the `getInternetRadioStations` row whose
//!    `streamUrl` equals the playing url ([`match_saved_station`]), list cached 60s.
//! 4. FAVICON - `https://<homePageUrl host>/favicon.ico` of that same saved station
//!    ([`favicon_url`]), image only, and only adopted after one bounded fetch through
//!    the remote cover path actually returned image bytes (which also warms the cover
//!    cache, so `albumart` serves it without a second fetch).
//!
//! The ICY `icy-name` sits BELOW all of these at read time (`currentsong` overwrites
//! `Name` with a resolved identity name).
//!
//! # Honest gaps (task r7ql64x P6)
//!
//! - Matching is by url string. A station reached through a redirecting or tokenised
//!   url (a `?sid=` session parameter, a playlist `.pls` that resolves elsewhere) only
//!   matches a config `url` written as a prefix of it, or a `host` entry.
//! - The Navidrome tier needs the stream to be QUEUED by its exact saved `streamUrl`;
//!   the same station added by a different url form is not recognised.
//! - The favicon is whatever `/favicon.ico` the homepage host serves: often 16 to 48
//!   px, sometimes absent, never the `<link rel=icon>` a page declares (parsing HTML is
//!   not cheap or bounded). Subsonic stations have no artwork field at all, so a
//!   station with no homepage and no config logo stays art-less.
//! - A config `logo` file is read when a client asks for art, not at load; a missing
//!   or oversized (> 2 MiB) file degrades to "no art" with nothing logged per request.
//! - NTS live rotation trusts `end_timestamp`; CloudFront can serve the previous show
//!   for a few minutes past a boundary (bounded retries cover it, not instantly).
//! - Resolution runs once per stream track-start. A `[[stream]]` edit or a renamed
//!   saved station shows on the next start, not mid-play.

use std::path::PathBuf;

use serde::Deserialize;

use crate::config::{StreamConfig, StreamLogo};
use crate::model::Station;

/// The NTS mixtapes catalogue endpoint (no auth). Static content; the caller fetches
/// it once behind a long-TTL cache and re-matches subsequent stream URLs against it.
pub const NTS_MIXTAPES_URL: &str = "https://www.nts.live/api/v2/mixtapes";

/// The cache key under which the caller stores the fetched NTS mixtapes catalogue JSON
/// (a single static document, so one fixed key).
pub const NTS_CATALOGUE_CACHE_KEY: &str = "nts/mixtapes";

/// Where a resolved [`StationIdentity`] came from, for provenance / priority. Only the
/// NTS mixtapes provider exists in slices P1-P3; the live-channel and configured-station
/// providers are clean follow-up seams (P4-P6). The mere PRESENCE of a resolved identity
/// means the URL was CLASSIFIED by a provider, so its name outranks a stream's empty
/// ICY name at read time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StationIdentitySource {
    /// Matched against the NTS `/api/v2/mixtapes` catalogue by `audio_stream_endpoint`.
    NtsMixtape,
    /// The show currently on an NTS LIVE channel, from `/api/v2/live` (task r7ql64x P4).
    /// Rotates per show, so the caller re-resolves at the show's `end_timestamp`.
    NtsLive,
    /// A `[[stream]]` config entry (task r7ql64x P5, the highest tier).
    Config,
    /// The name of a matching Navidrome saved internet-radio station.
    SavedStation,
    /// Only a favicon of a saved station's homepage.
    Favicon,
}

/// A resolved station/show identity for a raw stream: a display `name` and a cover
/// `image_url`, either of which may be absent (a provider might name a stream without a
/// cover, or vice versa). Stored in the qid-gated `State.station_identity` slot and
/// merged with the ICY / recognized slots at read time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StationIdentity {
    /// The station/show display name (an NTS mixtape's `title`, e.g. "4 To The Floor"),
    /// or `None` when the provider matched but carried no usable name.
    pub name: Option<String>,
    /// A cover-art image URL (an NTS mixtape's 400x400 `picture_medium`, else
    /// `picture_large`), fetched by the existing bounded remote-cover path. `None` when
    /// the provider matched but carried no image.
    pub image_url: Option<String>,
    /// A LOCAL logo file declared by a `[[stream]]` entry, already path-validated. It
    /// outranks `image_url` when both are set (only the config tier sets it).
    pub image_file: Option<PathBuf>,
    /// Which provider resolved this identity (provenance; see [`StationIdentitySource`]).
    pub source: StationIdentitySource,
}

/// The NTS `/api/v2/mixtapes` response envelope. Only `results` is read; unknown fields
/// are ignored by serde so a catalogue-shape addition never breaks the parse.
#[derive(Debug, Clone, Deserialize)]
struct NtsMixtapesResponse {
    results: Vec<NtsMixtape>,
}

/// One NTS mixtape row. Only the fields this matcher needs are named; the rest are
/// ignored. All optional so a partial/renamed row degrades to "no identity", never a
/// parse error that drops the whole catalogue.
#[derive(Debug, Clone, Deserialize)]
struct NtsMixtape {
    title: Option<String>,
    audio_stream_endpoint: Option<String>,
    media: Option<NtsMedia>,
}

/// The cover-art URLs on an NTS mixtape's `media`. Prefer `picture_medium` (400x400,
/// the size the existing 2 MiB-capped fetch handles comfortably), falling back to
/// `picture_large`.
#[derive(Debug, Clone, Deserialize)]
struct NtsMedia {
    picture_medium: Option<String>,
    picture_large: Option<String>,
}

/// Cheap host prefilter: is `url` plausibly an NTS stream, so the mixtapes catalogue is
/// worth fetching for it? The mixtape stream endpoints live on the `ntslive.net` domain
/// (e.g. `stream-mixtape-geo.ntslive.net/mixtape5`), so this gates the network call to
/// NTS-shaped URLs and never fetches the catalogue for an arbitrary stream.
pub fn is_nts_stream_url(url: &str) -> bool {
    url.contains("ntslive.net")
}

/// Match a playing stream `url` against the NTS mixtapes catalogue JSON, returning the
/// resolved [`StationIdentity`] on a hit or `None` on a miss / parse failure. PURE (no
/// network) so the match is unit-tested offline against a captured fixture. Matching is
/// STRING EQUALITY on the full URL (scheme-insensitive, trailing-slash-insensitive),
/// never `mixtapeN`-suffix arithmetic (the alias-to-number map is non-sequential).
pub fn match_nts_mixtape(catalogue_json: &str, url: &str) -> Option<StationIdentity> {
    let parsed: NtsMixtapesResponse = serde_json::from_str(catalogue_json).ok()?;
    let want = normalize_url(url);
    let m = parsed
        .results
        .iter()
        .find(|m| m.audio_stream_endpoint.as_deref().is_some_and(|e| normalize_url(e) == want))?;
    let image_url = m
        .media
        .as_ref()
        .and_then(|md| md.picture_medium.clone().or_else(|| md.picture_large.clone()))
        .filter(|s| !s.trim().is_empty());
    Some(StationIdentity {
        name: m.title.clone().filter(|t| !t.trim().is_empty()),
        image_url,
        image_file: None,
        source: StationIdentitySource::NtsMixtape,
    })
}

/// The NTS live-channel endpoint (no auth): the show now on each of the two channels,
/// with its `end_timestamp`.
pub const NTS_LIVE_URL: &str = "https://www.nts.live/api/v2/live";

/// Is the mixtapes catalogue body a real catalogue? A captive portal or CDN error page
/// can answer 200 with HTML, and caching that would poison NTS resolution for the whole
/// TTL - so the caller caches only a body this accepts.
pub fn is_valid_nts_catalogue(json: &str) -> bool {
    serde_json::from_str::<NtsMixtapesResponse>(json).is_ok_and(|r| !r.results.is_empty())
}

/// Which NTS LIVE channel a stream url plays, by NTS's url convention: path `/stream` is
/// channel `"1"`, `/stream2` is channel `"2"`, on an `ntslive.net` host. `None` for a
/// mixtape or any other url, so the live endpoint is only ever fetched for a live stream.
pub fn nts_live_channel(url: &str) -> Option<&'static str> {
    let rest = normalize_url(url);
    let (host, path) = rest.split_once('/')?;
    if !host.ends_with("ntslive.net") {
        return None;
    }
    match path.split(['?', '#']).next().unwrap_or("").trim_end_matches('/') {
        "stream" => Some("1"),
        "stream2" => Some("2"),
        _ => None,
    }
}

#[derive(Debug, Clone, Deserialize)]
struct NtsLiveResponse {
    results: Vec<NtsLiveChannel>,
}

#[derive(Debug, Clone, Deserialize)]
struct NtsLiveChannel {
    channel_name: Option<String>,
    now: Option<NtsLiveNow>,
}

#[derive(Debug, Clone, Deserialize)]
struct NtsLiveNow {
    broadcast_title: Option<String>,
    end_timestamp: Option<String>,
    embeds: Option<NtsLiveEmbeds>,
}

#[derive(Debug, Clone, Deserialize)]
struct NtsLiveEmbeds {
    details: Option<NtsLiveDetails>,
}

#[derive(Debug, Clone, Deserialize)]
struct NtsLiveDetails {
    name: Option<String>,
    media: Option<NtsMedia>,
}

/// Resolve the show now on live `channel` from the `/api/v2/live` JSON: the identity
/// (name = `NTS <channel> - <show>`, the show being `embeds.details.name`, else
/// `broadcast_title`; image = the show's 400x400 picture) and the show's END as unix
/// seconds, when the body carries a parseable one. PURE, unit-tested against a captured
/// fixture.
///
/// The name LEADS with the channel because it lands in `Name:`, which every client reads
/// as the STATION ("on <Name>"). A bare show title is ambiguous there: NTS 2 aired a show
/// called "Movietone", so a recognized Can track rendered "on Movietone" beside the show
/// art and read as the previous track's album leaking through.
pub fn match_nts_live(live_json: &str, channel: &str) -> Option<(StationIdentity, Option<i64>)> {
    let parsed: NtsLiveResponse = serde_json::from_str(live_json).ok()?;
    let now = parsed
        .results
        .into_iter()
        .find(|c| c.channel_name.as_deref() == Some(channel))?
        .now?;
    let details = now.embeds.and_then(|e| e.details);
    let nonblank = |s: Option<String>| s.filter(|t| !t.trim().is_empty());
    let show = nonblank(details.as_ref().and_then(|d| d.name.clone())).or_else(|| nonblank(now.broadcast_title));
    let name = Some(match show {
        Some(show) => format!("NTS {channel} - {}", show.trim()),
        None => format!("NTS {channel}"),
    });
    let image_url = nonblank(
        details
            .and_then(|d| d.media)
            .and_then(|md| md.picture_medium.or(md.picture_large)),
    );
    let end = now
        .end_timestamp
        .as_deref()
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
        .map(|d| d.timestamp());
    Some((StationIdentity { name, image_url, image_file: None, source: StationIdentitySource::NtsLive }, end))
}

impl StationIdentity {
    /// Does this identity carry any image (a url or a local file)?
    pub fn has_image(&self) -> bool {
        self.image_url.is_some() || self.image_file.is_some()
    }
}

/// Merge two tiers: `hi` wins every field it has, `lo` fills the gaps. The image is
/// taken as a UNIT (url and file together) so a lower tier never pairs its url with a
/// higher tier's file. Provenance follows the tier that supplied the name, else the
/// image.
pub fn merge(hi: Option<StationIdentity>, lo: Option<StationIdentity>) -> Option<StationIdentity> {
    match (hi, lo) {
        (None, lo) => lo,
        (hi, None) => hi,
        (Some(hi), Some(lo)) => {
            let source = if hi.name.is_some() || lo.name.is_none() { hi.source.clone() } else { lo.source.clone() };
            let (image_url, image_file) =
                if hi.has_image() { (hi.image_url, hi.image_file) } else { (lo.image_url, lo.image_file) };
            Some(StationIdentity { name: hi.name.or(lo.name), image_url, image_file, source })
        }
    }
}

/// The host of a url (scheme, userinfo and port stripped), lowercased.
pub fn url_host(url: &str) -> Option<String> {
    let rest = normalize_url(url);
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?;
    let host = host.split(':').next()?.trim();
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// Tier 1: the `[[stream]]` entry for `url`. Exact url first, then the LONGEST url
/// prefix that ends at a path boundary (`/`, `?`, `#`), then exact host. PURE.
pub fn match_config_stream<'a>(streams: &'a [StreamConfig], url: &str) -> Option<&'a StreamConfig> {
    let want = normalize_url(url);
    let url_of = |e: &'a StreamConfig| e.url.as_deref().map(normalize_url).filter(|u| !u.is_empty());
    if let Some(e) = streams.iter().find(|e| url_of(e) == Some(want)) {
        return Some(e);
    }
    let prefix = streams
        .iter()
        .filter_map(|e| url_of(e).map(|u| (e, u)))
        .filter(|(_, u)| {
            want.strip_prefix(u)
                .is_some_and(|rest| rest.starts_with(['/', '?', '#']) || u.ends_with('/'))
        })
        .max_by_key(|(_, u)| u.len());
    if let Some((e, _)) = prefix {
        return Some(e);
    }
    let host = url_host(url)?;
    streams.iter().find(|e| {
        e.host
            .as_deref()
            .map(|h| h.trim().to_ascii_lowercase())
            .is_some_and(|h| !h.is_empty() && h == host)
    })
}

/// The identity a matched `[[stream]]` entry yields, or `None` when it carries
/// neither a usable name nor a usable logo.
pub fn config_identity(entry: &StreamConfig) -> Option<StationIdentity> {
    let name = entry.name.clone().filter(|n| !n.trim().is_empty());
    let (image_url, image_file) = match entry.parsed_logo() {
        Some(StreamLogo::Url(u)) => (Some(u), None),
        Some(StreamLogo::File(p)) => (None, Some(p)),
        None => (None, None),
    };
    if name.is_none() && image_url.is_none() && image_file.is_none() {
        return None;
    }
    Some(StationIdentity { name, image_url, image_file, source: StationIdentitySource::Config })
}

/// Tier 3: the saved station whose `streamUrl` equals `url` (scheme- and
/// trailing-slash-insensitive). PURE.
pub fn match_saved_station<'a>(stations: &'a [Station], url: &str) -> Option<&'a Station> {
    let want = normalize_url(url);
    stations.iter().find(|s| normalize_url(&s.stream_url) == want)
}

/// Tier 4: the conventional favicon url of a station homepage, always https (the
/// remote cover path is https-only). `None` for a missing or hostless homepage.
pub fn favicon_url(home_page_url: Option<&str>) -> Option<String> {
    let home = home_page_url?.trim();
    if home.is_empty() {
        return None;
    }
    Some(format!("https://{}/favicon.ico", url_host(home)?))
}

/// Normalize a stream URL for equality: strip an `http(s)://` scheme and a trailing
/// slash so a queued `https://.../mixtape5` matches a catalogue `https://.../mixtape5`
/// even if one side lacks the scheme or carries a trailing slash. Kept minimal - the
/// path is what identifies the mixtape.
fn normalize_url(u: &str) -> &str {
    let u = u.trim();
    let u = u.strip_prefix("https://").or_else(|| u.strip_prefix("http://")).unwrap_or(u);
    u.trim_end_matches('/')
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A trimmed but STRUCTURALLY REAL capture of `GET /api/v2/mixtapes` (two rows,
    /// including the live-verified `mixtape5` -> "4 To The Floor"), so the match test is
    /// offline-deterministic. The `poolside` alias maps to `mixtape4` - a NON-sequential
    /// alias-to-number map that would break any `mixtapeN`-suffix arithmetic.
    const NTS_FIXTURE: &str = r#"{
      "metadata": { "credits": [] },
      "results": [
        {
          "mixtape_alias": "poolside",
          "title": "Poolside",
          "audio_stream_endpoint": "https://stream-mixtape-geo.ntslive.net/mixtape4",
          "media": {
            "picture_medium": "https://media.ntslive.co.uk/resize/400x400/poolside.jpeg",
            "picture_large": "https://media2.ntslive.co.uk/resize/1600x1600/poolside.jpeg"
          }
        },
        {
          "mixtape_alias": "4-to-the-floor",
          "title": "4 To The Floor",
          "audio_stream_endpoint": "https://stream-mixtape-geo.ntslive.net/mixtape5",
          "media": {
            "picture_medium": "https://media.ntslive.co.uk/resize/400x400/fourtothefloor.jpeg",
            "picture_large": "https://media2.ntslive.co.uk/resize/1600x1600/fourtothefloor.jpeg"
          }
        }
      ],
      "links": []
    }"#;

    #[test]
    fn nts_mixtape_url_resolves_name_and_image() {
        let id = match_nts_mixtape(NTS_FIXTURE, "https://stream-mixtape-geo.ntslive.net/mixtape5")
            .expect("mixtape5 must match its catalogue row");
        assert_eq!(id.name.as_deref(), Some("4 To The Floor"));
        assert_eq!(
            id.image_url.as_deref(),
            Some("https://media.ntslive.co.uk/resize/400x400/fourtothefloor.jpeg"),
            "prefers picture_medium (400x400)"
        );
        assert_eq!(id.source, StationIdentitySource::NtsMixtape);
    }

    #[test]
    fn nts_mixtape_match_is_scheme_and_slash_insensitive() {
        // A queued URL without the scheme / with a trailing slash still matches the
        // catalogue's https endpoint - normalization keys on the path.
        let id = match_nts_mixtape(NTS_FIXTURE, "stream-mixtape-geo.ntslive.net/mixtape5/")
            .expect("scheme-less, trailing-slash URL must still match");
        assert_eq!(id.name.as_deref(), Some("4 To The Floor"));
    }

    #[test]
    fn nts_mixtape_match_is_string_equality_not_alias_arithmetic() {
        // `poolside` is mixtape4, "4 To The Floor" is mixtape5: a non-sequential map. A
        // string match on the endpoint returns the RIGHT row (poolside), never one
        // derived by treating the number as an alias index.
        let id = match_nts_mixtape(NTS_FIXTURE, "https://stream-mixtape-geo.ntslive.net/mixtape4")
            .expect("mixtape4 must match the poolside row");
        assert_eq!(id.name.as_deref(), Some("Poolside"));
    }

    const NTS_LIVE_FIXTURE: &str = r#"{"results":[
      {"channel_name":"1","now":{"broadcast_title":"BODY MOTION W/ SEEP",
        "end_timestamp":"2026-11-24T01:00:00Z",
        "embeds":{"details":{"name":"Body Motion W/ SEEP",
          "media":{"picture_medium":"https://media.ntslive.co.uk/resize/400x400/a.png",
                   "picture_large":"https://media2.ntslive.co.uk/resize/1600x1600/a.png"}}}}},
      {"channel_name":"2","now":{"broadcast_title":"miss(ed) connections",
        "end_timestamp":"not a time","embeds":{"details":{"name":"  "}}}}
    ]}"#;

    #[test]
    fn nts_live_channel_follows_the_url_convention() {
        assert_eq!(nts_live_channel("https://stream-relay-geo.ntslive.net/stream"), Some("1"));
        assert_eq!(nts_live_channel("http://stream-relay-geo.ntslive.net/stream2/"), Some("2"));
        assert_eq!(nts_live_channel("https://stream-relay-geo.ntslive.net/stream2?client=x"), Some("2"));
        assert_eq!(nts_live_channel("https://stream-mixtape-geo.ntslive.net/mixtape5"), None);
        assert_eq!(nts_live_channel("https://example.com/stream"), None);
    }

    #[test]
    fn nts_live_resolves_name_image_and_end() {
        let (id, end) = match_nts_live(NTS_LIVE_FIXTURE, "1").expect("channel 1");
        assert_eq!(id.name.as_deref(), Some("NTS 1 - Body Motion W/ SEEP"));
        assert_eq!(id.image_url.as_deref(), Some("https://media.ntslive.co.uk/resize/400x400/a.png"));
        assert_eq!(id.source, StationIdentitySource::NtsLive);
        assert_eq!(end, Some(1_795_482_000));
        // A blank details name falls back to the broadcast title; a bad end is None.
        let (id2, end2) = match_nts_live(NTS_LIVE_FIXTURE, "2").expect("channel 2");
        assert_eq!(id2.name.as_deref(), Some("NTS 2 - miss(ed) connections"));
        assert_eq!(end2, None);
        assert!(match_nts_live(NTS_LIVE_FIXTURE, "3").is_none());
        assert!(match_nts_live("<html>portal</html>", "1").is_none());
    }

    #[test]
    fn only_a_parseable_catalogue_is_cacheable() {
        assert!(is_valid_nts_catalogue(NTS_FIXTURE));
        assert!(!is_valid_nts_catalogue("<html>captive portal</html>"));
        assert!(!is_valid_nts_catalogue(r#"{"results":[]}"#));
    }

    #[test]
    fn non_matching_url_yields_no_identity() {
        assert!(match_nts_mixtape(NTS_FIXTURE, "https://example.com/some-other-stream").is_none());
        // A garbage catalogue is a clean miss, never a panic.
        assert!(match_nts_mixtape("not json", "https://stream-mixtape-geo.ntslive.net/mixtape5").is_none());
    }

    fn sc(url: Option<&str>, host: Option<&str>, name: &str) -> StreamConfig {
        StreamConfig {
            url: url.map(String::from),
            host: host.map(String::from),
            name: Some(name.to_string()),
            logo: None,
        }
    }

    #[test]
    fn config_tier_prefers_exact_then_longest_prefix_then_host() {
        let streams = vec![
            sc(None, Some("radio.example"), "by host"),
            sc(Some("https://radio.example/"), None, "short prefix"),
            sc(Some("https://radio.example/live"), None, "long prefix"),
            sc(Some("http://radio.example/live/hi.mp3"), None, "exact"),
        ];
        let name = |u: &str| match_config_stream(&streams, u).and_then(|e| e.name.clone());
        assert_eq!(name("https://radio.example/live/hi.mp3").as_deref(), Some("exact"), "scheme-insensitive exact");
        assert_eq!(name("https://radio.example/live/lo.aac").as_deref(), Some("long prefix"));
        assert_eq!(name("https://radio.example/live?sid=3").as_deref(), Some("long prefix"));
        assert_eq!(name("https://radio.example/other").as_deref(), Some("short prefix"));
        // `/live` must not prefix-match `/livestream`: a path boundary is required.
        assert_eq!(name("https://radio.example/livestream").as_deref(), Some("short prefix"));
        assert_eq!(name("https://user@RADIO.example:8000/x").as_deref(), Some("by host"));
        assert_eq!(name("https://other.example/live"), None);
    }

    #[test]
    fn config_identity_carries_name_and_logo_kind() {
        let mut e = sc(Some("https://a/x"), None, "A");
        e.logo = Some("/srv/a.png".into());
        let id = config_identity(&e).unwrap();
        assert_eq!(id.image_file, Some(PathBuf::from("/srv/a.png")));
        assert_eq!(id.image_url, None);
        e.logo = Some("/srv/../a.png".into());
        assert!(!config_identity(&e).unwrap().has_image(), "an invalid path is no image");
        e.name = None;
        assert!(config_identity(&e).is_none());
    }

    #[test]
    fn merge_lets_higher_tiers_win_and_lower_fill_gaps() {
        let cfg = StationIdentity { name: None, image_url: None, image_file: Some("/l.png".into()), source: StationIdentitySource::Config };
        let nav = StationIdentity { name: Some("Saved".into()), image_url: Some("https://f/favicon.ico".into()), image_file: None, source: StationIdentitySource::SavedStation };
        let m = merge(Some(cfg.clone()), Some(nav.clone())).unwrap();
        assert_eq!(m.name.as_deref(), Some("Saved"));
        assert_eq!(m.image_file, Some(PathBuf::from("/l.png")));
        assert_eq!(m.image_url, None, "the image is a unit: no lower url beside a higher file");
        assert_eq!(m.source, StationIdentitySource::SavedStation, "provenance follows the name");
        assert_eq!(merge(None, Some(nav.clone())), Some(nav.clone()));
        assert_eq!(merge(Some(cfg.clone()), None), Some(cfg));
    }

    #[test]
    fn saved_station_and_favicon_tiers() {
        let st = |url: &str, home: Option<&str>| Station {
            id: crate::model::StationId("1".into()),
            name: "Radar".into(),
            stream_url: url.into(),
            home_page_url: home.map(String::from),
        };
        let list = vec![st("https://radio.example/stream", Some("http://www.radio.example/about"))];
        let hit = match_saved_station(&list, "http://radio.example/stream/").unwrap();
        assert_eq!(hit.name, "Radar");
        assert!(match_saved_station(&list, "https://radio.example/stream2").is_none());
        assert_eq!(
            favicon_url(hit.home_page_url.as_deref()).as_deref(),
            Some("https://www.radio.example/favicon.ico")
        );
        assert_eq!(favicon_url(None), None);
        assert_eq!(favicon_url(Some("  ")), None);
    }

    #[test]
    fn is_nts_stream_url_gates_the_fetch() {
        assert!(is_nts_stream_url("https://stream-mixtape-geo.ntslive.net/mixtape5"));
        assert!(!is_nts_stream_url("https://ice.somafm.com/groovesalad"));
    }

    /// LIVE proof against the REAL NTS mixtapes catalogue (network). Proves the endpoint
    /// shape this module parses is still current: mixtape5 resolves to a non-empty name
    /// and an https image URL. Ignored by default so the offline suite stays hermetic.
    ///
    /// It reaches NTS, a third party, so it passes the `station-identity` egress gate
    /// first, like every other station-identity call, and skips (printing why, making
    /// no connection) when the path is off. It never reads the person's own consent
    /// file: point `HYPODJ_EGRESS_DIR` at a directory whose `egress.toml` turns the
    /// path on, for example
    /// `HYPODJ_EGRESS_DIR=$d djc egress enable station-identity --yes`, then
    /// `HYPODJ_EGRESS_DIR=$d cargo test -p hypodj-core -- --ignored nts_mixtapes_live`.
    #[tokio::test]
    #[ignore = "hits the live NTS /api/v2/mixtapes endpoint, only when station-identity is on"]
    async fn nts_mixtapes_live_resolves_mixtape5() {
        if std::env::var_os(hypodj_setup::egress::DIR_ENV).is_none() {
            eprintln!(
                "skipping: set {} to a consent directory with station-identity on; nothing was sent",
                hypodj_setup::egress::DIR_ENV
            );
            return;
        }
        if let Err(r) = hypodj_setup::egress::Gatekeeper::from_env().gate(hypodj_setup::egress::STATION_IDENTITY) {
            eprintln!("skipping: {r}");
            return;
        }
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .expect("build client");
        let json = client
            .get(NTS_MIXTAPES_URL)
            .send()
            .await
            .expect("fetch catalogue")
            .text()
            .await
            .expect("read body");
        let id = match_nts_mixtape(&json, "https://stream-mixtape-geo.ntslive.net/mixtape5")
            .expect("mixtape5 must still match the live catalogue");
        assert!(id.name.is_some_and(|n| !n.trim().is_empty()), "live mixtape5 has a name");
        assert!(
            id.image_url.is_some_and(|u| u.starts_with("https://")),
            "live mixtape5 has an https image"
        );
    }
}
