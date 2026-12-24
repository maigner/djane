//! Playlists as `.m3u8` files: one path per line, UTF-8, readable by other
//! players.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::scan::write_atomically;

/// Read a playlist file. Paths that are not absolute are taken relative to
/// the folder the playlist is in. Comment lines and blank lines are skipped.
///
/// The file is UTF-8 (`.m3u8`); one that is not, as plain `.m3u` files
/// from other programs often are, is read as Latin-1.
pub fn read(file: &Path) -> Result<Vec<PathBuf>> {
    let bytes =
        std::fs::read(file).with_context(|| format!("cannot read playlist {}", file.display()))?;
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(not_utf8) => not_utf8.into_bytes().into_iter().map(char::from).collect(),
    };
    let base = file.parent().unwrap_or(Path::new(""));
    Ok(parse(&text, base, &|path| path.is_file()))
}

/// `is_file` says whether a path is a file: a line that starts with `#` is
/// a comment, unless a file is called just that.
fn parse(text: &str, base: &Path, is_file: &dyn Fn(&Path) -> bool) -> Vec<PathBuf> {
    let place = |line: &str| {
        let path = Path::new(line);
        if path.is_absolute() { path.to_path_buf() } else { base.join(path) }
    };
    text.trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter(|line| !line.starts_with('#') || (!line.starts_with("#EXT") && is_file(&place(line))))
        .map(|line| match line.strip_prefix("file://") {
            // As some programs write them: file:///Users/me/a%20b.mp3
            Some(rest) => PathBuf::from(percent_decoded(rest.strip_prefix("localhost").unwrap_or(rest))),
            None => place(line),
        })
        .collect()
}

/// `%20` and the like turned back into the characters they stand for.
fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
        match (bytes[i], hex.and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(byte)) => {
                out.push(byte);
                i += 3;
            }
            (byte, _) => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A track's length and name for the playlist file, where known.
pub struct EntryInfo {
    pub duration_s: f32,
    pub name: String,
}

/// Write a playlist file with absolute paths. `info` supplies the optional
/// length and name line that other players show.
pub fn write(
    file: &Path,
    entries: &[PathBuf],
    info: impl Fn(&Path) -> Option<EntryInfo>,
) -> Result<()> {
    write_atomically(file, &format(entries, info), djane_files::Sync::Yes)
}

fn format(entries: &[PathBuf], info: impl Fn(&Path) -> Option<EntryInfo>) -> String {
    let mut text = String::from("#EXTM3U\n");
    for path in entries {
        if let Some(info) = info(path) {
            // The name sits on one line; a line break in a tag must not split it.
            let name = info.name.replace(['\n', '\r'], " ");
            text.push_str(&format!("#EXTINF:{},{name}\n", info.duration_s.round() as i64));
        }
        text.push_str(&path.to_string_lossy());
        text.push('\n');
    }
    text
}

/// An ordered list of tracks for one deck, with a marker on the entry that
/// is on the deck now. The entry after the marker is the one to play next.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Playlist {
    entries: Vec<PathBuf>,
    current: Option<usize>,
}

impl Playlist {
    pub fn from_entries(entries: Vec<PathBuf>) -> Playlist {
        Playlist { entries, current: None }
    }

    pub fn entries(&self) -> &[PathBuf] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Index of the entry that is on the deck, if it came from this list.
    pub fn current(&self) -> Option<usize> {
        self.current
    }

    pub fn set_current(&mut self, index: Option<usize>) {
        self.current = index.filter(|&i| i < self.entries.len());
    }

    /// Index of the entry to play next: the one after the current entry, or
    /// the first when nothing from this list is on the deck. `None` at the
    /// end of the list.
    pub fn next_index(&self) -> Option<usize> {
        let next = self.current.map_or(0, |i| i + 1);
        (next < self.entries.len()).then_some(next)
    }

    pub fn next(&self) -> Option<&Path> {
        self.next_index().map(|i| self.entries[i].as_path())
    }

    pub fn push(&mut self, path: PathBuf) {
        self.entries.push(path);
    }

