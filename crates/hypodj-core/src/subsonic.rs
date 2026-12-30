//! Thin wrapper over the `opensubsonic` client crate.
//!
//! FOUNDATION. The vertical slice covers, for REAL, against a live server:
//! ping, browse artists (`get_artists`), album list (`get_album_list2`), and
//! stream-URL resolution. The remaining ~75 endpoints are TODO(next-phase) but
//! they all land here as new methods, mapping wire types -> `crate::model`.
//!
//! Rationale for the wrapper: every other module talks to `SubsonicClient`, not
//! to `opensubsonic::Client`. If we ever swap the client crate or the API
//! version, the blast radius is this one file. The upstream error enum is also
//! flattened to a string here, so callers never depend on its shape.
//!
//! Endpoint coverage note (verified against opensubsonic 0.3.0 source, not just
//! docs): every endpoint the 9-feature porting map needs EXISTS with a concrete
//! typed return - `get_artists -> ArtistsId3`, `get_album_list2 -> Vec<AlbumId3>`,
//! `search3 -> SearchResult3`, `scrobble`, `star/unstar`, `get_similar_songs2`
//! (in the browsing module), `get_genres -> Vec<Genre>`, `get_cover_art -> Bytes`.
//! So the honest remaining gap is field-level wire->model mapping, NOT endpoint
//! existence and NOT a get()/raw fallback or a fork.

use std::collections::HashSet;
use std::time::Duration;

use crate::config::ServerConfig;
use crate::model::{
    Album, AlbumId, AlbumTags, Artist, ArtistId, Favorite, Genre, Playlist, PlaylistId, Song, SongId, Station,
    StationId,
};
use opensubsonic::{AlbumListType, data};
use opensubsonic::Auth;
use url::Url;

/// The OpenSubsonic extension name that advertises the sonic-similarity endpoints
/// (`getSonicSimilarTracks` / `findSonicPath`). Navidrome (>= 0.62) advertises
/// this in `getOpenSubsonicExtensions`; [`SubsonicClient::supports`] gates the
/// sonic call on it. The exact advertised string MUST be confirmed against a live
/// Navidrome (see the P4 live-probe test) - a wrong guess is non-fatal because
/// [`SubsonicClient::similar`] falls through to `getSimilarSongs2` on any error or
/// empty result.
const SONIC_SIMILARITY_EXT: &str = "sonicSimilarity";
/// The OpenSubsonic extension name for per-song lyrics. Same posture as
/// [`SONIC_SIMILARITY_EXT`]: probed, never assumed, and a server that does not
/// advertise it simply takes the legacy path.
const SONG_LYRICS_EXT: &str = "songLyrics";

/// Connect timeout for the METADATA HTTP client (see
/// [`build_metadata_http_client`]). Bounds the one failure the kernel otherwise
/// stretches to minutes: a BLACKHOLED server address (a suspended box, a captive
/// portal, a dead VPN) answers neither SYN nor RST, and the default SYN retry
/// ladder runs ~127s PER CALL. Five seconds is generous for a LAN/Tailscale
/// Navidrome and still turns "server is gone" into a second-scale verdict.
const METADATA_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Total per-request timeout for the METADATA HTTP client, covering the whole
/// request including the body read. Only JSON endpoints plus small cover-art
/// fetches flow through this client, so 15s is far above any healthy response and
/// far below a hang worth calling transient. AUDIO never flows through it -
/// playback is mpv's own HTTP - so this cannot truncate a long stream.
const METADATA_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Build the bounded HTTP client injected into the upstream
/// `opensubsonic::Client`, which otherwise constructs a bare
/// `reqwest::Client::new()` with NO timeout of any kind (opensubsonic 0.3.0
/// client.rs:54). That default is what made "flip to offline on the first
/// transient failure" unbounded in practice: every metadata call - the startup
/// greet, a resume restore, `enqueue_uri` - could sit in kernel SYN retries for
/// minutes against a blackholed address.
///
/// HARD-FAILS at construction instead of degrading to an unbounded fallback, the
/// same posture as `build_cover_http_client` in handler.rs: the bound IS the
/// feature here, so a silent fallback would reintroduce the very hang it exists to
/// prevent. The error surfaces as [`SubsonicError::Init`] out of
/// [`SubsonicClient::connect`], which is already a fallible sync constructor.
fn build_metadata_http_client() -> Result<reqwest::Client, SubsonicError> {
    reqwest::Client::builder()
        .connect_timeout(METADATA_CONNECT_TIMEOUT)
        .timeout(METADATA_REQUEST_TIMEOUT)
        .build()
        .map_err(|e| SubsonicError::Init(format!("bounded metadata http client: {e}")))
}

/// Query parameters that carry Subsonic credentials: `u` (user), `t`
/// (md5(password + salt), a replayable token), `s` (salt), `p` (plain or `enc:`
/// password) and `apiKey`. Each value is replaced by [`REDACTED`].
const SECRET_QUERY_KEYS: [&str; 5] = ["u", "t", "s", "p", "apiKey"];
const REDACTED: &str = "REDACTED";

/// Strip credential VALUES from any URL query embedded in `text`.
///
/// Every request this module makes bakes auth into the query, and `reqwest`'s
/// error Display embeds the full request URL ("error sending request for url
/// (...?u=..&t=..&s=..)"). So any error string that crosses out of this file -
/// into an MPD ACK, a log line, the journal, an `nl` reply, a store/scrobble
/// failure - would carry a replayable token. This is the one boundary filter:
/// [`SubsonicError`]'s Display and Debug both run through it, so no construction
/// site can forget it. A key matches only right after `?` or `&`, so ordinary
/// prose ("s=" inside a word) is untouched; the value ends at `&`, `#`, a quote,
/// a closing bracket or whitespace.
pub fn redact_secrets(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(['?', '&']) {
        out.push_str(&rest[..=i]);
        rest = &rest[i + 1..];
        let key = SECRET_QUERY_KEYS
            .iter()
            .find(|k| rest.starts_with(**k) && rest[k.len()..].starts_with('='));
        if let Some(k) = key {
            let after = &rest[k.len() + 1..];
            let end = after
                .find(|c: char| matches!(c, '&' | '#' | '"' | '\'' | ')' | ']' | '>') || c.is_whitespace())
                .unwrap_or(after.len());
            out.push_str(k);
            out.push('=');
            out.push_str(REDACTED);
            rest = &after[end..];
        }
    }
    out.push_str(rest);
    out
}

/// Errors surfaced from the Subsonic layer. We flatten the upstream error into
/// a message so callers don't depend on the upstream error enum. Display AND
/// Debug pass the message through [`redact_secrets`], so a credential-bearing
/// request URL inside it can never reach a user-visible surface.
#[derive(thiserror::Error)]
pub enum SubsonicError {
    #[error("subsonic client init: {}", redact_secrets(.0))]
    Init(String),
    #[error("subsonic request: {}", redact_secrets(.0))]
    Request(String),
    /// The server answered, authoritatively, that the requested data does not
    /// exist (Subsonic API error code 70). Distinct from [`Request`] (a
    /// transport / transient failure) because a permanent NotFound means the
    /// item is gone for good - a resume restore skips it rather than aborting
    /// and retrying forever.
    #[error("subsonic not found: {}", redact_secrets(.0))]
    NotFound(String),
    /// The server answered and REFUSED, permanently as far as a retry loop is
    /// concerned: an HTTP 401/403/404/410 (a wrong URL, a proxy in the way, a gone
    /// endpoint) or a Subsonic auth/permission code (40 to 50). Asking again in a
    /// minute gets the same answer, so a background retry must stop on it rather
    /// than loop forever; unlike [`NotFound`] it says nothing about one item.
    #[error("subsonic refused: {}", redact_secrets(.0))]
    Refused(String),
}

impl std::fmt::Debug for SubsonicError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (name, msg) = match self {
            SubsonicError::Init(m) => ("Init", m),
            SubsonicError::Request(m) => ("Request", m),
            SubsonicError::NotFound(m) => ("NotFound", m),
            SubsonicError::Refused(m) => ("Refused", m),
        };
        f.debug_tuple(name).field(&redact_secrets(msg)).finish()
    }
}

/// Map an upstream `opensubsonic::Error` into our flattened [`SubsonicError`],
/// preserving the ONE distinction restore cares about: an authoritative
/// "not found" (API code 70) becomes [`SubsonicError::NotFound`]; everything
/// else (transport, parse, other API codes) stays [`SubsonicError::Request`].
fn map_request_error(e: opensubsonic::Error) -> SubsonicError {
    use opensubsonic::SubsonicErrorCode;
    match &e {
        opensubsonic::Error::Api(api) => match api.error_code() {
            Some(SubsonicErrorCode::NotFound) => return SubsonicError::NotFound(e.to_string()),
            Some(
                SubsonicErrorCode::WrongCredentials
                | SubsonicErrorCode::TokenAuthNotSupported
                | SubsonicErrorCode::AuthMechanismNotSupported
                | SubsonicErrorCode::ConflictingAuthentication
                | SubsonicErrorCode::InvalidApiKey
                | SubsonicErrorCode::NotAuthorized,
            ) => return SubsonicError::Refused(e.to_string()),
            _ => {}
        },
        opensubsonic::Error::Http(h) if h.status().is_some_and(|s| refused_status(s.as_u16())) => {
            return SubsonicError::Refused(e.to_string());
        }
        _ => {}
    }
    SubsonicError::Request(e.to_string())
}

/// HTTP statuses a retry cannot change: unauthorized, forbidden, not found, gone.
fn refused_status(code: u16) -> bool {
    matches!(code, 401 | 403 | 404 | 410)
}

/// Cover bytes plus whether the server allows keeping them (see
/// [`SubsonicClient::cover_art_fetch`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverArt {
    pub bytes: Vec<u8>,
    pub cacheable: bool,
}

/// Does a (lowercased) `Cache-Control` value permit storing the response? Pure, so
/// the header rule is unit-testable without a server. Absent means yes.
pub fn cache_control_allows_store(cc: &str) -> bool {
    !cc.split(',').map(str::trim).any(|d| {
        d == "no-store" || d == "no-cache" || d == "max-age=0"
    })
}

/// The Subsonic REST protocol version (`v`) every request declares.
const API_VERSION: &str = "1.16.1";

/// What an authenticated REST URL is made of, for the one endpoint the upstream crate
/// can call but not build a URL for (its `build_url` is private): `download`.
struct RestBase {
    base: Url,
    auth: Auth,
    client_name: String,
}

impl RestBase {
    /// `{base}/rest/{endpoint}` with the common query and `id`. The path is APPENDED, so
    /// a base with a prefix (`https://host/music`) keeps it.
    fn url(&self, endpoint: &str, id: &str) -> Url {
        let mut url = self.base.clone();
        url.set_path(&format!("{}/rest/{endpoint}", self.base.path().trim_end_matches('/')));
        {
            let mut q = url.query_pairs_mut();
            if let Some(user) = self.auth.username() {
                q.append_pair("u", user);
            }
            // A fresh salt and token per call.
            q.extend_pairs(self.auth.params());
            q.append_pair("v", API_VERSION);
            q.append_pair("c", &self.client_name);
            q.append_pair("f", "json");
            q.append_pair("id", id);
        }
        url
    }
}

pub struct SubsonicClient {
    inner: opensubsonic::Client,
    rest: RestBase,
    /// The same bounded client `inner` rides, kept so [`Self::cover_art_fetch`] can
    /// read the response HEADERS, which the upstream `get_cover_art` discards.
    http: reqwest::Client,
    /// Names of the OpenSubsonic extensions the server advertised. Filled once
    /// by [`SubsonicClient::probe_extensions`] right after connect (see below on
    /// why this is a separate async step, not part of the sync `connect`).
    /// Currently only observed for logging; the hook for future extension-gated
    /// behaviour (see `probe_extensions`).
    supported_exts: HashSet<String>,
}

impl SubsonicClient {
    /// Build the client from config. Uses token auth (MD5(password+salt)+salt),
    /// the recommended OpenSubsonic scheme - the password never crosses the
    /// wire in the clear.
    ///
    /// This is SYNC (it only builds a URL + auth), so it cannot call the async
    /// `getOpenSubsonicExtensions`. The extension set therefore starts empty and
    /// is filled by [`probe_extensions`](Self::probe_extensions), which the
    /// daemon calls once immediately after connect, before the client is moved
    /// into the handler. (Critique mustChange #1: the "cached at connect" claim
    /// is not implementable in a sync connect; this `&mut self` probe is.)
    ///
    /// Pure construction: it builds a URL, an auth token, and an HTTP client, and
    /// never touches the network - so an unreachable server does NOT fail here.
    /// The first network contact is the daemon's startup greet, which warns and
    /// continues (offline-tolerant startup).
    pub fn connect(cfg: &ServerConfig) -> Result<Self, SubsonicError> {
        let auth = Auth::token(&cfg.username, &cfg.password);
        // Build the bounded client BEFORE handing off to the upstream constructor:
        // `Client::new` internally unwraps this same reqwest builder, so building
        // ours first turns a TLS-backend init failure (the certless build sandbox)
        // into an honest Init error rather than an upstream panic.
        let http = build_metadata_http_client()?;
        // Send the configured client_name as the OpenSubsonic `c` param, rather
        // than the crate's default. This is the `server.client_name` config field
        // (and the module's `clientName` option) actually taking effect.
        //
        // `with_http_client` replaces the upstream's UNBOUNDED default client with
        // the timeout-bounded one above; every metadata call in the daemon rides it.
        let inner = opensubsonic::Client::new(&cfg.url, auth.clone())
            .map_err(|e| SubsonicError::Init(e.to_string()))?
            .with_client_name(&cfg.client_name)
            .with_api_version(API_VERSION)
            .with_http_client(http.clone());
        let rest = RestBase {
            base: Url::parse(&cfg.url).map_err(|e| SubsonicError::Init(e.to_string()))?,
            auth,
            client_name: cfg.client_name.clone(),
        };
        Ok(Self {
            inner,
            rest,
            http,
            supported_exts: HashSet::new(),
        })
    }

