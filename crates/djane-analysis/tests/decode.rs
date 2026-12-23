//! Decoding checks against generated fixtures (one second of a 1 kHz sine,
//! made with `ffmpeg -f lavfi -i sine=frequency=1000:...`).

use std::path::PathBuf;

use djane_analysis::decode::{DecodedTrack, decode_file};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

/// Frequency of the left channel, from upward zero crossings.
fn left_frequency(track: &DecodedTrack) -> f64 {
    let left: Vec<f32> = track.samples.chunks_exact(2).map(|f| f[0]).collect();
    let crossings = left.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
    crossings as f64 / track.duration_s()
}

#[test]
fn stereo_44100_decodes_to_exactly_one_second() {
    let track = decode_file(&fixture("sine-1k-stereo-44100.mp3")).unwrap();
    assert_eq!(track.sample_rate, 44_100);
    // Exact length proves encoder delay and padding were trimmed.
    assert_eq!(track.frames(), 44_100);
    assert_eq!(track.skipped_packets, 0);
    assert!((left_frequency(&track) - 1000.0).abs() < 2.0, "{}", left_frequency(&track));
}

#[test]
fn mono_is_duplicated_to_both_channels() {
    let track = decode_file(&fixture("sine-1k-mono-48000.mp3")).unwrap();
    assert_eq!(track.sample_rate, 48_000);
    assert_eq!(track.frames(), 48_000);
    assert!(track.samples.chunks_exact(2).all(|f| f[0] == f[1]));
    assert!((left_frequency(&track) - 1000.0).abs() < 2.0, "{}", left_frequency(&track));
}

fn peak_db(track: &DecodedTrack) -> f32 {
    let peak = track.samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    20.0 * peak.log10()
}

#[test]
fn signal_level_matches_reference_decoder() {
    // Reference peaks measured with `ffmpeg -af volumedetect` on the fixtures.
    // (The stereo file is 3 dB lower because ffmpeg's mono-to-stereo upmix
    // attenuates.)
    let stereo = decode_file(&fixture("sine-1k-stereo-44100.mp3")).unwrap();
    assert!((peak_db(&stereo) - -21.3).abs() < 0.3, "{}", peak_db(&stereo));
    let mono = decode_file(&fixture("sine-1k-mono-48000.mp3")).unwrap();
    assert!((peak_db(&mono) - -18.4).abs() < 0.3, "{}", peak_db(&mono));
}

#[test]
fn missing_file_is_an_error() {
    assert!(decode_file(&fixture("does-not-exist.mp3")).is_err());
}
