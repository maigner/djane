//! The per-deck 3-band EQ.
//!
//! A crossover splits the signal into low, mid and high with 24 dB/octave
//! Linkwitz-Riley filters; each band gets a gain; the bands are summed. With
//! all gains at 1 the sum has a flat frequency response, and once the gains
//! have settled there the EQ steps aside completely and passes its input
//! through bit for bit.

use crate::smooth::Smoothed;
use crate::Band;

pub const LOW_CROSSOVER_HZ: f64 = 250.0;
pub const HIGH_CROSSOVER_HZ: f64 = 2500.0;
/// Top of a band's range: +6 dB.
pub const EQ_MAX_GAIN: f32 = 2.0;

const BUTTERWORTH_Q: f64 = std::f64::consts::FRAC_1_SQRT_2;
const GAIN_SMOOTHING_S: f32 = 0.005;
const BYPASS_FADE_S: f32 = 0.003;

#[derive(Clone, Copy)]
enum Kind {
    Lowpass,
    Highpass,
    Allpass,
}

/// One second-order filter section (transposed direct form II).
#[derive(Clone, Copy, Default)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Biquad {
    fn set(&mut self, kind: Kind, freq_hz: f64, sample_rate: u32) {
        let w0 = std::f64::consts::TAU * freq_hz / sample_rate as f64;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * BUTTERWORTH_Q);
        let (b0, b1, b2) = match kind {
            Kind::Lowpass => ((1.0 - cos) / 2.0, 1.0 - cos, (1.0 - cos) / 2.0),
            Kind::Highpass => ((1.0 + cos) / 2.0, -(1.0 + cos), (1.0 + cos) / 2.0),
            Kind::Allpass => (1.0 - alpha, -2.0 * cos, 1.0 + alpha),
        };
        let a0 = 1.0 + alpha;
        self.b0 = b0 / a0;
        self.b1 = b1 / a0;
        self.b2 = b2 / a0;
        self.a1 = -2.0 * cos / a0;
        self.a2 = (1.0 - alpha) / a0;
    }

    #[inline]
    fn process(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        // Stop the state decaying into denormal numbers, which are very slow
        // on x86, once the input has gone silent.
        if self.z1.abs() < 1e-30 {
            self.z1 = 0.0;
        }
        if self.z2.abs() < 1e-30 {
            self.z2 = 0.0;
        }
        y
    }
}

/// The crossover for one audio channel.
#[derive(Clone, Copy, Default)]
struct Crossover {
    low_lp: [Biquad; 2],
    low_hp: [Biquad; 2],
    /// Gives the low band the same phase shift the high crossover gives the
    /// other two, so that the three sum back to a flat response.
    low_align: Biquad,
    high_lp: [Biquad; 2],
    high_hp: [Biquad; 2],
}

impl Crossover {
    fn set_sample_rate(&mut self, sample_rate: u32) {
        for f in &mut self.low_lp {
            f.set(Kind::Lowpass, LOW_CROSSOVER_HZ, sample_rate);
        }
        for f in &mut self.low_hp {
            f.set(Kind::Highpass, LOW_CROSSOVER_HZ, sample_rate);
        }
        self.low_align.set(Kind::Allpass, HIGH_CROSSOVER_HZ, sample_rate);
        for f in &mut self.high_lp {
            f.set(Kind::Lowpass, HIGH_CROSSOVER_HZ, sample_rate);
        }
        for f in &mut self.high_hp {
            f.set(Kind::Highpass, HIGH_CROSSOVER_HZ, sample_rate);
        }
    }

    /// Forget what has passed through; the filters themselves stay as set.
    fn reset(&mut self) {
        let all = self.low_lp.iter_mut().chain(&mut self.low_hp).chain(&mut self.high_lp).chain(&mut self.high_hp);
        for f in all.chain([&mut self.low_align]) {
            (f.z1, f.z2) = (0.0, 0.0);
        }
    }

