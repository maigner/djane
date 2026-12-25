//! The library in memory, and searching it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use crate::arrange::Filed;
use crate::meta::TrackMeta;

/// Text reduced for comparison: lower case, accents removed. "Beyoncé" and
/// "beyonce" become the same, and so do "Trentemøller" and "trentemoller".
pub fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.nfd().filter(|c| !is_combining_mark(*c)).flat_map(char::to_lowercase) {
        // Letters that are not a plain letter with a mark on it, and so
        // are not taken apart by the step above.
        match c {
            'ø' => out.push('o'),
            'ł' => out.push('l'),
            'đ' | 'ð' => out.push('d'),
            'ħ' => out.push('h'),
            'ı' => out.push('i'),
            'æ' => out.push_str("ae"),
            'œ' => out.push_str("oe"),
            'ß' => out.push_str("ss"),
            'þ' => out.push_str("th"),
            _ => out.push(c),
        }
    }
    out
}

/// A search as typed, taken apart: plain words, and filters on what
/// analysis has measured.
///
/// `bpm:120-128` keeps tracks with a tempo in that range, `bpm:126` those
/// within half a BPM of it. `key:8A` keeps tracks in that key; several keys
/// can be given, as in `key:8A,9A,8B`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Query {
    /// The words that are not filters, for [`Library::search`].
    pub words: String,
    /// Lowest and highest tempo, both included.
    pub bpm: Option<(f64, f64)>,
    /// Camelot codes in upper case; empty means any key.
    pub keys: Vec<String>,
}

impl Query {
    pub fn parse(text: &str) -> Query {
        let mut query = Query::default();
        let mut words = Vec::new();
        for word in text.split_whitespace() {
            let lower = word.to_lowercase();
            if let Some(range) = lower.strip_prefix("bpm:") {
                let number = |s: &str| s.replace(',', ".").parse::<f64>().ok().filter(|n| *n > 0.0);
                let parsed = match range.split_once('-') {
                    Some((low, high)) => number(low).zip(number(high)),
                    None => number(range).map(|n| (n - 0.5, n + 0.5)),
                };
                // A filter still being typed ("bpm:", "bpm:12-") filters
                // nothing yet.
                if let Some((low, high)) = parsed {
                    query.bpm = Some((low.min(high), low.max(high)));
                }
            } else if let Some(keys) = lower.strip_prefix("key:") {
                query.keys.extend(
                    keys.split(',').map(|k| k.trim().to_uppercase()).filter(|k| !k.is_empty()),
                );
            } else {
                words.push(word);
            }
        }
        query.words = words.join(" ");
        query
    }

    /// Whether the query filters on tempo or key at all.
    pub fn has_filters(&self) -> bool {
        self.bpm.is_some() || !self.keys.is_empty()
    }

    /// Whether a track with this tempo and key (as far as they are known)
    /// passes the filters. A track that has not been analysed passes only if
    /// there is no filter on what is missing.
    pub fn accepts(&self, bpm: Option<f64>, key: Option<&str>) -> bool {
        if let Some((low, high)) = self.bpm
            && !bpm.is_some_and(|b| b >= low && b <= high)
        {
            return false;
        }
        if !self.keys.is_empty() && !key.is_some_and(|k| self.keys.iter().any(|want| want == k)) {
            return false;
        }
        true
    }
}

/// All tracks of the music folder, sorted for display and ready to search.
#[derive(Default)]
pub struct Library {
    root: PathBuf,
    pub(crate) tracks: Vec<TrackMeta>,
    /// Per track, the normalized text a search looks through.
    keys: Vec<String>,
    by_path: HashMap<PathBuf, usize>,
    /// What the orders other than by artist go by (see `arrange`).
    pub(crate) filed: Filed,
}

