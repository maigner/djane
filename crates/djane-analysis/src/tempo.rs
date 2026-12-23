//! Tempo estimation: how long a beat is, at each point of the track, found
//! from how the onset envelope repeats.


/// The range of tempi considered. A track outside it comes out at half or
/// double its tempo.
pub const MIN_BPM: f64 = 60.0;
pub const MAX_BPM: f64 = 200.0;

/// Tempi near this are preferred when the envelope repeats equally well at,
/// say, 70 and 140 BPM.
const PREFERRED_BPM: f64 = 120.0;
/// How quickly that preference falls off, in octaves.
const PREFERENCE_WIDTH: f64 = 1.0;
/// Tempo is estimated over windows of this length, this far apart.
const WINDOW_S: f64 = 12.0;
const WINDOW_STEP_S: f64 = 3.0;
/// Penalty for the tempo changing from one window to the next, per squared
/// octave of change. Keeps the estimate from jumping between a tempo and its
/// half or double while allowing real changes.
const CHANGE_PENALTY: f64 = 20.0;

/// How well the envelope matches itself shifted by each lag, for lags up to
/// `max_lag`, averaged over the terms that overlap.
fn autocorrelation(env: &[f32], max_lag: usize) -> Vec<f64> {
    (0..=max_lag)
        .map(|lag| {
            if lag >= env.len() {
                return 0.0;
            }
            let terms = env.len() - lag;
            let sum: f64 =
                env[..terms].iter().zip(&env[lag..]).map(|(&a, &b)| a as f64 * b as f64).sum();
            sum / terms as f64
        })
        .collect()
}

fn preference(bpm: f64) -> f64 {
    let octaves = (bpm / PREFERRED_BPM).log2() / PREFERENCE_WIDTH;
    (-0.5 * octaves * octaves).exp()
}

/// For each candidate lag in `lo..=hi`: how strongly the window suggests a
/// beat of that many frames, scaled so the best candidate is 1.
fn candidate_scores(env: &[f32], lo: usize, hi: usize, rate: f64) -> Vec<f64> {
    let acf = autocorrelation(env, 4 * hi + 1);
    let mut scores: Vec<f64> = (lo..=hi)
        .map(|lag| {
            // A true beat length repeats at two, three and four times the
            // lag as well. One and a half beats, a common false candidate in
            // syncopated music, repeats well only at every second multiple.
            let at = |multiple: usize| {
                let centre = multiple * lag;
                acf[centre - 1].max(acf[centre]).max(acf[centre + 1])
            };
            let strength = acf[lag] + at(2) / 2.0 + at(3) / 3.0 + at(4) / 4.0;
            strength.max(0.0) * preference(60.0 * rate / lag as f64)
        })
        .collect();
    let best = scores.iter().cloned().fold(0.0, f64::max);
    if best > 0.0 {
        for s in &mut scores {
            *s /= best;
        }
    }
    scores
}

/// The beat period, in envelope frames, at every frame of the onset curve
/// `env` (which has `rate` values per second). `None` when there is no
/// rhythm to find (silence, or too short).
pub fn tempo_curve(env: &[f32], rate: f64) -> Option<Vec<f32>> {
    let lo = (rate * 60.0 / MAX_BPM).floor() as usize;
    let hi = (rate * 60.0 / MIN_BPM).ceil() as usize;
    let n = env.len();
    if n < 4 * hi || lo < 2 {
        return None;
    }

    let window = ((WINDOW_S * rate) as usize).min(n);
    let step = (WINDOW_STEP_S * rate) as usize;
    let mut starts: Vec<usize> = (0..=(n - window)).step_by(step.max(1)).collect();
    if starts.last() != Some(&(n - window)) {
        starts.push(n - window);
    }

    let scores: Vec<Vec<f64>> =
        starts.iter().map(|&s| candidate_scores(&env[s..s + window], lo, hi, rate)).collect();
    if scores.iter().all(|w| w.iter().all(|&s| s == 0.0)) {
        return None;
    }

    // Find the best path of lags through the windows: each window votes for
    // its lags, and changing lag between windows costs.
    let lags = hi - lo + 1;
    let octave: Vec<f64> = (lo..=hi).map(|lag| (lag as f64).log2()).collect();
    let mut total = scores[0].clone();
    let mut came_from: Vec<Vec<usize>> = Vec::with_capacity(scores.len());
    for window_scores in &scores[1..] {
        let mut next = vec![0.0; lags];
        let mut back = vec![0usize; lags];
        for j in 0..lags {
            let (mut best, mut best_i) = (f64::NEG_INFINITY, 0);
            for i in 0..lags {
                let change = octave[j] - octave[i];
                let value = total[i] - CHANGE_PENALTY * change * change;
                if value > best {
                    (best, best_i) = (value, i);
                }
            }
            next[j] = best + window_scores[j];
            back[j] = best_i;
        }
        total = next;
        came_from.push(back);
    }
    let mut choice = (0..lags).max_by(|&a, &b| total[a].total_cmp(&total[b]))?;
    let mut path = vec![choice; scores.len()];
    for (w, back) in came_from.iter().enumerate().rev() {
        choice = back[choice];
        path[w] = choice;
    }

    // Refine each window's lag to a fraction of a frame from the scores
    // either side of it.
    let periods: Vec<f64> = path
        .iter()
        .zip(&scores)
        .map(|(&j, s)| {
            let mut lag = (lo + j) as f64;
            if j > 0 && j + 1 < lags {
                let (a, b, c) = (s[j - 1], s[j], s[j + 1]);
                let curve = a - 2.0 * b + c;
                if curve < 0.0 {
                    lag += (0.5 * (a - c) / curve).clamp(-0.5, 0.5);
                }
            }
            lag
        })
        .collect();

    // Spread the per-window periods over the frames, gliding between window
    // centres.
    let centres: Vec<f64> = starts.iter().map(|&s| s as f64 + window as f64 / 2.0).collect();
    let mut curve = Vec::with_capacity(n);
    let mut w = 0;
    for frame in 0..n {
        let x = frame as f64;
        while w + 1 < centres.len() && x > centres[w + 1] {
            w += 1;
        }
        let period = if w + 1 >= centres.len() || x <= centres[w] {
            periods[w]
        } else {
            let t = (x - centres[w]) / (centres[w + 1] - centres[w]);
            periods[w] + (periods[w + 1] - periods[w]) * t
        };
        curve.push(period as f32);
    }
    Some(curve)
}
