//! Key-lock: playing a track faster or slower without changing its pitch.
//!
//! The work is done by the Signalsmith Stretch library. This module feeds it
//! from the track and keeps its output lined up with the deck's playhead.
//!
//! A stretcher delays what passes through it. Because the whole track is in
//! memory, the delay is made up for by feeding the stretcher from further
//! ahead in the track than the playhead: what comes out belongs to the
//! playhead's position, as if there were no delay.

use signalsmith_stretch::Stretch;

use crate::Track;

/// The most output frames asked for in one go.
pub const MAX_BLOCK: usize = 256;
/// The most input frames taken in one go: enough for double speed with a
/// track at four times the output's sample rate, and to spare.
const MAX_INPUT: usize = MAX_BLOCK * 16;
/// The time constant with which the feed closes a gap to where it should
/// be, and the most it speeds up or slows down for that, as a fraction.
const FEED_CORRECTION_S: f64 = 0.1;
const FEED_CORRECTION_MOST: f64 = 0.03;

/// Which of the stretch library's two settings key-lock uses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyLockQuality {
    /// The library's standard setting: the better sound.
    #[default]
    High,
    /// The library's lighter setting: shorter analysis blocks, fewer of
    /// them, and the work spread evenly over the buffers. About half the
    /// peak load.
    Light,
}

pub struct KeyLock {
    stretch: Stretch,
    /// Frames the stretcher wants ahead of the point it is working on, and
    /// frames by which its output trails that point.
    input_latency: f64,
    output_latency: f64,
    /// How much track is handed over before the start, to warm up on.
    preroll: usize,
    /// Output frames produced and thrown away after a jump, before the
    /// output is used: the stretcher takes this long to reach full level.
    warm_up: usize,
    /// Scratch space for input, and the current block of output; both
    /// interleaved stereo.
    input: Vec<f32>,
    output: Vec<f32>,
    /// Frames of `output` that hold the current block, and how many of
    /// them have been read.
    filled: usize,
    read: usize,
    /// The next track frame to hand to the stretcher, and the fraction of a
    /// frame carried over from block to block.
    feed: i64,
    carry: f64,
    /// Output frames per second, for timing the feed's corrections.
    sample_rate: f64,
    /// Whether the stretcher's state belongs to the audio now playing.
    primed: bool,
}

impl KeyLock {
    /// Set up for output at `sample_rate`. This allocates, and warms the
    /// stretcher up so that it does not allocate later: call it away from
    /// the audio thread.
    pub fn new(sample_rate: u32, quality: KeyLockQuality) -> KeyLock {
        let stretch = match quality {
            KeyLockQuality::High => Stretch::preset_default(2, sample_rate),
            KeyLockQuality::Light => Stretch::preset_cheaper(2, sample_rate),
        };
        let input_latency = stretch.input_latency();
        let output_latency = stretch.output_latency();
        let preroll = input_latency + output_latency + sample_rate as usize / 20;
        let mut lock = KeyLock {
            stretch,
            input_latency: input_latency as f64,
            output_latency: output_latency as f64,
            preroll,
            // Measured: full level is reached about 60 ms after a start.
            warm_up: sample_rate as usize * 8 / 100,
            input: vec![0.0; (MAX_INPUT.max(preroll)) * 2],
            output: vec![0.0; MAX_BLOCK * 2],
            filled: 0,
            read: 0,
            feed: 0,
            carry: 0.0,
            sample_rate: sample_rate as f64,
            primed: false,
        };
        // One pass through every code path, so that the library's own
        // buffers reach their working size here.
        lock.stretch.seek(&lock.input[..preroll * 2], 1.0);
        lock.stretch.process(&lock.input[..MAX_BLOCK * 2], &mut lock.output[..]);
        lock.stretch.reset();
        lock
    }

    /// Forget the audio passed through so far: after a jump of the playhead.
    pub fn invalidate(&mut self) {
        self.primed = false;
        self.filled = 0;
        self.read = 0;
    }

    /// How far ahead of the playhead the stretcher is fed, in track frames,
    /// when the playhead moves `step` track frames per output frame.
    fn lookahead(&self, step: f64) -> f64 {
        self.input_latency + self.output_latency * step
    }

    /// Copy track frames `from..from + count` into the input scratch space;
    /// silence where that is outside the track.
    fn gather(&mut self, track: &Track, from: i64, count: usize) {
        let frames = track.frames() as i64;
        for (i, slot) in self.input[..count * 2].chunks_exact_mut(2).enumerate() {
            let frame = from + i as i64;
            if frame >= 0 && frame < frames {
                let at = frame as usize * 2;
                slot.copy_from_slice(&track.samples[at..at + 2]);
            } else {
                slot.fill(0.0);
            }
        }
    }

