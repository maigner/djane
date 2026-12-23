//! Rhythm analysis against generated audio with known tempo and beats.

use djane_analysis::beats::{Rhythm, analyse_rhythm};
use djane_analysis::testsignal::{Signal, click_track, drum_pattern};

fn analyse(signal: &Signal) -> Rhythm {
    analyse_rhythm(&signal.samples(), signal.sample_rate).expect("no rhythm found")
}

/// Distance in seconds from `time_s` to the nearest beat of the grid.
fn distance_to_grid(rhythm: &Rhythm, time_s: f64) -> f64 {
    let beat = rhythm.tempo.nearest_beat(time_s).unwrap();
    rhythm.tempo.beat_time(beat).unwrap() - time_s
}

fn assert_bpm(rhythm: &Rhythm, expected: f64) {
    let bpm = rhythm.tempo.bpm();
    assert!((bpm - expected).abs() < 0.05, "{bpm:.3} BPM, expected {expected}");
}

/// The grid must pass within `tolerance_s` of each of the given true beats.
fn assert_on_grid(rhythm: &Rhythm, true_beats: &[f64], tolerance_s: f64) {
    for &t in true_beats {
        let off = distance_to_grid(rhythm, t);
        assert!(off.abs() < tolerance_s, "grid is {:+.1} ms from the beat at {t} s", off * 1000.0);
    }
}

#[test]
fn click_tracks_are_measured_exactly() {
    for (bpm, rate) in [(120.0, 44_100), (128.0, 48_000), (93.7, 44_100), (100.0, 96_000)] {
        let first = 0.31;
        let rhythm = analyse(&click_track(bpm, first, 45.0, rate));
        assert_eq!(rhythm.tempo.segments.len(), 1, "{bpm} BPM at {rate} Hz");
        assert_bpm(&rhythm, bpm);
        let period = 60.0 / bpm;
        assert_on_grid(&rhythm, &[first + 4.0 * period, first + 40.0 * period], 0.004);
        assert!(rhythm.confidence > 0.9, "confidence {}", rhythm.confidence);
    }
}

#[test]
fn the_grid_lands_on_the_kicks_not_the_off_beat_hats() {
    let (bpm, first_one) = (126.0, 60.0 / 126.0 * 4.0);
    let rhythm = analyse(&drum_pattern(bpm, first_one, 60.0, 44_100));
    assert_bpm(&rhythm, bpm);
    let period = 60.0 / bpm;
    assert_on_grid(&rhythm, &[first_one, first_one + 50.0 * period, first_one + 100.0 * period], 0.006);
}

#[test]
fn a_tempo_outside_the_range_comes_out_at_half() {
    let rhythm = analyse(&click_track(174.0, 0.2, 45.0, 44_100));
    // 174 BPM is inside the range, but 87 is nearer the preferred tempo.
    assert_bpm(&rhythm, 87.0);
    let rhythm = analyse(&click_track(230.0, 0.2, 45.0, 44_100));
    assert_bpm(&rhythm, 115.0);
}

#[test]
fn the_one_is_found_when_the_track_starts_with_a_pickup() {
    // Two beats of pickup, then bars with a bass note on each ONE.
    let bpm = 124.0;
    let period = 60.0 / bpm;
    let first_one = 2.0 * period;
    let rhythm = analyse(&drum_pattern(bpm, first_one, 60.0, 44_100));

    let one = rhythm.tempo.nearest_beat(first_one + 8.0 * period).unwrap();
    assert_eq!(rhythm.bars.beat_in_bar(&rhythm.tempo, one), 0);
    let two = rhythm.tempo.nearest_beat(first_one + 9.0 * period).unwrap();
    assert_eq!(rhythm.bars.beat_in_bar(&rhythm.tempo, two), 1);
    assert!(rhythm.one_confidence > 0.1, "{}", rhythm.one_confidence);
}

#[test]
fn a_tempo_change_gives_two_segments() {
    // 30 seconds at 120 BPM, then on at 132 BPM without a gap.
    let mut signal = Signal::silence(60.0, 44_100);
    let mut t = 0.25;
    let mut true_change = 0.0;
    while t < 60.0 {
        signal.click(t, 0.8);
        let bpm = if t < 30.0 { 120.0 } else { 132.0 };
        if bpm == 132.0 && true_change == 0.0 {
            true_change = t;
        }
        t += 60.0 / bpm;
    }
    let rhythm = analyse(&signal);

    let segments = &rhythm.tempo.segments;
    assert_eq!(segments.len(), 2, "{segments:?}");
    assert!((segments[0].bpm - 120.0).abs() < 0.1, "{}", segments[0].bpm);
    assert!((segments[1].bpm - 132.0).abs() < 0.1, "{}", segments[1].bpm);
    assert!((segments[1].start_s - true_change).abs() < 1.5, "{} vs {true_change}", segments[1].start_s);
    // The grid is on the clicks well inside both parts.
    assert_on_grid(&rhythm, &[10.25, 20.25], 0.006);
    assert_on_grid(&rhythm, &[true_change + 20.0 * 60.0 / 132.0], 0.006);
}

#[test]
fn a_silent_intro_does_not_disturb_the_grid() {
    let bpm = 110.0;
    let period = 60.0 / bpm;
    let mut signal = Signal::silence(70.0, 44_100);
    let first = 8.123;
    let mut beat = 0;
    while first + beat as f64 * period < 62.0 {
        signal.kick(first + beat as f64 * period, 0.7);
        signal.hat(first + (beat as f64 + 0.5) * period, 0.2);
        beat += 1;
    }
    let rhythm = analyse(&signal);
    assert_eq!(rhythm.tempo.segments.len(), 1, "{:?}", rhythm.tempo.segments);
    assert_bpm(&rhythm, bpm);
    assert_on_grid(&rhythm, &[first, first + 60.0 * period], 0.006);
    // The grid runs through the silence too, from the start of the track.
    assert!(rhythm.tempo.segments[0].start_s < period);
}

#[test]
fn quiet_hiss_under_the_beat_is_tolerated() {
    let mut signal = drum_pattern(122.0, 0.4, 50.0, 44_100);
    signal.hiss(0.02);
    let rhythm = analyse(&signal);
    assert_bpm(&rhythm, 122.0);
    assert_on_grid(&rhythm, &[0.4 + 40.0 * 60.0 / 122.0], 0.006);
}

#[test]
fn no_rhythm_no_result() {
    assert!(analyse_rhythm(&Signal::silence(30.0, 44_100).samples(), 44_100).is_none());
    assert!(analyse_rhythm(&click_track(120.0, 0.1, 2.0, 44_100).samples(), 44_100).is_none());
    assert!(analyse_rhythm(&[], 44_100).is_none());
}

#[test]
fn the_grid_covers_the_whole_track() {
    let rhythm = analyse(&click_track(120.0, 0.25, 40.0, 44_100));
    let beats: Vec<f64> = rhythm.tempo.beat_times().collect();
    assert!(beats[0] >= 0.0 && beats[0] < 0.5, "{}", beats[0]);
    assert!(*beats.last().unwrap() > 39.5 && *beats.last().unwrap() < 40.0);
    assert_eq!(beats.len(), 80);
}
