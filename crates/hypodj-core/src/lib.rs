//! hypodj-core: the reusable library half of the daemon.
//!
//! Module map (FOUNDATION vs next-phase):
//!   config    - FOUNDATION: TOML config load.
//!   model     - FOUNDATION: internal domain types (decoupled from wire).
//!   subsonic  - FOUNDATION: real ping/artists/album_list/stream_url; the other
//!               ~75 endpoints are next-phase methods on the same wrapper.
//!   player    - FOUNDATION: the actor boundary (`PlayerHandle` + `PlayerEvent`)
//!               and a real `NullPlayer` actor over it; `MpvPlayer` next-phase.
//!   mpd       - FOUNDATION: MPD command/response/handler INTERFACE (incl. the
//!               ncmpcpp-blocking command set + binary response shape); the TCP
//!               accept/codec loop is next-phase.

pub mod arc;
pub mod cache;
pub mod clock;
pub mod config;
pub mod cover_store;
pub mod director;
pub mod echo;
pub mod event;
pub mod executor;
pub mod fade;
pub mod find_rank;
pub mod fuzzy;
pub mod features;
pub mod graph;
pub mod handler;
pub mod heard;
pub mod intelligence;
/// The UNDO JOURNAL behind `journal` / `undo` (internal: the wire is the surface).
pub(crate) mod journal;
pub mod library_match;
pub mod listenbrainz;
pub mod meaning;
pub mod model;
pub mod mpd;
pub mod mpris;
pub mod nl;
pub mod plan;
pub mod plan_store;
pub mod player;
pub mod reach;
pub mod recognize;
pub mod resume;
pub mod scrobble;
pub mod shelves;
pub mod similar;
pub mod beyond;
pub mod station_identity;
pub mod station_resolve;
pub mod acquire;
pub mod announce;
pub mod trash;
pub mod station_meta;
pub mod store;
pub mod subsonic;
pub mod tape;
pub mod taste;
pub mod timer;
pub mod viz;
pub mod tts;
pub mod voice;