    /// Fetch and cache the server's OpenSubsonic extension names (feature 9).
    /// Called ONCE, right after connect, before the client is Arc-wrapped. A
    /// server that doesn't implement the endpoint (plain Subsonic) yields an
    /// error we swallow into an empty set.
    ///
    /// HONEST SCOPE: today this negotiation only *records and logs* the advertised
    /// set - nothing yet gates behaviour on it, because every feature we ship
    /// (scrobble/star/rating/search3/cover art/genres/radio) is CORE Subsonic and
    /// needs no extension. The cached set is the hook for a future optional path
    /// (e.g. `playbackReport` finer-grained now-playing) to branch on; until such
    /// a caller exists we do not pretend an extension changes anything.
    pub async fn probe_extensions(&mut self) {
        match self.inner.get_open_subsonic_extensions().await {
            Ok(exts) => {
                self.supported_exts = exts.into_iter().map(|e| e.name).collect();
                tracing::info!(
                    count = self.supported_exts.len(),
                    "negotiated OpenSubsonic extensions"
                );
            }
            Err(e) => {
                tracing::debug!(error = %e, "getOpenSubsonicExtensions unavailable; core-only");
            }
        }
    }

    /// Whether the server advertised the named OpenSubsonic extension. The FIRST
    /// real consumer of the [`probe_extensions`](Self::probe_extensions) hook: a
    /// plain-Subsonic backend (empty set) returns `false` for everything, so a
    /// gated optional path degrades cleanly. Used by [`similar`](Self::similar) to
    /// gate the sonic-similarity endpoint.
    pub fn supports(&self, ext: &str) -> bool {
        self.supported_exts.contains(ext)
    }

