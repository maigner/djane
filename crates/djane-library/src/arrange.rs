//! The orders the library can be listed in, and the headings each of them
//! puts the tracks under: by artist and album as the folders have them, by
//! album, the newest files first, by tempo and by key.

use std::cmp::Ordering;
use std::ops::Range;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::meta::TrackMeta;
use crate::search::{Library, normalize};

/// What the library list is sorted by, and so what its headings are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Order {
    /// Artist, album, track, as the folders say: a heading for every
    /// folder in the music folder (`Artist`), under it one for every
    /// folder with music below that (`Album`, or `Album/CD1`), and under
    /// that the tracks in the order of their files. The folders decide, not
    /// the tags: a compilation stays in one piece, and an artist is not
    /// taken apart by a guest on one track. (A settings file that asks for
    /// the earlier order by folder gets this one.)
    #[default]
    #[serde(alias = "folder")]
    Artist,
    /// A heading per album, the albums by name; under it the tracks in the
    /// order of their files, which is the album's where the file names
    /// begin with the track's number.
    Album,
    /// The files that changed last come first, a heading per month. A
    /// file's date is all that is known about when it came into the
    /// library.
    Newest,
    /// The slowest first, a heading for every ten beats per minute; the
    /// tracks whose tempo is not known come last.
    Tempo,
    /// Round the Camelot wheel, 1A, 1B, 2A and so on, within a key the
    /// slowest first; the tracks whose key is not known come last.
    Key,
}

impl Order {
    pub const ALL: [Order; 5] = [Order::Artist, Order::Album, Order::Newest, Order::Tempo, Order::Key];
}

/// The tracks under one heading, among the results of a search. They
/// follow one another in the [`Arrangement`]'s results.
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    /// The heading: the artist's folder, the album, "December 2026",
    /// "120–129 BPM", "8A". Empty for the tracks that have nothing of the
    /// kind: files in the music folder itself, no measured tempo.
    pub name: String,
    /// What goes with the heading, to be shown more quietly: an album's
    /// artist. Mostly empty.
    pub detail: String,
    /// What makes two tracks belong under the same heading, to remember a
    /// heading by.
    pub key: String,
    /// Which of the [`Arrangement`]'s marks the heading is filed under.
    pub mark: usize,
    /// Which of the results are under this heading.
    pub results: Range<usize>,
    /// The headings under this one, in the order by artist: the albums.
    /// They follow one another to the end of `results`; what comes before
    /// the first of them is directly under this heading (files in the
    /// artist's folder itself). Empty in the other orders.
    pub parts: Vec<Part>,
}

/// A heading under a heading: an album under its artist.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    /// The folder below the artist's: "Album", or "Album/CD1".
    pub name: String,
    /// To remember the heading by; no [`Group`] and no other part has it.
    pub key: String,
    /// Which of the results are under this heading.
    pub results: Range<usize>,
}

/// The results of a search, put in an [`Order`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Arrangement {
    /// Indices into the library, in the order asked for.
    pub results: Vec<usize>,
    /// The headings, in the order they come in.
    pub groups: Vec<Group>,
    /// What a strip beside the list has to go by: `#` and A to Z for
    /// names, the years for the newest files, the tens for tempos, 1 to 12
    /// for keys. `?` stands for the tracks of which nothing is known.
    pub marks: Vec<String>,
}

/// What analysis has found out about a track, as far as it has: its tempo
/// in beats per minute, and its key as a Camelot code such as "8A".
pub type Measured = (Option<f64>, Option<String>);

/// The mark for the tracks of which the order's fact is not known.
pub const UNKNOWN_MARK: &str = "?";

/// What the orders go by, worked out once per library: per track, in the
/// library's own order.
#[derive(Default)]
pub(crate) struct Filed {
    /// The artist as [`normalize`] leaves it.
    artists: Vec<String>,
    /// The album as [`normalize`] leaves it.
    albums: Vec<String>,
    /// The folder the file is in, below the music folder: "Artist/Album";
    /// empty for a file in the music folder itself.
    folders: Vec<String>,
    /// How far the first part of `folders` goes, in bytes: the artist's
    /// folder. What follows it, after the separator, is the album's.
    artist_ends: Vec<usize>,
    /// The track's place when the library is sorted by artist and album as
    /// the folders have them, by album, and with the newest files first.
    by_artist: Vec<u32>,
    by_album: Vec<u32>,
    by_date: Vec<u32>,
}

