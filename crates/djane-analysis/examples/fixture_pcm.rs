//! Writes the audio of the test fixture `tests/fixtures/drums-125-a-minor.mp3`
//! to standard output as raw 32-bit float stereo at 44.1 kHz:
//!
//! ```text
//! cargo run -p djane-analysis --example fixture_pcm | \
//!   ffmpeg -f f32le -ar 44100 -ac 2 -i - -c:a libmp3lame -b:a 96k \
//!   crates/djane-analysis/tests/fixtures/drums-125-a-minor.mp3
//! ```
//!
//! The track: a drum pattern at 125 BPM whose first ONE comes after two
//! beats of pickup, over a chord progression in A minor.

use std::io::Write;

use djane_analysis::testsignal::{chord_progression, drum_pattern};

fn main() {
    let (bpm, seconds, rate) = (125.0, 24.0, 44_100);
    let first_one = 2.0 * 60.0 / bpm;
    let drums = drum_pattern(bpm, first_one, seconds, rate).samples();
    let chords = chord_progression(9, true, 0.0, seconds, rate).samples();

    let mut out = std::io::stdout().lock();
    for (d, c) in drums.iter().zip(&chords) {
        let sample = (d * 0.7 + c * 0.6).clamp(-1.0, 1.0);
        out.write_all(&sample.to_le_bytes()).expect("cannot write to standard output");
    }
}
