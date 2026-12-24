//! Analysis of a real MP3 file end to end, and the life of its sidecar.
//!
//! The fixture `drums-125-a-minor.mp3` is generated audio (see
//! `examples/fixture_pcm.rs`): drums at 125 BPM, the first ONE two beats in,
//! over chords in A minor.

use std::path::{Path, PathBuf};

use djane_analysis::analyse::{KEY_ALGORITHM, RHYTHM_ALGORITHM, analyse_file};
use djane_analysis::grid::{BarGrid, TempoMap};
use djane_analysis::key::{Key, KeyInfo};
use djane_analysis::sidecar::{Sidecar, Source, Store, TempoInfo};

/// A fresh folder holding a copy of the fixture.
fn workspace(name: &str) -> (PathBuf, PathBuf) {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let track = dir.join("Drums in A minor.mp3");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/drums-125-a-minor.mp3");
    std::fs::copy(fixture, &track).unwrap();
    (dir, track)
}

fn store() -> Store {
    Store::default()
}

fn on_disk(track: &Path) -> Sidecar {
    serde_json::from_str(&std::fs::read_to_string(Store::beside(track)).unwrap()).unwrap()
}

#[test]
fn the_sidecar_sits_hidden_next_to_the_track() {
    assert_eq!(
        Store::beside(Path::new("/music/House/Song.mp3")),
        Path::new("/music/House/.Song.mp3.djane.json")
    );
}

#[test]
fn an_mp3_is_analysed_and_the_result_written() {
    let (_dir, track) = workspace("analyse");
    let sidecar = analyse_file(&store(), &track, false).unwrap();

    let tempo = sidecar.tempo.as_ref().expect("no tempo");
    assert!((tempo.bpm - 125.0).abs() < 0.05, "{}", tempo.bpm);
    assert_eq!(tempo.map.segments.len(), 1);

    // The grid is on the kicks, and the ONE is the third beat of the file.
    let period = 60.0 / 125.0;
    let grid = sidecar.grid.as_ref().expect("no grid");
    let beat = tempo.map.nearest_beat(2.0 * period).unwrap();
    assert!((tempo.map.beat_time(beat).unwrap() - 2.0 * period).abs() < 0.008);
    assert_eq!(grid.beat_in_bar(&tempo.map, beat), 0);
    assert!(!grid.edited_by_user);

    let key = sidecar.key.as_ref().expect("no key");
    assert_eq!((key.name.as_str(), key.camelot.as_str()), ("A minor", "8A"));

    assert_eq!(sidecar.analysis.rhythm.as_deref(), Some(RHYTHM_ALGORITHM));
    assert_eq!(sidecar.analysis.key.as_deref(), Some(KEY_ALGORITHM));
    assert!(sidecar.analysis.confidence > 0.9);
    assert!((sidecar.source.duration_s - 24.0).abs() < 0.01);
    assert!(sidecar.gain_db.is_some());
    assert!(sidecar.is_complete());

    // What is on disk is what was returned, and it reads like the plan says.
    assert_eq!(on_disk(&track), sidecar);
    let text = std::fs::read_to_string(Store::beside(&track)).unwrap();
    for part in ["\"version\": 1", "\"segments\"", "\"beats_per_bar\": 4", "\"camelot\": \"8A\""] {
        assert!(text.contains(part), "{part} missing from:\n{text}");
    }
}

#[test]
fn a_complete_sidecar_is_used_as_it_is() {
    let (_dir, track) = workspace("reuse");
    let mut sidecar = analyse_file(&store(), &track, false).unwrap();

    // Mark the file on disk; if the next call analysed again, the mark
    // would be gone.
    sidecar.gain_db = Some(-1.25);
    store().write(&track, &sidecar).unwrap();
    assert_eq!(analyse_file(&store(), &track, false).unwrap().gain_db, Some(-1.25));

    // Asking for a fresh analysis replaces it.
    let fresh = analyse_file(&store(), &track, true).unwrap();
    assert_ne!(fresh.gain_db, Some(-1.25));
    assert!((fresh.tempo.unwrap().bpm - 125.0).abs() < 0.05);
}

