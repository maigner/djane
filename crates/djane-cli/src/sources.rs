//! The two things milestone 0 plays: a test tone and a decoded track.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use djane_analysis::decode::DecodedTrack;
use djane_engine::hermite;

use crate::audio::Source;

/// One stretch of a test-tone sequence: the tone on some channels (or
/// silence, with no channels) for a number of frames.
pub struct ToneStep {
    pub channels: Vec<usize>,
    pub frames: u64,
}

/// A sine tone that plays a sequence of [`ToneStep`]s, with a short fade at
/// both ends of each step so nothing clicks.
pub struct Tone {
    steps: Vec<ToneStep>,
    step: usize,
    pos: u64,
    phase: f64,
    phase_inc: f64,
    amplitude: f32,
    fade_frames: u64,
    /// Index of the step now playing, for progress output.
    current_step: Arc<AtomicUsize>,
}

impl Tone {
    pub fn new(
        steps: Vec<ToneStep>,
        freq_hz: f64,
        amplitude: f32,
        sample_rate: u32,
        current_step: Arc<AtomicUsize>,
    ) -> Self {
        Tone {
            steps,
            step: 0,
            pos: 0,
            phase: 0.0,
            phase_inc: std::f64::consts::TAU * freq_hz / sample_rate as f64,
            amplitude,
            fade_frames: (sample_rate as u64 / 100).max(1), // 10 ms
            current_step,
        }
    }
}

impl Source for Tone {
    fn render(&mut self, frame: &mut [f32]) -> bool {
        while self.step < self.steps.len() && self.pos >= self.steps[self.step].frames {
            self.step += 1;
            self.pos = 0;
            self.phase = 0.0;
        }
        let Some(step) = self.steps.get(self.step) else {
            return false;
        };
        self.current_step.store(self.step, Ordering::Relaxed);

        let to_edge = self.pos.min(step.frames - 1 - self.pos);
        let fade = (to_edge as f32 / self.fade_frames as f32).min(1.0);
        let value = self.phase.sin() as f32 * self.amplitude * fade;
        for &ch in &step.channels {
            if let Some(slot) = frame.get_mut(ch) {
                *slot = value;
            }
        }

        self.phase = (self.phase + self.phase_inc) % std::f64::consts::TAU;
        self.pos += 1;
        true
    }
}

/// Plays a decoded track on one stereo pair, converting from the file's
/// sample rate to the device's.
pub struct TrackPlayer {
    track: Arc<DecodedTrack>,
    /// Playhead in file frames; fractional when the rates differ.
    pos: f64,
    start: f64,
    end: f64,
    /// File frames per output frame.
    step: f64,
    left: usize,
    gain: f32,
    fade_frames: f64,
    /// Whole file frames played so far, for progress output.
    position: Arc<AtomicU64>,
}

impl TrackPlayer {
    pub fn new(
        track: Arc<DecodedTrack>,
        device_rate: u32,
        left_channel: usize,
        start_s: f64,
        length_s: Option<f64>,
        gain: f32,
        position: Arc<AtomicU64>,
    ) -> Self {
        let rate = track.sample_rate as f64;
        let total = track.frames() as f64;
        let start = (start_s * rate).clamp(0.0, total);
        let end = match length_s {
            Some(len) => (start + len * rate).min(total),
            None => total,
        };
        TrackPlayer {
            pos: start,
            start,
            end,
            step: rate / device_rate as f64,
            left: left_channel,
            gain,
            fade_frames: rate * 0.005, // 5 ms
            position,
            track,
        }
    }

    fn sample(&self, frame: isize, channel: usize) -> f32 {
        if frame < 0 {
            return 0.0;
        }
        self.track.samples.get(frame as usize * 2 + channel).copied().unwrap_or(0.0)
    }
}

