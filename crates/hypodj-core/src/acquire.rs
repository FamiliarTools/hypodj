//! Acquire: sentences that bring something NEW in from outside (doc
//! `docs/design/acquire.md`). In this unit only AddStation works end to end: a
//! URL pasted into an `nl` sentence that resolves to a live radio stream is echoed,
//! held under an `nl` token, and saved through the EXISTING `station add` path on
//! `nl confirm`. Every other URL class answers one plain line.
//!
//! # The agent-surface invariant (doc 3.3)
//!
//! - [`parse`]'s only input is the RAW argument of the `nl` wire command. It never
//!   sees translator output, a model's text or a plan field, so a URL in the
//!   sentence never reaches any model.
//! - A held verb lives in [`AcquireDesk`], its own registry, NOT in the plan
//!   pending map. The only code path that executes it is the `nl confirm` wire
//!   arm. Nothing in `plan.rs`, the executor or `run_action_outcome` can name it.
//! - It is NOT a `plan::Action`: a station write is a human verb with a true
//!   inverse (`station rm`), named in the result line, not a journaled effect.
//! - `dj-mcp` has no acquire, station or `nl` tool (tested there).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use tokio::time::Instant;
use url::Url;

use crate::model::Station;
use crate::mpd::{MpdResponse, StationCmd};
use crate::station_resolve::{self, Resolved, ResolveError};

/// How long a held acquire verb waits for its confirm (same as an `nl` plan).
const HELD_TTL: Duration = Duration::from_secs(300);
/// The `nl` ACK code the existing arm uses for a refusal.
const ACK_UNKNOWN: u32 = 5;

/// What a sentence asks for, decided by rules over the raw text alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcquireIntent {
    /// A URL to turn into a saved station. `page_scan` = the words say radio /
    /// station / stream, which lets the resolver read an HTML page for a link.
    AddStation { url: Url, page_scan: bool, name: Option<String> },
    /// A URL class that is recognised but not served (yet), or a bad URL. The
    /// string is the whole line the listener sees.
    Refuse(String),
}

/// Hosts whose audio is fetched by the NAS door (doc 3.2), not yet built.
const FETCH_SITES: &[(&str, &str)] = &[
    ("youtube.com", "youtube"),
    ("youtu.be", "youtube"),
    ("music.youtube.com", "youtube"),
    ("soundcloud.com", "soundcloud"),
    ("bandcamp.com", "bandcamp"),
    ("mixcloud.com", "mixcloud"),
];

/// PURE. The first `http(s)://` token in `raw`, trailing punctuation stripped.
pub fn extract_url(raw: &str) -> Option<&str> {
    let lower = raw.to_ascii_lowercase();
    let start = [lower.find("https://"), lower.find("http://")].into_iter().flatten().min()?;
    let tail = &raw[start..];
    let end = tail.find(char::is_whitespace).unwrap_or(tail.len());
    let tok = tail[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '}', '>', '\'', '"']);
    Some(tok)
}

/// PURE. Classify a raw `nl` request. `None` = no URL, so not an acquire sentence
/// in this unit: the existing translator handles it, unchanged.
///
/// The ONLY input is the raw request string as the tokenizer delivered it.
pub fn parse(raw: &str) -> Option<AcquireIntent> {
    let tok = extract_url(raw)?;
    let url = match Url::parse(tok) {
        Ok(u) => u,
        Err(_) => return Some(AcquireIntent::Refuse(format!("refused: {tok} is not a url I can read"))),
    };
    if let Err(e) = station_resolve::check_url(&url) {
        return Some(AcquireIntent::Refuse(e.to_string()));
    }
    let host = url.host_str().unwrap_or_default().trim_start_matches("www.").to_ascii_lowercase();
    for (h, site) in FETCH_SITES {
        if host == *h || host.ends_with(&format!(".{h}")) {
            return Some(AcquireIntent::Refuse(format!(
                "fetching audio from {site} is not available yet"
            )));
        }
    }
    if host == "bbc.co.uk" && url.path().starts_with("/sounds/play/") && station_resolve::match_site(&url).is_none() {
        return Some(AcquireIntent::Refuse(
            "BBC Sounds programmes are not available - only live stations (bbc.co.uk/sounds/play/live/...)".into(),
        ));
    }
    let words = raw.replace(tok, " ").to_ascii_lowercase();
    let page_scan = words
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| matches!(w, "radio" | "station" | "stream"));
    Some(AcquireIntent::AddStation { url, page_scan, name: name_override(&raw.replace(tok, " ")) })
}