#[test]
fn the_users_corrections_survive_fresh_analysis_and_a_changed_file() {
    let (_dir, track) = workspace("edits");
    let mut sidecar = analyse_file(&store(), &track, false).unwrap();

    // The user sets their own grid and key.
    let own_map = TempoMap::steady(62.5, 0.1, 24.0);
    sidecar.tempo = Some(TempoInfo { bpm: 62.5, map: own_map.clone() });
    sidecar.grid = Some(BarGrid { beats_per_bar: 3, one_s: 1.06, edited_by_user: true });
    sidecar.key = Some(KeyInfo::new(Key { tonic: 0, minor: false }, 1.0, true));
    store().write(&track, &sidecar).unwrap();

    let fresh = analyse_file(&store(), &track, true).unwrap();
    assert_eq!(fresh.tempo.as_ref().unwrap().map, own_map);
    assert_eq!(fresh.grid.as_ref().unwrap().beats_per_bar, 3);
    assert_eq!(fresh.key.as_ref().unwrap().camelot, "8B");

    // The file is retagged: its size changes. The corrections stay; had
    // they not been corrections, they would be measured again.
    let mut bytes = std::fs::read(&track).unwrap();
    bytes.extend_from_slice(&[0u8; 128]);
    std::fs::write(&track, bytes).unwrap();
    let after = analyse_file(&store(), &track, false).unwrap();
    assert_eq!(after.tempo.as_ref().unwrap().map, own_map);
    assert_eq!(after.key.as_ref().unwrap().camelot, "8B");
    assert_eq!(after.source.size, std::fs::metadata(&track).unwrap().len());
}

#[test]
fn a_changed_file_without_corrections_is_analysed_again() {
    let (_dir, track) = workspace("changed");
    let mut sidecar = analyse_file(&store(), &track, false).unwrap();
    sidecar.tempo.as_mut().unwrap().bpm = 99.0;
    store().write(&track, &sidecar).unwrap();

    let mut bytes = std::fs::read(&track).unwrap();
    bytes.extend_from_slice(&[0u8; 128]);
    std::fs::write(&track, bytes).unwrap();

    let again = analyse_file(&store(), &track, false).unwrap();
    assert!((again.tempo.unwrap().bpm - 125.0).abs() < 0.05);
}

#[test]
fn a_damaged_sidecar_is_replaced() {
    let (_dir, track) = workspace("damaged");
    std::fs::write(Store::beside(&track), "{ this is not json").unwrap();
    assert!(store().read(&track).is_none());
    let sidecar = analyse_file(&store(), &track, false).unwrap();
    assert!(sidecar.is_complete());
    assert_eq!(on_disk(&track), sidecar);
}

#[cfg(unix)]
#[test]
fn a_read_only_music_folder_uses_the_fallback_folder() {
    use std::os::unix::fs::PermissionsExt;

    let (dir, track) = workspace("readonly");
    let fallback = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("readonly-fallback");
    let _ = std::fs::remove_dir_all(&fallback);
    let with_fallback = Store { fallback_dir: Some(fallback.clone()) };

    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    // The system administrator's account may write anywhere, read-only or
    // not; tests run under it (in a container, say) cannot try this.
    if std::fs::write(dir.join("probe"), b"").is_ok() {
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        eprintln!("skipped: this account can write to read-only folders");
        return;
    }
    let result = analyse_file(&with_fallback, &track, false);
    let without = analyse_file(&store(), &track, false);
    let reread = with_fallback.read(&track);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();

    let sidecar = result.unwrap();
    assert!(!Store::beside(&track).exists());
    assert_eq!(std::fs::read_dir(&fallback).unwrap().count(), 1);
    assert_eq!(reread, Some(sidecar));
    assert!(without.is_err(), "with nowhere to write, the failure is reported");
}

