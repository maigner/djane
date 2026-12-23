//! Fitting one steady beat grid to a track's onsets.
//!
//! Most dance music runs at one tempo from start to end. For such a track a
//! single period and phase, fitted to all its onsets at once, gives a far
//! better grid than following the beats one by one: breakdowns without drums
//! cannot pull it off course, and the tempo comes out precise enough for the
//! grid to stay on the beat over the whole track.

use crate::onset::OnsetEnvelope;

/// Onset peaks below this (in standard deviations of the curve) are ignored.
const MIN_PEAK: f32 = 0.3;
/// How far around the estimated beat length the exact one is looked for.
const SEARCH_RANGE: f64 = 0.03;
/// An onset this close to a grid line belongs to it.
const ON_GRID_S: f64 = 0.03;
/// The track is checked for steadiness in windows of this length.
const WINDOW_S: f64 = 8.0;
/// Resolution of the phase search.
const PHASE_STEP_S: f64 = 0.002;
/// A stretch of the track has a rhythm at some beat length when its onsets
/// gather at one position in the beat this many times more densely than
/// they would if spread evenly. Busy music with onsets on every sixteenth
/// reaches about 2; onsets folded at a wrong beat length stay near 1.
const CLEAR_RHYTHM: f64 = 1.4;

/// A moment where new sound starts, and how strongly.
#[derive(Clone, Copy, Debug)]
pub struct Onset {
    pub time_s: f64,
    pub weight: f64,
}

/// The peaks of an onset curve, located to a fraction of a frame.
pub fn onsets(curve: &[f32], env: &OnsetEnvelope) -> Vec<Onset> {
    let mut found = Vec::new();
    for i in 1..curve.len().saturating_sub(1) {
        let (a, b, c) = (curve[i - 1], curve[i], curve[i + 1]);
        if b < MIN_PEAK || b <= a || b < c {
            continue;
        }
        // The top of the parabola through the three points.
        let bend = a - 2.0 * b + c;
        let shift = if bend < 0.0 { (0.5 * (a - c) / bend).clamp(-0.5, 0.5) } else { 0.0 };
        found.push(Onset { time_s: env.time_of(i as f64 + shift as f64), weight: b as f64 });
    }
    found
}

/// A steady grid: a beat every `period_s` seconds, one of them at `phase_s`.
#[derive(Clone, Copy, Debug)]
pub struct Lattice {
    pub period_s: f64,
    pub phase_s: f64,
    /// 0..1: the share of the track's rhythm that agrees with this grid. A
    /// track that changes tempo scores low.
    pub steadiness: f32,
}

/// How well the onsets line up at beat length `period`: the size of the sum
/// of all onsets, each turned by its position within the beat. Onsets that
/// repeat every beat add up; anything else cancels. Half-beat repetition
/// (off-beat hats) is counted too, at half weight.
fn alignment(onsets: &[Onset], period: f64) -> f64 {
    let (mut x1, mut y1, mut x2, mut y2) = (0.0, 0.0, 0.0, 0.0);
    for onset in onsets {
        let angle = std::f64::consts::TAU * onset.time_s / period;
        let (sin, cos) = angle.sin_cos();
        x1 += onset.weight * cos;
        y1 += onset.weight * sin;
        // The double angle, from the single one.
        x2 += onset.weight * (cos * cos - sin * sin);
        y2 += onset.weight * (2.0 * sin * cos);
    }
    x1.hypot(y1) + 0.5 * x2.hypot(y2)
}

/// The position within the beat (0..period) where most onset weight sits,
/// and how much sits there.
fn best_phase(onsets: &[Onset], period: f64) -> (f64, f64) {
    let bins = ((period / PHASE_STEP_S).ceil() as usize).max(8);
    let mut histogram = vec![0.0f64; bins];
    for onset in onsets {
        let position = onset.time_s.rem_euclid(period) / period;
        histogram[((position * bins as f64) as usize).min(bins - 1)] += onset.weight;
    }
    // Onsets near a grid line count for it, less the further away they are.
    let reach = (ON_GRID_S / PHASE_STEP_S) as isize;
    let (mut best, mut best_score) = (0usize, -1.0f64);
    for bin in 0..bins {
        let mut score = 0.0;
        for offset in -reach..=reach {
            let neighbour = (bin as isize + offset).rem_euclid(bins as isize) as usize;
            score += histogram[neighbour] * (1.0 - offset.abs() as f64 / (reach + 1) as f64);
        }
        if score > best_score {
            (best, best_score) = (bin, score);
        }
    }
    ((best as f64 + 0.5) / bins as f64 * period, best_score)
}

/// Distance from `time` to the nearest grid line, and that line's number.
fn to_grid(time: f64, period: f64, phase: f64) -> (f64, f64) {
    let number = ((time - phase) / period).round();
    (time - phase - number * period, number)
}

/// How strongly the onsets gather at one position in the beat, compared
/// with being spread evenly (1.0), and where that position is.
fn concentration(onsets: &[Onset], period: f64) -> (f64, f64) {
    let weight: f64 = onsets.iter().map(|o| o.weight).sum();
    if weight <= 0.0 {
        return (0.0, 0.0);
    }
    let (phase, score) = best_phase(onsets, period);
    // What an even spread would score: the share of the beat that the
    // "near a grid line" window covers.
    let even = weight * ON_GRID_S / period;
    (phase, score / even)
}