impl Library {
    pub fn new(root: PathBuf, mut tracks: Vec<TrackMeta>) -> Library {
        // Artist, then title; untagged files sort by file name among them.
        tracks.sort_by_cached_key(|t| {
            (normalize(&t.artist), normalize(&t.display_name()), t.path.clone())
        });
        let keys = tracks.iter().map(|t| search_key(&root, t)).collect();
        let by_path = tracks.iter().enumerate().map(|(i, t)| (t.path.clone(), i)).collect();
        let filed = Filed::of(&root, &tracks);
        Library { root, tracks, keys, by_path, filed }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn tracks(&self) -> &[TrackMeta] {
        &self.tracks
    }

    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&TrackMeta> {
        self.tracks.get(index)
    }

    pub fn by_path(&self, path: &Path) -> Option<&TrackMeta> {
        self.by_path.get(path).map(|&i| &self.tracks[i])
    }

    /// Indices of the tracks matching `query`, in display order.
    ///
    /// The query is split into words; a track matches when every word occurs
    /// somewhere in its artist, title, album or path below the music folder.
    /// Case and accents are ignored. An empty query matches everything.
    pub fn search(&self, query: &str) -> Vec<usize> {
        let query = normalize(query);
        let words: Vec<&str> = query.split_whitespace().collect();
        self.keys
            .iter()
            .enumerate()
            .filter(|(_, key)| words.iter().all(|w| key.contains(w)))
            .map(|(i, _)| i)
            .collect()
    }
}

fn search_key(root: &Path, track: &TrackMeta) -> String {
    let relative = track.path.strip_prefix(root).unwrap_or(&track.path);
    normalize(&format!(
        "{} {} {} {}",
        track.artist,
        track.title,
        track.album,
        relative.to_string_lossy()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(artist: &str, title: &str, album: &str, path: &str) -> TrackMeta {
        TrackMeta {
            path: path.into(),
            artist: artist.into(),
            title: title.into(),
            album: album.into(),
            ..Default::default()
        }
    }

    fn library() -> Library {
        Library::new(
            "/music".into(),
            vec![
                track("New Order", "Blue Monday", "Substance", "/music/80s/new order/blue monday.mp3"),
                track("Beyoncé", "Déjà Vu", "B'Day", "/music/pop/track02.mp3"),
                track("", "", "", "/music/unsorted/Daft Punk - Around the World.mp3"),
                track("Björk", "Hyperballad", "Post", "/music/90s/bjork.mp3"),
                track("Blue Boy", "Remember Me", "", "/music/90s/remember.mp3"),
            ],
        )
    }

    fn names(lib: &Library, query: &str) -> Vec<String> {
        lib.search(query).into_iter().map(|i| lib.get(i).unwrap().display_name()).collect()
    }

    #[test]
    fn normalize_strips_case_and_accents() {
        assert_eq!(normalize("Beyoncé"), "beyonce");
        assert_eq!(normalize("DÉJÀ VU"), "deja vu");
        assert_eq!(normalize("Björk"), "bjork");
        assert_eq!(normalize("Motörhead – Ace"), "motorhead – ace");
        // Letters that are no plain letter with a mark on it.
        assert_eq!(normalize("Trentemøller"), "trentemoller");
        assert_eq!(normalize("Zbigniew Wodecki – Łódź"), "zbigniew wodecki – lodz");
        assert_eq!(normalize("Straße / Ænima / Œuvre"), "strasse / aenima / oeuvre");
    }

    #[test]
    fn tracks_are_sorted_by_artist_then_title() {
        let lib = library();
        let order: Vec<String> = lib.tracks().iter().map(|t| t.display_name()).collect();
        assert_eq!(
            order,
            [
                // No artist tag sorts first.
                "Daft Punk - Around the World",
                "Beyoncé – Déjà Vu",
                "Björk – Hyperballad",
                "Blue Boy – Remember Me",
                "New Order – Blue Monday",
            ]
        );
    }

    #[test]
    fn empty_query_matches_everything() {
        assert_eq!(library().search("").len(), 5);
        assert_eq!(library().search("   ").len(), 5);
    }

    #[test]
    fn every_word_must_match_somewhere() {
        let lib = library();
        assert_eq!(names(&lib, "blue"), ["Blue Boy – Remember Me", "New Order – Blue Monday"]);
        assert_eq!(names(&lib, "blue order"), ["New Order – Blue Monday"]);
        assert_eq!(names(&lib, "monday new"), ["New Order – Blue Monday"]);
        assert!(names(&lib, "blue punk").is_empty());
    }

    #[test]
    fn accents_and_case_do_not_matter() {
        let lib = library();
        assert_eq!(names(&lib, "beyonce deja"), ["Beyoncé – Déjà Vu"]);
        assert_eq!(names(&lib, "BJÖRK"), ["Björk – Hyperballad"]);
        assert_eq!(names(&lib, "bjork"), ["Björk – Hyperballad"]);
    }

    #[test]
    fn album_folder_and_file_name_are_searched() {
        let lib = library();
        assert_eq!(names(&lib, "substance"), ["New Order – Blue Monday"]);
        assert_eq!(names(&lib, "90s").len(), 2);
        assert_eq!(names(&lib, "daft around"), ["Daft Punk - Around the World"]);
    }

    #[test]
    fn the_music_folder_itself_is_not_searched() {
        // Every path starts with /music; that must not make "music" match all.
        assert!(library().search("music").is_empty());
    }

    #[test]
    fn queries_are_taken_apart_into_words_and_filters() {
        let q = Query::parse("daft bpm:120-128 punk key:8a,9A");
        assert_eq!(q.words, "daft punk");
        assert_eq!(q.bpm, Some((120.0, 128.0)));
        assert_eq!(q.keys, ["8A", "9A"]);
        assert!(q.has_filters());

        assert_eq!(Query::parse("BPM:126").bpm, Some((125.5, 126.5)));
        assert_eq!(Query::parse("bpm:128-120").bpm, Some((120.0, 128.0)));
        assert_eq!(Query::parse("bpm:99,5-100,5").bpm, Some((99.5, 100.5)));

        // Half-typed filters do not filter, and do not become search words.
        for typing in ["bpm:", "bpm:12-", "bpm:x", "key:"] {
            let q = Query::parse(typing);
            assert!(!q.has_filters() && q.words.is_empty(), "{typing}");
        }
        assert_eq!(Query::parse("  blue   monday ").words, "blue monday");
        assert_eq!(Query::parse(""), Query::default());
    }

    #[test]
    fn filters_accept_only_what_is_known_to_fit() {
        let q = Query::parse("bpm:120-128 key:8A");
        assert!(q.accepts(Some(124.0), Some("8A")));
        assert!(q.accepts(Some(120.0), Some("8A")), "the ends are included");
        assert!(!q.accepts(Some(129.0), Some("8A")));
        assert!(!q.accepts(Some(124.0), Some("9A")));
        assert!(!q.accepts(None, Some("8A")), "an unmeasured tempo does not pass");
        assert!(!q.accepts(Some(124.0), None));

        let tempo_only = Query::parse("bpm:120-128");
        assert!(tempo_only.accepts(Some(124.0), None));
        assert!(Query::parse("anything").accepts(None, None));
    }

    #[test]
    fn lookup_by_path() {
        let lib = library();
        let found = lib.by_path(Path::new("/music/pop/track02.mp3")).unwrap();
        assert_eq!(found.title, "Déjà Vu");
        assert!(lib.by_path(Path::new("/music/nope.mp3")).is_none());
    }
}
