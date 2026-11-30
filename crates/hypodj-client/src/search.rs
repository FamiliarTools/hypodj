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
    pub subtitle: Option<String>,
    pub uri: String,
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
        let mut hit = if uri.starts_with("station/") {
            Hit {
                kind: HitKind::Station,
                title: find(b, "Title").unwrap_or(&uri["station/".len()..]).to_string(),
                subtitle: Some(match find(b, "X-StreamHost") {
                    Some(h) => format!("radio station - {h}"),
                    None => "radio station".into(),
                }),
                uri: uri.clone(),
            }
        } else if k == "file" {
            Hit {
                kind: HitKind::Song,
                title: find(b, "Title").unwrap_or(uri).to_string(),
                subtitle: find(b, "Artist").map(str::to_string),
                uri: uri.clone(),
            }
        } else if uri.starts_with("artist/") {
            Hit {
                kind: HitKind::Artist,
                title: find(b, "Artist").unwrap_or(uri).to_string(),
                subtitle: Some("artist".into()),
                uri: uri.clone(),
            }
        } else if uri.starts_with("album/") {
            Hit {
                kind: HitKind::Album,
                title: find(b, "Album").unwrap_or(uri).to_string(),
                subtitle: find(b, "AlbumArtist").or(find(b, "Artist")).map(str::to_string),
                uri: uri.clone(),
            }
        } else {
            continue;
        };
        // A fuzzy "did you mean" hit (`X-Approximate: 1`) says so in its subtitle.
        if find(b, "X-Approximate") == Some("1") {
            hit.subtitle = Some(match hit.subtitle.take() {
                Some(s) => format!("Did you mean? {s}"),
                None => "Did you mean?".into(),
            });
        }
        out.push(hit);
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
}