    /// Whether the next [`KeyLock::fill`] has to start afresh, with the
    /// burst of work that takes.
    pub fn needs_start(&self) -> bool {
        !self.primed
    }

    /// Produce the next `frames` output frames (at most [`MAX_BLOCK`]) for a
    /// deck whose playhead is at track frame `pos` and moves `step` track
    /// frames per output frame. `transpose` corrects the pitch for a track
    /// whose sample rate differs from the output's: track rate over output
    /// rate.
    pub fn fill(&mut self, track: &Track, pos: f64, step: f64, frames: usize, transpose: f32) {
        let frames = frames.min(MAX_BLOCK);
        if !self.primed {
            // Start a little before the playhead and run up to it, throwing
            // the output away: by the playhead the stretcher is at full
            // level. This costs a burst of work once per jump.
            self.stretch.reset();
            self.stretch.set_transpose_factor(transpose, None);
            let start = pos - self.warm_up as f64 * step;
            self.feed = (start + self.lookahead(step)).round() as i64;
            let preroll = self.preroll;
            self.gather(track, self.feed - preroll as i64, preroll);
            self.stretch.seek(&self.input[..preroll * 2], step);

            let mut done = 0;
            while done < self.warm_up {
                let chunk = (self.warm_up - done).min(MAX_BLOCK);
                done += chunk;
                let reached = start + done as f64 * step;
                let target = (reached + self.lookahead(step)).round() as i64;
                let count = (target - self.feed).clamp(0, MAX_INPUT as i64) as usize;
                self.gather(track, self.feed, count);
                self.feed += count as i64;
                self.stretch.process(&self.input[..count * 2], &mut self.output[..chunk * 2]);
            }
            self.carry = 0.0;
            self.primed = true;
        }

        // Feed the stretcher as much track as the playhead covers in this
        // block, so that it runs at the deck's speed.
        let mut wanted = frames as f64 * step + self.carry;
        // Where the feed should have got to by the end of the block for the
        // output to belong to the playhead. When the speed changes, that
        // moves; the feed closes the gap a little at a time (a twentieth
        // of it per block at most 3 % faster or slower) instead of in one
        // go, which the ear would notice.
        let ideal = pos + frames as f64 * step + self.lookahead(step);
        let gap = ideal - (self.feed as f64 + wanted);
        let share = (frames as f64 / (FEED_CORRECTION_S * self.sample_rate)).min(1.0);
        let most = frames as f64 * step.abs() * FEED_CORRECTION_MOST;
        wanted += (gap * share).clamp(-most, most);

        let count = (wanted.max(0.0).floor() as usize).min(MAX_INPUT);
        self.carry = (wanted - count as f64).clamp(0.0, 1.0);
        self.gather(track, self.feed, count);
        self.feed += count as i64;

        self.stretch.process(&self.input[..count * 2], &mut self.output[..frames * 2]);
        self.filled = frames;
        self.read = 0;
    }