    /// Liveness + credential check. Vertical-slice step 2.
    ///
    /// NOT a startup precondition: the daemon's greet treats a failure as a WARN
    /// and serves MPD anyway (offline-tolerant startup). Bounded by the injected
    /// metadata client, so an unreachable server answers in seconds.
    pub async fn ping(&self) -> Result<(), SubsonicError> {
        self.inner
            .ping()
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))
    }

    /// One heartbeat probe: a ping, classified into the reachability verdict
    /// [`crate::reach`] publishes. Classified HERE, before the upstream error is
    /// flattened to a string, because only the typed error chain can tell "no route
    /// from this machine" (an io error the kernel raised) from "the server is not
    /// answering" (a timeout, a refusal).
    pub async fn probe_reach(&self) -> crate::reach::Reach {
        use crate::reach::Reach;
        match self.inner.ping().await {
            Ok(_) => Reach::Online,
            Err(opensubsonic::Error::Http(e)) => {
                let mut src: Option<&(dyn std::error::Error + 'static)> = Some(&e);
                while let Some(s) = src {
                    if let Some(io) = s.downcast_ref::<std::io::Error>() {
                        // ENETUNREACH (101) / EHOSTUNREACH (113): nothing to route by.
                        if matches!(io.raw_os_error(), Some(101) | Some(113)) {
                            return Reach::NoNetwork;
                        }
                    }
                    src = s.source();
                }
                Reach::Unreachable
            }
            Err(_) => Reach::Error,
        }
    }

    /// Browse: all artists. Vertical-slice step 3a. REAL: calls `get_artists`
    /// and flattens the `ArtistsId3 { index: Vec<IndexId3 { artist: Vec<..> }> }`
    /// shape into our flat `Vec<Artist>`.
    pub async fn artists(&self) -> Result<Vec<Artist>, SubsonicError> {
        let data = self
            .inner
            .get_artists(None)
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))?;
        let artists = data
            .index
            .into_iter()
            .flat_map(|idx| idx.artist)
            .map(map_artist)
            .collect();
        Ok(artists)
    }

    /// Browse: a list of albums. Vertical-slice step 3b. REAL: calls
    /// `get_album_list2`.
    ///
    /// Verified signature (opensubsonic 0.3.0, lists.rs:87 - it is a flat 7-arg
    /// call, NOT a tuple): `get_album_list2(list_type: AlbumListType, size,
    /// offset, from_year, to_year, genre, music_folder_id) -> Vec<AlbumId3>`.
    /// `AlbumListType` is re-exported from the crate root. The porting map's
    /// "smart album lists" feature is just varying `list_type` here.
    /// `offset` pages the list (the 3rd positional arg). It was hardcoded `None`
    /// here while its sibling [`album_list_by_genre`](Self::album_list_by_genre)
    /// already took one, which is why no flat A-Z index could exist: a single call
    /// can only ever return the first `size` albums.
    pub async fn album_list(
        &self,
        list_type: AlbumListType,
        size: Option<i32>,
        offset: Option<i32>,
    ) -> Result<Vec<Album>, SubsonicError> {
        let albums = self
            .inner
            .get_album_list2(list_type, size, offset, None, None, None, None)
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))?;
        Ok(albums.into_iter().map(map_album).collect())
    }

    /// List albums of a given genre. REAL: calls `get_album_list2` with
    /// `type=byGenre` and the `genre` arg (both confirmed present in
    /// opensubsonic 0.3.0). Backs `list album genre <X>`, which the generic
    /// [`album_list`](Self::album_list) cannot serve (it hardcodes `genre=None`).
    pub async fn album_list_by_genre(
        &self,
        genre: &str,
        size: Option<i32>,
        offset: Option<i32>,
    ) -> Result<Vec<Album>, SubsonicError> {
        let albums = self
            .inner
            .get_album_list2(AlbumListType::ByGenre, size, offset, None, None, Some(genre), None)
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))?;
        Ok(albums.into_iter().map(map_album).collect())
    }

    /// List the songs of an album. REAL: calls `get_album` (returns
    /// `AlbumWithSongsId3`, whose `song: Vec<Child>` are the tracks) and maps
    /// each `Child` into our `Song`. This is the "resolve an album's tracks so
    /// we can queue+stream them" step the play-probe needs to pick a real song
    /// id without guessing.
    ///
    /// Errors route through [`map_request_error`], so an API code 70 arrives as
    /// [`SubsonicError::NotFound`] rather than [`SubsonicError::Request`]. That
    /// distinction is LOAD-BEARING for the offline store's album pins: a DELETED
    /// album must expand to nothing (its tracks demote), while a flapping server
    /// must abort the whole pin set (nothing demotes). Mapping every failure to
    /// `Request` - as this did - collapses those two into one and would have made
    /// the split silently inoperative.
    pub async fn album_songs(&self, id: &AlbumId) -> Result<Vec<Song>, SubsonicError> {
        let album = self
            .inner
            .get_album(&id.0)
            .await
            .map_err(map_request_error)?;
        Ok(album.song.into_iter().map(map_song).collect())
    }

    /// List an artist's albums. REAL: calls `get_artist` (returns
    /// `ArtistWithAlbumsId3`, whose `album: Vec<AlbumId3>` are the albums) and
    /// maps each into our `Album`. Backs the MPD `lsinfo` drill-down into an
    /// artist directory.
    ///
    /// Errors route through [`map_request_error`] for the same reason
    /// [`album_songs`](Self::album_songs) does: a deleted artist must expand to
    /// nothing, a flapping server must abort the pin set.
    pub async fn artist_albums(&self, id: &ArtistId) -> Result<Vec<Album>, SubsonicError> {
        let artist = self
            .inner
            .get_artist(&id.0)
            .await
            .map_err(map_request_error)?;
        Ok(artist.album.into_iter().map(map_album).collect())
    }

    /// Fetch a single song's metadata (real `get_song`). Used to resolve a queued
    /// uri (`song/<id>`) into full tags for `addid`/`currentsong`.
    pub async fn song(&self, id: &SongId) -> Result<Song, SubsonicError> {
        let child = self
            .inner
            .get_song(&id.0)
            .await
            .map_err(map_request_error)?;
        Ok(map_song(child))
    }

    /// Resolve a playable stream URL for a song. Vertical-slice step 4.
    ///
    /// This is the handoff point to the audio player: hand this URL straight to
    /// mpv. We keep the return type as `url::Url` (not String) so there is no
    /// parse round-trip at the handoff - `libmpv2`/`reqwest` both accept a `Url`,
    /// and MPD serialization can `Display` it. `stream_url` is SYNC upstream (it
    /// only builds a URL, no request), so this method is sync too.
    pub fn stream_url(&self, id: &SongId) -> Result<Url, SubsonicError> {
        self.inner
            .stream_url(&id.0, None, None)
            .map_err(|e| SubsonicError::Request(e.to_string()))
    }

    /// The `/rest/download` URL for a song: the ORIGINAL file, byte for byte, with
    /// no transcoding applied. This is the ONLY endpoint the offline store ever
    /// fetches, which deletes the entire transcoding-settings validity class by
    /// construction - server-side transcoding changes what `stream` returns, never
    /// what `download` returns.
    ///
    /// Built on its own, NOT from [`stream_url`](Self::stream_url): whatever that URL
    /// ever carries for playback (`maxBitRate`, `format`) must not be able to reach a
    /// file the store keeps as an original. The two share the server, the credentials,
    /// the api version and the client name, and nothing else. Sync - it only builds a
    /// URL, so it cannot fail once the client exists; the `Result` is the shape callers
    /// share with `stream_url`.
    ///
    /// NOT the crate's own `download()`: that buffers the WHOLE file into memory
    /// before returning it, which for a 60 MB original is a 60 MB spike per
    /// download. The store streams this URL through a bounded chunk loop instead.
    pub fn download_url(&self, id: &SongId) -> Result<Url, SubsonicError> {
        Ok(self.rest.url("download", &id.0))
    }

    // ── scrobbling (feature 1) ─────────────────────────────────────────────
    //
    // `submission=false` is a now-playing notification; `submission=true` is a
    // real play submission. `time` is epoch MILLIS of playback START per the
    // Subsonic spec (getting the unit wrong silently mis-dates plays).

    /// Now-playing notification (does not count as a play).
    pub async fn now_playing(&self, id: &SongId) -> Result<(), SubsonicError> {
        self.inner
            .scrobble(&id.0, None, Some(false))
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))
    }

    /// Submit a completed play. `start_epoch_ms` is the epoch-millis timestamp of
    /// when playback STARTED.
    pub async fn submit_play(&self, id: &SongId, start_epoch_ms: i64) -> Result<(), SubsonicError> {
        self.inner
            .scrobble(&id.0, Some(start_epoch_ms), Some(true))
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))
    }

    // ── star / rating (feature 3) ──────────────────────────────────────────

    /// Star a favorite (song / album / artist). The [`Favorite`] variant selects
    /// the single wire star slice (id / albumId / artistId), so a song can never
    /// cross into the album bucket.
    ///
    /// GRACEFUL DEGRADATION: a plain-Subsonic backend that ignores albumId /
    /// artistId will silently no-op an album/artist star (support is not cheaply
    /// detectable - same honesty note as `probe_extensions`). A song star is core
    /// Subsonic and always takes effect.
    pub async fn star(&self, f: &Favorite) -> Result<(), SubsonicError> {
        tracing::debug!(uri = %f.uri(), "star");
        let (ids, album_ids, artist_ids) = star_slices(f);
        self.inner
            .star(&ids, &album_ids, &artist_ids)
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))
    }

    /// Unstar a favorite (song / album / artist). Mirrors [`star`](Self::star):
    /// the variant selects the wire slice. Same plain-Subsonic degradation note.
    pub async fn unstar(&self, f: &Favorite) -> Result<(), SubsonicError> {
        tracing::debug!(uri = %f.uri(), "unstar");
        let (ids, album_ids, artist_ids) = star_slices(f);
        self.inner
            .unstar(&ids, &album_ids, &artist_ids)
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))
    }

    /// Set a 0..=5 star rating on a song (0 clears it).
    pub async fn set_rating(&self, id: &SongId, rating: u8) -> Result<(), SubsonicError> {
        let r = (rating.min(5)) as i32;
        self.inner
            .set_rating(&id.0, r)
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))
    }

    /// The user's full starred set (songs + albums + artists), from a SINGLE
    /// getStarred2 round-trip so the three buckets can never tear against each
    /// other. Decomposed to our model at the boundary via the shared mappers.
    /// NEVER cached - it must reflect the latest star state.
    ///
    /// A plain-Subsonic server that ignores album/artist starring returns a
    /// getStarred2 with those keys absent; `Starred2Content`'s `#[serde(default)]`
    /// yields empty vecs (no error), so `albums`/`artists` degrade to empty.
    pub async fn starred(&self) -> Result<Starred, SubsonicError> {
        let starred = self
            .inner
            .get_starred2(None)
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))?;
        Ok(Starred {
            songs: starred.song.into_iter().map(map_song).collect(),
            albums: starred.album.into_iter().map(map_album).collect(),
            artists: starred.artist.into_iter().map(map_artist).collect(),
        })
    }

    /// The user's starred songs (ID3). Thin wrapper over [`starred`](Self::starred)
    /// so existing songs-only callers are untouched. NEVER cached.
    pub async fn starred_songs(&self) -> Result<Vec<Song>, SubsonicError> {
        Ok(self.starred().await?.songs)
    }

    // ── radio / similar / top (feature 4) ──────────────────────────────────

    /// Songs similar to a seed song/artist id.
    /// Split server text into lines safe to put on the MPD wire.
    ///
    /// THIS IS A PROTOCOL REQUIREMENT, not tidiness. Pairs are serialized as
    /// `"{key}: {value}\n"` with no escaping anywhere, so a value carrying a newline
    /// can fabricate a bare `OK` line - ending the response frame early and desyncing
    /// the socket for the rest of the connection. Control characters are stripped for
    /// the same reason.
    ///
    /// `.lines()` handles CRLF, which matters because `.lrc` lyric files commonly use
    /// it and the client's own line reader strips a trailing `\r` only at the frame
    /// level, not inside a value.
    fn clean_lines(text: &str) -> Vec<String> {
        text.lines()
            .map(|l| {
                l.chars()
                    .filter(|c| !c.is_control())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .filter(|l| !l.is_empty())
            .collect()
    }

    /// Written notes about an album, or `None` when the server has none.
    ///
    /// A metadata agent that is disabled or has nothing for this album is NOT an error
    /// condition to the caller - it is the ordinary case, and the only honest rendering
    /// is an absent section. So every failure collapses to `None` here rather than
    /// propagating: the alternative is an error string reaching the wire, and
    /// `opensubsonic::Error::Parse` embeds the ENTIRE response body, which would be
    /// both a protocol hazard and useless to a reader.
    pub async fn album_notes(&self, id: &AlbumId) -> Option<crate::model::AlbumNotes> {
        let info = self.inner.get_album_info2(&id.0).await.ok()?;
        let notes = info.notes.as_deref().map(Self::clean_lines).unwrap_or_default();
        // Nothing to say is `None`, not an empty struct: the caller renders sections by
        // presence, so an empty one would draw a heading over nothing.
        if notes.is_empty() && info.last_fm_url.is_none() && info.music_brainz_id.is_none() {
            return None;
        }
        Some(crate::model::AlbumNotes {
            notes,
            last_fm_url: info.last_fm_url,
            music_brainz_id: info.music_brainz_id,
        })
    }

    /// An artist's biography, plus the names of similar artists. Same all-failures-are-
    /// `None` posture as [`Self::album_notes`].
    ///
    /// The similar list is mapped to plain NAMES: the wire's artist aggregate must not
    /// escape this file, which is the one-file blast radius the architecture rests on.
    pub async fn artist_bio(&self, id: &ArtistId) -> Option<crate::model::ArtistBio> {
        let info = self.inner.get_artist_info2(&id.0, Some(5), None).await.ok()?;
        let biography = info.biography.as_deref().map(Self::clean_lines).unwrap_or_default();
        // CLEANED LIKE EVERYTHING ELSE. An artist name is server-controlled text and
        // ends up as a pair value, so it is subject to exactly the same frame hazard as
        // a biography - it was the one field on this path that bypassed `clean_lines`.
        // A name is one line by nature, so anything past the first is dropped rather
        // than emitted as a second nameless entry.
        let similar: Vec<String> = info
            .similar_artist
            .into_iter()
            .filter_map(|a| Self::clean_lines(&a.name).into_iter().next())
            .collect();
        if biography.is_empty() && similar.is_empty() && info.last_fm_url.is_none() {
            return None;
        }
        Some(crate::model::ArtistBio {
            biography,
            last_fm_url: info.last_fm_url,
            music_brainz_id: info.music_brainz_id,
            similar,
        })
    }

    /// A song's lyrics: the OpenSubsonic extension when advertised, else legacy
    /// `getLyrics`. Mirrors [`Self::similar`]'s probe-then-fall-through shape.
    ///
    /// THE INNER BUDGET IS LOAD-BEARING. The metadata client's own per-request timeout
    /// is 15s, far longer than the caller's whole deadline, so a server that advertises
    /// `songLyrics` and then answers slowly would consume the entire allowance and the
    /// legacy fallback would never be tried - leaving an advertising server WORSE off
    /// than a plain-Subsonic one. Two seconds bounds the attempt so the fallback is
    /// still reachable.
    ///
    /// The extension's `StructuredLyrics` requires `lang` and `synced` on the wire, so a
    /// server omitting either fails deserialization for the WHOLE list. That is caught
    /// here as an ordinary miss and falls through, rather than propagating.
    pub async fn lyrics(&self, song: &Song) -> Option<crate::model::SongLyrics> {
        if self.supports(SONG_LYRICS_EXT) {
            let attempt = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                self.inner.get_lyrics_by_song_id(&song.id.0, Some(false)),
            )
            .await;
            if let Ok(Ok(list)) = attempt {
                // PREFER THE MAIN LYRICS. A server may return several entries for one
                // song - the original plus translations - and `kind` is how it says
                // which is which. Taking the first would show a reader a translation
                // into a language they did not ask for, chosen by response order.
                // An entry with no `kind` at all is treated as the main one, which is
                // what a server that only has one set sends.
                let mut entries = list.structured_lyrics;
                let main = entries.iter().position(|e| {
                    e.kind.as_deref().is_none_or(|k| k.eq_ignore_ascii_case("main"))
                });
                let pick = match main {
                    Some(i) => Some(entries.swap_remove(i)),
                    None => entries.into_iter().next(),
                };
                if let Some(sl) = pick {
                    let lines: Vec<String> = sl
                        .line
                        .iter()
                        .flat_map(|l| Self::clean_lines(&l.value))
                        .collect();
                    if !lines.is_empty() {
                        return Some(crate::model::SongLyrics {
                            lines,
                            lang: Some(sl.lang),
                            synced: sl.synced,
                        });
                    }
                }
            }
        }
        // LEGACY, by artist NAME and title - getLyrics takes no id. Reached when the
        // extension is absent, slow, malformed, or simply empty.
        let legacy = self
            .inner
            .get_lyrics(song.artist.as_deref(), Some(&song.title))
            .await
            .ok()?;
        let lines = Self::clean_lines(legacy.value.as_deref()?);
        if lines.is_empty() {
            return None;
        }
        Some(crate::model::SongLyrics { lines, lang: None, synced: false })
    }

    pub async fn similar_songs(
        &self,
        id: &SongId,
        count: Option<i32>,
    ) -> Result<Vec<Song>, SubsonicError> {
        let songs = self
            .inner
            .get_similar_songs2(&id.0, count)
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))?;
        Ok(songs.into_iter().map(map_song).collect())
    }

    /// Songs sonically similar to a seed, via the OpenSubsonic `sonicSimilarity`
    /// extension (`getSonicSimilarTracks`, Navidrome >= 0.62). Each wire
    /// [`data::SonicMatch`] is a [`data::Child`] (`entry`) plus a `similarity`
    /// score; we map `entry` through the shared [`map_song`] and DROP the score in
    /// v1 (it is a future ANN re-rank input, not needed for enqueue ordering).
    ///
    /// This is a raw wire wrapper - it does NOT gate on the extension; the caller
    /// ([`similar`](Self::similar)) does. On a server lacking the endpoint this
    /// surfaces the transport error to the caller, which falls through.
    pub async fn sonic_similar_tracks(
        &self,
        id: &SongId,
        count: Option<i32>,
    ) -> Result<Vec<Song>, SubsonicError> {
        let matches = self
            .inner
            .get_sonic_similar_tracks(&id.0, count)
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))?;
        Ok(matches.into_iter().map(|m| map_song(m.entry)).collect())
    }

    /// The gated similar-tracks orchestrator (P4). If the server advertised the
    /// `sonicSimilarity` extension, try [`sonic_similar_tracks`](Self::sonic_similar_tracks)
    /// first; on an error OR an empty result, fall through to
    /// [`similar_songs`](Self::similar_songs) (core-ish `getSimilarSongs2`).
    ///
    /// Returns whatever the fallback yields, which MAY be empty - the genre/random
    /// fallback for an empty pool is the SELECTOR's job in the handler, keeping this
    /// a thin wire wrapper. This NEVER returns an error for a plain-Subsonic backend
    /// that simply lacks the sonic endpoint; only a real transport failure of the
    /// `getSimilarSongs2` fallback surfaces as an error.
    pub async fn similar(
        &self,
        id: &SongId,
        count: Option<i32>,
    ) -> Result<Vec<Song>, SubsonicError> {
        if self.supports(SONIC_SIMILARITY_EXT) {
            if let Ok(songs) = self.sonic_similar_tracks(id, count).await {
                if !songs.is_empty() {
                    return Ok(songs);
                }
            }
        }
        self.similar_songs(id, count).await
    }

    /// Top songs for an artist. NOTE: `get_top_songs` takes an artist NAME, not
    /// an id (verified against the crate) - the caller surfaces the name from the
    /// browse path.
    pub async fn top_songs(
        &self,
        artist: &str,
        count: Option<i32>,
    ) -> Result<Vec<Song>, SubsonicError> {
        let songs = self
            .inner
            .get_top_songs(artist, count)
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))?;
        Ok(songs.into_iter().map(map_song).collect())
    }

    /// A fresh batch of random songs. NEVER cached - randomness is the point.
    pub async fn random_songs(&self, size: Option<i32>) -> Result<Vec<Song>, SubsonicError> {
        let songs = self
            .inner
            .get_random_songs(size, None, None, None, None)
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))?;
        Ok(songs.into_iter().map(map_song).collect())
    }

    // ── genres (feature 6) ─────────────────────────────────────────────────

    pub async fn genres(&self) -> Result<Vec<Genre>, SubsonicError> {
        let genres = self
            .inner
            .get_genres()
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))?;
        Ok(genres.into_iter().map(map_genre).collect())
    }

    pub async fn songs_by_genre(&self, genre: &str) -> Result<Vec<Song>, SubsonicError> {
        let songs = self
            .inner
            .get_songs_by_genre(genre, Some(500), None, None)
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))?;
        Ok(songs.into_iter().map(map_song).collect())
    }

    // ── search3 with tag-classed results (feature 7) ───────────────────────

    /// Full search3, returning songs/albums/artists so callers can filter by tag
    /// class. Subsonic search3 is full-text only; precise MPD-tag semantics need
    /// the caller's client-side post-filter on top of these results.
    pub async fn search3(&self, query: &str) -> Result<SearchHits, SubsonicError> {
        let res = self
            .inner
            .search3(query, Some(20), None, Some(50), None, Some(200), None, None)
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))?;
        Ok(SearchHits {
            artists: res.artist.into_iter().map(map_artist).collect(),
            albums: res.album.into_iter().map(map_album).collect(),
            songs: res.song.into_iter().map(map_song).collect(),
        })
    }

    /// Paged search3: same as [`search3`](Self::search3) but lets the caller
    /// drive `song_count`/`song_offset` so a bulk findadd can page past the
    /// default 200-song cap instead of silently truncating. Artist/album counts
    /// are irrelevant to the paging caller so they stay at the fixed defaults.
    pub async fn search3_paged(
        &self,
        query: &str,
        song_count: Option<i32>,
        song_offset: Option<i32>,
    ) -> Result<SearchHits, SubsonicError> {
        let res = self
            .inner
            .search3(query, Some(20), None, Some(50), None, song_count, song_offset, None)
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))?;
        Ok(SearchHits {
            artists: res.artist.into_iter().map(map_artist).collect(),
            albums: res.album.into_iter().map(map_album).collect(),
            songs: res.song.into_iter().map(map_song).collect(),
        })
    }

    /// One page of EVERY song: search3 with the empty query (Navidrome lists the
    /// whole library for `""`), artists and albums off. Feeds the fuzzy name index.
    pub async fn all_songs_page(&self, count: i32, offset: i32) -> Result<Vec<Song>, SubsonicError> {
        let res = self
            .inner
            .search3("\"\"", Some(0), None, Some(0), None, Some(count), Some(offset), None)
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))?;
        Ok(res.song.into_iter().map(map_song).collect())
    }

    /// One page of the whole library as [`LibraryEntry`]s: the same paged
    /// empty-query search3 as [`all_songs_page`](Self::all_songs_page), keeping
    /// what a server-side feature batch needs and the domain `Song` drops (the
    /// reported `path`). An entry without a path or a size cannot be located or
    /// fingerprinted, so it is left out.
    pub async fn library_page(&self, count: i32, offset: i32) -> Result<LibraryPage, SubsonicError> {
        let res = self
            .inner
            .search3("\"\"", Some(0), None, Some(0), None, Some(count), Some(offset), None)
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))?;
        let listed = res.song.len();
        let entries = res.song.into_iter().filter_map(map_library_entry).collect();
        Ok(LibraryPage { listed, entries })
    }

    /// One song as a file: the domain [`Song`] plus the `path` the server reports
    /// (UNVALIDATED wire data, often synthesized; see [`LibraryEntry::path`]).
    /// For `remove`, which locates the real file from it under its own root.
    pub async fn song_file(&self, id: &SongId) -> Result<(Song, String), SubsonicError> {
        let c = self
            .inner
            .get_song(&id.0)
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))?;
        let path = c.path.clone().unwrap_or_default();
        Ok((map_song(c), path))
    }

    /// `startScan`: ask the server to rescan the library now, so a removed or
    /// restored file leaves or rejoins it without waiting for the watcher.
    /// Reachable only from the human `remove` / `restore` verbs.
    pub async fn start_scan(&self) -> Result<(), SubsonicError> {
        self.inner
            .start_scan()
            .await
            .map(|_| ())
            .map_err(|e| SubsonicError::Request(e.to_string()))
    }

    /// `getScanStatus` as (scanning, item count). The count moving is how the fuzzy
    /// index learns a rescan changed the library without re-fetching it to compare.
    pub async fn scan_status(&self) -> Result<(bool, Option<i64>), SubsonicError> {
        let s = self
            .inner
            .get_scan_status()
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))?;
        Ok((s.scanning, s.count))
    }

    // ── cover art (feature 2) ──────────────────────────────────────────────

    /// Build a `getCoverArt` URL for a cover id, with auth baked in exactly like
    /// [`stream_url`](Self::stream_url) (token + salt in the query). SYNC (no
    /// request). This is what MPRIS hands desktops as `mpris:artUrl` so the
    /// desktop fetches the image itself - the auth in the query makes it work
    /// without any hypodj-side proxying.
    pub fn cover_art_url(&self, cover_id: &str) -> Result<Url, SubsonicError> {
        self.inner
            .cover_art_url(cover_id, None)
            .map_err(|e| SubsonicError::Request(e.to_string()))
    }

    /// Fetch the full cover-art bytes for a cover id. NOTE the id is a cover-art
    /// id (`Child.cover_art`), NOT a song id - though most servers accept the
    /// media id directly as a fallback.
    pub async fn cover_art(&self, cover_id: &str) -> Result<Vec<u8>, SubsonicError> {
        let bytes = self
            .inner
            .get_cover_art(cover_id, None)
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))?;
        Ok(bytes.to_vec())
    }

    /// Fetch cover art AND the server's verdict on whether those bytes may be kept.
    ///
    /// Navidrome answers a cover id it has no art for with its generic placeholder
    /// image, a 200 like any other, but marks it `Cache-Control: no-store`; real art
    /// comes back `public, max-age=31536000, immutable` (observed live 2026-12-03).
    /// The id itself is NOT versioned by the art: a song's `mf-<id>_<hex>` id stayed
    /// identical across a cover.jpg rewrite and rescan. So the header is the only
    /// signal that separates "this is the cover" from "there is no cover YET", and a
    /// disk cache that ignores it pins the placeholder for good. `cacheable` is false
    /// for `no-store` / `no-cache` / `max-age=0`; a server that sends no
    /// Cache-Control at all keeps the old behaviour (cacheable).
    pub async fn cover_art_fetch(&self, cover_id: &str) -> Result<CoverArt, SubsonicError> {
        let url = self.cover_art_url(cover_id)?;
        let resp = self
            .http
            .get(url)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| SubsonicError::Request(e.to_string()))?;
        let header = |name| {
            resp.headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase()
        };
        // A Subsonic error rides a 200 with a JSON body on binary endpoints too.
        let content_type = header(reqwest::header::CONTENT_TYPE);
        if content_type.contains("json") || content_type.contains("xml") {
            return Err(SubsonicError::Request(format!(
                "getCoverArt returned {content_type}, not an image"
            )));
        }
        let cacheable = cache_control_allows_store(&header(reqwest::header::CACHE_CONTROL));
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))?
            .to_vec();
        Ok(CoverArt { bytes, cacheable })
    }

    // ── stored playlists (GAP cusq3zaw: persist a curated queue) ───────────
    //
    // These are CORE Subsonic endpoints (createPlaylist / updatePlaylist /
    // getPlaylists / getPlaylist / deletePlaylist), NOT the synthetic `Starred`
    // pseudo-playlist the handler keeps special. `SubsonicClient` stays the one
    // file that touches the opensubsonic wire types.

    /// Create a NEW named playlist from a list of song ids and return its
    /// server-assigned id (Subsonic `createPlaylist` with `name`, no
    /// `playlistId`). The wire returns the created `PlaylistWithSongs`, whose
    /// `id` is the fresh playlist id.
    pub async fn create_playlist(
        &self,
        name: &str,
        song_ids: &[SongId],
    ) -> Result<PlaylistId, SubsonicError> {
        let ids: Vec<&str> = song_ids.iter().map(|s| s.0.as_str()).collect();
        let created = self
            .inner
            .create_playlist(None, Some(name), &ids)
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))?;
        Ok(PlaylistId(created.id))
    }

    /// Append song ids to an EXISTING playlist (Subsonic `updatePlaylist` with
    /// `songIdToAdd`). No removals, no rename - the create-or-append path only
    /// ever grows the playlist.
    pub async fn add_to_playlist(
        &self,
        id: &PlaylistId,
        song_ids: &[SongId],
    ) -> Result<(), SubsonicError> {
        let ids: Vec<&str> = song_ids.iter().map(|s| s.0.as_str()).collect();
        self.inner
            .update_playlist(&id.0, None, None, None, &ids, &[])
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))
    }

    /// Remove the song at a zero-based position from an EXISTING playlist
    /// (Subsonic `updatePlaylist` with `songIndexToRemove`). Backs a non-`Starred`
    /// `playlistdelete <name> <pos>`: no add, no rename - it only ever shrinks the
    /// playlist by one entry. Any Subsonic error surfaces to the caller so it can
    /// become a proper ACK rather than a silent no-op.
    pub async fn remove_from_playlist(
        &self,
        id: &PlaylistId,
        index: u32,
    ) -> Result<(), SubsonicError> {
        self.inner
            .update_playlist(&id.0, None, None, None, &[], &[index as i32])
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))
    }

    /// Truncate an EXISTING playlist to empty, keeping it (Subsonic
    /// `updatePlaylist` removing every index `0..len`). Backs `playlistclear`,
    /// which in MPD empties a playlist rather than deleting it.
    pub async fn clear_playlist(&self, id: &PlaylistId, len: usize) -> Result<(), SubsonicError> {
        let all: Vec<i32> = (0..len as i32).collect();
        self.inner
            .update_playlist(&id.0, None, None, None, &[], &all)
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))
    }

    /// All of the user's stored playlists (Subsonic `getPlaylists`). Songs are
    /// NOT included (`song_count` carries the count); use [`get_playlist`](Self::get_playlist)
    /// for the tracks. NEVER cached here - the handler owns any caching.
    pub async fn get_playlists(&self) -> Result<Vec<Playlist>, SubsonicError> {
        let playlists = self
            .inner
            .get_playlists(None)
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))?;
        Ok(playlists.into_iter().map(map_playlist).collect())
    }

    /// A single playlist WITH its songs (Subsonic `getPlaylist`). The wire
    /// `entry: Vec<Child>` maps through the shared [`map_song`].
    pub async fn get_playlist(&self, id: &PlaylistId) -> Result<Playlist, SubsonicError> {
        let pl = self
            .inner
            .get_playlist(&id.0)
            .await
            .map_err(map_request_error)?;
        Ok(map_playlist_with_songs(pl))
    }

    /// Delete a stored playlist (Subsonic `deletePlaylist`). Used by the live
    /// round-trip proof to clean up its throwaway playlist.
    pub async fn delete_playlist(&self, id: &PlaylistId) -> Result<(), SubsonicError> {
        self.inner
            .delete_playlist(&id.0)
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))
    }

    // ── internet radio stations (task cchte88: save + surface stations) ─────
    //
    // The CORE Subsonic Internet Radio endpoints (getInternetRadioStations /
    // createInternetRadioStation / updateInternetRadioStation /
    // deleteInternetRadioStation), NOT the synthetic algorithmic `Radio` browse
    // dir the handler keeps for random. `SubsonicClient` stays the one
    // file that touches the opensubsonic wire types; each wire
    // `data::InternetRadioStation` is decomposed to our `Station` at this boundary.

    /// All of the user's saved internet radio stations (Subsonic
    /// `getInternetRadioStations`). NEVER cached here - the handler owns any
    /// caching, and the Stations browse dir wants the freshest set right after a
    /// create/delete. Each wire row maps through the shared [`map_station`].
    pub async fn get_internet_radio_stations(&self) -> Result<Vec<Station>, SubsonicError> {
        let stations = self
            .inner
            .get_internet_radio_stations()
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))?;
        Ok(stations.into_iter().map(map_station).collect())
    }

    /// Create a NEW internet radio station from a raw stream URL, a display name,
    /// and an optional homepage (Subsonic `createInternetRadioStation`). NOTE the
    /// upstream returns `()`, NOT the created station or its id, so a caller that
    /// needs the fresh id must re-list via [`get_internet_radio_stations`](Self::get_internet_radio_stations)
    /// and match by name/url. The save flow does not need the id, so it does not
    /// re-list on the happy path.
    pub async fn create_internet_radio_station(
        &self,
        stream_url: &str,
        name: &str,
        home_page_url: Option<&str>,
    ) -> Result<(), SubsonicError> {
        self.inner
            .create_internet_radio_station(stream_url, name, home_page_url)
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))
    }

    /// Update an existing station's stream URL, name, and optional homepage
    /// (Subsonic `updateInternetRadioStation`). The station id selects which row
    /// to rewrite.
    pub async fn update_internet_radio_station(
        &self,
        id: &StationId,
        stream_url: &str,
        name: &str,
        home_page_url: Option<&str>,
    ) -> Result<(), SubsonicError> {
        self.inner
            .update_internet_radio_station(&id.0, stream_url, name, home_page_url)
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))
    }

    /// Delete a saved station (Subsonic `deleteInternetRadioStation`). Backs the
    /// live round-trip cleanup so a self-test leaves no station litter behind.
    pub async fn delete_internet_radio_station(
        &self,
        id: &StationId,
    ) -> Result<(), SubsonicError> {
        self.inner
            .delete_internet_radio_station(&id.0)
            .await
            .map_err(|e| SubsonicError::Request(e.to_string()))
    }
}