#[cfg(unix)]
#[test]
fn of_two_sidecars_the_one_written_last_counts() {
    use std::os::unix::fs::PermissionsExt;

    let (dir, track) = workspace("two-sidecars");
    let fallback = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("two-sidecars-fallback");
    let _ = std::fs::remove_dir_all(&fallback);
    let store = Store { fallback_dir: Some(fallback.clone()) };
    let count = |dir: &Path| std::fs::read_dir(dir).map_or(0, |d| d.count());

    // Analysed while the folder could be written to …
    let mut sidecar = analyse_file(&store, &track, false).unwrap();
    assert!(Store::beside(&track).exists());
    // … and corrected by hand once it no longer can.
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    if std::fs::write(dir.join("probe"), b"").is_ok() {
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        eprintln!("skipped: this account can write to read-only folders");
        return;
    }
    sidecar.set_key(Key { tonic: 2, minor: false });
    let written = store.write(&track, &sidecar);
    let reread = store.read(&track);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(written.unwrap().starts_with(&fallback));
    assert_eq!(reread.as_ref(), Some(&sidecar), "the correction is what is read back");

    // Written next to the track again, it is the only one.
    sidecar.set_key(Key { tonic: 4, minor: true });
    assert_eq!(store.write(&track, &sidecar).unwrap(), Store::beside(&track));
    assert_eq!(count(&fallback), 0);
    assert_eq!(store.read(&track), Some(sidecar));
    assert_eq!(count(&dir), 2, "the track and its sidecar, no temporary files");
}

#[test]
fn a_sidecar_from_a_later_version_is_left_as_it_is() {
    let (_dir, track) = workspace("later-version");
    let later = r#"{ "version": 2, "source": { "size": 1, "mtime_s": 1, "duration_s": 8.0 },
        "grid": { "bars": "in some new form", "edited_by_user": true } }"#;
    std::fs::write(Store::beside(&track), later).unwrap();

    assert!(store().read(&track).is_none(), "this version cannot use it");
    let error = analyse_file(&store(), &track, false).unwrap_err();
    assert!(format!("{error:#}").contains("later version"), "{error:#}");
    assert_eq!(std::fs::read_to_string(Store::beside(&track)).unwrap(), later);

    // The track is analysed and usable all the same.
    let analysis = djane_analysis::analyse::analyse(&store(), &track, false).unwrap();
    assert!(analysis.sidecar.is_complete());
    assert!(analysis.not_kept.is_some());
}

#[test]
fn sections_this_version_does_not_know_are_kept() {
    let (_dir, track) = workspace("unknown-sections");
    analyse_file(&store(), &track, false).unwrap();
    let file = Store::beside(&track);
    let mut json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    json["cue_points"] = serde_json::json!([{ "at_s": 12.5, "name": "drop" }]);
    std::fs::write(&file, serde_json::to_string(&json).unwrap()).unwrap();

    let mut sidecar = store().read(&track).unwrap();
    assert!(sidecar.is_complete());
    sidecar.set_key(Key { tonic: 9, minor: true });
    store().write(&track, &sidecar).unwrap();

    let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(json["cue_points"][0]["name"], "drop");
    assert_eq!(json["key"]["edited_by_user"], true);
}

#[test]
fn a_track_without_a_beat_is_not_analysed_over_and_over() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("no-beat");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let track = dir.join("sine.mp3");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sine-1k-stereo-44100.mp3");
    std::fs::copy(fixture, &track).unwrap();

    let sidecar = analyse_file(&store(), &track, false).unwrap();
    assert!(sidecar.tempo.is_none() && sidecar.grid.is_none());
    assert_eq!(sidecar.analysis.rhythm.as_deref(), Some(RHYTHM_ALGORITHM));
    assert!(sidecar.is_complete());
}

