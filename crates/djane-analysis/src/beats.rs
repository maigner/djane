//! From the onset envelope to a beat grid.
//!
//! A track at one steady tempo, which is most dance music, gets a single
//! grid fitted to all its onsets at once (see [`crate::lattice`]). A track
//! whose tempo changes is followed beat by beat and described as stretches
//! of steady tempo.

use crate::grid::{BarGrid, TempoMap, segment_between};
use crate::lattice::{Onset, fit_lattice, onsets};
use crate::onset::onset_envelope;
use crate::spectrum::{Spectrogram, to_mono};
use crate::tempo::tempo_curve;

/// How strongly the beat tracker holds on to the expected beat length. Higher
/// values give steadier beats that follow the music's hits less closely.
const TIGHTNESS: f64 = 100.0;
/// A beat counts as "on the music" when the envelope near it reaches this
/// fraction of the typical beat's.
const SUPPORT_FRACTION: f32 = 0.3;
/// A stretch is described by one steady tempo if its beats stay this close to
/// the steady grid (root mean square, in seconds).
const STEADY_TOLERANCE_S: f64 = 0.012;
/// The shortest stretch that gets a tempo of its own, in beats.
const MIN_SEGMENT_BEATS: usize = 16;
const MAX_SEGMENTS: usize = 8;
/// A beat this close to its grid position counts as agreeing with it.
const AGREEMENT_S: f64 = 0.025;
/// A track counts as steady when this share of its rhythm sits on one grid.
const STEADY_SHARE: f32 = 0.75;
/// The band looked at for the guess at the ONE.
const BASS_BOTTOM_HZ: f64 = 30.0;
const BASS_TOP_HZ: f64 = 300.0;
const BASS_COMPRESSION: f32 = 100.0;

/// What rhythm analysis found.
#[derive(Clone, Debug, PartialEq)]
pub struct Rhythm {
    pub tempo: TempoMap,
    /// A guess at the bars, assuming four beats to the bar.
    pub bars: BarGrid,
    /// 0..1: the share of the music's rhythm that sits on the grid.
    pub confidence: f32,
    /// 0..1: how much the chosen ONE stood out from the other three beats.
    pub one_confidence: f32,
}

/// Analyse the rhythm of interleaved stereo `samples`. `None` when no beat
/// can be found, as in silence or a track of a few seconds.
pub fn analyse_rhythm(samples: &[f32], sample_rate: u32) -> Option<Rhythm> {
    let duration_s = (samples.len() / 2) as f64 / sample_rate as f64;
    let env = onset_envelope(samples, sample_rate);
    let curve = env.beat_curve();
    let periods = tempo_curve(&curve, env.rate)?;
    let peaks = onsets(&curve, &env);
    let mono = to_mono(samples);

    // One steady grid, if the track has one.
    let typical_period_s = median(&periods) as f64 / env.rate;
    let period_at = |time_s: f64| {
        let frame = env.index_of(time_s).clamp(0.0, (periods.len() - 1) as f64) as usize;
        periods[frame] as f64 / env.rate
    };
    if let Some(lattice) = fit_lattice(&peaks, typical_period_s, &period_at)
        && lattice.steadiness >= STEADY_SHARE
    {
        let tempo = TempoMap::steady(60.0 / lattice.period_s, lattice.phase_s, duration_s);
        if !tempo.is_empty() {
            let (bars, one_confidence) = guess_bars(&mono, sample_rate, &tempo);
            return Some(Rhythm { tempo, bars, confidence: lattice.steadiness, one_confidence });
        }
    }

    // Otherwise follow the beats and describe them as steady stretches.
    let beats = track_beats(&curve, &periods);
    if beats.len() < 8 {
        return None;
    }

    let times: Vec<f64> = beats.iter().map(|&b| env.time_of(b as f64)).collect();
    let strengths: Vec<f32> = beats.iter().map(|&b| strength_near(&curve, b)).collect();
    let typical = median(&strengths);
    let supported: Vec<bool> =
        strengths.iter().map(|&s| typical > 0.0 && s >= typical * SUPPORT_FRACTION).collect();
    if supported.iter().filter(|&&s| s).count() < 8 {
        return None;
    }

    let mut fits = fit_stretches(&times, &supported);
    refine_stretches(&mut fits, &times, &peaks);
    let tempo = to_tempo_map(&fits, &times, duration_s);
    if tempo.is_empty() {
        return None;
    }

    // Confidence: of the beats the music supports, how many agree with the grid.
    let (mut agree, mut total) = (0usize, 0usize);
    for (&t, _) in times.iter().zip(&supported).filter(|(_, s)| **s) {
        total += 1;
        if let Some(beat) = tempo.nearest_beat(t)
            && tempo.beat_time(beat).is_some_and(|g| (g - t).abs() <= AGREEMENT_S)
        {
            agree += 1;
        }
    }
    let confidence = agree as f32 / total.max(1) as f32;

    let (bars, one_confidence) = guess_bars(&mono, sample_rate, &tempo);
    Some(Rhythm { tempo, bars, confidence, one_confidence })
}