/// Tag-classed search3 hits, decomposed from the wire `SearchResult3` aggregate
/// so the aggregate never leaks past this boundary.
pub struct SearchHits {
    pub artists: Vec<Artist>,
    pub albums: Vec<Album>,
    pub songs: Vec<Song>,
}

/// The user's full starred set, decomposed from the single wire
/// `Starred2Content` aggregate (songs + albums + artists) so the aggregate never
/// leaks past this boundary. Mirrors [`SearchHits`].
pub struct Starred {
    pub songs: Vec<Song>,
    pub albums: Vec<Album>,
    pub artists: Vec<Artist>,
}

/// Route a [`Favorite`] to the three id slices the wire star/unstar call takes
/// (`id`, `albumId`, `artistId`). Exactly one slice is ever non-empty, so the
/// entity kind can never cross buckets. Kept as a free fn so the pure routing is
/// unit-testable without a network client.
fn star_slices(f: &Favorite) -> (Vec<&str>, Vec<&str>, Vec<&str>) {
    match f {
        Favorite::Song(id) => (vec![id.0.as_str()], vec![], vec![]),
        Favorite::Album(id) => (vec![], vec![id.0.as_str()], vec![]),
        Favorite::Artist(id) => (vec![], vec![], vec![id.0.as_str()]),
    }
}

// ── wire -> model mapping ──────────────────────────────────────────────────
//
// The wire types use i64/Option heavily; our model prefers non-optional u32 for
// counts. These mappers own that lossy conversion in ONE place (unwrap_or(0),
// then a saturating i64->u32 cast) so no caller has to think about it.

fn map_artist(a: data::ArtistId3) -> Artist {
    Artist {
        id: ArtistId(a.id),
        name: a.name,
        // wire album_count is Option<i64>; default 0, saturate into u32.
        album_count: i64_to_u32(a.album_count.unwrap_or(0)),
        starred: a.starred.is_some(),
        cover_art: a.cover_art,
    }
}

fn map_album(a: data::AlbumId3) -> Album {
    Album {
        id: AlbumId(a.id),
        name: a.name,
        artist: a.artist.unwrap_or_default(),
        artist_id: a.artist_id.map(ArtistId),
        year: a.year.map(|y| y.max(0) as u32),
        genre: a.genre,
        cover_art: a.cover_art,
        song_count: i64_to_u32(a.song_count.unwrap_or(0)),
        created: a.created,
        play_count: a.play_count.map(i64_to_u32),
        starred: a.starred.is_some(),
        tags: AlbumTags {
            labels: a.record_labels.unwrap_or_default().into_iter().map(|l| l.name).collect(),
            genres: a.genres.unwrap_or_default().into_iter().map(|g| g.name).collect(),
            moods: a.moods.unwrap_or_default(),
            release_types: a.release_types.unwrap_or_default(),
        },
    }
}

/// Map a wire `Child` (the universal media/song row) into our `Song`. Only the
/// song-relevant fields are carried; video/rating/podcast fields are dropped at
/// this boundary so the model never grows a wire-shaped tail.
/// Map a wire `Playlist` (list row, no songs) into our model. `song_count` is
/// Option<i64> on the wire; default 0, saturate into u32.
fn map_playlist(p: data::Playlist) -> Playlist {
    Playlist {
        id: PlaylistId(p.id),
        name: p.name,
        song_count: i64_to_u32(p.song_count.unwrap_or(0)),
        songs: Vec::new(),
        changed: p.changed,
    }
}

/// Map a wire `InternetRadioStation` into our model. Every field is String /
/// Option<String>, so this is a straight field copy with no lossy cast.
fn map_station(s: data::InternetRadioStation) -> Station {
    Station {
        id: StationId(s.id),
        name: s.name,
        stream_url: s.stream_url,
        home_page_url: s.home_page_url,
    }
}

/// Map a wire `PlaylistWithSongs` (the getPlaylist shape) into our model,
/// carrying the `entry` tracks through the shared [`map_song`].
fn map_playlist_with_songs(p: data::PlaylistWithSongs) -> Playlist {
    let songs: Vec<Song> = p.entry.into_iter().map(map_song).collect();
    Playlist {
        id: PlaylistId(p.id),
        // Prefer the true count from the materialized entries.
        song_count: songs.len() as u32,
        name: p.name,
        songs,
        changed: p.changed,
    }
}

/// One page of [`SubsonicClient::library_page`]. `listed` is the wire count, so a
/// pager can tell the end of the library (`listed < count`) from a page whose
/// entries were all dropped.
#[derive(Debug, Clone)]
pub struct LibraryPage {
    pub listed: usize,
    pub entries: Vec<LibraryEntry>,
}

