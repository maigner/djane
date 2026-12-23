//! Generated audio with known tempo, beat positions and key, for tests. No
//! recorded music is needed, or kept in the repository.

use std::f64::consts::TAU;

/// A stereo signal under construction.
pub struct Signal {
    pub sample_rate: u32,
    /// Mono while it is built; both channels get the same.
    mono: Vec<f32>,
    noise_state: u32,
}

impl Signal {
    pub fn silence(seconds: f64, sample_rate: u32) -> Signal {
        let frames = (seconds * sample_rate as f64).round() as usize;
        Signal { sample_rate, mono: vec![0.0; frames], noise_state: 0x2545_F491 }
    }

    pub fn duration_s(&self) -> f64 {
        self.mono.len() as f64 / self.sample_rate as f64
    }

    /// Interleaved stereo samples.
    pub fn samples(&self) -> Vec<f32> {
        self.mono.iter().flat_map(|&v| [v, v]).collect()
    }

    /// Repeatable pseudo-random noise in −1..1.
    fn noise(&mut self) -> f32 {
        self.noise_state ^= self.noise_state << 13;
        self.noise_state ^= self.noise_state >> 17;
        self.noise_state ^= self.noise_state << 5;
        (self.noise_state as f32 / u32::MAX as f32) * 2.0 - 1.0
    }

    /// Add `value(t)` for `t` seconds from 0 up to `length_s`, starting at
    /// `start_s`. Parts outside the signal are dropped.
    fn add(&mut self, start_s: f64, length_s: f64, mut value: impl FnMut(&mut Self, f64) -> f32) {
        let rate = self.sample_rate as f64;
        let first = (start_s * rate).ceil().max(0.0) as usize;
        let last = (((start_s + length_s) * rate) as usize).min(self.mono.len());
        for frame in first..last {
            let t = frame as f64 / rate - start_s;
            let v = value(self, t);
            self.mono[frame] += v;
        }
    }

    /// A short, sharp tick.
    pub fn click(&mut self, time_s: f64, amplitude: f32) -> &mut Self {
        self.add(time_s, 0.012, |_, t| {
            ((TAU * 1800.0 * t).sin() * (-t / 0.002).exp()) as f32 * amplitude
        });
        self
    }

    /// A bass drum: a sine falling from about 130 Hz to 50 Hz.
    pub fn kick(&mut self, time_s: f64, amplitude: f32) -> &mut Self {
        self.add(time_s, 0.25, |_, t| {
            let phase = TAU * (50.0 * t + 80.0 * 0.03 * (1.0 - (-t / 0.03).exp()));
            let attack = (t / 0.001).min(1.0);
            (phase.sin() * (-t / 0.07).exp() * attack) as f32 * amplitude
        });
        self
    }

    /// A snare: a burst of noise over a short 190 Hz tone.
    pub fn snare(&mut self, time_s: f64, amplitude: f32) -> &mut Self {
        self.add(time_s, 0.15, |s, t| {
            let decay = (-t / 0.04).exp() as f32;
            (s.noise() * 0.7 + (TAU * 190.0 * t).sin() as f32 * 0.5) * decay * amplitude
        });
        self
    }

    /// A closed hi-hat: a very short burst of bright noise.
    pub fn hat(&mut self, time_s: f64, amplitude: f32) -> &mut Self {
        let mut previous = 0.0f32;
        self.add(time_s, 0.04, |s, t| {
            let n = s.noise();
            // Differencing removes the low end of the noise.
            let bright = (n - previous) * 0.5;
            previous = n;
            bright * (-t / 0.008).exp() as f32 * amplitude
        });
        self
    }

    /// A sustained note with a few overtones, faded in and out.
    pub fn note(&mut self, freq_hz: f64, start_s: f64, length_s: f64, amplitude: f32) -> &mut Self {
        self.add(start_s, length_s, |_, t| {
            let fade = (t / 0.02).min(1.0).min((length_s - t) / 0.02).max(0.0);
            let tone = (TAU * freq_hz * t).sin()
                + 0.5 * (TAU * 2.0 * freq_hz * t).sin()
                + 0.25 * (TAU * 3.0 * freq_hz * t).sin();
            (tone * fade) as f32 * amplitude
        });
        self
    }

    /// Quiet noise over the whole signal.
    pub fn hiss(&mut self, amplitude: f32) -> &mut Self {
        let length = self.duration_s();
        self.add(0.0, length, |s, _| s.noise() * amplitude);
        self
    }
}

/// Clicks at a steady tempo: the first at `first_s`, then every 60/bpm
/// seconds to the end.
pub fn click_track(bpm: f64, first_s: f64, seconds: f64, sample_rate: u32) -> Signal {
    let mut signal = Signal::silence(seconds, sample_rate);
    let period = 60.0 / bpm;
    let mut t = first_s;
    while t < seconds {
        signal.click(t, 0.8);
        t += period;
    }
    signal
}

/// A four-to-the-bar drum pattern: a kick on every beat, a snare on beats 2
/// and 4, hats on the off-beats, and a bass note that starts on each ONE.
/// The first ONE is at `first_one_s`; beats before it (a pickup) are played
/// without the bass note.
pub fn drum_pattern(bpm: f64, first_one_s: f64, seconds: f64, sample_rate: u32) -> Signal {
    let mut signal = Signal::silence(seconds, sample_rate);
    let period = 60.0 / bpm;
    // Beat number 0 is the first ONE; negative numbers are the pickup.
    let mut beat = -((first_one_s / period).floor() as i64);
    loop {
        let t = first_one_s + beat as f64 * period;
        if t >= seconds {
            break;
        }
        let in_bar = beat.rem_euclid(4);
        signal.kick(t, 0.7);
        if in_bar == 1 || in_bar == 3 {
            signal.snare(t, 0.4);
        }
        signal.hat(t + period / 2.0, 0.25);
        if in_bar == 0 && beat >= 0 {
            signal.note(55.0, t, period * 1.5, 0.3);
        }
        beat += 1;
    }
    signal
}

/// Frequency of a note: `semitone` 0 is C, 9 is A; `octave` 4 holds A = 440 Hz
/// when `tuning_cents` is 0.
pub fn note_hz(semitone: i32, octave: i32, tuning_cents: f64) -> f64 {
    let from_a4 = (semitone - 9) as f64 + (octave - 4) as f64 * 12.0 + tuning_cents / 100.0;
    440.0 * 2f64.powf(from_a4 / 12.0)
}

/// A chord progression that states a key plainly: I–IV–V–I in a major key,
/// i–iv–V–i in a minor key, each chord two seconds long with a bass note,
/// repeated to fill `seconds`. `tonic` is the key's semitone, 0 for C.
pub fn chord_progression(
    tonic: i32,
    minor: bool,
    tuning_cents: f64,
    seconds: f64,
    sample_rate: u32,
) -> Signal {
    let mut signal = Signal::silence(seconds, sample_rate);
    let third = if minor { 3 } else { 4 };
    // (root offset from the tonic, third of that chord)
    let chords = [(0, third), (5, third), (7, 4), (0, third)];
    let chord_s = 2.0;
    let mut index = 0;
    while (index as f64) * chord_s < seconds {
        let (root, chord_third) = chords[index % chords.len()];
        let start = index as f64 * chord_s;
        let root = tonic + root;
        signal.note(note_hz(root, 2, tuning_cents), start, chord_s, 0.25);
        for offset in [0, chord_third, 7] {
            signal.note(note_hz(root + offset, 4, tuning_cents), start, chord_s, 0.12);
        }
        index += 1;
    }
    signal
}