/// PURE. A name he gave: `as "<name>"` or `named "<name>"` (double quotes). Only a
/// quoted name counts, so ordinary words are never mistaken for one.
pub fn name_override(words: &str) -> Option<String> {
    let lower = words.to_ascii_lowercase();
    for key in [" as \"", " named \""] {
        if let Some(i) = lower.find(key) {
            let rest = &words[i + key.len()..];
            let end = rest.find('"')?;
            let n = rest[..end].trim();
            if !n.is_empty() {
                return Some(n.to_string());
            }
        }
    }
    None
}

/// What the station list already holds under the resolved name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Existing {
    /// No station by that name.
    New,
    /// A station by that name with another url (the url it has now).
    Replace(String),
    /// The url is already saved under another name (that name): confirm renames it.
    Rename(String),
    /// The name is one station and the url another: `station add` refuses this.
    Conflict(String),
    /// The same name AND the same url: nothing to do.
    Already,
    /// The list could not be read; the echo says so.
    Unknown,
}

/// PURE. Judge `r` against the station list with the same keys `station add`'s
/// upsert uses (the url, and the name by the rule `station rm` resolves with), so
/// the echo names exactly the row the confirm will touch.
pub fn existing(list: Result<&[Station], ()>, r: &Resolved) -> Existing {
    let Ok(list) = list else { return Existing::Unknown };
    let by_url = list.iter().find(|s| s.stream_url == r.stream_url);
    match (by_url, crate::handler::station_for_name(list, &r.name)) {
        (Some(u), Some(n)) if u.id == n.id => Existing::Already,
        (Some(u), Some(_)) => Existing::Conflict(u.name.clone()),
        (None, Some(n)) => Existing::Replace(n.stream_url.clone()),
        (Some(u), None) => Existing::Rename(u.name.clone()),
        (None, None) => Existing::New,
    }
}

/// A held, echoed, unconfirmed station add.
#[derive(Debug, Clone)]
pub struct HeldStation {
    pub resolved: Resolved,
    /// What the echo said the confirm would touch.
    pub existing: Existing,
    owner: u64,
    created: Instant,
}

impl HeldStation {
    /// The existing `station add` this confirm runs.
    pub fn station_cmd(&self) -> StationCmd {
        StationCmd::Add { url: self.resolved.stream_url.clone(), name: self.resolved.name.clone() }
    }
}

/// A held, echoed, unconfirmed remove-from-library or restore (see
/// [`crate::trash`]). The command is fully resolved at echo time (a song id, a
/// named trash entry), so the confirm runs exactly what was echoed.
#[derive(Debug, Clone)]
pub struct HeldLibrary {
    pub cmd: crate::mpd::LibraryCmd,
    owner: u64,
    created: Instant,
}

/// The held-verb registry. Its own map, so nothing that handles plans can reach it.
#[derive(Default)]
pub struct AcquireDesk {
    held: Mutex<HashMap<String, HeldStation>>,
    /// Held library verbs: the same registry rules, a second map so a station
    /// confirm and a file move can never be mistaken for each other.
    held_library: Mutex<HashMap<String, HeldLibrary>>,
    /// Confirms executed (each one is one `station add`). For the invariant tests.
    confirmed: AtomicU64,
    /// Test seam: a fixed resolution instead of the network.
    #[cfg(test)]
    pub(crate) stub: Mutex<Option<Result<Resolved, ResolveError>>>,
}

fn refuse(line: &str) -> MpdResponse {
    MpdResponse::Ack { code: ACK_UNKNOWN, command: "nl".into(), message: line.to_string() }
}