    /// Split one sample into (low, mid, high).
    #[inline]
    fn split(&mut self, x: f64) -> (f64, f64, f64) {
        let two = |pair: &mut [Biquad; 2], x: f64| -> f64 {
            let y = pair[0].process(x);
            pair[1].process(y)
        };
        let low = two(&mut self.low_lp, x);
        let low = self.low_align.process(low);
        let rest = two(&mut self.low_hp, x);
        let mid = two(&mut self.high_lp, rest);
        let high = two(&mut self.high_hp, rest);
        (low, mid, high)
    }
}

pub struct Eq3 {
    channels: [Crossover; 2],
    gains: [Smoothed; 3],
    /// 0 = input passed through untouched, 1 = filtered signal.
    wet: Smoothed,
}

impl Eq3 {
    pub fn new(sample_rate: u32) -> Self {
        let mut eq = Eq3 {
            channels: [Crossover::default(); 2],
            gains: [Smoothed::new(1.0, GAIN_SMOOTHING_S, sample_rate); 3],
            wet: Smoothed::new(0.0, BYPASS_FADE_S, sample_rate),
        };
        eq.set_sample_rate(sample_rate);
        eq
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        for ch in &mut self.channels {
            ch.set_sample_rate(sample_rate);
        }
        for g in &mut self.gains {
            g.set_sample_rate(sample_rate);
        }
        self.wet.set_sample_rate(sample_rate);
    }

    pub fn set_gain(&mut self, band: Band, gain: f32) {
        self.gains[band as usize].set(gain.clamp(0.0, EQ_MAX_GAIN));
    }

