//! Prints how the steady-grid fit sees a track, window by window:
//!
//! ```text
//! cargo run -p djane-analysis --example rhythm_debug -- track.mp3
//! ```

use djane_analysis::decode::decode_file;
use djane_analysis::lattice::{fit_lattice_with_report, onsets};
use djane_analysis::onset::onset_envelope;
use djane_analysis::tempo::tempo_curve;

fn main() {
    for path in std::env::args().skip(1) {
        let track = decode_file(path.as_ref()).expect("cannot decode");
        let env = onset_envelope(&track.samples, track.sample_rate);
        let curve = env.beat_curve();
        let Some(periods) = tempo_curve(&curve, env.rate) else {
            println!("{path}: no tempo");
            continue;
        };
        let mut sorted = periods.clone();
        sorted.sort_by(f32::total_cmp);
        let typical = sorted[sorted.len() / 2] as f64 / env.rate;
        let peaks = onsets(&curve, &env);
        let period_at = |t: f64| {
            let frame = env.index_of(t).clamp(0.0, (periods.len() - 1) as f64) as usize;
            periods[frame] as f64 / env.rate
        };
        let mut rows = Vec::new();
        let lattice = fit_lattice_with_report(&peaks, typical, &period_at, &mut |w| rows.push(w));
        println!("{path}");
        println!("  tempo curve: typical {:.2} BPM, range {:.1}..{:.1}", 60.0 / typical,
            60.0 * env.rate / *sorted.last().unwrap() as f64, 60.0 * env.rate / sorted[0] as f64);
        match lattice {
            Some(l) => println!("  grid: {:.3} BPM, steadiness {:.2}", 60.0 / l.period_s, l.steadiness),
            None => println!("  grid: none"),
        }
        for w in rows {
            println!("  {:6.1}s weight {:6.1} strength {:4.1} apart {:5.1} ms local {:6.2} BPM  {}",
                w.start_s, w.weight, w.strength, w.apart_s * 1000.0, 60.0 / period_at(w.start_s + 4.0),
                match w.verdict { 1 => "agrees", -1 => "DISAGREES", _ => "-" });
        }
    }
}