/// A library song as a file: where the server says it lives and the identity the
/// offline store would fingerprint it by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryEntry {
    pub id: SongId,
    /// Library-relative path exactly as the server reports it. UNVALIDATED wire
    /// data: a caller confines it under its own root before touching the disk.
    /// Navidrome reports the real path only to players with "report real path"
    /// on; otherwise it is a synthesized `artist/album/nn - title.suffix`.
    pub path: String,
    /// The store fingerprint, built exactly as the store builds it at commit
    /// (size, sanitized suffix, verbatim `created`), so a feature file made from
    /// this entry carries the same validity key as one made from the mirror.
    pub fingerprint: crate::store::Fingerprint,
    /// "artist - title", for logs.
    pub label: String,
    /// The length the server reports, in seconds, when it reports one.
    pub duration_secs: Option<u32>,
}

fn map_library_entry(c: data::Child) -> Option<LibraryEntry> {
    let path = c.path.clone().filter(|p| !p.is_empty())?;
    let song = map_song(c);
    let fingerprint = crate::store::Fingerprint {
        size: song.size?,
        suffix: crate::store::sanitize_suffix(song.suffix.as_deref()),
        created: song.created.clone(),
        indexed: None,
    };
    let label = format!("{} - {}", song.artist.as_deref().unwrap_or("?"), song.title);
    let duration_secs = song.duration_secs;
    Some(LibraryEntry { id: song.id, path, fingerprint, label, duration_secs })
}

fn map_song(c: data::Child) -> Song {
    Song {
        id: SongId(c.id),
        title: c.title,
        album: c.album,
        album_id: c.album_id.map(AlbumId),
        artist: c.artist,
        track: c.track.map(|t| t.max(0) as u32),
        duration_secs: c.duration.map(|d| i64_to_u32(d)),
        cover_art: c.cover_art,
        starred: c.starred.is_some(),
        // richer metadata (feature 7)
        musicbrainz_id: c.music_brainz_id,
        disc: c.disc_number.map(|d| d.max(0) as u32),
        year: c.year.map(|y| y.max(0) as u32),
        genre: c.genre,
        bitrate: c.bit_rate.map(|b| b.max(0) as u32),
        comment: c.comment,
        // user_rating is 0..=5 on the wire; clamp into u8.
        user_rating: c.user_rating.map(|r| r.clamp(0, 5) as u8),
        // Composer: prefer the ready-made display string, else join the
        // "composer"-role contributors by artist name (OpenSubsonic only).
        composer: c
            .display_composer
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| contributors_by_role(&c.contributors, "composer")),
        // Performer: no display field exists; derive from the "performer"-role
        // contributors joined by artist name (OpenSubsonic only).
        performer: contributors_by_role(&c.contributors, "performer"),
        // Store identity fingerprint. These describe the ORIGINAL file, so they
        // are exactly the identity of what `/rest/download` returns - the whole
        // reason the store only ever mirrors originals. Deliberately NOT the
        // `transcoded_*` twins: mixing provenances is what the sidecar's
        // `endpoint = "download"` marker exists to make impossible.
        //
        // `size` is `i64` on the wire; a negative value is nonsense, so clamp it
        // to 0 rather than wrapping into a huge u64 (a huge fingerprint would
        // make every commit check fail forever instead of once).
        // THE ARTIST AS A HANDLE, not a name. `artist` is a display string; this is
        // what a client can navigate with, and the daemon has never emitted one.
        artist_id: c.artist_id.map(crate::model::ArtistId),
        // Four more `.max(0)` clamps for the same reason `size` has one: these are
        // `Option<i32>` on the wire, and a negative sample rate is nonsense rather
        // than a signal worth preserving.
        bpm: c.bpm.map(|v| v.max(0) as u32),
        sampling_rate: c.sampling_rate.map(|v| v.max(0) as u32),
        bit_depth: c.bit_depth.map(|v| v.max(0) as u32),
        channel_count: c.channel_count.map(|v| v.max(0) as u32),
        size: c.size.map(|s| s.max(0) as u64),
        // Kept verbatim here; the store sanitizes it to `[a-z0-9]{1,8}` (else
        // `bin`) before it can ever become a path component.
        suffix: c.suffix,
        content_type: c.content_type,
        created: c.created,
        // The user's listening history, as the server records it. Both are
        // `Option` on the wire AND the server omits the keys entirely when
        // there is no play record - it never sends `0` or `null` - so `None`
        // here honestly means "never played", and a missing stat can never read
        // as "played zero times just now". Do NOT `unwrap_or(0)` these the way
        // the count fields above do: a fabricated zero would be indistinguishable
        // from a real never-played row and would destroy the only signal.
        //
        // The count goes through the shared saturating cast (negative -> 0, huge
        // -> u32::MAX) but is `map`ped rather than `unwrap_or(0)`-ed, which is
        // the whole distinction. `played` is kept VERBATIM, exactly like
        // `created` - parsing is `Song::played_days_ago`'s job and cannot panic.
        play_count: c.play_count.map(i64_to_u32),
        played: c.played,
    }
}

/// Join the artist names of the `contributors` whose role matches `role`
/// (ASCII case-insensitive), into a ", "-separated display string. Returns
/// `None` when there are no contributors or none match the role - so a
/// plain-Subsonic server (which omits contributors) maps cleanly to `None`.
fn contributors_by_role(
    contributors: &Option<Vec<data::Contributor>>,
    role: &str,
) -> Option<String> {
    let names: Vec<&str> = contributors
        .as_ref()?
        .iter()
        .filter(|c| c.role.eq_ignore_ascii_case(role))
        .map(|c| c.artist.name.trim())
        .filter(|n| !n.is_empty())
        .collect();
    if names.is_empty() {
        None
    } else {
        Some(names.join(", "))
    }
}

/// Map a wire `Genre` (whose `name` is the renamed `value` field) into our
/// `Genre`, saturating the i64 counts into u32.
fn map_genre(g: data::Genre) -> Genre {
    Genre {
        name: g.name,
        song_count: i64_to_u32(g.song_count),
        album_count: i64_to_u32(g.album_count),
    }
}

/// Saturating i64 -> u32. Negative (never expected for a count) clamps to 0.
fn i64_to_u32(v: i64) -> u32 {
    v.clamp(0, u32::MAX as i64) as u32
}