    /// Process one stereo frame.
    #[inline]
    pub fn process(&mut self, input: [f32; 2]) -> [f32; 2] {
        // A sample that is not a number would stay in the filters for
        // good and take every later sample with it: it is not let in.
        let input = input.map(|v| if v.is_finite() { v } else { 0.0 });
        let low = self.gains[0].next() as f64;
        let mid = self.gains[1].next() as f64;
        let high = self.gains[2].next() as f64;

        // The filters run even while bypassed, so their state is current the
        // moment a knob moves.
        let mut filtered = [0.0f32; 2];
        for (ch, out) in filtered.iter_mut().enumerate() {
            let (l, m, h) = self.channels[ch].split(input[ch] as f64);
            *out = (l * low + m * mid + h * high) as f32;
            if !out.is_finite() {
                // The filters have run away (it takes a faulty sample rate
                // or the like): start them afresh.
                self.channels[ch].reset();
                *out = 0.0;
            }
        }

        let flat = self.gains.iter().all(|g| g.is_settled() && g.target() == 1.0);
        self.wet.set(if flat { 0.0 } else { 1.0 });
        let wet = self.wet.next();
        if wet == 0.0 {
            input
        } else {
            [
                input[0] + (filtered[0] - input[0]) * wet,
                input[1] + (filtered[1] - input[1]) * wet,
            ]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 44_100;

    /// Level in dB of a sine at `freq` after the EQ, relative to its input,
    /// measured once the filters have settled.
    fn response_db(eq: &mut Eq3, freq: f64) -> f64 {
        let step = std::f64::consts::TAU * freq / RATE as f64;
        let (mut sum_in, mut sum_out) = (0.0f64, 0.0f64);
        for n in 0..RATE {
            let x = (n as f64 * step).sin() as f32;
            let y = eq.process([x, x]);
            if n >= RATE / 2 {
                sum_in += (x as f64).powi(2);
                sum_out += (y[0] as f64).powi(2);
            }
        }
        10.0 * (sum_out / sum_in).log10()
    }

    /// An EQ forced onto its filter path, with the gains given.
    fn engaged(low: f32, mid: f32, high: f32) -> Eq3 {
        let mut eq = Eq3::new(RATE);
        eq.set_gain(Band::Low, low);
        eq.set_gain(Band::Mid, mid);
        eq.set_gain(Band::High, high);
        for _ in 0..RATE {
            eq.process([0.0, 0.0]);
        }
        eq
    }

    #[test]
    fn flat_settings_pass_the_input_bit_for_bit() {
        let mut eq = Eq3::new(RATE);
        for n in 0..10_000 {
            let x = [(n as f32 * 0.37).sin() * 0.8, (n as f32 * 0.11).cos() * 0.3];
            assert_eq!(eq.process(x), x);
        }
    }

    #[test]
    fn the_crossover_itself_sums_flat() {
        // Unity on low and mid, a hair off on high: the filter path is in use
        // and every frequency must still come through at its own level.
        for freq in [40.0, 120.0, 250.0, 600.0, 1000.0, 2500.0, 5000.0, 12_000.0] {
            let mut eq = engaged(1.0, 1.0, 1.0001);
            let db = response_db(&mut eq, freq);
            assert!(db.abs() < 0.05, "{freq} Hz: {db:.3} dB");
        }
    }

    #[test]
    fn killing_low_removes_bass_and_leaves_the_rest() {
        let mut eq = engaged(0.0, 1.0, 1.0);
        assert!(response_db(&mut eq, 60.0) < -40.0);
        let mut eq = engaged(0.0, 1.0, 1.0);
        assert!(response_db(&mut eq, 1000.0).abs() < 0.5);
        let mut eq = engaged(0.0, 1.0, 1.0);
        assert!(response_db(&mut eq, 8000.0).abs() < 0.1);
    }

    #[test]
    fn killing_high_and_mid() {
        let mut eq = engaged(1.0, 1.0, 0.0);
        assert!(response_db(&mut eq, 12_000.0) < -40.0);
        let mut eq = engaged(1.0, 1.0, 0.0);
        assert!(response_db(&mut eq, 60.0).abs() < 0.1);
        let mut eq = engaged(1.0, 0.0, 1.0);
        assert!(response_db(&mut eq, 800.0) < -12.0);
    }

    #[test]
    fn boost_is_six_db() {
        let mut eq = engaged(EQ_MAX_GAIN, 1.0, 1.0);
        let db = response_db(&mut eq, 50.0);
        assert!((db - 6.02).abs() < 0.2, "{db}");
    }

    #[test]
    fn all_three_killed_is_silence() {
        let mut eq = engaged(0.0, 0.0, 0.0);
        for n in 0..1000 {
            let y = eq.process([(n as f32 * 0.2).sin(), 0.5]);
            assert_eq!(y, [0.0, 0.0]);
        }
    }

    #[test]
    fn a_kill_and_its_release_do_not_click() {
        // A 1 kHz tone at half scale moves at most 0.071 per sample. Killing
        // and restoring a band it barely touches must not add a jump.
        let mut eq = Eq3::new(RATE);
        let step = std::f64::consts::TAU * 1000.0 / RATE as f64;
        let mut prev = 0.0f32;
        let mut worst = 0.0f32;
        for n in 0..RATE {
            if n == 10_000 {
                eq.set_gain(Band::Low, 0.0);
            }
            if n == 25_000 {
                eq.set_gain(Band::Low, 1.0);
            }
            let x = ((n as f64 * step).sin() * 0.5) as f32;
            let y = eq.process([x, x])[0];
            worst = worst.max((y - prev).abs());
            prev = y;
        }
        assert!(worst < 0.09, "largest jump {worst}");
    }

    #[test]
    fn returns_to_exact_passthrough_after_use() {
        let mut eq = engaged(0.0, 1.0, 1.0);
        eq.set_gain(Band::Low, 1.0);
        for _ in 0..RATE {
            eq.process([0.1, 0.1]);
        }
        assert_eq!(eq.process([0.123, -0.456]), [0.123, -0.456]);
    }
}