impl Filed {
    pub(crate) fn of(root: &Path, tracks: &[TrackMeta]) -> Filed {
        let artists: Vec<String> = tracks.iter().map(|t| normalize(&t.artist)).collect();
        let albums: Vec<String> = tracks.iter().map(|t| normalize(&t.album)).collect();
        let folders: Vec<String> = tracks
            .iter()
            .map(|t| {
                let below = t.path.strip_prefix(root).unwrap_or(&t.path);
                below.parent().map(|folder| folder.to_string_lossy().into_owned()).unwrap_or_default()
            })
            .collect();
        let folder_keys: Vec<String> = folders.iter().map(|folder| normalize(folder)).collect();
        let separator = std::path::MAIN_SEPARATOR;
        let artist_ends: Vec<usize> =
            folders.iter().map(|folder| folder.find(separator).unwrap_or(folder.len())).collect();
        // Folder by folder, not the path as one text: "Foo Bar" must not
        // come between "Foo" and "Foo/Album". Without regard to case and
        // accents, but two folders that differ in nothing else stay two.
        let by_artist = {
            let key = |track: usize| {
                let (folder, end) = (&folders[track], artist_ends[track]);
                let (artist, album) = (&folder[..end], folder[end..].trim_start_matches(separator));
                (normalize(artist), artist, normalize(album), folder, &tracks[track].path)
            };
            let keys: Vec<_> = (0..tracks.len()).map(key).collect();
            places(tracks.len(), |a, b| keys[a].cmp(&keys[b]))
        };

        // Albums of the same name in different folders are different
        // albums ("Greatest Hits"); one album in one folder is one album
        // whoever plays on it (a compilation).
        let by_album = places(tracks.len(), |a, b| {
            (&albums[a], &folder_keys[a], &tracks[a].path).cmp(&(&albums[b], &folder_keys[b], &tracks[b].path))
        });
        let by_date = places(tracks.len(), |a, b| tracks[b].mtime_s.cmp(&tracks[a].mtime_s));
        Filed { artists, albums, folders, artist_ends, by_artist, by_album, by_date }
    }

    /// The artist's folder of a track: the first folder below the music
    /// folder on the way to the file. Empty for a file in the music folder
    /// itself.
    fn artist_folder(&self, track: usize) -> &str {
        &self.folders[track][..self.artist_ends[track]]
    }

    /// The album's folder of a track: what lies between the artist's
    /// folder and the file. Empty for a file in the artist's folder itself.
    fn album_folder(&self, track: usize) -> &str {
        self.folders[track][self.artist_ends[track]..].trim_start_matches(std::path::MAIN_SEPARATOR)
    }

    fn same_album(&self, a: usize, b: usize) -> bool {
        self.albums[a] == self.albums[b] && (self.albums[a].is_empty() || self.folders[a] == self.folders[b])
    }
}

/// Per track, its place when the tracks are sorted by `compare`. Tracks
/// that compare equal stay in the library's order.
fn places(count: usize, compare: impl Fn(usize, usize) -> Ordering) -> Vec<u32> {
    let mut sorted: Vec<usize> = (0..count).collect();
    sorted.sort_by(|&a, &b| compare(a, b));
    let mut places = vec![0; count];
    for (place, track) in sorted.into_iter().enumerate() {
        places[track] = place as u32;
    }
    places
}

/// How many letters names are filed under: one for everything that does
/// not begin with a letter from A to Z, then the 26 letters.
const LETTERS: usize = 27;

/// The name of one of the [`LETTERS`]: `#`, then `A` to `Z`.
fn letter_name(letter: usize) -> char {
    match letter {
        1..LETTERS => (b'A' + (letter - 1) as u8) as char,
        _ => '#',
    }
}