/// Map a smart-list browse dirname to an `AlbumListType` (feature 5). The five
/// smart lists are the PascalCase variants defined in `api::lists` (re-exported
/// at the crate root as `AlbumListType`).
pub fn list_type_from_dirname(name: &str) -> Option<AlbumListType> {
    match name {
        "frequent" => Some(AlbumListType::Frequent),
        "newest" => Some(AlbumListType::Newest),
        "recent" => Some(AlbumListType::Recent),
        "highest" => Some(AlbumListType::Highest),
        "random" => Some(AlbumListType::Random),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // These deserialize the EXACT camelCase wire JSON an OpenSubsonic server
    // sends (through the real `opensubsonic::data` structs), then run our
    // wire->model mappers. This exercises the boundary honestly: if the crate's
    // field names/shapes drift, deserialization fails here, not silently in
    // production. It does not need a live server (the wire shape is fixed).

    #[test]
    fn map_request_error_distinguishes_notfound_from_transient() {
        // API code 70 (the item was authoritatively deleted) -> NotFound, so a
        // resume restore skips just that song instead of aborting forever.
        let not_found = opensubsonic::Error::Api(opensubsonic::SubsonicApiError {
            code: 70,
            message: "song not found".into(),
            help_url: None,
        });
        assert!(matches!(
            map_request_error(not_found),
            SubsonicError::NotFound(_)
        ));

        // Any other API code stays a (retryable) Request error.
        let generic = opensubsonic::Error::Api(opensubsonic::SubsonicApiError {
            code: 0,
            message: "generic".into(),
            help_url: None,
        });
        assert!(matches!(map_request_error(generic), SubsonicError::Request(_)));

        // A transport-level failure (backend not reachable) stays a Request
        // error, so restore aborts and preserves the saved queue for a retry.
        let other = opensubsonic::Error::Other("connection refused".into());
        assert!(matches!(map_request_error(other), SubsonicError::Request(_)));
    }

    #[test]
    fn map_request_error_calls_an_auth_failure_refused() {
        let auth = opensubsonic::Error::Api(opensubsonic::SubsonicApiError {
            code: 40,
            message: "wrong username or password".into(),
            help_url: None,
        });
        assert!(matches!(map_request_error(auth), SubsonicError::Refused(_)));
        assert!(refused_status(404) && refused_status(410) && refused_status(401));
        assert!(!refused_status(500) && !refused_status(503) && !refused_status(429));
    }

    #[test]
    fn map_artist_flattens_optional_count_and_starred() {
        let wire: data::ArtistId3 = serde_json::from_str(
            r#"{ "id": "ar-1", "name": "Kalabrese", "albumCount": 3,
                 "starred": "2024-01-02T03:04:05Z", "coverArt": "ca-9" }"#,
        )
        .unwrap();
        let a = map_artist(wire);
        assert_eq!(a.id, ArtistId("ar-1".into()));
        assert_eq!(a.name, "Kalabrese");
        assert_eq!(a.album_count, 3);
        assert!(a.starred);
        assert_eq!(a.cover_art.as_deref(), Some("ca-9"));
    }

    #[test]
    fn map_artist_defaults_missing_count_to_zero_and_unstarred() {
        let wire: data::ArtistId3 =
            serde_json::from_str(r#"{ "id": "ar-2", "name": "1300" }"#).unwrap();
        let a = map_artist(wire);
        assert_eq!(a.album_count, 0);
        assert!(!a.starred);
        assert_eq!(a.cover_art, None);
    }

    #[test]
    fn map_album_carries_year_genre_and_song_count() {
        let wire: data::AlbumId3 = serde_json::from_str(
            r#"{ "id": "al-1", "name": "Let Love Rumpel - Part 2",
                 "artist": "Kalabrese", "artistId": "ar-1", "year": 2019,
                 "genre": "Electronic", "songCount": 8 }"#,
        )
        .unwrap();
        let al = map_album(wire);
        assert_eq!(al.id, AlbumId("al-1".into()));
        assert_eq!(al.name, "Let Love Rumpel - Part 2");
        assert_eq!(al.artist, "Kalabrese");
        assert_eq!(al.artist_id, Some(ArtistId("ar-1".into())));
        assert_eq!(al.year, Some(2019));
        assert_eq!(al.genre.as_deref(), Some("Electronic"));
        assert_eq!(al.song_count, 8);
    }

    #[test]
    fn map_album_tolerates_missing_optionals() {
        let wire: data::AlbumId3 =
            serde_json::from_str(r#"{ "id": "al-2", "name": "Untitled" }"#).unwrap();
        let al = map_album(wire);
        assert_eq!(al.artist, ""); // unwrap_or_default
        assert_eq!(al.artist_id, None);
        assert_eq!(al.year, None);
        assert_eq!(al.song_count, 0);
    }

    #[test]
    fn map_song_maps_child_track_duration_and_album_link() {
        let wire: data::Child = serde_json::from_str(
            r#"{ "id": "so-1", "title": "Independent Us", "album": "Let Love Rumpel",
                 "albumId": "al-1", "artist": "Kalabrese", "track": 4,
                 "duration": 372, "coverArt": "ca-1",
                 "starred": "2024-05-01T00:00:00Z", "isDir": false }"#,
        )
        .unwrap();
        let s = map_song(wire);
        assert_eq!(s.id, SongId("so-1".into()));
        assert_eq!(s.title, "Independent Us");
        assert_eq!(s.album.as_deref(), Some("Let Love Rumpel"));
        assert_eq!(s.album_id, Some(AlbumId("al-1".into())));
        assert_eq!(s.artist.as_deref(), Some("Kalabrese"));
        assert_eq!(s.track, Some(4));
        assert_eq!(s.duration_secs, Some(372));
        assert_eq!(s.cover_art.as_deref(), Some("ca-1"));
        assert!(s.starred);
    }

    #[test]
    fn map_song_carries_richer_metadata_from_camelcase_wire() {
        // Feature 7: the richer tags must round-trip through the real Child
        // deserialization (camelCase wire names) into our Song.
        let wire: data::Child = serde_json::from_str(
            r#"{ "id": "so-9", "title": "Rumpel Pumpel", "isDir": false,
                 "year": 2019, "genre": "Electronic", "bitRate": 320,
                 "discNumber": 2, "comment": "vinyl rip",
                 "userRating": 5,
                 "musicBrainzId": "8f3e-abc" }"#,
        )
        .unwrap();
        let s = map_song(wire);
        assert_eq!(s.year, Some(2019));
        assert_eq!(s.genre.as_deref(), Some("Electronic"));
        assert_eq!(s.bitrate, Some(320));
        assert_eq!(s.disc, Some(2));
        assert_eq!(s.comment.as_deref(), Some("vinyl rip"));
        assert_eq!(s.user_rating, Some(5));
        assert_eq!(s.musicbrainz_id.as_deref(), Some("8f3e-abc"));
    }

    #[test]
    fn map_song_carries_the_store_fingerprint_fields() {
        // The offline store's identity fingerprint (size, suffix, created) plus
        // content_type must round-trip through the real camelCase Child wire
        // shape. `size` is the commit check for a download, so a drift in the
        // wire field name here must fail at THIS boundary, not silently produce
        // `None` and a store that can never commit anything.
        let wire: data::Child = serde_json::from_str(
            r#"{ "id": "so-11", "title": "Sonderbar", "isDir": false,
                 "size": 22548990, "suffix": "flac",
                 "contentType": "audio/flac",
                 "created": "2024-05-01T12:34:56.000Z",
                 "transcodedSuffix": "mp3",
                 "transcodedContentType": "audio/mpeg" }"#,
        )
        .unwrap();
        let s = map_song(wire);
        assert_eq!(s.size, Some(22_548_990));
        assert_eq!(s.suffix.as_deref(), Some("flac"));
        assert_eq!(s.content_type.as_deref(), Some("audio/flac"));
        assert_eq!(s.created.as_deref(), Some("2024-05-01T12:34:56.000Z"));
    }

    #[test]
    fn map_library_entry_keeps_path_and_builds_the_store_fingerprint() {
        let wire: data::Child = serde_json::from_str(
            r#"{ "id": "so-12", "title": "Changes", "artist": "David Bowie", "isDir": false,
                 "path": "David Bowie/Hunky Dory/01 - Changes.flac",
                 "size": 21171343, "suffix": "FLAC",
                 "created": "2024-05-01T12:34:56.000Z" }"#,
        )
        .unwrap();
        let e = map_library_entry(wire).unwrap();
        assert_eq!(e.id, SongId("so-12".into()));
        assert_eq!(e.path, "David Bowie/Hunky Dory/01 - Changes.flac");
        assert_eq!(e.label, "David Bowie - Changes");
        // The same mapping the store commits with: sanitized suffix, verbatim created.
        assert_eq!(
            e.fingerprint,
            crate::store::Fingerprint {
                size: 21_171_343,
                suffix: crate::store::sanitize_suffix(Some("FLAC")),
                created: Some("2024-05-01T12:34:56.000Z".into()),
                indexed: None,
            }
        );
        // No path or no size: cannot be located or fingerprinted, so dropped.
        let no_path: data::Child =
            serde_json::from_str(r#"{ "id": "a", "title": "t", "isDir": false, "size": 3 }"#).unwrap();
        assert!(map_library_entry(no_path).is_none());
        let no_size: data::Child =
            serde_json::from_str(r#"{ "id": "a", "title": "t", "isDir": false, "path": "x.flac" }"#).unwrap();
        assert!(map_library_entry(no_size).is_none());
    }

    #[test]
    fn map_song_store_fingerprint_absent_is_none_and_negative_size_clamps() {
        // A plain-Subsonic / minimal Child omits all four: honest None, never a
        // fabricated zero-size fingerprint that would let a 0-byte file commit.
        let bare: data::Child =
            serde_json::from_str(r#"{ "id": "so-12", "title": "X", "isDir": false }"#).unwrap();
        let s = map_song(bare);
        assert_eq!(s.size, None);
        assert_eq!(s.suffix, None);
        assert_eq!(s.content_type, None);
        assert_eq!(s.created, None);

        // A negative wire size (nonsense) clamps to 0 rather than wrapping into
        // ~1.8e19, which would make the commit length check unsatisfiable.
        let negative: data::Child = serde_json::from_str(
            r#"{ "id": "so-13", "title": "Y", "isDir": false, "size": -1 }"#,
        )
        .unwrap();
        assert_eq!(map_song(negative).size, Some(0));
    }

    #[test]
    fn map_song_carries_the_user_play_stats_from_the_camelcase_wire() {
        // `playCount` / `played` ride along on responses the daemon already makes
        // (getStarred2, getAlbum, search3, getSimilarSongs2), so a drift in either
        // wire field name must fail HERE and not silently degrade to "no history"
        // everywhere. The stamp is carried VERBATIM, offset and all - `map_song`
        // does no date arithmetic.
        let wire: data::Child = serde_json::from_str(
            r#"{ "id": "so-20", "title": "The Beginning of the End", "isDir": false,
                 "playCount": 21, "played": "2026-08-06T14:17:24+01:00" }"#,
        )
        .unwrap();
        let s = map_song(wire);
        assert_eq!(s.play_count, Some(21));
        assert_eq!(s.played.as_deref(), Some("2026-08-06T14:17:24+01:00"));

        // Nanosecond precision is a real shape on the wire and must survive
        // untouched too - it is the parser's problem, not the mapper's.
        let nanos: data::Child = serde_json::from_str(
            r#"{ "id": "so-21", "title": "Z", "isDir": false,
                 "playCount": 1, "played": "2026-07-10T11:45:09.98345312+01:00" }"#,
        )
        .unwrap();
        assert_eq!(
            map_song(nanos).played.as_deref(),
            Some("2026-07-10T11:45:09.98345312+01:00")
        );
    }

    #[test]
    fn map_song_absent_play_stats_are_none_and_never_a_fabricated_zero() {
        // THE load-bearing null case. The server OMITS both keys when there is no
        // play record - it never sends 0 and never sends null - so absence IS the
        // never-played signal. Mapping it to `Some(0)` (the `unwrap_or(0)` the
        // count fields above use) would make "never played" indistinguishable from
        // "played zero times just now" and destroy the signal entirely.
        let bare: data::Child =
            serde_json::from_str(r#"{ "id": "so-22", "title": "X", "isDir": false }"#).unwrap();
        let s = map_song(bare);
        assert_eq!(s.play_count, None, "absent playCount must NOT become Some(0)");
        assert_ne!(s.play_count, Some(0));
        assert_eq!(s.played, None);
        assert_eq!(s.played_days_ago(1_786_320_000), None);

        // One key present without the other is honest in both directions: neither
        // is inferred from the other.
        let only_count: data::Child = serde_json::from_str(
            r#"{ "id": "so-23", "title": "X", "isDir": false, "playCount": 4 }"#,
        )
        .unwrap();
        let s = map_song(only_count);
        assert_eq!(s.play_count, Some(4));
        assert_eq!(s.played, None);

        let only_played: data::Child = serde_json::from_str(
            r#"{ "id": "so-24", "title": "X", "isDir": false,
                 "played": "2026-08-06T14:17:24+01:00" }"#,
        )
        .unwrap();
        let s = map_song(only_played);
        assert_eq!(s.play_count, None);
        assert_eq!(s.played.as_deref(), Some("2026-08-06T14:17:24+01:00"));
    }

    #[test]
    fn map_song_play_count_saturates_instead_of_wrapping() {
        // A negative count is nonsense: clamp to 0 rather than wrapping into ~4.3e9,
        // which would read as the most-played track in the library forever. Note
        // this is `Some(0)` - a PRESENT but absurd count - which is a different
        // fact from the absent case above, and stays distinguishable.
        let negative: data::Child = serde_json::from_str(
            r#"{ "id": "so-25", "title": "X", "isDir": false, "playCount": -7 }"#,
        )
        .unwrap();
        assert_eq!(map_song(negative).play_count, Some(0));

        // A count beyond u32 saturates at the ceiling rather than truncating to a
        // small number (a plain `as u32` on i64::MAX would yield u32::MAX here by
        // luck, but on 2^32 would yield 0 - the case that must not silently pass).
        let huge: data::Child = serde_json::from_str(
            r#"{ "id": "so-26", "title": "X", "isDir": false, "playCount": 4294967296 }"#,
        )
        .unwrap();
        assert_eq!(map_song(huge).play_count, Some(u32::MAX));
    }

    #[test]
    fn map_song_derives_composer_and_performer_from_opensubsonic_fields() {
        // Composer comes from the ready-made displayComposer; performer is
        // derived from the contributors whose role is "performer" (joined by
        // artist name). Both are OpenSubsonic-only and must round-trip through
        // the real camelCase Child deserialization.
        let wire: data::Child = serde_json::from_str(
            r#"{ "id": "so-7", "title": "Air on the G String", "isDir": false,
                 "displayComposer": "J.S. Bach",
                 "contributors": [
                   { "role": "composer", "artist": { "id": "ar-b", "name": "J.S. Bach" } },
                   { "role": "performer", "subRole": "violin",
                     "artist": { "id": "ar-v", "name": "Itzhak Perlman" } },
                   { "role": "performer", "subRole": "cello",
                     "artist": { "id": "ar-c", "name": "Yo-Yo Ma" } }
                 ] }"#,
        )
        .unwrap();
        let s = map_song(wire);
        assert_eq!(s.composer.as_deref(), Some("J.S. Bach"));
        assert_eq!(s.performer.as_deref(), Some("Itzhak Perlman, Yo-Yo Ma"));
    }

    #[test]
    fn map_song_composer_falls_back_to_contributors_when_no_display() {
        // No displayComposer: fall back to the "composer"-role contributors.
        let wire: data::Child = serde_json::from_str(
            r#"{ "id": "so-8", "title": "Nocturne", "isDir": false,
                 "contributors": [
                   { "role": "COMPOSER", "artist": { "id": "ar-x", "name": "Chopin" } }
                 ] }"#,
        )
        .unwrap();
        let s = map_song(wire);
        assert_eq!(s.composer.as_deref(), Some("Chopin"));
        assert_eq!(s.performer, None);
    }

    #[test]
    fn map_song_empty_display_composer_falls_back_and_never_yields_empty() {
        // An EMPTY displayComposer must not short-circuit the contributor
        // fallback (else the real composer is lost and composer=Some("") would
        // spuriously match `find composer ""`).
        let wire: data::Child = serde_json::from_str(
            r#"{ "id": "so-9", "title": "Prelude", "isDir": false,
                 "displayComposer": "",
                 "contributors": [
                   { "role": "composer", "artist": { "id": "ar-y", "name": "Bach" } }
                 ] }"#,
        )
        .unwrap();
        let s = map_song(wire);
        assert_eq!(s.composer.as_deref(), Some("Bach"));
        // No contributors and empty display -> None, never Some("").
        let bare: data::Child = serde_json::from_str(
            r#"{ "id": "so-10", "title": "X", "isDir": false, "displayComposer": "" }"#,
        )
        .unwrap();
        assert_eq!(map_song(bare).composer, None);
    }

    #[test]
    fn map_genre_saturates_counts() {
        let wire: data::Genre = serde_json::from_str(
            r#"{ "value": "Techno", "songCount": 42, "albumCount": 7 }"#,
        )
        .unwrap();
        let g = map_genre(wire);
        assert_eq!(g.name, "Techno");
        assert_eq!(g.song_count, 42);
        assert_eq!(g.album_count, 7);
    }

    #[test]
    fn list_type_from_dirname_maps_the_five_smart_lists() {
        use opensubsonic::AlbumListType as T;
        assert!(matches!(list_type_from_dirname("frequent"), Some(T::Frequent)));
        assert!(matches!(list_type_from_dirname("newest"), Some(T::Newest)));
        assert!(matches!(list_type_from_dirname("recent"), Some(T::Recent)));
        assert!(matches!(list_type_from_dirname("highest"), Some(T::Highest)));
        assert!(matches!(list_type_from_dirname("random"), Some(T::Random)));
        assert!(list_type_from_dirname("bogus").is_none());
    }

    #[test]
    fn connect_threads_configured_client_name_into_c_param() {
        // The configured client_name must reach the OpenSubsonic `c=` param, not
        // the crate's default. stream_url bakes the full query (including c=) so
        // we can read it back off a real SubsonicClient built via connect().
        let cfg = ServerConfig {
            url: "https://music.example.com".into(),
            username: "alice".into(),
            password: "s3cr3t".into(),
            client_name: "hypodj-custom".into(),
        };
        // connect() builds a real reqwest client, which needs system CA certs.
        // In a network-isolated build sandbox no CA certs are present and the
        // upstream reqwest builder aborts; that is environmental, not a wiring
        // failure, so skip the assertion there. Outside the sandbox (devshell /
        // CI with certs) this runs and proves the c= param carries client_name.
        let client = match std::panic::catch_unwind(|| SubsonicClient::connect(&cfg)) {
            Ok(Ok(c)) => c,
            _ => {
                eprintln!("skipping: no CA certs (sandbox); connect() not exercisable here");
                return;
            }
        };
        let url = client.stream_url(&SongId("so-1".into())).expect("stream url");
        let has_c = url
            .query_pairs()
            .any(|(k, v)| k == "c" && v == "hypodj-custom");
        assert!(has_c, "c= param must carry configured client_name; got {url}");
    }

    #[test]
    fn download_url_is_built_on_its_own_and_carries_no_stream_parameter() {
        // The offline store keeps ORIGINALS ONLY. A base URL with a PATH PREFIX is the
        // case a naively built URL breaks (`/music/rest/download`, not `/rest/download`).
        for base in ["https://music.example.com/music", "https://music.example.com/music/"] {
            let cfg = ServerConfig {
                url: base.into(),
                username: "alice".into(),
                password: "s3cr3t".into(),
                client_name: "hypodj".into(),
            };
            let client = match std::panic::catch_unwind(|| SubsonicClient::connect(&cfg)) {
                Ok(Ok(c)) => c,
                _ => {
                    eprintln!("skipping: no CA certs (sandbox); connect() not exercisable here");
                    return;
                }
            };
            let q = |u: &Url| -> std::collections::BTreeMap<String, String> {
                u.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect()
            };
            let id = SongId("so-1".into());
            let download = client.download_url(&id).expect("download url");
            assert_eq!(download.host_str(), Some("music.example.com"));
            assert_eq!(download.path(), "/music/rest/download");
            let mut d = q(&download);
            assert_eq!(
                d.keys().map(String::as_str).collect::<Vec<_>>(),
                ["c", "f", "id", "s", "t", "u", "v"],
                "exactly the auth and identity query"
            );
            assert_eq!(d["id"], "so-1");

            // What `stream_url` would build if playback asked for a transcode: its extra
            // parameters are real, and they are the ONLY difference from the download.
            // The salt and token are re-minted per call, so they never compare equal.
            let transcoded =
                client.inner.stream_url(&id.0, Some(192), Some("opus")).expect("stream url");
            let mut t = q(&transcoded);
            assert_eq!(t.remove("maxBitRate").as_deref(), Some("192"));
            assert_eq!(t.remove("format").as_deref(), Some("opus"));
            for k in ["s", "t"] {
                assert!(!d.remove(k).unwrap_or_default().is_empty(), "{k} authenticates it");
                t.remove(k);
            }
            assert_eq!(d, t, "same user, version, client and id as what plays");
        }
    }

    #[test]
    fn metadata_http_bounds_are_ordered_and_far_under_the_kernel_syn_wait() {
        // The reason the injected client exists: an unreachable server must be a
        // second-scale verdict, not the ~127s of kernel SYN retries the upstream's
        // timeout-less `reqwest::Client::new()` inherits. A connect bound at or
        // above the total bound would be dead code, so pin the ordering too.
        assert!(
            METADATA_CONNECT_TIMEOUT < METADATA_REQUEST_TIMEOUT,
            "a connect bound at/above the total bound can never fire"
        );
        assert!(
            METADATA_REQUEST_TIMEOUT <= Duration::from_secs(30),
            "the total bound must stay well under a blackhole SYN ladder"
        );
    }

    /// The BOUND ITSELF, exercised end to end - the one thing the constant-ordering
    /// assertions above cannot prove. Drop `.with_http_client(http)` from `connect`
    /// and this test is what fails: the upstream's timeout-less default client would
    /// sit on a server that never answers until the kernel gives up, which is the
    /// ~127s-per-call hang the injection exists to delete.
    ///
    /// Needs NO outbound network: plain http to a loopback listener this test binds
    /// itself, ACCEPTED and then answered with nothing - the blackhole shape without
    /// the blackhole, so only the client's own timeout can end the request.
    ///
    /// It DOES need a constructible HTTP client, which the certless nix build
    /// sandbox cannot give: reqwest's rustls platform verifier has no roots to load
    /// there, so `Client::builder().build()` fails and `connect` returns Init before
    /// any URL is touched (verified: the sandbox reports `builder error`). That is
    /// the same environmental bar `handler_with_null_player` skips on, so this test
    /// skips on exactly that ONE condition - a client that BUILDS and is not bounded
    /// still fails. The devshell `cargo test --workspace` gate is where it bites.
    ///
    /// The clock is PAUSED, so the 15s bound is observed in virtual time (tokio
    /// auto-advances while the runtime is idle) and the test costs milliseconds. The
    /// outer guard turns a regression into a FAILURE rather than a hung harness.
    #[tokio::test(start_paused = true)]
    async fn ping_is_bounded_when_the_server_accepts_and_then_answers_nothing() {
        let cfg = ServerConfig {
            url: "http://127.0.0.1:1".into(),
            username: "u".into(),
            password: "p".into(),
            client_name: "hypodj-test".into(),
        };
        if let Err(e) = SubsonicClient::connect(&cfg) {
            eprintln!("skipping: no HTTP client is constructible here ({e})");
            return;
        }

        let listener =
            tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind a loopback port");
        let addr = listener.local_addr().expect("local addr");
        // Accept and HOLD every connection: an open socket that never replies. If
        // the streams were dropped the peer would see EOF and fail early, proving
        // nothing about the timeout.
        let sink = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                held.push(stream);
            }
        });

        let client = SubsonicClient::connect(&ServerConfig { url: format!("http://{addr}"), ..cfg })
            .expect("connect builds the bounded client");
        let guard = METADATA_REQUEST_TIMEOUT * 4;
        let started = tokio::time::Instant::now();
        let outcome = tokio::time::timeout(guard, client.ping()).await;
        let waited = started.elapsed();
        sink.abort();

        match outcome {
            Ok(Err(_)) => {}
            Ok(Ok(())) => panic!("a server that never answers cannot ping successfully"),
            Err(_) => panic!(
                "ping() outlasted {guard:?} against a socket that accepts and never answers: the metadata client is NOT bounded (is `with_http_client` still wired into connect?)"
            ),
        }
        assert!(
            waited <= METADATA_REQUEST_TIMEOUT,
            "the failure must land ON the configured bound, not somewhere past it (waited {waited:?})"
        );
    }

    #[tokio::test]
    async fn ping_surfaces_a_refused_connection_as_a_transient_error() {
        // Wiring proof for the injected client: a request through it still reports
        // failures as ordinary transient errors (what the daemon's greet warns on
        // and continues past), rather than panicking or reporting NotFound. Port 1
        // on loopback is unbindable by any normal process, so this is an instant
        // local ECONNREFUSED - no network and no wall-clock wait.
        let cfg = ServerConfig {
            url: "http://127.0.0.1:1".into(),
            username: "u".into(),
            password: "p".into(),
            client_name: "hypodj-test".into(),
        };
        let client = match std::panic::catch_unwind(|| SubsonicClient::connect(&cfg)) {
            Ok(Ok(c)) => c,
            _ => {
                eprintln!("skipping: no CA certs (sandbox); connect() not exercisable here");
                return;
            }
        };
        match client.ping().await {
            Err(SubsonicError::Request(_)) => {}
            other => panic!("a refused port must be a transient Request error, got {other:?}"),
        }
    }

    /// Assert `text` carries no credential value: every `u=`/`t=`/`s=`/`p=`/`apiKey=`
    /// query param must read `REDACTED`, and the fixture user/password never appear.
    fn assert_no_secrets(text: &str, user: &str, password: &str) {
        assert!(!text.contains(user), "username leaked: {text}");
        assert!(!text.contains(password), "password leaked: {text}");
        for sep in ['?', '&'] {
            for k in SECRET_QUERY_KEYS {
                let needle = format!("{sep}{k}=");
                for (i, _) in text.match_indices(&needle) {
                    assert!(
                        text[i + needle.len()..].starts_with(REDACTED),
                        "{k}= value not redacted: {text}"
                    );
                }
            }
        }
    }

    #[test]
    fn cover_cacheability_follows_the_servers_cache_control() {
        // The two shapes Navidrome actually sends (live, 2026-12-03).
        assert!(cache_control_allows_store("public, max-age=31536000, immutable"));
        assert!(!cache_control_allows_store("no-store"), "the placeholder");
        assert!(!cache_control_allows_store("private, no-cache"));
        assert!(!cache_control_allows_store("max-age=0"));
        assert!(cache_control_allows_store(""), "no header keeps the old behaviour");
    }

    #[test]
    fn redact_secrets_strips_every_auth_param_and_nothing_else() {
        let raw = "error sending request for url (http://h:4533/rest/getStarred2?u=alice&t=abc123&s=salt9&v=1.16.1&c=hypodj&f=json&p=enc:7365&apiKey=K)";
        let red = redact_secrets(raw);
        assert_eq!(
            red,
            "error sending request for url (http://h:4533/rest/getStarred2?u=REDACTED&t=REDACTED&s=REDACTED&v=1.16.1&c=hypodj&f=json&p=REDACTED&apiKey=REDACTED)"
        );
        // Prose and non-auth params are untouched.
        assert_eq!(redact_secrets("songs=3 & tags=x ?q=1"), "songs=3 & tags=x ?q=1");
        // Display and Debug both redact, whatever variant a caller built.
        for e in [
            SubsonicError::Request(raw.into()),
            SubsonicError::Init(raw.into()),
            SubsonicError::NotFound(raw.into()),
        ] {
            assert_no_secrets(&e.to_string(), "alice", "abc123");
            assert_no_secrets(&format!("{e:?}"), "alice", "abc123");
        }
    }

    #[tokio::test]
    async fn connection_errors_never_carry_the_auth_query() {
        // Regression for the offline `djc what is favorited` leak: reqwest's error
        // Display embeds the full request URL, auth query included. Port 1 on
        // loopback refuses instantly (no network, no wall-clock wait).
        let (user, password) = ("fixtureuser-q7", "fixturepass-z9");
        let cfg = ServerConfig {
            url: "http://127.0.0.1:1".into(),
            username: user.into(),
            password: password.into(),
            client_name: "hypodj-test".into(),
        };
        let client = match std::panic::catch_unwind(|| SubsonicClient::connect(&cfg)) {
            Ok(Ok(c)) => c,
            _ => {
                eprintln!("skipping: no CA certs (sandbox); connect() not exercisable here");
                return;
            }
        };
        // The token the request would carry, so the assertion is about real values.
        let stream = client.stream_url(&SongId("x".into())).expect("stream url");
        let token: String = stream.query_pairs().find(|(k, _)| k == "t").map(|(_, v)| v.into_owned()).unwrap_or_default();
        let errs = [
            client.ping().await.err(),
            client.starred().await.err(),
            client.search3("anything").await.err(),
            client.song(&SongId("x".into())).await.err(),
            client.cover_art("x").await.err(),
            client.cover_art_fetch("x").await.err(),
        ];
        for e in errs {
            let e = e.expect("an unreachable server must error");
            for text in [e.to_string(), format!("{e:?}")] {
                assert!(text.contains("127.0.0.1"), "error should still name the host: {text}");
                assert_no_secrets(&text, user, password);
                if !token.is_empty() {
                    assert!(!text.contains(&token), "token leaked: {text}");
                }
            }
        }
    }

    #[test]
    fn star_slices_populate_exactly_one_bucket_per_kind() {
        // Offline proxy for the network-only star()/unstar() send: assert the
        // Favorite variant selects exactly the right one of (id, albumId,
        // artistId), so a song can never cross into the album/artist bucket.
        let song = Favorite::Song(SongId("so-1".into()));
        let (s, a, r) = star_slices(&song);
        assert_eq!(s, vec!["so-1"]);
        assert!(a.is_empty() && r.is_empty());

        let album = Favorite::Album(AlbumId("al-1".into()));
        let (s, a, r) = star_slices(&album);
        assert_eq!(a, vec!["al-1"]);
        assert!(s.is_empty() && r.is_empty());

        let artist = Favorite::Artist(ArtistId("ar-1".into()));
        let (s, a, r) = star_slices(&artist);
        assert_eq!(r, vec!["ar-1"]);
        assert!(s.is_empty() && a.is_empty());
    }

    #[test]
    fn starred_maps_all_three_buckets_from_camelcase_wire() {
        // An EXACT getStarred2 payload with populated artist+album+song arrays
        // deserialized through the real Starred2Content, then mapped. A future
        // crate field rename breaks deserialization here, not silently in prod.
        let wire: opensubsonic::Starred2Content = serde_json::from_str(
            r#"{
                "artist": [{ "id": "ar-1", "name": "Kalabrese", "starred": "2024-01-01T00:00:00Z" }],
                "album": [{ "id": "al-1", "name": "Rumpel", "artist": "Kalabrese", "songCount": 8 }],
                "song": [{ "id": "so-1", "title": "Independent Us", "isDir": false,
                           "starred": "2024-05-01T00:00:00Z" }]
            }"#,
        )
        .unwrap();
        let starred = Starred {
            songs: wire.song.into_iter().map(map_song).collect(),
            albums: wire.album.into_iter().map(map_album).collect(),
            artists: wire.artist.into_iter().map(map_artist).collect(),
        };
        assert_eq!(starred.songs.len(), 1);
        assert_eq!(starred.songs[0].id, SongId("so-1".into()));
        assert!(starred.songs[0].starred);
        assert_eq!(starred.albums.len(), 1);
        assert_eq!(starred.albums[0].id, AlbumId("al-1".into()));
        assert_eq!(starred.artists.len(), 1);
        assert_eq!(starred.artists[0].id, ArtistId("ar-1".into()));
        assert!(starred.artists[0].starred);
    }

    #[test]
    fn starred_degrades_to_empty_album_artist_on_plain_subsonic() {
        // A plain-Subsonic getStarred2 with ONLY the song array: #[serde(default)]
        // yields empty album+artist vecs, no error.
        let wire: opensubsonic::Starred2Content = serde_json::from_str(
            r#"{ "song": [{ "id": "so-1", "title": "X", "isDir": false }] }"#,
        )
        .unwrap();
        let starred = Starred {
            songs: wire.song.into_iter().map(map_song).collect(),
            albums: wire.album.into_iter().map(map_album).collect(),
            artists: wire.artist.into_iter().map(map_artist).collect(),
        };
        assert_eq!(starred.songs.len(), 1);
        assert!(starred.albums.is_empty());
        assert!(starred.artists.is_empty());
    }

    #[test]
    fn map_sonic_match_entry_through_map_song_preserves_fields() {
        // A getSonicSimilarTracks row is a Child flattened alongside a similarity
        // score. Deserialize the EXACT wire shape through the real SonicMatch, then
        // map `entry` via map_song - the same boundary sonic_similar_tracks uses.
        // The score is dropped in v1; id/title/genre/year must survive.
        let wire: data::SonicMatch = serde_json::from_str(
            r#"{ "id": "so-42", "title": "Similar One", "isDir": false,
                 "genre": "Techno", "year": 2021, "similarity": 0.87 }"#,
        )
        .unwrap();
        assert!((wire.similarity - 0.87).abs() < 1e-9);
        let s = map_song(wire.entry);
        assert_eq!(s.id, SongId("so-42".into()));
        assert_eq!(s.title, "Similar One");
        assert_eq!(s.genre.as_deref(), Some("Techno"));
        assert_eq!(s.year, Some(2021));
    }

    /// The one guarantee that keeps server text from corrupting the MPD frame.
    ///
    /// Pairs go out as `"{key}: {value}\n"` with no escaping, so a value containing a
    /// newline can fabricate a bare `OK` and end the response early - desyncing the
    /// socket for the rest of the connection. Nothing downstream re-checks this, so it
    /// is checked here, at the only place multi-line server text is turned into values.
    #[test]
    fn clean_lines_splits_crlf_and_can_never_return_an_embeddable_newline() {
        let out = SubsonicClient::clean_lines("line one\r\n\r\nline: two\r\n");
        assert_eq!(out, vec!["line one".to_string(), "line: two".to_string()]);
        // A colon inside a line is FINE and must survive: MPD splits a pair on the
        // FIRST ": ", so a lyric like "line: two" is a well-formed value.
        assert!(out.iter().any(|l| l.contains(": ")));
        // The invariant, stated as the test's real subject: no element may carry a
        // character that could terminate or forge a protocol line.
        for l in &out {
            assert!(!l.contains('\n'), "a newline would end the frame early: {l:?}");
            assert!(!l.contains('\r'), "a CR would corrupt the line: {l:?}");
            assert!(!l.chars().any(char::is_control), "no control chars: {l:?}");
        }
        // Text that is only whitespace and terminators yields nothing at all, so a
        // heading is never drawn over an empty section.
        assert!(SubsonicClient::clean_lines("\r\n   \r\n").is_empty());
        assert!(SubsonicClient::clean_lines("").is_empty());
        // A lone bare "OK" from a server is kept as a VALUE - it is only dangerous if
        // it reaches the start of a line, which the "key: " prefix prevents.
        assert_eq!(SubsonicClient::clean_lines("OK"), vec!["OK".to_string()]);
    }

    #[test]
    fn supports_is_true_only_for_probed_ext_and_false_on_empty_set() {
        // Offline construction of the extension set (no network): a plain-Subsonic
        // backend has an empty set, so supports() is false for everything; a probed
        // set returns true only for names actually present.
        let cfg = ServerConfig {
            url: "https://music.example.com".into(),
            username: "alice".into(),
            password: "s3cr3t".into(),
            client_name: "hypodj".into(),
        };
        let mut client = match std::panic::catch_unwind(|| SubsonicClient::connect(&cfg)) {
            Ok(Ok(c)) => c,
            _ => {
                eprintln!("skipping: no CA certs (sandbox); connect() not exercisable here");
                return;
            }
        };
        assert!(!client.supports(SONIC_SIMILARITY_EXT));
        assert!(!client.supports("anything"));
        client.supported_exts.insert(SONIC_SIMILARITY_EXT.to_string());
        assert!(client.supports(SONIC_SIMILARITY_EXT));
        assert!(!client.supports("playbackReport"));
    }

    #[test]
    fn i64_to_u32_saturates_and_clamps() {
        assert_eq!(i64_to_u32(-5), 0);
        assert_eq!(i64_to_u32(0), 0);
        assert_eq!(i64_to_u32(42), 42);
        assert_eq!(i64_to_u32(i64::MAX), u32::MAX);
    }

    #[test]
    fn map_playlist_list_row_carries_id_name_count_and_no_songs() {
        // A getPlaylists row (no songs). song_count comes from the wire; the
        // list fetch never materializes tracks, so `songs` stays empty.
        let wire: data::Playlist = serde_json::from_str(
            r#"{ "id": "pl-7", "name": "Warm Room", "songCount": 12,
                 "owner": "alice", "public": false }"#,
        )
        .unwrap();
        let p = map_playlist(wire);
        assert_eq!(p.id, PlaylistId("pl-7".into()));
        assert_eq!(p.name, "Warm Room");
        assert_eq!(p.song_count, 12);
        assert!(p.songs.is_empty());
    }

    #[test]
    fn map_station_from_camelcase_wire() {
        // The EXACT getInternetRadioStations row shape (camelCase streamUrl /
        // homepageUrl) deserialized through the real InternetRadioStation, then
        // mapped. A future crate field rename breaks deserialization HERE, not
        // silently in production.
        let wire: data::InternetRadioStation = serde_json::from_str(
            r#"{ "id": "ir-1", "name": "NTS 1",
                 "streamUrl": "https://stream-relay-geo.ntslive.net/stream",
                 "homePageUrl": "https://nts.live" }"#,
        )
        .unwrap();
        let s = map_station(wire);
        assert_eq!(s.id, StationId("ir-1".into()));
        assert_eq!(s.name, "NTS 1");
        assert_eq!(s.stream_url, "https://stream-relay-geo.ntslive.net/stream");
        assert_eq!(s.home_page_url.as_deref(), Some("https://nts.live"));
    }

    #[test]
    fn map_station_tolerates_missing_homepage() {
        // homepageUrl is optional on the wire (serde default None); a station
        // without one maps cleanly to `home_page_url == None`.
        let wire: data::InternetRadioStation = serde_json::from_str(
            r#"{ "id": "ir-2", "name": "NTS 2", "streamUrl": "https://n/2" }"#,
        )
        .unwrap();
        let s = map_station(wire);
        assert_eq!(s.id, StationId("ir-2".into()));
        assert_eq!(s.stream_url, "https://n/2");
        assert_eq!(s.home_page_url, None);
    }

    #[test]
    fn map_playlist_with_songs_materializes_entries_and_recomputes_count() {
        // A getPlaylist row carries `entry: [Child]`; songs map through map_song
        // and song_count is derived from the true entry count.
        let wire: data::PlaylistWithSongs = serde_json::from_str(
            r#"{ "id": "pl-9", "name": "Set", "songCount": 99,
                 "entry": [
                   { "id": "s-1", "title": "One", "isDir": false },
                   { "id": "s-2", "title": "Two", "isDir": false }
                 ] }"#,
        )
        .unwrap();
        let p = map_playlist_with_songs(wire);
        assert_eq!(p.id, PlaylistId("pl-9".into()));
        assert_eq!(p.songs.len(), 2);
        assert_eq!(p.song_count, 2);
        assert_eq!(p.songs[0].id, SongId("s-1".into()));
        assert_eq!(p.songs[1].title, "Two");
    }

    // ── LIVE Navidrome round-trip (GAP cusq3zaw proof) ─────────────────────
    //
    // The sanctioned proof per CLAUDE.md: a REAL create -> read-back -> delete
    // against the live server the daemon is configured for, leaving no litter.
    // `#[ignore]` so the default/sandboxed test run skips it (certless, no
    // network); run with `cargo test -p hypodj-core -- --ignored
    // playlist_round_trip`. Reads config from env, NEVER printing the password.
    #[tokio::test]
    #[ignore = "requires a live Navidrome (HYPODJ_TEST_URL/USER/PASS) + two real song ids"]
    async fn live_playlist_create_readback_delete_round_trip() {
        // Config from env; the password is never echoed anywhere.
        let (url, username, password) = match (
            std::env::var("HYPODJ_TEST_URL"),
            std::env::var("HYPODJ_TEST_USER"),
            std::env::var("HYPODJ_TEST_PASS"),
        ) {
            (Ok(u), Ok(n), Ok(p)) => (u, n, p),
            _ => {
                eprintln!("skipping live round-trip: HYPODJ_TEST_URL/USER/PASS not set");
                return;
            }
        };
        let cfg = ServerConfig {
            url,
            username,
            password,
            client_name: "hypodj-selftest".into(),
        };
        let client = SubsonicClient::connect(&cfg).expect("connect");
        client.ping().await.expect("ping live server");

        // Pick two real song ids from a random-songs pull (no hardcoded ids).
        let seed = client.random_songs(Some(2)).await.expect("random songs");
        assert!(seed.len() >= 2, "need at least 2 songs on the server");
        let song_ids: Vec<SongId> = seed.iter().take(2).map(|s| s.id.clone()).collect();

        // Uniquely-named throwaway so a leftover from a crashed run never clashes.
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let name = format!("hypodj-selftest-{nonce}");

        // (a) create
        let pid = client
            .create_playlist(&name, &song_ids)
            .await
            .expect("create_playlist");

        // (b) read back: it exists in the list AND carries our songs.
        let listed = client.get_playlists().await.expect("get_playlists");
        assert!(
            listed.iter().any(|p| p.id == pid && p.name == name),
            "created playlist must appear in getPlaylists"
        );
        let full = client.get_playlist(&pid).await.expect("get_playlist");
        let got: std::collections::HashSet<_> = full.songs.iter().map(|s| &s.id).collect();
        for want in &song_ids {
            assert!(got.contains(want), "playlist must contain seeded song {want:?}");
        }

        // (c) delete: clean up the side effect - leave no litter.
        client.delete_playlist(&pid).await.expect("delete_playlist");
        let after = client.get_playlists().await.expect("get_playlists after delete");
        assert!(
            !after.iter().any(|p| p.id == pid),
            "deleted playlist must be gone"
        );
    }

    // ── LIVE playlist position-delete + whole-clear (Part 1 proof) ─────────
    //
    // Proves the two paths a non-`Starred` `playlistdelete`/`playlistclear` drive:
    // remove a song at a position via updatePlaylist(songIndexToRemove), then
    // remove the whole playlist via deletePlaylist. `#[ignore]` (certless/no
    // network in the sandbox); run with `cargo test -p hypodj-core -- --ignored
    // live_playlist_position_delete_and_clear`. Never prints the password; leaves
    // no litter.
    #[tokio::test]
    #[ignore = "requires a live Navidrome (HYPODJ_TEST_URL/USER/PASS) + three real song ids"]
    async fn live_playlist_position_delete_and_clear() {
        let (url, username, password) = match (
            std::env::var("HYPODJ_TEST_URL"),
            std::env::var("HYPODJ_TEST_USER"),
            std::env::var("HYPODJ_TEST_PASS"),
        ) {
            (Ok(u), Ok(n), Ok(p)) => (u, n, p),
            _ => {
                eprintln!("skipping live delete: HYPODJ_TEST_URL/USER/PASS not set");
                return;
            }
        };
        let cfg = ServerConfig { url, username, password, client_name: "hypodj-selftest".into() };
        let client = SubsonicClient::connect(&cfg).expect("connect");
        client.ping().await.expect("ping live server");

        let seed = client.random_songs(Some(3)).await.expect("random songs");
        assert!(seed.len() >= 3, "need at least 3 songs on the server");
        let song_ids: Vec<SongId> = seed.iter().take(3).map(|s| s.id.clone()).collect();

        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let name = format!("hypodj-selftest-del-{nonce}");

        let pid = client.create_playlist(&name, &song_ids).await.expect("create");

        // Position-delete: drop index 0, then verify that song is gone and the
        // other two remain (order-independent membership check).
        let removed = song_ids[0].clone();
        client.remove_from_playlist(&pid, 0).await.expect("remove_from_playlist");
        let after_remove = client.get_playlist(&pid).await.expect("get_playlist");
        let ids: std::collections::HashSet<_> = after_remove.songs.iter().map(|s| &s.id).collect();
        assert!(!ids.contains(&removed), "position-deleted song must be gone");
        assert_eq!(after_remove.songs.len(), 2, "exactly one song removed");
        for want in &song_ids[1..] {
            assert!(ids.contains(want), "surviving song {want:?} must remain");
        }

        // Whole-clear: deletePlaylist removes it entirely.
        client.delete_playlist(&pid).await.expect("delete_playlist");
        let after = client.get_playlists().await.expect("get_playlists after delete");
        assert!(!after.iter().any(|p| p.id == pid), "cleared playlist must be gone");
    }

    // ── LIVE Navidrome internet-radio round-trip (task cchte88 proof) ──────
    //
    // The sanctioned proof per CLAUDE.md: a REAL create -> read-back -> delete of
    // a CLEARLY test-named throwaway station against the live server, leaving no
    // litter in the user's real Navidrome. `#[ignore]` so the default/sandboxed
    // run skips it (certless, no network); run with `cargo test -p hypodj-core --
    // --ignored live_internet_radio_station_round_trip`. Reads config from env,
    // NEVER printing the password.
    #[tokio::test]
    #[ignore = "requires a live Navidrome (HYPODJ_TEST_URL/USER/PASS)"]
    async fn live_internet_radio_station_round_trip() {
        let (url, username, password) = match (
            std::env::var("HYPODJ_TEST_URL"),
            std::env::var("HYPODJ_TEST_USER"),
            std::env::var("HYPODJ_TEST_PASS"),
        ) {
            (Ok(u), Ok(n), Ok(p)) => (u, n, p),
            _ => {
                eprintln!("skipping live radio round-trip: HYPODJ_TEST_URL/USER/PASS not set");
                return;
            }
        };
        let cfg = ServerConfig { url, username, password, client_name: "hypodj-selftest".into() };
        let client = SubsonicClient::connect(&cfg).expect("connect");
        client.ping().await.expect("ping live server");

        // A uniquely-named throwaway so a crashed prior run never clashes with the
        // user's real stations. The NTS mixtape carries no ICY - the exact
        // save-default fallback case the task flags.
        let stream = "https://stream-mixtape-geo.ntslive.net/mixtape5";
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let name = format!("hypodj-selftest-radio-{nonce}");

        // (a) create
        client
            .create_internet_radio_station(stream, &name, None)
            .await
            .expect("create_internet_radio_station");

        // (b) read back: exactly our nonce station surfaces with the expected url.
        let listed = client
            .get_internet_radio_stations()
            .await
            .expect("get_internet_radio_stations");
        let found = listed
            .iter()
            .find(|s| s.name == name)
            .expect("created station must appear in getInternetRadioStations");
        assert_eq!(found.stream_url, stream);
        let id = found.id.clone();

        // (d) delete: clean up the side effect - leave no litter.
        client
            .delete_internet_radio_station(&id)
            .await
            .expect("delete_internet_radio_station");
        let after = client
            .get_internet_radio_stations()
            .await
            .expect("get_internet_radio_stations after delete");
        assert!(!after.iter().any(|s| s.id == id), "deleted station must be gone");
    }
}
