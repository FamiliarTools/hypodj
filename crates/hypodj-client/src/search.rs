//! The ONE reading of a `searchall` answer. djg, djq and the GNOME Shell search
//! provider all render this, so a hit the app shows can never be missing from the
//! overview (a provider-local parser once dropped every `station/` row, so "nts radio"
//! found two stations in djg and nothing in Activities).

/// What a search hit is, which decides what activating it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitKind {
    Artist,
    Album,
    Song,
    /// A saved internet radio station (`station/<name>`), enqueued like a song.
    Station,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub kind: HitKind,
    pub title: String,
    /// The display line the apps render: `detail`, prefixed "Did you mean?" when
    /// `approx`, or "radio station - <host>" for a station. Derived, never parsed back.
    pub subtitle: Option<String>,
    /// The daemon's uri, verbatim (activation sends exactly this).
    pub uri: String,
    /// The secondary fact as data: the artist of a song/album, the stream host of a
    /// station, none for an artist. Readers needing structure use this, not `subtitle`.
    pub detail: Option<String>,
    /// A fuzzy "did you mean" hit (`X-Approximate: 1`).
    pub approx: bool,
}

fn find<'a>(b: &'a [(String, String)], key: &str) -> Option<&'a str> {
    b.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

/// `searchall` hits: artists, then albums, then songs and stations (in the daemon's
/// order), so a long song list never buries what is above it.
pub fn hits(pairs: &[(String, String)]) -> Vec<Hit> {
    let mut blocks: Vec<Vec<(String, String)>> = Vec::new();
    for (k, v) in pairs {
        if k == "directory" || k == "file" {
            blocks.push(Vec::new());
        }
        if let Some(b) = blocks.last_mut() {
            b.push((k.clone(), v.clone()));
        }
    }
    let mut out: Vec<Hit> = Vec::new();
    for b in &blocks {
        let (k, uri) = (&b[0].0, &b[0].1);
        // A present-but-empty tag is no name at all.
        let tag = |key: &str| find(b, key).filter(|v| !v.is_empty());
        // Only the kinds the daemon's `searchall` emits; anything else (a `file`
        // row with some other uri) has no activation the readers know, so it is dropped.
        let (kind, title, detail) = if let Some(name) = uri.strip_prefix("station/") {
            let title = tag("Title").or((!name.is_empty()).then_some(name));
            (HitKind::Station, title, tag("X-StreamHost"))
        } else if k == "file" && uri.starts_with("song/") {
            (HitKind::Song, Some(tag("Title").unwrap_or(uri)), tag("Artist"))
        } else if k == "directory" && uri.starts_with("artist/") {
            // A nameless artist/album row would show its raw uri; the old provider
            // dropped those, and so does the one reader now.
            (HitKind::Artist, tag("Artist"), None)
        } else if k == "directory" && uri.starts_with("album/") {
            (HitKind::Album, tag("Album"), tag("AlbumArtist").or(tag("Artist")))
        } else {
            continue;
        };
        let Some(title) = title else { continue };
        let approx = find(b, "X-Approximate") == Some("1");
        let base = match kind {
            HitKind::Artist => Some("artist".to_string()),
            HitKind::Station => Some(match detail {
                Some(h) => format!("radio station - {h}"),
                None => "radio station".into(),
            }),
            _ => detail.map(str::to_string),
        };
        // A fuzzy "did you mean" hit says so in its subtitle.
        let subtitle = if approx {
            Some(match base {
                Some(s) => format!("Did you mean? {s}"),
                None => "Did you mean?".into(),
            })
        } else {
            base
        };
        out.push(Hit {
            kind,
            title: title.to_string(),
            subtitle,
            uri: uri.clone(),
            detail: detail.map(str::to_string),
            approx,
        });
    }
    out.sort_by_key(|h| match h.kind {
        HitKind::Artist => 0,
        HitKind::Album => 1,
        HitKind::Song | HitKind::Station => 2,
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter().map(|(k, x)| (k.to_string(), x.to_string())).collect()
    }

    #[test]
    fn ranks_artists_albums_then_songs() {
        let pairs = p(&[
            ("X-Hits", "song 1 20"),
            ("file", "song/9"),
            ("Title", "Idioteque"),
            ("Artist", "Radiohead"),
            ("directory", "album/1"),
            ("Album", "Kid A"),
            ("directory", "artist/4"),
            ("Artist", "Radiohead"),
        ]);
        let kinds: Vec<_> = hits(&pairs).iter().map(|h| h.kind).collect();
        assert_eq!(kinds, vec![HitKind::Artist, HitKind::Album, HitKind::Song]);
    }

    // Regression: the exact frame the daemon's `station_hit_pairs` emits for
    // "nts radio". Both stations must survive, as stations, with their host.
    #[test]
    fn station_rows_are_hits() {
        let pairs = p(&[
            ("file", "station/NTS Radio Live 1 - London"),
            ("Title", "NTS Radio Live 1 - London"),
            ("X-StreamHost", "stream-relay-geo.ntslive.net"),
            ("file", "station/NTS Radio Live 2 - Los Angeles"),
            ("Title", "NTS Radio Live 2 - Los Angeles"),
        ]);
        let got = hits(&pairs);
        assert_eq!(got.len(), 2);
        assert!(got.iter().all(|h| h.kind == HitKind::Station));
        assert_eq!(got[0].title, "NTS Radio Live 1 - London");
        assert_eq!(got[0].uri, "station/NTS Radio Live 1 - London");
        assert_eq!(got[0].subtitle.as_deref(), Some("radio station - stream-relay-geo.ntslive.net"));
        assert_eq!(got[1].subtitle.as_deref(), Some("radio station"));
    }

    #[test]
    fn an_approximate_hit_says_did_you_mean() {
        let pairs = p(&[
            ("directory", "artist/4"),
            ("Artist", "Massive Attack"),
            ("X-Approximate", "1"),
            ("directory", "artist/5"),
            ("Artist", "Massive"),
        ]);
        let got = hits(&pairs);
        assert_eq!(got[0].subtitle.as_deref(), Some("Did you mean? artist"));
        assert_eq!(got[1].subtitle.as_deref(), Some("artist"));
    }

    // Regression (w40 review): every structured fact survives an approximate
    // station, nameless artist/album rows and foreign `file` kinds are dropped, and a
    // station with an empty Title is named from its uri.
    #[test]
    fn structured_fields_and_dropped_rows() {
        let pairs = p(&[
            ("file", "station/Late\tNight"),
            ("Title", ""),
            ("X-StreamHost", "h.example"),
            ("X-Approximate", "1"),
            ("directory", "artist/9"),
            ("directory", "album/9"),
            ("Album", ""),
            ("file", "playlist/x"),
            ("Title", "Not a song"),
            ("file", "song/1"),
            ("Title", "Everest"),
        ]);
        let got = hits(&pairs);
        assert_eq!(got.len(), 2, "{got:?}");
        let st = &got[0];
        assert_eq!(st.kind, HitKind::Station);
        assert_eq!(st.title, "Late\tNight");
        assert_eq!(st.uri, "station/Late\tNight");
        assert_eq!(st.detail.as_deref(), Some("h.example"));
        assert!(st.approx);
        assert_eq!(st.subtitle.as_deref(), Some("Did you mean? radio station - h.example"));
        assert_eq!(got[1].kind, HitKind::Song);
        assert!(!got[1].approx);
    }
}
