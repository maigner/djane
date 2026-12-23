//! Finding the audio files under a folder and reading their tags, with an
//! index on disk so that only new and changed files are read again.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::meta::{TrackMeta, file_stamp, read_meta};

/// File extensions the library picks up (lower case).
const AUDIO_EXTENSIONS: [&str; 1] = ["mp3"];

fn is_hidden(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'))
}

fn is_audio(path: &Path) -> bool {
    path.extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .is_some_and(|e| AUDIO_EXTENSIONS.contains(&e.as_str()))
}

/// All audio files under `root`, sorted by path.
///
/// Hidden files and folders (names starting with a dot) are skipped; that
/// covers djane's own sidecar files and macOS's `._` companions. Symbolic
/// links to folders are not followed, so a link cannot cause a loop.
/// Folders that cannot be read are skipped.
pub fn find_audio_files(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if is_hidden(&path) {
                continue;
            }
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(path),
                Ok(kind) if kind.is_file() && is_audio(&path) => found.push(path),
                // A link to a file counts as that file.
                Ok(kind) if kind.is_symlink() && is_audio(&path) && path.is_file() => {
                    found.push(path)
                }
                _ => {}
            }
        }
    }
    found.sort();
    found
}

/// Counters a scan updates while it runs, for a progress display.
#[derive(Default)]
pub struct ScanProgress {
    pub total: AtomicUsize,
    pub done: AtomicUsize,
}

/// Scan `root`. Files that `known` already describes, with unchanged size
/// and modification time, are taken from there; the rest have their tags
/// read, several files at a time.
pub fn scan(root: &Path, known: &[TrackMeta], progress: &ScanProgress) -> Vec<TrackMeta> {
    let files = find_audio_files(root);
    progress.total.store(files.len(), Ordering::Relaxed);
    progress.done.store(0, Ordering::Relaxed);

    let known: HashMap<&Path, &TrackMeta> = known.iter().map(|m| (m.path.as_path(), m)).collect();
    files
        .par_iter()
        .map(|path| {
            let unchanged = known.get(path.as_path()).filter(|old| {
                file_stamp(path).is_some_and(|(size, mtime)| old.size == size && old.mtime_s == mtime)
            });
            let meta = match unchanged {
                Some(old) => (*old).clone(),
                None => read_meta(path),
            };
            progress.done.fetch_add(1, Ordering::Relaxed);
            meta
        })
        .collect()
}

/// The index file: what the last scan found, and under which folder.
#[derive(Default, Serialize, Deserialize)]
pub struct Index {
    pub root: PathBuf,
    pub tracks: Vec<TrackMeta>,
}

impl Index {
    /// Read an index file. A missing or unreadable file is an empty index:
    /// the index is only a cache, and the next scan rebuilds it.
    pub fn load(file: &Path) -> Index {
        std::fs::read_to_string(file)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, file: &Path) -> Result<()> {
        let text = serde_json::to_string(self).context("cannot encode the library index")?;
        write_atomically(file, &text)
    }
}

/// Write `text` to `file` by way of a temporary file, so that a crash never
/// leaves a half-written file behind.
pub(crate) fn write_atomically(file: &Path, text: &str) -> Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("cannot create folder {}", dir.display()))?;
    }
    let mut tmp = file.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, text).with_context(|| format!("cannot write {}", tmp.display()))?;
    std::fs::rename(&tmp, file).with_context(|| format!("cannot write {}", file.display()))
}