/// A sidecar for a 60-second track with a steady 120 BPM grid: beats at
/// 0.25, 0.75, …; the ONE at 0.25.
fn sixty_seconds_at_120() -> Sidecar {
    let mut sidecar = Sidecar::new(Source { size: 1, mtime_s: 1, duration_s: 60.0 });
    let map = TempoMap::steady(120.0, 0.25, 60.0);
    sidecar.tempo = Some(TempoInfo { bpm: 120.0, map });
    sidecar.grid = Some(BarGrid { beats_per_bar: 4, one_s: 0.25, edited_by_user: false });
    sidecar.analysis.rhythm = Some(RHYTHM_ALGORITHM.into());
    sidecar
}

fn beats(sidecar: &Sidecar, count: usize) -> Vec<f64> {
    sidecar.tempo.as_ref().unwrap().map.beat_times().take(count).map(|t| (t * 1000.0).round() / 1000.0).collect()
}

fn bar_positions(sidecar: &Sidecar, count: usize) -> Vec<u32> {
    let (tempo, grid) = (sidecar.tempo.as_ref().unwrap(), sidecar.grid.as_ref().unwrap());
    (0..count).map(|b| grid.beat_in_bar(&tempo.map, b)).collect()
}

#[test]
fn setting_the_one_snaps_to_the_nearest_beat() {
    let mut s = sixty_seconds_at_120();
    assert_eq!(bar_positions(&s, 6), [0, 1, 2, 3, 0, 1]);
    assert!(s.set_one(1.3)); // nearest beat: 1.25, the third
    assert_eq!(s.grid.as_ref().unwrap().one_s, 1.25);
    assert_eq!(bar_positions(&s, 6), [2, 3, 0, 1, 2, 3]);
    assert!(s.grid_is_edited());
    assert!(!s.needs_rhythm());
}

#[test]
fn shifting_the_grid_moves_beats_and_one_together() {
    let mut s = sixty_seconds_at_120();
    assert!(s.shift_grid(0.01));
    assert_eq!(beats(&s, 3), [0.26, 0.76, 1.26]);
    assert_eq!(bar_positions(&s, 5), [0, 1, 2, 3, 0]);

    // Shifted back past the start of the track, the grid still begins at
    // the first beat that is inside the track.
    assert!(s.shift_grid(-0.3));
    assert_eq!(beats(&s, 3), [0.46, 0.96, 1.46]);
    assert_eq!(s.tempo.as_ref().unwrap().map.beat_count(), 120);
    // The beat that was the ONE is now before the start (at −0.04 s) and
    // no longer part of the grid. The bars stay where they are in the
    // music all the same: the next ONE is four beats on, at 1.96 s.
    assert!((s.grid.as_ref().unwrap().one_s - 1.96).abs() < 1e-9);
    assert_eq!(bar_positions(&s, 5), [1, 2, 3, 0, 1]);

    let mut s = sixty_seconds_at_120();
    assert!(s.shift_grid_half_a_beat());
    assert_eq!(beats(&s, 3), [0.0, 0.5, 1.0]);
}

#[test]
fn a_grid_moved_a_touch_earlier_keeps_its_bars() {
    // A track that starts on its first kick, the ONE, 3 ms in.
    let mut s = Sidecar::new(Source { size: 1, mtime_s: 1, duration_s: 60.0 });
    assert!(s.set_steady_tempo(120.0, 0.003));
    assert_eq!(bar_positions(&s, 5), [0, 1, 2, 3, 0]);
    // One step of 5 ms to the left puts that beat before the start.
    assert!(s.shift_grid(-0.005));
    assert_eq!(beats(&s, 4), [0.498, 0.998, 1.498, 1.998]);
    assert_eq!(bar_positions(&s, 5), [1, 2, 3, 0, 1]);
    // And back: the first beat is the ONE again.
    assert!(s.shift_grid(0.005));
    assert_eq!(beats(&s, 2), [0.003, 0.503]);
    assert_eq!(bar_positions(&s, 5), [0, 1, 2, 3, 0]);
}