/// Fit a steady grid to `onsets`, given a first idea of the beat length.
/// `local_period_s` tells the beat length the tempo estimate found around a
/// given time; it is used to tell a breakdown from a change of tempo.
/// `None` if there is too little to go by.
pub fn fit_lattice(
    onsets: &[Onset],
    period_guess_s: f64,
    local_period_s: &dyn Fn(f64) -> f64,
) -> Option<Lattice> {
    fit_lattice_with_report(onsets, period_guess_s, local_period_s, &mut |_| {})
}

/// One window of the steadiness check, for diagnosis.
#[derive(Clone, Copy, Debug)]
pub struct WindowReport {
    pub start_s: f64,
    pub weight: f64,
    /// How strongly the window's onsets gather at the grid's beat length.
    pub strength: f64,
    /// Distance of the window's own best phase from the grid, in seconds.
    pub apart_s: f64,
    /// +1 agrees, −1 disagrees, 0 counts neither way.
    pub verdict: i8,
}

/// [`fit_lattice`], reporting each window of the steadiness check.
pub fn fit_lattice_with_report(
    onsets: &[Onset],
    period_guess_s: f64,
    local_period_s: &dyn Fn(f64) -> f64,
    report: &mut dyn FnMut(WindowReport),
) -> Option<Lattice> {
    if onsets.len() < 16 || period_guess_s <= 0.0 {
        return None;
    }
    let span = onsets.last()?.time_s - onsets.first()?.time_s;
    if span < 8.0 * period_guess_s {
        return None;
    }

    // The beat length: scan around the guess. The alignment's peak is about
    // period/span wide (relative), so step in eighths of that, then once
    // more, finer, around the best.
    let coarse = period_guess_s * (period_guess_s / span) / 8.0;
    let scan = |centre: f64, half_width: f64, step: f64| -> f64 {
        let steps = (half_width / step).ceil() as i64;
        let mut best = (centre, f64::NEG_INFINITY);
        for k in -steps..=steps {
            let period = centre + k as f64 * step;
            let score = alignment(onsets, period);
            if score > best.1 {
                best = (period, score);
            }
        }
        best.0
    };
    let mut period = scan(period_guess_s, period_guess_s * SEARCH_RANGE, coarse);
    period = scan(period, coarse, coarse / 16.0);

    let (mut phase, _) = best_phase(onsets, period);

    // Polish both with a straight-line fit through the onsets that sit on
    // the grid: time = phase + number · period.
    for _ in 0..3 {
        let (mut w, mut n, mut nn, mut t, mut nt) = (0.0, 0.0, 0.0, 0.0, 0.0);
        let origin = onsets[0].time_s;
        for onset in onsets {
            let (distance, number) = to_grid(onset.time_s, period, phase);
            if distance.abs() > ON_GRID_S {
                continue;
            }
            let time = onset.time_s - origin;
            w += onset.weight;
            n += onset.weight * number;
            nn += onset.weight * number * number;
            t += onset.weight * time;
            nt += onset.weight * number * time;
        }
        let spread = w * nn - n * n;
        if w <= 0.0 || spread <= 0.0 {
            break;
        }
        let fitted = (w * nt - n * t) / spread;
        // A fit that wanders off was fed too few onsets; keep what we had.
        if (fitted / period - 1.0).abs() > 0.01 {
            break;
        }
        phase = origin + (t - fitted * n) / w;
        period = fitted;
    }

    // Steadiness: window by window, does the rhythm sit on this grid?
    //
    // For each window, find where in the beat its onsets gather most. If
    // that is on the grid lines (or exactly between them, as off-beats are)
    // the window agrees, provided it has a rhythm at all. If it is somewhere
    // else, and the window has a rhythm at the tempo estimated for that part
    // of the track, it disagrees: another phase, or another tempo. Windows
    // without a rhythm, such as breakdowns, count neither way.
    let (mut agreeing, mut disagreeing) = (0.0f64, 0.0f64);
    let grid_position = phase.rem_euclid(period);
    let mut start = 0;
    while start < onsets.len() {
        let window_start = onsets[start].time_s;
        let end = start + onsets[start..].partition_point(|o| o.time_s < window_start + WINDOW_S);
        let window = &onsets[start..end];
        start = end;
        let weight: f64 = window.iter().map(|o| o.weight).sum();

        let (local, strength) = concentration(window, period);
        let apart = (local - grid_position).rem_euclid(period);
        let apart = apart.min(period - apart);
        let on_grid = apart < ON_GRID_S || (apart - period / 2.0).abs() < ON_GRID_S;
        let mut entry = WindowReport { start_s: window_start, weight, strength, apart_s: apart, verdict: 0 };
        if on_grid {
            if strength >= CLEAR_RHYTHM {
                agreeing += weight;
                entry.verdict = 1;
            }
        } else {
            let guess = local_period_s(window_start + WINDOW_S / 2.0);
            let own = (-10..=10)
                .map(|k| guess * (1.0 + k as f64 * 0.002))
                .max_by(|&a, &b| alignment(window, a).total_cmp(&alignment(window, b)))
                .unwrap_or(guess);
            if guess > 0.0 && concentration(window, own).1 >= CLEAR_RHYTHM {
                disagreeing += weight;
                entry.verdict = -1;
            }
        }
        report(entry);
    }
    if agreeing + disagreeing <= 0.0 {
        return None;
    }
    let steadiness = (agreeing / (agreeing + disagreeing)) as f32;
    Some(Lattice { period_s: period, phase_s: phase, steadiness })
}
