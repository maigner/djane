//! The onset envelope: for each short slice of the track, how much new sound
//! starts in it. Drum hits and note starts show up as peaks; tempo and beat
//! tracking work on this curve instead of the audio.

use realfft::RealFftPlanner;

/// Slices per second the envelope aims for.
const TARGET_RATE: f64 = 172.0;
/// Frequencies below this count as "low" for the bass envelope.
const LOW_BAND_HZ: f64 = 150.0;
/// How strongly magnitudes are compressed before differencing. Higher values
/// make quiet onsets count for more next to loud ones.
const COMPRESSION: f32 = 1000.0;
/// Weight of the bass envelope in the curve that beats are tracked on. In a
/// lot of dance music the hi-hats on the off-beats are the sharpest onsets;
/// without this weight the grid would land on them instead of the kicks.
const LOW_WEIGHT: f32 = 3.0;
/// Width of the local average that is subtracted from the raw curve.
const LOCAL_MEAN_S: f64 = 0.8;
/// Where in an analysis window a sharp onset is registered, as a fraction of
/// the window. Measured with generated click and kick-drum tracks: the curve
/// peaks when the onset is this far into the window.
const ONSET_POSITION_IN_WINDOW: f64 = 0.70;

pub struct OnsetEnvelope {
    /// Envelope values per second.
    pub rate: f64,
    /// Onset strength over all frequencies; zero or above, scaled so that
    /// its standard deviation is 1.
    pub all: Vec<f32>,
    /// Onset strength of the bass only, same scaling approach.
    pub low: Vec<f32>,
    /// Time in seconds that index 0 stands for.
    offset_s: f64,
}

impl OnsetEnvelope {
    pub fn len(&self) -> usize {
        self.all.len()
    }

    /// The curve beats are tracked on: all onsets, with the bass counted
    /// extra, scaled to a standard deviation of 1.
    pub fn beat_curve(&self) -> Vec<f32> {
        let mut curve: Vec<f32> =
            self.all.iter().zip(&self.low).map(|(&a, &l)| a + LOW_WEIGHT * l).collect();
        scale_to_unit_deviation(&mut curve);
        curve
    }

    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    /// The time in the track that an (even fractional) envelope index
    /// stands for.
    pub fn time_of(&self, index: f64) -> f64 {
        self.offset_s + index / self.rate
    }

    /// The envelope index for a time in the track.
    pub fn index_of(&self, time_s: f64) -> f64 {
        (time_s - self.offset_s) * self.rate
    }
}

/// Compute the onset envelope of interleaved stereo `samples`.
pub fn onset_envelope(samples: &[f32], sample_rate: u32) -> OnsetEnvelope {
    let hop = ((sample_rate as f64 / TARGET_RATE).round() as usize).max(1);
    // About 23 ms at any sample rate: 1024 samples up to 48 kHz, 2048 up to
    // 96 kHz, and so on.
    let window = 1024 * ((sample_rate as f64 / 48_000.0).ceil() as usize).next_power_of_two();
    let rate = sample_rate as f64 / hop as f64;
    let offset_s = window as f64 * ONSET_POSITION_IN_WINDOW / sample_rate as f64;

    let mono = crate::spectrum::to_mono(samples);
    if mono.len() < window {
        return OnsetEnvelope { rate, all: Vec::new(), low: Vec::new(), offset_s };
    }

    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(window);
    let mut input = fft.make_input_vec();
    let mut spectrum = fft.make_output_vec();
    let hann: Vec<f32> = (0..window)
        .map(|n| 0.5 - 0.5 * (std::f32::consts::TAU * n as f32 / window as f32).cos())
        .collect();

    let bins = spectrum.len();
    let low_bins = ((LOW_BAND_HZ * window as f64 / sample_rate as f64).ceil() as usize).clamp(2, bins);
    // A full-scale sine has magnitude window/4 after the Hann window.
    let scale = 4.0 / window as f32;

    let frames = (mono.len() - window) / hop + 1;
    let mut previous = vec![0.0f32; bins];
    let mut all = Vec::with_capacity(frames);
    let mut low = Vec::with_capacity(frames);
    for frame in 0..frames {
        let start = frame * hop;
        for ((dst, &src), &w) in input.iter_mut().zip(&mono[start..start + window]).zip(&hann) {
            *dst = src * w;
        }
        // The lengths are right by construction, so this cannot fail.
        fft.process(&mut input, &mut spectrum).expect("FFT buffer sizes");

        let (mut rise_all, mut rise_low) = (0.0f32, 0.0f32);
        for (bin, (value, prev)) in spectrum.iter().zip(previous.iter_mut()).enumerate() {
            let level = (1.0 + COMPRESSION * value.norm() * scale).ln();
            let rise = (level - *prev).max(0.0);
            rise_all += rise;
            if bin < low_bins {
                rise_low += rise;
            }
            *prev = level;
        }
        // The very first frame has nothing to be compared with.
        if frame == 0 {
            (rise_all, rise_low) = (0.0, 0.0);
        }
        all.push(rise_all);
        low.push(rise_low);
    }

    let width = (LOCAL_MEAN_S * rate) as usize;
    OnsetEnvelope { rate, all: tidy(&all, width), low: tidy(&low, width), offset_s }
}

/// Subtract the local average, keep what stands out above it, and scale the
/// result to a standard deviation of 1.
fn tidy(raw: &[f32], width: usize) -> Vec<f32> {
    let half = (width / 2).max(1);
    let mut prefix = Vec::with_capacity(raw.len() + 1);
    prefix.push(0.0f64);
    for &v in raw {
        prefix.push(prefix.last().unwrap() + v as f64);
    }
    let mut out: Vec<f32> = (0..raw.len())
        .map(|i| {
            let from = i.saturating_sub(half);
            let to = (i + half + 1).min(raw.len());
            let mean = (prefix[to] - prefix[from]) / (to - from) as f64;
            (raw[i] as f64 - mean).max(0.0) as f32
        })
        .collect();

    scale_to_unit_deviation(&mut out);
    out
}

fn scale_to_unit_deviation(values: &mut [f32]) {
    let n = values.len().max(1) as f64;
    let mean = values.iter().map(|&v| v as f64).sum::<f64>() / n;
    let variance = values.iter().map(|&v| (v as f64 - mean).powi(2)).sum::<f64>() / n;
    let deviation = variance.sqrt();
    if deviation > 1e-9 {
        for v in values.iter_mut() {
            *v = (*v as f64 / deviation) as f32;
        }
    } else {
        values.fill(0.0);
    }
}