/// Which of the [`LETTERS`] a name is filed under, given the name as
/// [`normalize`] leaves it: "Björk" under B, "2Pac" and no name at all
/// under `#`.
fn letter_of(normalized: &str) -> usize {
    match normalized.chars().next() {
        Some(c @ 'a'..='z') => 1 + (c as u8 - b'a') as usize,
        _ => 0,
    }
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// The year and the month (1 to 12) of a time in seconds since 1970, by
/// the calendar and in universal time. `None` for no time at all (0, as
/// the library has it for a file whose date could not be read).
fn year_and_month(unix_s: i64) -> Option<(i64, usize)> {
    if unix_s <= 0 {
        return None;
    }
    // Days since 1 March of the year 0, in eras of 400 years: the leap
    // day is then the last day of a year, and of an era.
    let days = unix_s.div_euclid(86_400) + 719_468;
    let (era, day_of_era) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let month = if month_from_march < 10 { month_from_march + 3 } else { month_from_march - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    Some((year, month as usize))
}

/// Where a Camelot code such as "8A" stands on the way round the wheel:
/// 1A, 1B, 2A … 12B are 0 to 23.
fn place_on_the_wheel(code: &str) -> Option<u32> {
    let code = code.trim();
    let letter = code.chars().last()?.to_ascii_uppercase();
    let number: u32 = code[..code.len() - letter.len_utf8()].parse().ok()?;
    let second = match letter {
        'A' => 0,
        'B' => 1,
        _ => return None,
    };
    (1..=12).contains(&number).then(|| (number - 1) * 2 + second)
}

impl Library {
    /// Put the results of a [`search`](Self::search) in an order, and
    /// under the headings that go with it.
    ///
    /// `measured` gives a track's tempo and key: the orders by tempo and by
    /// key go by them. It is not asked for the others.
    pub fn arrange(
        &self,
        mut results: Vec<usize>,
        order: Order,
        measured: &dyn Fn(&Path) -> Measured,
    ) -> Arrangement {
        let filed = &self.filed;
        results.retain(|&track| track < self.tracks.len());

        // Per result, for the orders by tempo and by key: the tens of its
        // tempo, or its place on the wheel.
        let mut classes: Vec<Option<u32>> = Vec::new();
        match order {
            Order::Artist => results.sort_unstable_by_key(|&track| filed.by_artist[track]),
            Order::Album => results.sort_unstable_by_key(|&track| filed.by_album[track]),
            Order::Newest => results.sort_unstable_by_key(|&track| filed.by_date[track]),
            Order::Tempo | Order::Key => {
                let mut sorted: Vec<(u32, u64, usize)> = results
                    .iter()
                    .map(|&track| {
                        let (tempo, key) = measured(&self.tracks[track].path);
                        let tempo = tempo.filter(|bpm| bpm.is_finite() && *bpm > 0.0);
                        let hundredths = tempo.map(|bpm| (bpm * 100.0).round() as u64);
                        let class = match order {
                            // By the tempo as it is shown, to a tenth:
                            // 129.96 reads 130.0 and is filed so.
                            Order::Tempo => tempo.map(|bpm| ((bpm * 10.0).round() as u32) / 100 * 10),
                            _ => key.as_deref().and_then(place_on_the_wheel),
                        };
                        // What is not known comes last.
                        (class.unwrap_or(u32::MAX), hundredths.unwrap_or(u64::MAX), track)
                    })
                    .collect();
                sorted.sort_unstable();
                results = sorted.iter().map(|&(_, _, track)| track).collect();
                classes = sorted.iter().map(|&(class, ..)| (class != u32::MAX).then_some(class)).collect();
            }
        }

        let mut marks: Vec<String> = match order {
            Order::Artist | Order::Album => {
                (0..LETTERS).map(|letter| letter_name(letter).to_string()).collect()
            }
            Order::Key => (1..=12).map(|number| number.to_string()).collect(),
            // The years and the tempos there are, as they come.
            Order::Newest | Order::Tempo => Vec::new(),
        };
        let mut mark = |label: String| match marks.iter().position(|mark| *mark == label) {
            Some(index) => index,
            None => {
                marks.push(label);
                marks.len() - 1
            }
        };

        let mut groups: Vec<Group> = Vec::new();
        for (at, &track) in results.iter().enumerate() {
            let class = classes.get(at).copied().flatten();
            if let Some(before) = at.checked_sub(1) {
                let (earlier, earlier_class) = (results[before], classes.get(before).copied().flatten());
                let same = match order {
                    Order::Artist => filed.artist_folder(earlier) == filed.artist_folder(track),
                    Order::Album => filed.same_album(earlier, track),
                    Order::Newest => {
                        year_and_month(self.tracks[earlier].mtime_s) == year_and_month(self.tracks[track].mtime_s)
                    }
                    Order::Tempo | Order::Key => earlier_class == class,
                };
                if same && let Some(group) = groups.last_mut() {
                    group.results.end = at + 1;
                    // Under the artist: the albums, a folder each.
                    if order == Order::Artist && !filed.album_folder(track).is_empty() {
                        match group.parts.last_mut() {
                            Some(part) if part.key == filed.folders[track] => part.results.end = at + 1,
                            _ => group.parts.push(Part {
                                name: filed.album_folder(track).to_string(),
                                key: filed.folders[track].clone(),
                                results: at..at + 1,
                            }),
                        }
                    }
                    continue;
                }
            }

            let meta = &self.tracks[track];
            let unknown = || (String::new(), String::new(), UNKNOWN_MARK.to_string());
            // The heading, what to remember it by, and the mark's label
            // (for names: the letter's place, which is its mark's too).
            let (name, key, label) = match order {
                Order::Artist => {
                    let folder = filed.artist_folder(track).to_string();
                    (folder.clone(), folder, String::new())
                }
                Order::Album if filed.albums[track].is_empty() => Default::default(),
                Order::Album => {
                    let key = format!("{}\u{1f}{}", filed.albums[track], filed.folders[track]);
                    (meta.album.clone(), key, String::new())
                }
                Order::Newest => match year_and_month(meta.mtime_s) {
                    Some((year, month)) => (
                        format!("{} {year}", MONTHS[month - 1]),
                        format!("{year}-{month:02}"),
                        format!("{:02}", year.rem_euclid(100)),
                    ),
                    None => unknown(),
                },
                Order::Tempo => match class {
                    Some(tens) => {
                        (format!("{tens}–{} BPM", tens + 9), tens.to_string(), tens.to_string())
                    }
                    None => unknown(),
                },
                Order::Key => match class {
                    Some(place) => {
                        let number = place / 2 + 1;
                        let code = format!("{number}{}", if place % 2 == 0 { 'A' } else { 'B' });
                        (code.clone(), code, number.to_string())
                    }
                    None => unknown(),
                },
            };
            let mark = match order {
                Order::Artist => letter_of(&normalize(filed.artist_folder(track))),
                Order::Album => letter_of(&filed.albums[track]),
                Order::Newest | Order::Tempo | Order::Key => mark(label),
            };
            // The first track under an artist may be in an album already.
            let mut parts = Vec::new();
            if order == Order::Artist && !filed.album_folder(track).is_empty() {
                parts.push(Part {
                    name: filed.album_folder(track).to_string(),
                    key: filed.folders[track].clone(),
                    results: at..at + 1,
                });
            }
            groups.push(Group { name, detail: String::new(), key, mark, results: at..at + 1, parts });
        }

        // An album's heading says whose it is.
        if order == Order::Album {
            for group in groups.iter_mut().filter(|group| !group.name.is_empty()) {
                let tracks = &results[group.results.clone()];
                let one_artist = tracks.windows(2).all(|pair| filed.artists[pair[0]] == filed.artists[pair[1]]);
                group.detail = match tracks.first() {
                    Some(&first) if one_artist => self.tracks[first].artist.clone(),
                    _ => "Various artists".to_string(),
                };
            }
        }
        Arrangement { results, groups, marks }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A day in seconds, and the first second of some months.
    const DAY: i64 = 86_400;
    const NOV_2026: i64 = 1_793_491_200;
    const DEC_2026: i64 = 1_796_083_200;
    const FEB_2024: i64 = 1_706_745_600;

    fn track(artist: &str, title: &str, album: &str, path: &str, mtime_s: i64) -> TrackMeta {
        TrackMeta {
            path: path.into(),
            artist: artist.into(),
            title: title.into(),
            album: album.into(),
            mtime_s,
            ..Default::default()
        }
    }

    fn library() -> Library {
        Library::new(
            "/music".into(),
            vec![
                track("New Order", "Blue Monday", "Substance", "/music/New Order/Substance/01 blue monday.mp3", NOV_2026),
                track("New Order", "Ceremony", "Substance", "/music/New Order/Substance/02 ceremony.mp3", NOV_2026 + DAY),
                track("Beyoncé", "Déjà Vu", "B'Day", "/music/pop/track02.mp3", DEC_2026 + 3 * DAY),
                track("BEYONCE", "Halo", "Greatest Hits", "/music/pop/hits/halo.mp3", FEB_2024),
                track("Björk", "Hyperballad", "Greatest Hits", "/music/Björk/Greatest Hits/03 hyperballad.mp3", FEB_2024 + DAY),
                track("2Pac", "Changes", "Bravo Hits", "/music/Bravo Hits/07 changes.mp3", DEC_2026),
                track("Blue Boy", "Remember Me", "Bravo Hits", "/music/Bravo Hits/02 remember me.mp3", DEC_2026 + DAY),
                track("", "", "", "/music/Daft Punk - Around the World.mp3", 0),
            ],
        )
    }

    fn nothing_measured(_: &Path) -> Measured {
        (None, None)
    }

    /// The arrangement as it would be listed: headings with their mark and
    /// the number of their tracks, the tracks set in under them; in the
    /// order by artist the albums in square brackets, set in as well.
    fn listed(lib: &Library, arrangement: &Arrangement) -> Vec<String> {
        let mut lines = Vec::new();
        let name = |index: &usize| lib.get(*index).unwrap().display_name();
        for group in &arrangement.groups {
            let detail = if group.detail.is_empty() { String::new() } else { format!(" / {}", group.detail) };
            let mark = &arrangement.marks[group.mark];
            lines.push(format!("{mark}: {}{detail} ({})", group.name, group.results.len()));
            let directly = group.parts.first().map_or(group.results.end, |part| part.results.start);
            for index in &arrangement.results[group.results.start..directly] {
                lines.push(format!("  {}", name(index)));
            }
            for part in &group.parts {
                lines.push(format!("  [{}] ({})", part.name, part.results.len()));
                for index in &arrangement.results[part.results.clone()] {
                    lines.push(format!("    {}", name(index)));
                }
            }
        }
        lines
    }

    fn all(lib: &Library, order: Order) -> Vec<String> {
        listed(lib, &lib.arrange(lib.search(""), order, &nothing_measured))
    }

    #[test]
    fn by_artist_and_album_as_the_folders_have_them() {
        let lib = library();
        assert_eq!(
            all(&lib, Order::Artist),
            [
                // In the music folder itself.
                "#:  (1)",
                "  Daft Punk - Around the World",
                "B: Björk (1)",
                "  [Greatest Hits] (1)",
                "    Björk – Hyperballad",
                // A folder of many artists stays in one piece, and its
                // tracks in the order of their files.
                "B: Bravo Hits (2)",
                "  Blue Boy – Remember Me",
                "  2Pac – Changes",
                "N: New Order (2)",
                "  [Substance] (2)",
                "    New Order – Blue Monday",
                "    New Order – Ceremony",
                // Files in the folder itself come before its folders.
                "P: pop (2)",
                "  Beyoncé – Déjà Vu",
                "  [hits] (1)",
                "    BEYONCE – Halo",
            ]
        );
        let everything = lib.arrange(lib.search(""), Order::Artist, &nothing_measured);
        assert_eq!(everything.marks.concat(), "#ABCDEFGHIJKLMNOPQRSTUVWXYZ");
        // Every result is under one heading, the headings follow one
        // another, and so do the albums, to the end of their artist.
        assert_eq!(everything.results.len(), lib.len());
        assert!(everything.groups.windows(2).all(|pair| pair[0].results.end == pair[1].results.start));
        for group in &everything.groups {
            assert!(group.parts.windows(2).all(|pair| pair[0].results.end == pair[1].results.start));
            assert!(group.parts.last().is_none_or(|last| last.results.end == group.results.end));
        }
        // No two headings are remembered by the same key.
        let keys: Vec<&str> = everything
            .groups
            .iter()
            .flat_map(|g| std::iter::once(g.key.as_str()).chain(g.parts.iter().map(|p| p.key.as_str())))
            .collect();
        let different: std::collections::HashSet<&str> = keys.iter().copied().collect();
        assert_eq!(different.len(), keys.len());

        // What a search finds, under the same headings.
        let found = lib.arrange(lib.search("blue"), Order::Artist, &nothing_measured);
        assert_eq!(
            listed(&lib, &found),
            ["B: Bravo Hits (1)", "  Blue Boy – Remember Me", "N: New Order (1)", "  [Substance] (1)", "    New Order – Blue Monday"]
        );
        assert_eq!(lib.arrange(Vec::new(), Order::Artist, &nothing_measured).groups, []);
    }

    #[test]
    fn folders_are_sorted_one_by_one_and_stay_apart() {
        let file = |path: &str| track("", "", "", path, 0);
        let lib = Library::new(
            "/music".into(),
            vec![
                file("/music/Foo Bar/Album/1.mp3"),
                file("/music/foo/Album/2.mp3"),
                file("/music/Foo/Album/CD2/1.mp3"),
                file("/music/Foo/Album/1.mp3"),
                file("/music/Foo/loose.mp3"),
                file("/music/Föö/Älbum/3.mp3"),
            ],
        );
        assert_eq!(
            all(&lib, Order::Artist),
            [
                // "Foo Bar" does not come between Foo's own file and Foo's
                // albums, as it would if the paths were sorted as text.
                "F: Foo (3)",
                "  loose",
                "  [Album] (1)",
                "    1",
                // A folder in an album's folder is an album of its own.
                "  [Album/CD2] (1)",
                "    1",
                // Folders that differ by case or accents only sort
                // together, and are still different folders.
                "F: Föö (1)",
                "  [Älbum] (1)",
                "    3",
                "F: foo (1)",
                "  [Album] (1)",
                "    2",
                "F: Foo Bar (1)",
                "  [Album] (1)",
                "    1",
            ]
        );
    }

    #[test]
    fn by_album_a_folder_is_an_album_whoever_plays_on_it() {
        let lib = library();
        assert_eq!(
            all(&lib, Order::Album),
            [
                "#:  (1)",
                "  Daft Punk - Around the World",
                "B: B'Day / Beyoncé (1)",
                "  Beyoncé – Déjà Vu",
                // A compilation: in the order of its files.
                "B: Bravo Hits / Various artists (2)",
                "  Blue Boy – Remember Me",
                "  2Pac – Changes",
                // Two albums of one name, in two folders.
                "G: Greatest Hits / Björk (1)",
                "  Björk – Hyperballad",
                "G: Greatest Hits / BEYONCE (1)",
                "  BEYONCE – Halo",
                "S: Substance / New Order (2)",
                "  New Order – Blue Monday",
                "  New Order – Ceremony",
            ]
        );
        let lists = lib.arrange(lib.search(""), Order::Album, &nothing_measured);
        let keys: std::collections::HashSet<&str> = lists.groups.iter().map(|g| g.key.as_str()).collect();
        assert_eq!(keys.len(), lists.groups.len(), "every heading can be told from the others");
    }

    #[test]
    fn the_newest_files_first_by_month() {
        let lib = library();
        assert_eq!(
            all(&lib, Order::Newest),
            [
                "26: December 2026 (3)",
                "  Beyoncé – Déjà Vu",
                "  Blue Boy – Remember Me",
                "  2Pac – Changes",
                "26: November 2026 (2)",
                "  New Order – Ceremony",
                "  New Order – Blue Monday",
                "24: February 2024 (2)",
                "  Björk – Hyperballad",
                "  BEYONCE – Halo",
                // A file whose date is not known.
                "?:  (1)",
                "  Daft Punk - Around the World",
            ]
        );
        let lists = lib.arrange(lib.search(""), Order::Newest, &nothing_measured);
        assert_eq!(lists.marks, ["26", "24", "?"]);
    }

    #[test]
    fn months_by_the_calendar() {
        assert_eq!(year_and_month(1), Some((1970, 1)));
        assert_eq!(year_and_month(NOV_2026), Some((2026, 11)));
        assert_eq!(year_and_month(DEC_2026 - 1), Some((2026, 11)));
        assert_eq!(year_and_month(DEC_2026), Some((2026, 12)));
        // A leap day, and the days around the turn of a year.
        assert_eq!(year_and_month(FEB_2024 + 28 * DAY), Some((2024, 2)));
        assert_eq!(year_and_month(FEB_2024 + 29 * DAY), Some((2024, 3)));
        assert_eq!(year_and_month(DEC_2026 + 30 * DAY), Some((2026, 12)));
        assert_eq!(year_and_month(DEC_2026 + 31 * DAY), Some((2027, 1)));
        assert_eq!(year_and_month(951_782_400), Some((2000, 2)), "29 February 2000");
        assert_eq!((year_and_month(0), year_and_month(-5)), (None, None));
    }

    /// Pretend analysis: by the track's file name.
    fn measured(path: &Path) -> Measured {
        let known = |bpm: f64, key: &str| (Some(bpm), Some(key.to_string()));
        match path.file_name().and_then(|name| name.to_str()).unwrap_or_default() {
            "01 blue monday.mp3" => known(130.4, "7A"),
            "02 ceremony.mp3" => known(129.96, "7a"),
            "track02.mp3" => known(106.0, "8B"),
            "halo.mp3" => known(79.5, "10A"),
            "07 changes.mp3" => (Some(111.0), None),
            "02 remember me.mp3" => (None, Some("7A".into())),
            _ => (None, None),
        }
    }

    #[test]
    fn by_tempo_the_slowest_first_in_tens() {
        let lib = library();
        let lists = lib.arrange(lib.search(""), Order::Tempo, &measured);
        assert_eq!(
            listed(&lib, &lists),
            [
                "70: 70–79 BPM (1)",
                "  BEYONCE – Halo",
                "100: 100–109 BPM (1)",
                "  Beyoncé – Déjà Vu",
                "110: 110–119 BPM (1)",
                "  2Pac – Changes",
                // 129.96 is 130.0 as it is shown, and is filed so.
                "130: 130–139 BPM (2)",
                "  New Order – Ceremony",
                "  New Order – Blue Monday",
                "?:  (3)",
                "  Daft Punk - Around the World",
                "  Björk – Hyperballad",
                "  Blue Boy – Remember Me",
            ]
        );
        assert_eq!(lists.marks, ["70", "100", "110", "130", "?"]);
    }

    #[test]
    fn by_key_round_the_wheel() {
        let lib = library();
        let lists = lib.arrange(lib.search(""), Order::Key, &measured);
        assert_eq!(
            listed(&lib, &lists),
            [
                // Within a key the slowest first, an unknown tempo last.
                "7: 7A (3)",
                "  New Order – Ceremony",
                "  New Order – Blue Monday",
                "  Blue Boy – Remember Me",
                "8: 8B (1)",
                "  Beyoncé – Déjà Vu",
                "10: 10A (1)",
                "  BEYONCE – Halo",
                "?:  (3)",
                "  2Pac – Changes",
                "  Daft Punk - Around the World",
                "  Björk – Hyperballad",
            ]
        );
        assert_eq!(lists.marks.len(), 13, "1 to 12, and one for the keys not known");
        // Nothing measured at all: one heading, and no mark but its own.
        let none = lib.arrange(lib.search(""), Order::Tempo, &nothing_measured);
        assert_eq!((none.groups.len(), none.marks.as_slice()), (1, &[UNKNOWN_MARK.to_string()][..]));
        assert_eq!(none.results, lib.search(""), "in the library's own order");
    }

    #[test]
    fn places_on_the_wheel() {
        assert_eq!(place_on_the_wheel("1A"), Some(0));
        assert_eq!(place_on_the_wheel("1B"), Some(1));
        assert_eq!(place_on_the_wheel(" 8a "), Some(14));
        assert_eq!(place_on_the_wheel("12B"), Some(23));
        for nonsense in ["", "A", "0A", "13B", "8C", "8", "é"] {
            assert_eq!(place_on_the_wheel(nonsense), None, "{nonsense}");
        }
    }

    #[test]
    fn letters_have_names() {
        let names: String = (0..LETTERS).map(letter_name).collect();
        assert_eq!(names, "#ABCDEFGHIJKLMNOPQRSTUVWXYZ");
        assert_eq!((letter_of("bjork"), letter_of("zz top"), letter_of("")), (2, 26, 0));
        assert_eq!((letter_of("2pac"), letter_of("…and you will"), letter_of("лес")), (0, 0, 0));
    }

    #[test]
    fn orders_have_names_for_the_settings_file() {
        #[derive(Serialize, Deserialize)]
        struct File {
            order: Order,
        }
        for (order, name) in Order::ALL.into_iter().zip(["artist", "album", "newest", "tempo", "key"]) {
            let text = toml::to_string(&File { order }).unwrap();
            assert_eq!(text.trim(), format!("order = \"{name}\""));
            assert_eq!(toml::from_str::<File>(&text).unwrap().order, order);
        }
        // The order by folder there once was is the order by artist now.
        assert_eq!(toml::from_str::<File>("order = \"folder\"").unwrap().order, Order::Artist);
    }
}
