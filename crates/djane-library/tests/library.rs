//! The library against a small music folder of generated files
//! (`tests/fixtures/music`: sine tones with made-up tags).

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use djane_library::scan::{Index, ScanProgress, find_audio_files, scan};
use djane_library::settings::{Paths, Settings};
use djane_library::{Library, playlist};

fn music() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/music")
}

/// A fresh, empty folder for one test.
fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn relative(paths: &[PathBuf]) -> Vec<String> {
    paths
        .iter()
        .map(|p| p.strip_prefix(music()).unwrap().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn finds_audio_files_and_skips_hidden_ones() {
    let files = find_audio_files(&music());
    assert_eq!(
        relative(&files),
        [
            // Upper-case extension counts; notes.txt, the dot-folder and the
            // "._" file do not.
            "Sub Folder/track02.mp3",
            "Sub Folder/untagged file.MP3",
            "new-order-blue-monday.mp3",
        ]
    );
}

#[test]
fn a_missing_folder_is_simply_empty() {
    assert!(find_audio_files(Path::new("/no/such/folder")).is_empty());
}

#[test]
fn a_scan_of_a_folder_that_is_not_there_says_so() {
    // The disk is not plugged in: that is not a library without tracks,
    // and what was known about its tracks must not be thrown away for it.
    let gone = scan(Path::new("/no/such/folder"), &[], &ScanProgress::default());
    assert!(gone.is_err());
    // A folder with no music in it is fine, and empty.
    let empty = scratch("no-music");
    assert!(scan(&empty, &[], &ScanProgress::default()).unwrap().is_empty());
}

#[test]
fn scan_reads_tags_and_lengths() {
    let progress = ScanProgress::default();
    let tracks = scan(&music(), &[], &progress).unwrap();
    assert_eq!(progress.total.load(Ordering::Relaxed), 3);
    assert_eq!(progress.done.load(Ordering::Relaxed), 3);

    let lib = Library::new(music(), tracks);
    let names: Vec<String> = lib.tracks().iter().map(|t| t.display_name()).collect();
    assert_eq!(names, ["untagged file", "Beyoncé – Déjà Vu", "New Order – Blue Monday"]);

    let tagged = lib.by_path(&music().join("new-order-blue-monday.mp3")).unwrap();
    assert_eq!(tagged.album, "Substance");
    assert!((tagged.duration_s - 2.0).abs() < 0.1, "{}", tagged.duration_s);
    assert!(tagged.size > 0 && tagged.mtime_s > 0);

    let untagged = lib.by_path(&music().join("Sub Folder/untagged file.MP3")).unwrap();
    assert_eq!((untagged.title.as_str(), untagged.artist.as_str()), ("", ""));
    assert!((untagged.duration_s - 1.0).abs() < 0.1, "{}", untagged.duration_s);

    assert_eq!(lib.search("deja").len(), 1);
    assert_eq!(lib.search("sub folder").len(), 2);
}

#[test]
fn unchanged_files_come_from_the_index_and_changed_ones_are_read_again() {
    let progress = ScanProgress::default();
    let mut known = scan(&music(), &[], &progress).unwrap();

    // Mark the index entries, and make one of them look out of date.
    for track in &mut known {
        track.title = "FROM INDEX".into();
    }
    let stale = known.iter_mut().find(|t| t.path.ends_with("track02.mp3")).unwrap();
    stale.size += 1;

    let again = scan(&music(), &known, &progress).unwrap();
    let title = |name: &str| again.iter().find(|t| t.path.ends_with(name)).unwrap().title.clone();
    assert_eq!(title("new-order-blue-monday.mp3"), "FROM INDEX");
    assert_eq!(title("untagged file.MP3"), "FROM INDEX");
    assert_eq!(title("track02.mp3"), "Déjà Vu");
}

#[test]
fn the_index_survives_a_round_trip_and_tolerates_damage() {
    let dir = scratch("index");
    let file = dir.join("cache/library-index.json");
    let tracks = scan(&music(), &[], &ScanProgress::default()).unwrap();

    Index { root: music(), tracks: tracks.clone() }.save(&file).unwrap();
    let loaded = Index::load(&file);
    assert_eq!(loaded.root, music());
    assert_eq!(loaded.tracks, tracks);

    std::fs::write(&file, "{ not json").unwrap();
    assert!(Index::load(&file).tracks.is_empty());
    assert!(Index::load(&dir.join("missing.json")).tracks.is_empty());
}

#[test]
fn settings_round_trip() {
    let paths = Paths::all_in(&scratch("settings"));
    let file = paths.settings_file();

    // No file yet: defaults.
    assert_eq!(Settings::load(&file).unwrap(), Settings::default());

    assert!(Settings::default().key_lock, "decks start with key-lock on unless told otherwise");
    let settings = Settings {
        music_folder: Some("/Volumes/Music/Ünïcode".into()),
        key_lock: false,
        key_lock_quality: "light".into(),
        output_device: Some("M4".into()),
        routing: "decks".into(),
        buffer_frames: 128,
        headroom_db: -4.5,
        cue_mix: 0.25,
        crossfader_curve: "cut".into(),
        library_order: djane_library::Order::Newest,
        library_wide: true,
    };
    settings.save(&file).unwrap();
    assert_eq!(Settings::load(&file).unwrap(), settings);
    assert_eq!(settings.clone().within_limits(), settings, "nothing out of range in there");

    // Values a hand-edited file may hold are brought into range.
    let wild = Settings { buffer_frames: 300, headroom_db: 6.0, cue_mix: f32::NAN, ..Settings::default() };
    let tamed = wild.within_limits();
    assert_eq!((tamed.buffer_frames, tamed.headroom_db, tamed.cue_mix), (256, 0.0, 0.0));
    assert_eq!(Settings::default().output_device, None, "the system's default output unless told");

    // A settings file from a later version, with a key this one does not
    // know, still loads.
    std::fs::write(&file, "music_folder = \"/m\"\nfuture_option = 3\n").unwrap();
    let loaded = Settings::load(&file).unwrap();
    assert_eq!(loaded.music_folder, Some("/m".into()));
    assert!(loaded.key_lock, "a setting the file does not mention keeps its default");

    // A broken file is reported, not replaced by defaults.
    std::fs::write(&file, "music_folder = [unterminated").unwrap();
    assert!(Settings::load(&file).is_err());
}

#[test]
fn one_value_that_makes_no_sense_does_not_cost_the_others() {
    let file = Paths::all_in(&scratch("settings-values")).settings_file();
    std::fs::write(
        &file,
        "music_folder = \"/m\"\nbuffer_frames = -1\nkey_lock = 1\noutput_device = \"M4\"\nheadroom_db = -3\n",
    )
    .unwrap();
    let (settings, problems) = Settings::load_with_problems(&file).unwrap();
    assert_eq!(settings.music_folder, Some("/m".into()));
    assert_eq!(settings.output_device.as_deref(), Some("M4"));
    assert_eq!(settings.headroom_db, -3.0, "a whole number will do for a fraction");
    assert_eq!((settings.buffer_frames, settings.key_lock), (256, true), "the defaults");
    assert_eq!(problems, ["key_lock = 1", "buffer_frames = -1"]);

    // The home folder, as one writes it by hand.
    let home = Settings { music_folder: Some("~/Music".into()), ..Settings::default() }.within_limits();
    let folder = home.music_folder.unwrap();
    assert!(folder.is_absolute() && folder.ends_with("Music"), "{}", folder.display());
}

#[test]
fn playlist_files_round_trip() {
    let paths = Paths::all_in(&scratch("playlists"));
    let file = paths.playlist("A");
    assert!(file.ends_with("playlist-a.m3u8"));

    let entries = vec![music().join("new-order-blue-monday.mp3"), PathBuf::from("/gone/ü.mp3")];
    playlist::write(&file, &entries, |p| {
        p.ends_with("new-order-blue-monday.mp3")
            .then(|| playlist::EntryInfo { duration_s: 2.0, name: "New Order – Blue Monday".into() })
    })
    .unwrap();

    assert_eq!(playlist::read(&file).unwrap(), entries);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.starts_with("#EXTM3U\n#EXTINF:2,New Order – Blue Monday\n"));
    assert!(playlist::read(&paths.playlist("b")).is_err(), "a missing playlist is an error");
}