/// Sharpen each stretch's tempo and phase with a grid fitted to the onsets
/// that fall within it.
fn refine_stretches(stretches: &mut [Stretch], times: &[f64], peaks: &[Onset]) {
    let starts: Vec<f64> = stretches.iter().map(|s| times[s.from]).collect();
    for (k, stretch) in stretches.iter_mut().enumerate() {
        let from_s = if k == 0 { f64::NEG_INFINITY } else { starts[k] };
        let to_s = starts.get(k + 1).copied().unwrap_or(f64::INFINITY);
        let within: Vec<Onset> =
            peaks.iter().copied().filter(|o| o.time_s >= from_s && o.time_s < to_s).collect();
        let own_period = stretch.period_s;
        let Some(lattice) = fit_lattice(&within, own_period, &|_| own_period) else {
            continue;
        };
        // Keep the grid line nearest to where the stretch was thought to start.
        let lines = ((stretch.start_s - lattice.phase_s) / lattice.period_s).round();
        stretch.start_s = lattice.phase_s + lines * lattice.period_s;
        stretch.period_s = lattice.period_s;
    }
}

/// The envelope's highest value within a frame of `index`.
fn strength_near(env: &[f32], index: usize) -> f32 {
    let from = index.saturating_sub(1);
    let to = (index + 2).min(env.len());
    env[from..to].iter().cloned().fold(0.0, f32::max)
}

fn median(values: &[f32]) -> f32 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f32::total_cmp);
    sorted.get(sorted.len() / 2).copied().unwrap_or(0.0)
}

/// Place beats on the envelope: each beat wants to sit on a strong onset and
/// to follow the previous one by the expected period. Returns the envelope
/// indices of the beats, in order.
///
/// This is the dynamic-programming beat tracker described by Ellis (2007).
pub fn track_beats(env: &[f32], periods: &[f32]) -> Vec<usize> {
    let n = env.len().min(periods.len());
    if n == 0 {
        return Vec::new();
    }
    let mut score = vec![0.0f64; n];
    let mut previous = vec![usize::MAX; n];

    for t in 0..n {
        let period = periods[t] as f64;
        let earliest = t as f64 - 2.0 * period;
        let latest = t as f64 - period / 2.0;
        let mut best = 0.0f64;
        let mut best_at = usize::MAX;
        if latest >= 0.0 {
            let from = earliest.ceil().max(0.0) as usize;
            let to = latest.floor() as usize;
            for (offset, &earlier) in score[from..=to].iter().enumerate() {
                let p = from + offset;
                let stretch = ((t - p) as f64 / period).ln();
                let value = earlier - TIGHTNESS * stretch * stretch;
                if best_at == usize::MAX || value > best {
                    (best, best_at) = (value, p);
                }
            }
        }
        score[t] = env[t] as f64 + best;
        previous[t] = best_at;
    }

    // The last beat: the best-scoring frame in the final beat's length.
    let tail = (periods[n - 1] as usize).clamp(1, n);
    let mut at = (n - tail..n).max_by(|&a, &b| score[a].total_cmp(&score[b])).unwrap_or(n - 1);
    let mut beats = vec![at];
    while previous[at] != usize::MAX {
        at = previous[at];
        beats.push(at);
    }
    beats.reverse();
    beats
}

/// Running sums over the supported beats, for fitting straight lines to any
/// range of beats quickly. A line `time = anchor + period · index` describes
/// a steady tempo.
struct Sums {
    n: Vec<f64>,
    i: Vec<f64>,
    ii: Vec<f64>,
    t: Vec<f64>,
    tt: Vec<f64>,
    it: Vec<f64>,
}