    /// Insert before position `at` (at the end if `at` is past it).
    pub fn insert(&mut self, at: usize, path: PathBuf) {
        let at = at.min(self.entries.len());
        self.entries.insert(at, path);
        if let Some(current) = &mut self.current
            && at <= *current
        {
            *current += 1;
        }
    }

    /// Remove an entry. If it was the current one, the marker moves to the
    /// entry before it, so that "next" still means what followed.
    pub fn remove(&mut self, index: usize) -> Option<PathBuf> {
        if index >= self.entries.len() {
            return None;
        }
        let removed = self.entries.remove(index);
        self.current = match self.current {
            Some(current) if index <= current => current.checked_sub(1),
            other => other,
        };
        Some(removed)
    }

    /// Move the entry at `from` so that it sits just before the entry now at
    /// `before` (`before == len` moves it to the end). The current marker
    /// stays on the same track.
    pub fn move_before(&mut self, from: usize, before: usize) {
        if from >= self.entries.len() {
            return;
        }
        let to = if from < before { before - 1 } else { before }.min(self.entries.len() - 1);
        if to == from {
            return;
        }
        let entry = self.entries.remove(from);
        self.entries.insert(to, entry);
        self.current = self.current.map(|current| {
            if current == from {
                to
            } else if from < current && to >= current {
                current - 1
            } else if from > current && to <= current {
                current + 1
            } else {
                current
            }
        });
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.current = None;
    }

    /// Put the entries in the order of `key` (entries with the same key
    /// keep their order). The current marker stays on its track.
    pub fn sort_by_key<K: Ord>(&mut self, mut key: impl FnMut(&Path) -> K) {
        let mut order: Vec<usize> = (0..self.entries.len()).collect();
        let keys: Vec<K> = self.entries.iter().map(|p| key(p)).collect();
        order.sort_by(|&a, &b| keys[a].cmp(&keys[b]));
        self.current = self.current.and_then(|current| order.iter().position(|&i| i == current));
        let mut old: Vec<Option<PathBuf>> = self.entries.drain(..).map(Some).collect();
        self.entries = order.into_iter().filter_map(|i| old[i].take()).collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_skips_comments_and_resolves_relative_paths() {
        let text = "\u{feff}#EXTM3U\r\n#EXTINF:123,New Order - Blue Monday\r\n/music/a.mp3\r\n\r\n  sub/b.mp3  \r\n# a comment\r\n";
        assert_eq!(
            parse(text, Path::new("/lists"), &|_| false),
            [PathBuf::from("/music/a.mp3"), PathBuf::from("/lists/sub/b.mp3")]
        );
    }

    #[test]
    fn a_file_whose_name_starts_with_a_hash_is_not_a_comment() {
        let text = "#EXTM3U\n#1 hits/a.mp3\n# really a comment\n#EXTINF:1,x\n/music/#2.mp3\n";
        let there = |path: &Path| path == Path::new("/lists/#1 hits/a.mp3");
        assert_eq!(
            parse(text, Path::new("/lists"), &there),
            [PathBuf::from("/lists/#1 hits/a.mp3"), PathBuf::from("/music/#2.mp3")]
        );
    }

    #[test]
    fn file_addresses_are_understood() {
        let text = "file:///music/a%20b.mp3\nfile://localhost/music/Bj%C3%B6rk.mp3\n/music/100%.mp3\n";
        assert_eq!(
            parse(text, Path::new("/lists"), &|_| false),
            [
                PathBuf::from("/music/a b.mp3"),
                PathBuf::from("/music/Björk.mp3"),
                PathBuf::from("/music/100%.mp3")
            ]
        );
    }

    #[test]
    fn a_playlist_that_is_not_utf8_is_read_as_latin_1() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp/tests/latin1");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("old.m3u");
        std::fs::write(&file, b"/music/Bj\xf6rk.mp3\r\nJ\xf3hann.mp3\r\n").unwrap();
        assert_eq!(
            read(&file).unwrap(),
            [PathBuf::from("/music/Björk.mp3"), dir.join("Jóhann.mp3")]
        );
    }

