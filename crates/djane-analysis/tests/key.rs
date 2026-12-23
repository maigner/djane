//! Key detection against generated chord progressions in known keys.

use djane_analysis::key::{Key, chroma, detect_key};
use djane_analysis::testsignal::{Signal, chord_progression, drum_pattern};

fn detected(signal: &Signal) -> Key {
    detect_key(&signal.samples(), signal.sample_rate).expect("no key found").key().unwrap()
}

#[test]
fn every_major_and_minor_key_is_identified() {
    for tonic in 0..12 {
        for minor in [false, true] {
            let signal = chord_progression(tonic, minor, 0.0, 24.0, 44_100);
            let expected = Key { tonic: tonic as u8, minor };
            assert_eq!(detected(&signal), expected, "{}", expected.name());
        }
    }
}

#[test]
fn a_track_tuned_away_from_440_is_still_identified() {
    for cents in [35.0, -40.0] {
        // F minor and G major, a third of a semitone sharp and flat.
        let signal = chord_progression(5, true, cents, 24.0, 44_100);
        assert_eq!(detected(&signal), Key { tonic: 5, minor: true }, "{cents} cents");
        let found = chroma(&signal.samples(), 44_100).tuning_cents;
        assert!((found - cents).abs() < 6.0, "tuning {found:.1}, expected {cents}");

        let signal = chord_progression(7, false, cents, 24.0, 48_000);
        assert_eq!(detected(&signal), Key { tonic: 7, minor: false }, "{cents} cents");
    }
}

#[test]
fn drums_over_the_chords_do_not_change_the_key() {
    // D minor chords with a drum pattern on top (whose bass note is an A).
    let signal = chord_progression(2, true, 0.0, 32.0, 44_100);
    let drums = drum_pattern(120.0, 0.0, 32.0, 44_100).samples();
    let mut mixed = signal.samples();
    for (m, d) in mixed.iter_mut().zip(&drums) {
        *m = (*m + d * 0.6).clamp(-1.0, 1.0);
    }
    let found = detect_key(&mixed, 44_100).unwrap();
    assert_eq!(found.key(), Some(Key { tonic: 2, minor: true }));
    assert_eq!((found.name.as_str(), found.camelot.as_str()), ("D minor", "7A"));
    assert!(!found.edited_by_user);
}

#[test]
fn silence_has_no_key() {
    assert!(detect_key(&Signal::silence(10.0, 44_100).samples(), 44_100).is_none());
    assert!(detect_key(&[], 44_100).is_none());
}
