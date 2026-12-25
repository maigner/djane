//! What the library knows about one audio file.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use lofty::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TrackMeta {
    pub path: PathBuf,
    /// From the file's tags; empty when the tag is missing.
    pub title: String,
    pub artist: String,
    pub album: String,
    /// Length in seconds as stated by the file; 0 when unknown.
    pub duration_s: f32,
    /// File size and modification time, to notice when the file changes.
    pub size: u64,
    pub mtime_s: i64,
}

impl TrackMeta {
    /// "Artist – Title" when both are tagged, else whichever there is, else
    /// the file name without its extension.
    pub fn display_name(&self) -> String {
        match (self.artist.is_empty(), self.title.is_empty()) {
            (false, false) => format!("{} – {}", self.artist, self.title),
            (true, false) => self.title.clone(),
            _ => file_stem(&self.path),
        }
    }

    /// The track's name where its artist is already said, as under the
    /// artist's heading in the library: the title, or the file name
    /// without its extension where there is no title tag.
    pub fn title_or_file_name(&self) -> String {
        if self.title.is_empty() { file_stem(&self.path) } else { self.title.clone() }
    }
}

pub fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Size and modification time of a file, or `None` if it cannot be read.
pub fn file_stamp(path: &Path) -> Option<(u64, i64)> {
    let info = std::fs::metadata(path).ok()?;
    let mtime = info.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs() as i64;
    Some((info.len(), mtime))
}

/// Read a file's tags and length. This never fails: a file whose tags cannot
/// be read simply has none, and shows up under its file name.
pub fn read_meta(path: &Path) -> TrackMeta {
    let (size, mtime_s) = file_stamp(path).unwrap_or((0, 0));
    let mut meta = TrackMeta { path: path.to_path_buf(), size, mtime_s, ..Default::default() };

    // Without the pictures in the tags, which are large and not shown. A
    // file that makes the tag reader give up altogether (it should not,
    // but files are what they are) is a file without tags, too: it must
    // not end the scan of all the others.
    let tags = std::panic::catch_unwind(|| {
        let options = lofty::config::ParseOptions::new().read_cover_art(false);
        lofty::probe::Probe::open(path)?.options(options).read()
    });
    if let Ok(Ok(file)) = tags {
        meta.duration_s = file.properties().duration().as_secs_f32();
        if let Some(tag) = file.primary_tag().or_else(|| file.first_tag()) {
            let clean = |s: Option<std::borrow::Cow<'_, str>>| {
                s.map(|s| s.trim().to_string()).unwrap_or_default()
            };
            meta.title = clean(tag.title());
            meta.artist = clean(tag.artist());
            meta.album = clean(tag.album());
        }
    }
    meta
}

/// The tempo and key written into a file's tags by whatever tagged it, if
/// any. Not used by the app, which measures both itself; useful for
/// comparing the measurements with what other software found.
pub fn tagged_tempo_and_key(path: &Path) -> (Option<f32>, Option<String>) {
    let Ok(file) = lofty::read_from_path(path) else {
        return (None, None);
    };
    let Some(tag) = file.primary_tag().or_else(|| file.first_tag()) else {
        return (None, None);
    };
    let bpm = [ItemKey::Bpm, ItemKey::IntegerBpm]
        .into_iter()
        .find_map(|key| tag.get_string(key)?.trim().replace(',', ".").parse::<f32>().ok())
        .filter(|bpm| *bpm > 0.0);
    let key = tag.get_string(ItemKey::InitialKey).map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
    (bpm, key)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(artist: &str, title: &str, path: &str) -> TrackMeta {
        TrackMeta {
            path: path.into(),
            artist: artist.into(),
            title: title.into(),
            ..Default::default()
        }
    }

    #[test]
    fn display_name_uses_what_is_there() {
        assert_eq!(meta("New Order", "Blue Monday", "/m/x.mp3").display_name(), "New Order – Blue Monday");
        assert_eq!(meta("", "Blue Monday", "/m/x.mp3").display_name(), "Blue Monday");
        assert_eq!(meta("New Order", "", "/m/07 blue.mp3").display_name(), "07 blue");
        assert_eq!(meta("", "", "/m/07 blue.mp3").display_name(), "07 blue");
    }
}