#[derive(Clone, Copy, Debug)]
struct Line {
    anchor: f64,
    period: f64,
    /// Sum of squared distances of the beats from the line.
    error: f64,
    count: f64,
}

impl Sums {
    fn new(times: &[f64], supported: &[bool]) -> Sums {
        let mut s = Sums {
            n: vec![0.0],
            i: vec![0.0],
            ii: vec![0.0],
            t: vec![0.0],
            tt: vec![0.0],
            it: vec![0.0],
        };
        // Times are taken relative to the first beat to keep the sums small.
        let origin = times.first().copied().unwrap_or(0.0);
        for (index, (&time, &ok)) in times.iter().zip(supported).enumerate() {
            let w = if ok { 1.0 } else { 0.0 };
            let (i, t) = (index as f64, time - origin);
            s.n.push(s.n[index] + w);
            s.i.push(s.i[index] + w * i);
            s.ii.push(s.ii[index] + w * i * i);
            s.t.push(s.t[index] + w * t);
            s.tt.push(s.tt[index] + w * t * t);
            s.it.push(s.it[index] + w * i * t);
        }
        s
    }

    /// Supported beats in `from..to`.
    fn count(&self, from: usize, to: usize) -> f64 {
        self.n[to] - self.n[from]
    }

    /// The best line through the supported beats in `from..to`; the anchor is
    /// relative to the first beat's time.
    fn fit(&self, from: usize, to: usize) -> Option<Line> {
        let d = |v: &Vec<f64>| v[to] - v[from];
        let (n, i, ii, t, tt, it) =
            (d(&self.n), d(&self.i), d(&self.ii), d(&self.t), d(&self.tt), d(&self.it));
        let spread = n * ii - i * i;
        if n < 2.0 || spread <= 0.0 {
            return None;
        }
        let period = (n * it - i * t) / spread;
        let anchor = (t - period * i) / n;
        let error = (tt - anchor * t - period * it).max(0.0);
        Some(Line { anchor, period, error, count: n })
    }
}

/// A run of beats, starting with beat number `from`, that one steady tempo
/// describes.
#[derive(Clone, Copy, Debug)]
struct Stretch {
    from: usize,
    /// Time of (the grid's idea of) beat `from`.
    start_s: f64,
    period_s: f64,
}

/// Describe the beats as as few steady stretches as fit them well.
fn fit_stretches(times: &[f64], supported: &[bool]) -> Vec<Stretch> {
    let sums = Sums::new(times, supported);
    let origin = times[0];
    let mut ranges = vec![(0usize, times.len())];
    let mut done = Vec::new();

    while let Some((from, to)) = ranges.pop() {
        let Some(line) = sums.fit(from, to) else {
            continue;
        };
        let rms = (line.error / line.count).sqrt();
        let may_split = rms > STEADY_TOLERANCE_S
            && line.count >= (2 * MIN_SEGMENT_BEATS) as f64
            && done.len() + ranges.len() + 2 <= MAX_SEGMENTS;
        let split = if may_split { best_split(&sums, from, to, line.error) } else { None };
        match split {
            Some(at) => {
                // Later part first, so that the earlier part is handled next.
                ranges.push((at, to));
                ranges.push((from, at));
            }
            None => done.push(Stretch {
                from,
                start_s: origin + line.anchor + line.period * from as f64,
                period_s: line.period,
            }),
        }
    }
    done.sort_by_key(|s| s.from);
    done
}

/// Where to cut `from..to` in two so that two lines fit much better than
/// one, if anywhere.
fn best_split(sums: &Sums, from: usize, to: usize, whole_error: f64) -> Option<usize> {
    let mut best: Option<(usize, f64)> = None;
    for at in from + 1..to {
        if sums.count(from, at) < MIN_SEGMENT_BEATS as f64
            || sums.count(at, to) < MIN_SEGMENT_BEATS as f64
        {
            continue;
        }
        let (Some(left), Some(right)) = (sums.fit(from, at), sums.fit(at, to)) else {
            continue;
        };
        let error = left.error + right.error;
        if best.is_none_or(|(_, e)| error < e) {
            best = Some((at, error));
        }
    }
    best.filter(|&(_, error)| error < whole_error * 0.5).map(|(at, _)| at)
}