    #[test]
    fn format_writes_names_where_known() {
        let entries = [PathBuf::from("/music/a.mp3"), PathBuf::from("/music/ü.mp3")];
        let text = format(&entries, |p| {
            p.ends_with("a.mp3")
                .then(|| EntryInfo { duration_s: 122.6, name: "Artist – Line\nbreak".into() })
        });
        assert_eq!(
            text,
            "#EXTM3U\n#EXTINF:123,Artist – Line break\n/music/a.mp3\n/music/ü.mp3\n"
        );
    }

    #[test]
    fn what_is_written_reads_back() {
        let entries = [PathBuf::from("/music/a.mp3"), PathBuf::from("/music/Björk – ü.mp3")];
        let text = format(&entries, |_| Some(EntryInfo { duration_s: 1.0, name: "x".into() }));
        assert_eq!(parse(&text, Path::new("/elsewhere"), &|_| false), entries);
    }

    fn list(names: &str) -> Playlist {
        Playlist::from_entries(names.chars().map(|c| PathBuf::from(c.to_string())).collect())
    }

    fn show(playlist: &Playlist) -> String {
        playlist
            .entries()
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let name = p.to_string_lossy();
                if playlist.current() == Some(i) { format!("[{name}]") } else { name.into_owned() }
            })
            .collect()
    }

    #[test]
    fn next_follows_the_current_entry() {
        let mut p = list("abc");
        assert_eq!(p.next(), Some(Path::new("a")));
        p.set_current(Some(0));
        assert_eq!(p.next(), Some(Path::new("b")));
        p.set_current(Some(2));
        assert_eq!(p.next(), None);
        p.set_current(Some(7));
        assert_eq!(p.current(), None, "an out-of-range marker is dropped");
        assert_eq!(list("").next(), None);
    }

    #[test]
    fn insert_and_remove_keep_the_marker_on_its_track() {
        let mut p = list("abcd");
        p.set_current(Some(1));
        p.insert(0, "x".into());
        assert_eq!(show(&p), "xa[b]cd");
        p.insert(99, "y".into());
        assert_eq!(show(&p), "xa[b]cdy");
        p.remove(0);
        assert_eq!(show(&p), "a[b]cdy");
        p.remove(3);
        assert_eq!(show(&p), "a[b]cy");
        assert_eq!(p.remove(42), None);
    }

    #[test]
    fn removing_the_current_entry_keeps_what_was_next() {
        let mut p = list("abcd");
        p.set_current(Some(1));
        assert_eq!(p.next(), Some(Path::new("c")));
        p.remove(1);
        assert_eq!(show(&p), "[a]cd");
        assert_eq!(p.next(), Some(Path::new("c")));

        let mut p = list("abc");
        p.set_current(Some(0));
        p.remove(0);
        assert_eq!(p.current(), None);
        assert_eq!(p.next(), Some(Path::new("b")));
    }

    #[test]
    fn sorting_keeps_the_marker_on_its_track() {
        let mut p = list("dbca");
        p.set_current(Some(2)); // on "c"
        p.sort_by_key(|path| path.to_string_lossy().into_owned());
        assert_eq!(show(&p), "ab[c]d");

        // Entries with equal keys keep their order.
        let mut p = list("bacd");
        p.set_current(Some(0));
        p.sort_by_key(|path| path.to_string_lossy().as_ref() > "b");
        assert_eq!(show(&p), "[b]acd");
    }

    #[test]
    fn move_before_reorders_and_keeps_the_marker() {
        let mut p = list("abcd");
        p.set_current(Some(1));
        p.move_before(0, 3); // a to just before d
        assert_eq!(show(&p), "[b]cad");
        p.move_before(3, 0); // d to the front
        assert_eq!(show(&p), "d[b]ca");
        p.move_before(1, 4); // the current entry to the end
        assert_eq!(show(&p), "dca[b]");
        p.move_before(3, 1); // and back up
        assert_eq!(show(&p), "d[b]ca");
        // Dropping an entry onto itself or just after itself changes nothing.
        p.move_before(2, 2);
        p.move_before(2, 3);
        p.move_before(9, 0);
        assert_eq!(show(&p), "d[b]ca");
    }
}
