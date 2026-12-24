//! Writing the small files djane keeps (settings, playlists, sidecars, the
//! library index) so that a file is always either the old one or the new
//! one, whole.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// Whether a write waits for the disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sync {
    /// The file is whole after a crash of the app. After a power cut or a
    /// crash of the whole computer just after the write it may be empty.
    /// For what can be made again, and for writes that must not hold up
    /// whoever makes them.
    No,
    /// The data is on the disk before the old file is replaced: whole also
    /// after a power cut. Takes some tens of milliseconds.
    Yes,
}

/// A name for the temporary file next to `file` that no other writer uses:
/// not another thread of this program, not another program.
fn temporary_name(file: &Path) -> PathBuf {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let mut name: OsString = file.as_os_str().to_owned();
    name.push(format!(".{}-{}.tmp", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
    PathBuf::from(name)
}

/// Write `bytes` to `file` by way of a temporary file next to it, which
/// then takes the file's place in one step. The folder has to be there;
/// see [`create_folder_of`].
///
/// Two writers at once do not disturb each other: one of the two versions
/// stands in the end, whole.
pub fn write_atomically(file: &Path, bytes: &[u8], sync: Sync) -> io::Result<()> {
    let tmp = temporary_name(file);
    let written = (|| {
        let mut out = File::create(&tmp)?;
        out.write_all(bytes)?;
        if sync == Sync::Yes {
            out.sync_all()?;
        }
        drop(out);
        std::fs::rename(&tmp, file)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// Make the folder `file` is to be in, if it is not there. For the app's
/// own folders; not for a track's folder, which is either there or, with
/// its disk, gone.
pub fn create_folder_of(file: &Path) -> io::Result<()> {
    match file.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => std::fs::create_dir_all(dir),
        _ => Ok(()),
    }
}

/// Set a file that could not be understood aside as `<name>.bad` before it
/// is written over, so that what was in it is not lost. Returns where it
/// went; `None` if there was nothing to set aside or it could not be done.
pub fn set_aside(file: &Path) -> Option<PathBuf> {
    let mut name: OsString = file.as_os_str().to_owned();
    name.push(".bad");
    let aside = PathBuf::from(name);
    std::fs::copy(file, &aside).ok().map(|_| aside)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp/tests/files").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_write_replaces_the_file_and_leaves_nothing_else_behind() {
        let dir = folder("replace");
        let file = dir.join("settings.toml");
        for (text, sync) in [("one", Sync::No), ("two, longer", Sync::Yes), ("3", Sync::No)] {
            write_atomically(&file, text.as_bytes(), sync).unwrap();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
        }
        assert_eq!(names(&dir), ["settings.toml"]);
    }

    #[test]
    fn a_write_that_fails_leaves_the_old_file_and_no_temporary_one() {
        let dir = folder("fails");
        // No such folder: nothing is created on the way.
        let nowhere = dir.join("gone").join("file.json");
        assert!(write_atomically(&nowhere, b"x", Sync::No).is_err());
        assert!(!dir.join("gone").exists());
        // The place is taken by a folder: the rename fails.
        let taken = dir.join("taken");
        std::fs::create_dir_all(taken.join("inside")).unwrap();
        assert!(write_atomically(&taken, b"x", Sync::No).is_err());
        assert_eq!(names(&dir), ["taken"]);
    }

    #[test]
    fn writers_at_the_same_time_leave_one_whole_version() {
        let dir = folder("together");
        let file = dir.join("track.json");
        let writers: Vec<_> = (0..8u8)
            .map(|n| {
                let file = file.clone();
                std::thread::spawn(move || {
                    let text = vec![b'a' + n; 200_000];
                    for _ in 0..20 {
                        write_atomically(&file, &text, Sync::No).unwrap();
                    }
                })
            })
            .collect();
        writers.into_iter().for_each(|w| w.join().unwrap());
        let text = std::fs::read(&file).unwrap();
        assert_eq!(text.len(), 200_000);
        assert!(text.iter().all(|&b| b == text[0]));
        assert_eq!(names(&dir), ["track.json"]);
    }

    #[test]
    fn folders_are_made_and_bad_files_set_aside() {
        let dir = folder("aside");
        let file = dir.join("a").join("b").join("midi.toml");
        create_folder_of(&file).unwrap();
        create_folder_of(Path::new("bare-name.toml")).unwrap();
        assert_eq!(set_aside(&file), None, "nothing there yet");
        write_atomically(&file, b"not toml [", Sync::Yes).unwrap();
        let aside = set_aside(&file).unwrap();
        assert_eq!(aside, dir.join("a").join("b").join("midi.toml.bad"));
        assert_eq!(std::fs::read(&aside).unwrap(), b"not toml [");
        assert!(file.exists());
    }
}