#[test]
fn the_tempo_is_not_doubled_or_halved_out_of_all_reason() {
    let mut s = sixty_seconds_at_120();
    assert!(s.double_tempo());
    assert!(!s.double_tempo(), "480 BPM");
    assert_eq!(s.tempo.as_ref().unwrap().bpm, 240.0);
    let mut s = sixty_seconds_at_120();
    assert!(s.halve_tempo() && s.halve_tempo());
    assert!(!s.halve_tempo(), "15 BPM");
    assert_eq!(s.tempo.as_ref().unwrap().bpm, 30.0);
}

#[test]
fn doubling_and_halving_the_tempo() {
    let mut s = sixty_seconds_at_120();
    assert!(s.double_tempo());
    assert_eq!(s.tempo.as_ref().unwrap().bpm, 240.0);
    assert_eq!(beats(&s, 3), [0.25, 0.5, 0.75]);
    assert_eq!(s.grid.as_ref().unwrap().one_s, 0.25);

    let mut s = sixty_seconds_at_120();
    assert!(s.halve_tempo());
    assert_eq!(s.tempo.as_ref().unwrap().bpm, 60.0);
    assert_eq!(beats(&s, 3), [0.25, 1.25, 2.25]);

    // With the ONE on a beat that halving would drop, the other beats go.
    let mut s = sixty_seconds_at_120();
    s.set_one(0.75);
    assert!(s.halve_tempo());
    assert_eq!(beats(&s, 3), [0.75, 1.75, 2.75]);
    assert_eq!(s.grid.as_ref().unwrap().one_s, 0.75);
    assert_eq!(bar_positions(&s, 5), [0, 1, 2, 3, 0]);
}

#[test]
fn a_tapped_tempo_replaces_the_grid() {
    let mut s = sixty_seconds_at_120();
    s.set_beats_per_bar(3);
    assert!(s.set_steady_tempo(100.0, 12.3));
    let tempo = s.tempo.as_ref().unwrap();
    assert_eq!((tempo.bpm, tempo.map.segments.len()), (100.0, 1));
    // One of the beats is at 12.3 s, and it is the ONE; three to the bar stays.
    let beat = tempo.map.nearest_beat(12.3).unwrap();
    assert!((tempo.map.beat_time(beat).unwrap() - 12.3).abs() < 1e-9);
    assert_eq!(s.grid.as_ref().unwrap().beat_in_bar(&tempo.map, beat), 0);
    assert_eq!(s.grid.as_ref().unwrap().beats_per_bar, 3);
    assert!(!s.set_steady_tempo(5.0, 0.0), "an absurd tempo is refused");

    // It also gives a grid to a track that had none.
    let mut bare = Sidecar::new(Source { size: 1, mtime_s: 1, duration_s: 30.0 });
    assert!(!bare.set_one(1.0) && !bare.shift_grid(0.1) && !bare.double_tempo());
    assert!(bare.set_steady_tempo(90.0, 0.5));
    assert!(bare.grid_is_edited());
}

#[test]
fn a_key_set_by_hand_is_kept() {
    let mut s = sixty_seconds_at_120();
    assert!(s.needs_key());
    s.set_key(Key { tonic: 9, minor: true });
    assert!(s.key_is_edited() && !s.needs_key());
    assert_eq!(s.key.as_ref().unwrap().camelot, "8A");
}

/// Numbers come back from the file exactly as they went in, whatever
/// their digits: these are ones that a quicker way of reading gets wrong
/// in the last place.
#[test]
fn numbers_survive_the_file_to_the_last_digit() {
    let (_dir, track) = workspace("digits");
    let mut sidecar = analyse_file(&store(), &track, false).unwrap();
    let awkward = [
        (124.99782213083289, 0.9655748944297444),
        (133.48000000000002, 0.1 + 0.2),
        (60.0 / 0.47, 1.0 / 3.0),
    ];
    for (bpm, one_s) in awkward {
        assert!(sidecar.set_steady_tempo(bpm, one_s));
        store().write(&track, &sidecar).unwrap();
        assert_eq!(store().read(&track), Some(sidecar.clone()), "{bpm} {one_s}");
    }
}