/// Turn the stretches into tempo segments that together cover the track.
fn to_tempo_map(stretches: &[Stretch], times: &[f64], duration_s: f64) -> TempoMap {
    let mut segments = Vec::new();
    for (k, stretch) in stretches.iter().enumerate() {
        if stretch.period_s <= 0.0 {
            continue;
        }
        // A stretch's grid runs from half a beat before its first beat to
        // half a beat before the next stretch's first; the first and last
        // reach to the ends of the track.
        let from_s = if k == 0 { 0.0 } else { times[stretch.from] - stretch.period_s / 2.0 };
        let to_s = match stretches.get(k + 1) {
            Some(next) => times[next.from] - next.period_s / 2.0,
            None => duration_s,
        };
        let segment = segment_between(60.0 / stretch.period_s, stretch.start_s, from_s, to_s);
        if segment.beats > 0 {
            segments.push(segment);
        }
    }
    TempoMap { segments }
}

/// Guess which beat of four is the ONE: the one on which, over the track,
/// most new bass appears.
///
/// Bass lines and chords tend to change on the ONE. The measure compares the
/// bass content of each whole beat with the beat before it, so a kick drum
/// that is the same on every beat cancels out, and so does the snare or clap
/// on two and four, which is often the loudest hit but sits above the bass.
fn guess_bars(mono: &[f32], sample_rate: u32, tempo: &TempoMap) -> (BarGrid, f32) {
    const BEATS_PER_BAR: usize = 4;
    let unknown = |one_s: f64| {
        (BarGrid { beats_per_bar: BEATS_PER_BAR as u32, one_s, edited_by_user: false }, 0.0)
    };
    let beats: Vec<f64> = tempo.beat_times().collect();
    let first = beats.first().copied().unwrap_or(0.0);

    // Long windows: bass notes a tone apart must land in different bins.
    let window = 8192 * ((sample_rate as f64 / 48_000.0).ceil() as usize).next_power_of_two();
    let spec = Spectrogram::new(mono, sample_rate, window, window / 4, BASS_TOP_HZ);
    let lowest = (BASS_BOTTOM_HZ / spec.bin_hz()).ceil() as usize;
    if spec.frames() == 0 || lowest >= spec.bins || beats.len() < 2 * BEATS_PER_BAR {
        return unknown(first);
    }
    let width = spec.bins - lowest;

    // The average bass spectrum of each beat, from one beat to the next.
    let mut profiles = vec![0.0f32; beats.len() * width];
    let mut counts = vec![0u32; beats.len()];
    let mut beat = 0;
    for frame in 0..spec.frames() {
        let t = spec.centre_s(frame);
        while beat + 1 < beats.len() && t >= beats[beat + 1] {
            beat += 1;
        }
        if t < beats[beat] {
            continue;
        }
        let profile = &mut profiles[beat * width..(beat + 1) * width];
        for (sum, &mag) in profile.iter_mut().zip(&spec.frame(frame)[lowest..]) {
            *sum += (1.0 + BASS_COMPRESSION * mag).ln();
        }
        counts[beat] += 1;
    }
    for (beat, &count) in counts.iter().enumerate() {
        if count > 0 {
            for v in &mut profiles[beat * width..(beat + 1) * width] {
                *v /= count as f32;
            }
        }
    }

    let mut weight = [0.0f64; BEATS_PER_BAR];
    for beat in 1..beats.len() {
        if counts[beat] == 0 || counts[beat - 1] == 0 {
            continue;
        }
        let now = &profiles[beat * width..(beat + 1) * width];
        let before = &profiles[(beat - 1) * width..beat * width];
        let new_bass: f32 = now.iter().zip(before).map(|(n, b)| (n - b).max(0.0)).sum();
        weight[beat % BEATS_PER_BAR] += new_bass as f64;
    }

    let best = (0..BEATS_PER_BAR).max_by(|&a, &b| weight[a].total_cmp(&weight[b])).unwrap_or(0);
    if weight[best] <= 0.0 {
        return unknown(first);
    }
    let runner_up =
        (0..BEATS_PER_BAR).filter(|&p| p != best).map(|p| weight[p]).fold(0.0, f64::max);
    let confidence = (1.0 - runner_up / weight[best]).clamp(0.0, 1.0);
    let one_s = tempo.beat_time(best).unwrap_or(first);
    (BarGrid { beats_per_bar: BEATS_PER_BAR as u32, one_s, edited_by_user: false }, confidence as f32)
}