/// The echo line: what the confirm will do, including what it would replace.
pub fn echo(r: &Resolved, ex: &Existing) -> String {
    let what = if r.describe.is_empty() { String::new() } else { format!(" ({})", r.describe) };
    match ex {
        Existing::Replace(old) => {
            format!("replace station \"{}\" (now {old}) -> {}{what} | via rules", r.name, r.stream_url)
        }
        Existing::Rename(old) => {
            format!("rename station \"{old}\" to \"{}\" ({}){what} | via rules", r.name, r.stream_url)
        }
        Existing::Unknown => format!(
            "save station \"{}\" -> {}{what} | could not check existing stations | via rules",
            r.name, r.stream_url
        ),
        Existing::New | Existing::Already | Existing::Conflict(_) => {
            format!("save station \"{}\" -> {}{what} | via rules", r.name, r.stream_url)
        }
    }
}

impl AcquireDesk {
    pub fn new() -> Self {
        Self::default()
    }

    async fn resolve(&self, url: &Url, page_scan: bool) -> Result<Resolved, ResolveError> {
        #[cfg(test)]
        if let Some(r) = self.stub.lock().unwrap().clone() {
            return r;
        }
        station_resolve::resolve(url, page_scan).await
    }

    /// The `nl` arm calls this BEFORE the translator. `None` = not an acquire
    /// sentence; the translator runs as before. Otherwise the full reply: a
    /// refusal, or `nl_echo` + `nl_token` for a held station add.
    ///
    /// `stations` reads the saved station list once (the source `lsinfo Stations`
    /// uses); it is awaited only after a station resolved.
    pub async fn on_translate<F>(
        &self,
        raw: &str,
        owner: u64,
        mint: impl FnOnce() -> String,
        stations: F,
    ) -> Option<MpdResponse>
    where
        F: std::future::Future<Output = Result<Vec<Station>, ()>>,
    {
        let (url, page_scan, name) = match parse(raw)? {
            AcquireIntent::Refuse(line) => return Some(refuse(&line)),
            AcquireIntent::AddStation { url, page_scan, name } => (url, page_scan, name),
        };
        // Network awaits; no lock is held here.
        let mut resolved = match self.resolve(&url, page_scan).await {
            Ok(r) => r,
            Err(e) => return Some(refuse(&e.to_string())),
        };
        if let Some(n) = name {
            resolved.name = n;
        }
        let list = stations.await;
        let ex = existing(list.as_deref().map_err(|_| ()), &resolved);
        if ex == Existing::Already {
            let line = format!("already saved: \"{}\"", resolved.name);
            return Some(MpdResponse::pairs().pair("nl_answer", line).build());
        }
        if let Existing::Conflict(other) = &ex {
            return Some(refuse(&format!(
                "refused: \"{}\" is another station, and that url is saved as \"{other}\"",
                resolved.name
            )));
        }
        let line = echo(&resolved, &ex);
        let token = mint();
        let mut g = self.held.lock().unwrap();
        g.retain(|_, h| h.created.elapsed() < HELD_TTL);
        g.insert(token.clone(), HeldStation { resolved, existing: ex, owner, created: Instant::now() });
        drop(g);
        Some(MpdResponse::pairs().pair("nl_echo", line).pair("nl_token", token).build())
    }

    /// Take the held verb for `token` if it exists, is live and is `owner`'s.
    /// Called only from the `nl confirm` wire arm.
    pub fn take(&self, token: &str, owner: u64) -> Option<HeldStation> {
        let mut g = self.held.lock().unwrap();
        g.retain(|_, h| h.created.elapsed() < HELD_TTL);
        match g.get(token) {
            Some(h) if h.owner == owner => {
                self.confirmed.fetch_add(1, Ordering::Relaxed);
                g.remove(token)
            }
            _ => None,
        }
    }

    /// Hold a resolved library verb under `token` (the `nl` arm, after its echo).
    pub fn hold_library(&self, token: String, cmd: crate::mpd::LibraryCmd, owner: u64) {
        let mut g = self.held_library.lock().unwrap();
        g.retain(|_, h| h.created.elapsed() < HELD_TTL);
        g.insert(token, HeldLibrary { cmd, owner, created: Instant::now() });
    }

