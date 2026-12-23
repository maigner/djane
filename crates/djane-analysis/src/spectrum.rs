//! A plain magnitude spectrogram, for the analyses that need fine frequency
//! resolution: key detection and the guess at the ONE.

use realfft::RealFftPlanner;

/// Average the two channels of interleaved stereo samples.
pub fn to_mono(samples: &[f32]) -> Vec<f32> {
    samples.chunks_exact(2).map(|f| (f[0] + f[1]) * 0.5).collect()
}

pub struct Spectrogram {
    pub sample_rate: u32,
    pub window: usize,
    pub hop: usize,
    /// Frequency bins kept per frame (the lowest ones).
    pub bins: usize,
    /// Magnitudes, frame after frame; a full-scale sine reads about 1.
    mags: Vec<f32>,
}

impl Spectrogram {
    /// Analyse `mono` with a Hann window of `window` samples every `hop`
    /// samples, keeping the bins up to `max_hz`.
    pub fn new(mono: &[f32], sample_rate: u32, window: usize, hop: usize, max_hz: f64) -> Spectrogram {
        let all_bins = window / 2 + 1;
        let bins = ((max_hz * window as f64 / sample_rate as f64).ceil() as usize + 1).min(all_bins);
        let mut mags = Vec::new();
        if mono.len() >= window && hop > 0 {
            let fft = RealFftPlanner::<f32>::new().plan_fft_forward(window);
            let mut input = fft.make_input_vec();
            let mut output = fft.make_output_vec();
            let hann: Vec<f32> = (0..window)
                .map(|n| 0.5 - 0.5 * (std::f32::consts::TAU * n as f32 / window as f32).cos())
                .collect();
            let scale = 4.0 / window as f32;
            let frames = (mono.len() - window) / hop + 1;
            mags.reserve(frames * bins);
            for frame in 0..frames {
                let start = frame * hop;
                for ((dst, &src), &w) in input.iter_mut().zip(&mono[start..start + window]).zip(&hann) {
                    *dst = src * w;
                }
                // The lengths are right by construction, so this cannot fail.
                fft.process(&mut input, &mut output).expect("FFT buffer sizes");
                mags.extend(output[..bins].iter().map(|c| c.norm() * scale));
            }
        }
        Spectrogram { sample_rate, window, hop, bins, mags }
    }

    pub fn frames(&self) -> usize {
        if self.bins == 0 { 0 } else { self.mags.len() / self.bins }
    }

    pub fn frame(&self, index: usize) -> &[f32] {
        &self.mags[index * self.bins..(index + 1) * self.bins]
    }

    /// Frequency of bin 1; bin `b` is at `b` times this.
    pub fn bin_hz(&self) -> f64 {
        self.sample_rate as f64 / self.window as f64
    }

    /// Time of the middle of a frame's window.
    pub fn centre_s(&self, frame: usize) -> f64 {
        (frame * self.hop + self.window / 2) as f64 / self.sample_rate as f64
    }
}