    /// The next frame of the current block; silence once it is used up.
    #[inline]
    pub fn next(&mut self) -> [f32; 2] {
        if self.read >= self.filled {
            return [0.0, 0.0];
        }
        let at = self.read * 2;
        self.read += 1;
        [self.output[at], self.output[at + 1]]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 44_100;

    /// A track of clicks every half second, the first at 0.5 s.
    fn clicks(sample_rate: u32, seconds: usize) -> (Track, Vec<f64>) {
        let mut samples = vec![0.0f32; seconds * sample_rate as usize * 2];
        let mut times = Vec::new();
        let mut t = 0.5;
        while t < seconds as f64 - 0.5 {
            let at = (t * sample_rate as f64).round() as usize;
            for i in 0..(sample_rate as usize / 500) {
                let v = (i as f32 * 0.9).sin() * (-(i as f32) / 12.0).exp() * 0.8;
                samples[(at + i) * 2] = v;
                samples[(at + i) * 2 + 1] = v;
            }
            times.push(at as f64 / sample_rate as f64);
            t += 0.5;
        }
        (Track { sample_rate, samples }, times)
    }

    /// Run `track` through key-lock at `speed` from the start, for output at
    /// `out_rate`; returns the left channel.
    fn run(track: &Track, out_rate: u32, speed: f64, seconds: f64, quality: KeyLockQuality) -> Vec<f32> {
        let mut lock = KeyLock::new(out_rate, quality);
        let step = speed * track.sample_rate as f64 / out_rate as f64;
        let transpose = track.sample_rate as f32 / out_rate as f32;
        let mut out = Vec::new();
        let mut pos = 0.0;
        while (out.len() as f64) < seconds * out_rate as f64 {
            lock.fill(track, pos, step, MAX_BLOCK, transpose);
            for _ in 0..MAX_BLOCK {
                out.push(lock.next()[0]);
            }
            pos += MAX_BLOCK as f64 * step;
        }
        out
    }

    /// Times, in seconds, of the loudest sample around each expected click.
    fn click_times(out: &[f32], rate: u32, expected: &[f64]) -> Vec<f64> {
        expected
            .iter()
            .filter_map(|&t| {
                let centre = (t * rate as f64) as usize;
                let from = centre.saturating_sub(rate as usize / 10);
                let to = (centre + rate as usize / 10).min(out.len());
                if from >= to {
                    return None;
                }
                let (best, _) = out[from..to]
                    .iter()
                    .enumerate()
                    .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))?;
                Some((from + best) as f64 / rate as f64)
            })
            .collect()
    }

    #[test]
    fn timing_report() {
        // Not a pass/fail check: prints what a block costs, and what the
        // first block after a jump costs. Run with --nocapture.
        use std::time::Instant;
        let (track, _) = clicks(RATE, 30);
        for quality in [KeyLockQuality::High, KeyLockQuality::Light] {
        let mut lock = KeyLock::new(RATE, quality);
        let (mut first, mut usual, mut worst) = (0.0f64, 0.0f64, 0.0f64);
        let rounds = 20;
        for round in 0..rounds {
            lock.invalidate();
            let mut pos = 2.0 * RATE as f64 + round as f64 * 1000.0;
            let started = Instant::now();
            lock.fill(&track, pos, 1.06, MAX_BLOCK, 1.0);
            first += started.elapsed().as_secs_f64();
            for _ in 0..200 {
                pos += MAX_BLOCK as f64 * 1.06;
                let started = Instant::now();
                lock.fill(&track, pos, 1.06, MAX_BLOCK, 1.0);
                let took = started.elapsed().as_secs_f64();
                usual += took;
                worst = worst.max(took);
            }
        }
        let budget = MAX_BLOCK as f64 / RATE as f64;
        println!(
            "{quality:?}: one deck, 256 frames ({:.1} ms): usual block {:.3} ms ({:.1} %), worst {:.3} ms ({:.1} %), \
             first after a jump {:.3} ms ({:.1} %)",
            budget * 1e3,
            usual / (rounds * 200) as f64 * 1e3,
            usual / (rounds * 200) as f64 / budget * 100.0,
            worst * 1e3,
            worst / budget * 100.0,
            first / rounds as f64 * 1e3,
            first / rounds as f64 / budget * 100.0,
        );
        }
    }

    #[test]
    fn alignment_report() {
        // Not a pass/fail check: prints where clicks come out relative to
        // where the playhead says they should. Run with --nocapture.
        for (track_rate, out_rate, speed, quality) in [
            (RATE, RATE, 1.06, KeyLockQuality::High),
            (RATE, RATE, 0.94, KeyLockQuality::High),
            (RATE, RATE, 1.0, KeyLockQuality::High),
            (RATE, 48_000, 1.06, KeyLockQuality::High),
            (48_000, RATE, 0.94, KeyLockQuality::High),
            (RATE, RATE, 1.06, KeyLockQuality::Light),
            (48_000, RATE, 0.94, KeyLockQuality::Light),
        ] {
            let (track, times) = clicks(track_rate, 20);
            let out = run(&track, out_rate, speed, 12.0, quality);
            let expected: Vec<f64> = times.iter().map(|t| t / speed).filter(|&t| t < 11.5).collect();
            let found = click_times(&out, out_rate, &expected);
            let errors: Vec<f64> =
                found.iter().zip(&expected).map(|(f, e)| (f - e) * 1000.0).collect();
            let mean = errors.iter().sum::<f64>() / errors.len() as f64;
            let worst = errors.iter().fold(0.0f64, |m, e| m.max((e - mean).abs()));
            println!(
                "{quality:?} {track_rate} -> {out_rate} at {speed}: clicks {mean:+.2} ms from the playhead \
                 (first {:+.2}, last {:+.2}, spread {worst:.2} ms)",
                errors[0],
                errors[errors.len() - 1]
            );
        }
    }
}