    /// Take the held library verb for `token` if it is live and `owner`'s.
    /// Called only from the `nl confirm` wire arm.
    pub fn take_library(&self, token: &str, owner: u64) -> Option<HeldLibrary> {
        let mut g = self.held_library.lock().unwrap();
        g.retain(|_, h| h.created.elapsed() < HELD_TTL);
        match g.get(token) {
            Some(h) if h.owner == owner => {
                self.confirmed.fetch_add(1, Ordering::Relaxed);
                g.remove(token)
            }
            _ => None,
        }
    }

    /// Drop `token` if it is `owner`'s (`nl cancel`). True when it was held here.
    pub fn cancel(&self, token: &str, owner: u64) -> bool {
        let lib = {
            let mut g = self.held_library.lock().unwrap();
            matches!(g.get(token), Some(h) if h.owner == owner) && g.remove(token).is_some()
        };
        let mut g = self.held.lock().unwrap();
        lib || (matches!(g.get(token), Some(h) if h.owner == owner) && g.remove(token).is_some())
    }

    /// Is `token` still pending here?
    pub fn is_pending(&self, token: &str) -> bool {
        self.held.lock().unwrap().contains_key(token) || self.held_library.lock().unwrap().contains_key(token)
    }

    /// Confirms executed so far.
    pub fn confirmed(&self) -> u64 {
        self.confirmed.load(Ordering::Relaxed)
    }
}