impl Source for TrackPlayer {
    fn render(&mut self, frame: &mut [f32]) -> bool {
        if self.pos >= self.end {
            return false;
        }
        let base = self.pos.floor();
        let t = (self.pos - base) as f32;
        let i = base as isize;

        let to_edge = (self.pos - self.start).min(self.end - self.pos);
        let gain = self.gain * (to_edge / self.fade_frames).min(1.0) as f32;

        for ch in 0..2 {
            let value = if t == 0.0 {
                // On a sample exactly: no interpolation, the file's own value.
                self.sample(i, ch)
            } else {
                hermite(
                    self.sample(i - 1, ch),
                    self.sample(i, ch),
                    self.sample(i + 1, ch),
                    self.sample(i + 2, ch),
                    t,
                )
            };
            if let Some(slot) = frame.get_mut(self.left + ch) {
                *slot = value * gain;
            }
        }

        self.pos += self.step;
        self.position.store(self.pos as u64, Ordering::Relaxed);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render_all(source: &mut impl Source, channels: usize) -> Vec<Vec<f32>> {
        let mut frames = Vec::new();
        loop {
            let mut frame = vec![0.0f32; channels];
            if !source.render(&mut frame) {
                return frames;
            }
            frames.push(frame);
        }
    }

    #[test]
    fn tone_walk_sounds_one_channel_per_step() {
        let steps = vec![
            ToneStep { channels: vec![0], frames: 1000 },
            ToneStep { channels: vec![], frames: 100 },
            ToneStep { channels: vec![3], frames: 1000 },
        ];
        let step = Arc::new(AtomicUsize::new(0));
        let mut tone = Tone::new(steps, 1000.0, 0.5, 48_000, step.clone());
        let frames = render_all(&mut tone, 4);
        assert_eq!(frames.len(), 2100);
        assert_eq!(step.load(Ordering::Relaxed), 2);

        let energy = |range: std::ops::Range<usize>, ch: usize| -> f32 {
            frames[range].iter().map(|f| f[ch] * f[ch]).sum()
        };
        assert!(energy(0..1000, 0) > 10.0);
        assert_eq!(energy(0..1000, 1) + energy(0..1000, 2) + energy(0..1000, 3), 0.0);
        assert_eq!((0..4).map(|ch| energy(1000..1100, ch)).sum::<f32>(), 0.0);
        assert!(energy(1100..2100, 3) > 10.0);
        assert_eq!(energy(1100..2100, 0), 0.0);
        // Steps start and end at silence.
        assert_eq!(frames[0][0], 0.0);
        assert!(frames[999][0].abs() < 0.01);
    }

    fn ramp_track(frames: usize, sample_rate: u32) -> Arc<DecodedTrack> {
        let samples = (0..frames).flat_map(|i| [i as f32, -(i as f32)]).collect();
        Arc::new(DecodedTrack { sample_rate, samples, skipped_packets: 0 })
    }

    #[test]
    fn same_rate_playback_is_sample_exact() {
        let track = ramp_track(48_000, 48_000);
        let pos = Arc::new(AtomicU64::new(0));
        let mut player = TrackPlayer::new(track.clone(), 48_000, 2, 0.0, None, 1.0, pos);
        let frames = render_all(&mut player, 4);
        assert_eq!(frames.len(), 48_000);
        // Away from the 5 ms fades, output equals the file bit for bit.
        for (i, frame) in frames.iter().enumerate().take(47_000).skip(1000) {
            assert_eq!(frame[..], [0.0, 0.0, i as f32, -(i as f32)]);
        }
    }

    #[test]
    fn rate_conversion_keeps_the_duration() {
        // One second at 44.1 kHz played on a 48 kHz device is 48 000 frames.
        let track = ramp_track(44_100, 44_100);
        let pos = Arc::new(AtomicU64::new(0));
        let mut player = TrackPlayer::new(track, 48_000, 0, 0.0, None, 1.0, pos);
        let frames = render_all(&mut player, 2);
        assert!((frames.len() as i64 - 48_000).abs() <= 1, "{}", frames.len());
        // The ramp stays a ramp: output frame n holds file position n * 44100/48000.
        let n = 24_000;
        let expected = n as f32 * 44_100.0 / 48_000.0;
        assert!((frames[n][0] - expected).abs() < 0.01, "{} vs {expected}", frames[n][0]);
    }

    #[test]
    fn start_and_length_select_a_section() {
        let track = ramp_track(48_000, 48_000);
        let pos = Arc::new(AtomicU64::new(0));
        let mut player = TrackPlayer::new(track, 48_000, 0, 0.5, Some(0.25), 1.0, pos);
        let frames = render_all(&mut player, 2);
        assert_eq!(frames.len(), 12_000);
        assert_eq!(frames[6000][0], 24_000.0 + 6000.0);
    }
}