/// Map the `station add` reply onto the `nl confirm` answer: an ACK passes
/// through; a success becomes one `result` line naming the undo.
pub fn confirm_reply(held: &HeldStation, station: MpdResponse) -> MpdResponse {
    let MpdResponse::Pairs(pairs) = &station else { return station };
    let outcome = pairs.iter().find(|(k, _)| k == "X-Station").map(|(_, v)| v.as_str());
    let name = pairs
        .iter()
        .find(|(k, _)| k == "Name")
        .map(|(_, v)| v.clone())
        .unwrap_or_else(|| held.resolved.name.clone());
    let undo = format!("undo: station rm \"{name}\"");
    let line = match outcome {
        Some("unchanged") => format!("station {name} was already saved - nothing changed"),
        // A same-named station already existed with another url. Name the url it
        // had, so the overwrite is visible and the undo puts it back.
        Some("updated") => match pairs.iter().find(|(k, _)| k == "X-PrevUrl") {
            Some((_, prev)) => format!(
                "re-pointed station {name} from {prev} to {} - undo: station add {prev} \"{name}\"",
                held.resolved.stream_url
            ),
            None => match &held.existing {
                Existing::Rename(old) => format!(
                    "renamed station {old} to {name} - undo: station add {} \"{old}\"",
                    held.resolved.stream_url
                ),
                _ => format!("re-pointed station {name} to {}", held.resolved.stream_url),
            },
        },
        _ => format!("saved station {name} - {undo}"),
    };
    MpdResponse::pairs().pair(crate::handler::PAIR_RESULT, line).build()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(raw: &str) -> (String, bool) {
        match parse(raw) {
            Some(AcquireIntent::AddStation { url, page_scan, .. }) => (url.to_string(), page_scan),
            other => panic!("{raw}: {other:?}"),
        }
    }

    fn refused(raw: &str) -> String {
        match parse(raw) {
            Some(AcquireIntent::Refuse(l)) => l,
            other => panic!("{raw}: {other:?}"),
        }
    }

    #[test]
    fn no_url_is_not_an_acquire_sentence() {
        assert_eq!(parse("play something calmer"), None);
        assert_eq!(parse("add the radio station bbc 1xtra"), None);
    }

    #[test]
    fn the_bbc_sentence() {
        let (u, scan) = add("add the radio stream: https://www.bbc.co.uk/sounds/play/live/bbc_1xtra");
        assert_eq!(u, "https://www.bbc.co.uk/sounds/play/live/bbc_1xtra");
        assert!(scan);
        let (u, _) = add("save https://www.bbc.co.uk/sounds/play/live/bbc_6music.");
        assert!(u.ends_with("bbc_6music"), "trailing dot stripped: {u}");
    }

    #[test]
    fn other_url_classes_are_plain_refusals() {
        assert!(refused("download https://www.youtube.com/watch?v=oNQ6r1tdzTc").contains("not available yet"));
        assert!(refused("get https://youtu.be/oNQ6r1tdzTc please").contains("youtube"));
        assert!(refused("grab https://artist.bandcamp.com/album/x").contains("bandcamp"));
        assert!(refused("add https://www.bbc.co.uk/sounds/play/m0012345").contains("programmes"));
        assert!(refused("add http://me:pw@radio.example/live").contains("credentials"));
    }

    #[test]
    fn page_scan_needs_the_words() {
        assert!(!add("add https://radio.example/listen").1);
        assert!(add("add this station https://radio.example/listen").1);
        // The word inside the URL is not a vote.
        assert!(!add("add https://radio.example/stream").1);
    }

    /// The parser's sole input is the raw request string: a function pointer of
    /// exactly `fn(&str) -> Option<AcquireIntent>` compiles, so no translator or
    /// model output type can be handed to it.
    #[test]
    fn the_parser_takes_only_the_raw_string() {
        let f: fn(&str) -> Option<AcquireIntent> = parse;
        assert!(f("https://www.bbc.co.uk/sounds/play/live/bbc_1xtra").is_some());
    }

    #[test]
    fn echo_and_result_lines() {
        let r = Resolved {
            stream_url: "https://a.files.bbci.co.uk/x/bbc_1xtra.m3u8".into(),
            name: "BBC Radio 1Xtra".into(),
            describe: "HLS, AAC 101k".into(),
        };
        assert_eq!(
            echo(&r, &Existing::New),
            "save station \"BBC Radio 1Xtra\" -> https://a.files.bbci.co.uk/x/bbc_1xtra.m3u8 (HLS, AAC 101k) | via rules"
        );
        let held = HeldStation { resolved: r.clone(), existing: Existing::New, owner: 1, created: Instant::now() };
        let ren = HeldStation { resolved: r, existing: Existing::Rename("Old 1X".into()), owner: 1, created: Instant::now() };
        let up = MpdResponse::pairs().pair("X-Station", "updated").pair("Name", "BBC Radio 1Xtra").build();
        let MpdResponse::Pairs(p) = confirm_reply(&ren, up) else { panic!() };
        assert_eq!(
            p[0].1,
            "renamed station Old 1X to BBC Radio 1Xtra - undo: station add https://a.files.bbci.co.uk/x/bbc_1xtra.m3u8 \"Old 1X\""
        );
        let ok = MpdResponse::pairs().pair("X-Station", "created").pair("Name", "BBC Radio 1Xtra").build();
        let MpdResponse::Pairs(p) = confirm_reply(&held, ok) else { panic!() };
        assert_eq!(p, vec![("result".into(), "saved station BBC Radio 1Xtra - undo: station rm \"BBC Radio 1Xtra\"".into())]);
        let up = MpdResponse::pairs()
            .pair("X-Station", "updated")
            .pair("Name", "BBC Radio 1Xtra")
            .pair("X-PrevUrl", "http://old.example/1x")
            .build();
        let MpdResponse::Pairs(p) = confirm_reply(&held, up) else { panic!() };
        assert!(p[0].1.contains("from http://old.example/1x"), "{}", p[0].1);
        assert!(p[0].1.ends_with("undo: station add http://old.example/1x \"BBC Radio 1Xtra\""), "{}", p[0].1);
    }

    #[test]
    fn a_quoted_name_overrides_the_resolved_one() {
        match parse("add https://www.bbc.co.uk/sounds/play/live/bbc_1xtra as \"ZZ probe\"") {
            Some(AcquireIntent::AddStation { name, .. }) => assert_eq!(name.as_deref(), Some("ZZ probe")),
            other => panic!("{other:?}"),
        }
        assert_eq!(name_override("add this as my station"), None, "unquoted words are not a name");
    }

    fn st(name: &str, url: &str) -> Station {
        Station {
            id: crate::model::StationId(url.into()),
            name: name.into(),
            stream_url: url.into(),
            home_page_url: None,
        }
    }

    fn held_desk(stub_url: &str) -> AcquireDesk {
        let d = AcquireDesk::new();
        *d.stub.lock().unwrap() =
            Some(Ok(Resolved { stream_url: stub_url.into(), name: "BBC Radio 1Xtra".into(), describe: String::new() }));
        d
    }

    fn pairs(r: MpdResponse) -> Vec<(String, String)> {
        match r {
            MpdResponse::Pairs(p) => p,
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn echo_names_a_station_it_would_replace() {
        let d = held_desk("https://new/1x");
        let list = vec![st("NTS 1", "https://nts/1"), st("bbc radio 1xtra", "https://old/1x")];
        let p = pairs(d.on_translate("add https://radio.example/x", 1, || "nl-r".into(), async { Ok(list) }).await.unwrap());
        assert_eq!(p[0], ("nl_echo".into(), "replace station \"BBC Radio 1Xtra\" (now https://old/1x) -> https://new/1x | via rules".into()));
        assert!(d.is_pending("nl-r"));
    }

    #[tokio::test]
    async fn same_name_and_url_is_already_saved_and_mints_nothing() {
        let d = held_desk("https://new/1x");
        let list = vec![st("BBC Radio 1Xtra", "https://new/1x")];
        let mut minted = false;
        let p = pairs(d.on_translate("add https://radio.example/x", 1, || { minted = true; "nl-a".into() }, async { Ok(list) }).await.unwrap());
        assert_eq!(p, vec![("nl_answer".into(), "already saved: \"BBC Radio 1Xtra\"".into())]);
        assert!(!minted && !d.is_pending("nl-a"), "no token registered");
    }

    #[tokio::test]
    async fn echo_names_a_station_it_would_rename_and_refuses_a_conflict() {
        let d = held_desk("https://new/1x");
        let list = vec![st("1Xtra old label", "https://new/1x")];
        let p = pairs(d.on_translate("add https://radio.example/x", 1, || "nl-n".into(), async { Ok(list) }).await.unwrap());
        assert_eq!(p[0].1, "rename station \"1Xtra old label\" to \"BBC Radio 1Xtra\" (https://new/1x) | via rules");
        let list = vec![st("1Xtra old label", "https://new/1x"), st("BBC Radio 1Xtra", "https://old/1x")];
        let r = d.on_translate("add https://radio.example/x", 1, || "nl-c".into(), async { Ok(list) }).await.unwrap();
        let MpdResponse::Ack { message, .. } = r else { panic!("{r:?}") };
        assert!(message.contains("saved as \"1Xtra old label\""), "{message}");
        assert!(!d.is_pending("nl-c"));
    }

    #[tokio::test]
    async fn a_failed_list_read_does_not_block_the_echo() {
        let d = held_desk("https://new/1x");
        let p = pairs(d.on_translate("add https://radio.example/x", 1, || "nl-u".into(), async { Err(()) }).await.unwrap());
        assert_eq!(p[0].1, "save station \"BBC Radio 1Xtra\" -> https://new/1x | could not check existing stations | via rules");
        assert!(d.is_pending("nl-u"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_held_verb_is_owner_scoped_and_expires() {
        let d = AcquireDesk::new();
        *d.stub.lock().unwrap() = Some(Ok(Resolved { stream_url: "https://s/x".into(), name: "X".into(), describe: String::new() }));
        let r = d.on_translate("add https://radio.example/x", 7, || "nl-t1".into(), async { Ok(vec![]) }).await.unwrap();
        let MpdResponse::Pairs(p) = r else { panic!() };
        assert!(p.contains(&("nl_token".into(), "nl-t1".into())));
        assert!(d.take("nl-t1", 8).is_none(), "another connection cannot confirm it");
        assert!(d.is_pending("nl-t1"));
        tokio::time::advance(HELD_TTL + Duration::from_secs(1)).await;
        assert!(d.take("nl-t1", 7).is_none(), "expired");
        assert_eq!(d.confirmed(), 0);
    }
}
