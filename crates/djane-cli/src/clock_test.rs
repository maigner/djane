//! Measure how evenly the MIDI clock arrives: send it out of a MIDI output
//! and time it coming back in, through a cable from that output to an
//! input, or through a virtual port inside the computer.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use clap::Args;
use djane_engine::{BeatGrid, Command, DeckId, Engine, GridSegment, Shared, Track, now_ns};
use djane_midi::ClockOut;
use midir::os::unix::VirtualInput;
use midir::{Ignore, MidiInput, MidiInputConnection};

use crate::midi::{input_port_names, output_port_names};

const CLIENT_NAME: &str = "djane clock-test";
const VIRTUAL_PORT: &str = "djane clock-test";
const RATE: u32 = 44_100;
const BUFFER: usize = 256;
/// Time given to the clock to settle before measuring, in seconds.
const SETTLE_S: f64 = 2.0;

#[derive(Args)]
pub struct ClockTestArgs {
    /// MIDI output to send the clock to: any part of its name. Whatever is
    /// connected there gets clock ticks (no Start or Stop)
    #[arg(long)]
    out: Option<String>,

    /// MIDI input the clock comes back on, by a cable from that output.
    /// Default: the input with the same name as --out
    #[arg(long = "in")]
    input: Option<String>,

    /// Go through a virtual MIDI port inside this computer instead of a
    /// cable: measures the app and the system, not an interface
    #[arg(long = "virtual")]
    virtual_port: bool,

    /// Tempo of the clock
    #[arg(long, default_value_t = 126.0)]
    bpm: f64,

    /// How long to measure, in seconds
    #[arg(long, default_value_t = 20.0)]
    secs: f64,
}

/// Arrival times of clock ticks, in microseconds on the MIDI system's clock.
type Arrivals = Arc<Mutex<Vec<u64>>>;

fn note_ticks(arrivals: &Arrivals) -> impl FnMut(u64, &[u8], &mut ()) + Send + 'static {
    let arrivals = arrivals.clone();
    move |stamp_us, bytes, _| {
        if bytes.first() == Some(&0xF8)
            && let Ok(mut arrivals) = arrivals.lock()
        {
            arrivals.push(stamp_us);
        }
    }
}

fn find<'a>(names: &'a [String], part: &str, kind: &str) -> Result<&'a String> {
    let needle = part.to_lowercase();
    names.iter().find(|n| n.to_lowercase().contains(&needle)).ok_or_else(|| {
        anyhow!("no MIDI {kind} matches \"{part}\" (found: {})", names.join(", "))
    })
}

/// A deck playing a silent track with beats at `bpm`, computed in real
/// time the way an audio device would ask for it: what the clock follows.
fn play_a_deck(bpm: f64, stop: Arc<AtomicBool>) -> Result<(Arc<Shared>, std::thread::JoinHandle<()>)> {
    let (mut engine, mut ctl) = Engine::new(RATE);
    // Silence, long enough for the longest run.
    let track = Arc::new(Track { sample_rate: RATE, samples: vec![0.0; RATE as usize * 2 * 660] });
    let grid = BeatGrid::new(vec![GridSegment { start_s: 0.0, period_s: 60.0 / bpm, beats: 1_000_000 }], 4, 0)
        .context("no beat grid for this tempo")?;
    ctl.send(Command::Load { deck: DeckId::A, track });
    ctl.send(Command::SetGrid { deck: DeckId::A, grid: Some(Arc::new(grid)) });
    let mut out = vec![0.0f32; BUFFER * 2];
    engine.process(&mut out, 2);
    ctl.send(Command::SetPlaying { deck: DeckId::A, playing: true });
    let shared = ctl.shared().clone();

    let started_ns = now_ns() + 50_000_000;
    let thread = std::thread::spawn(move || {
        let _ctl = ctl;
        let mut frames = 0u64;
        while !stop.load(Ordering::Relaxed) {
            // Each buffer is computed 12 ms before it is heard.
            let heard_ns = started_ns + frames * 1_000_000_000 / RATE as u64;
            let compute_at = heard_ns.saturating_sub(12_000_000);
            let now = now_ns();
            if now < compute_at {
                std::thread::sleep(Duration::from_nanos(compute_at - now));
            }
            engine.set_heard_time(Some(heard_ns));
            engine.process(&mut out, 2);
            frames += BUFFER as u64;
        }
    });
    Ok((shared, thread))
}

pub fn run(args: ClockTestArgs) -> Result<()> {
    if !(30.0..=300.0).contains(&args.bpm) {
        bail!("--bpm must be between 30 and 300");
    }
    if !(1.0..=600.0).contains(&args.secs) {
        bail!("--secs must be between 1 and 600");
    }
    let arrivals: Arrivals = Arc::default();

    // Where the clock comes back in.
    let (out_name, in_name, _listening): (String, String, MidiInputConnection<()>) = if args.virtual_port {
        let mut input = MidiInput::new(CLIENT_NAME).context("cannot open the MIDI system")?;
        input.ignore(Ignore::None);
        let port = input
            .create_virtual(VIRTUAL_PORT, note_ticks(&arrivals), ())
            .map_err(|e| anyhow!("cannot create a virtual MIDI port: {e}"))?;
        (VIRTUAL_PORT.into(), "a virtual port".into(), port)
    } else {
        let Some(out_part) = &args.out else {
            bail!(
                "say where to send the clock with --out <name> (outputs: {}), or use --virtual",
                output_port_names()?.join(", ")
            );
        };
        let outputs = output_port_names()?;
        let out_name = find(&outputs, out_part, "output")?.clone();
        let inputs = input_port_names()?;
        let in_name = find(&inputs, args.input.as_deref().unwrap_or(out_part), "input")?.clone();
        let mut input = MidiInput::new(CLIENT_NAME).context("cannot open the MIDI system")?;
        input.ignore(Ignore::None);
        let port = input
            .ports()
            .into_iter()
            .find(|p| input.port_name(p).is_ok_and(|n| djane_midi::port_name(&n) == in_name))
            .with_context(|| format!("MIDI input \"{in_name}\" disappeared"))?;
        let connection = input
            .connect(&port, "djane-clock-test", note_ticks(&arrivals), ())
            .map_err(|e| anyhow!("cannot listen to \"{in_name}\": {e}"))?;
        (out_name, format!("\"{in_name}\""), connection)
    };

    let stop = Arc::new(AtomicBool::new(false));
    let (shared, player) = play_a_deck(args.bpm, stop.clone())?;
    let mut clock = ClockOut::start(shared);
    clock.set_ports(vec![out_name.clone()]);
    // A port made a moment ago may take a moment to show up.
    for _ in 0..40 {
        clock.refresh_ports();
        if !clock.open_ports().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if clock.open_ports().is_empty() {
        stop.store(true, Ordering::Relaxed);
        let why = clock.error.as_ref().map(|e| format!(": {e}")).unwrap_or_default();
        bail!("cannot send to \"{out_name}\"{why}");
    }

    println!(
        "Clock at {:.2} BPM out of \"{out_name}\", back in on {in_name}, for {:.0} s…",
        args.bpm, args.secs
    );
    std::thread::sleep(Duration::from_secs_f64(SETTLE_S));
    if let Ok(mut arrivals) = arrivals.lock() {
        arrivals.clear();
    }
    clock.take_worst_lateness_s();
    std::thread::sleep(Duration::from_secs_f64(args.secs));
    let stamps = arrivals.lock().map(|a| a.clone()).unwrap_or_default();
    let sent_late_s = clock.take_worst_lateness_s();
    drop(clock);
    stop.store(true, Ordering::Relaxed);
    let _ = player.join();

    if stamps.len() < 3 {
        bail!(
            "{} clock ticks came back. Is there a cable from the output to the input?",
            stamps.len()
        );
    }
    print!("{}", report(&stamps, args.bpm, args.secs, sent_late_s));
    Ok(())
}

/// The figures, from the arrival times of the ticks in microseconds.
fn report(stamps_us: &[u64], bpm: f64, secs: f64, sent_late_s: f64) -> String {
    use std::fmt::Write;
    let expected_ms = 60_000.0 / bpm / 24.0;
    let times_ms: Vec<f64> = stamps_us.iter().map(|t| (*t - stamps_us[0]) as f64 / 1000.0).collect();
    let gaps: Vec<f64> = times_ms.windows(2).map(|w| w[1] - w[0]).collect();
    let mean = gaps.iter().sum::<f64>() / gaps.len() as f64;
    let off: Vec<f64> = gaps.iter().map(|g| (g - expected_ms).abs()).collect();
    let worst = off.iter().copied().fold(0.0, f64::max);
    let typical = (gaps.iter().map(|g| (g - mean).powi(2)).sum::<f64>() / gaps.len() as f64).sqrt();
    let within = |limit: f64| off.iter().filter(|o| **o < limit).count() as f64 * 100.0 / off.len() as f64;

    // How far each tick is from where a perfectly even clock at the mean
    // tempo would have put it: what a sampler counting ticks drifts by.
    let n = times_ms.len() as f64;
    let mean_time = times_ms.iter().sum::<f64>() / n;
    let mean_index = (n - 1.0) / 2.0;
    let wander = times_ms
        .iter()
        .enumerate()
        .map(|(i, t)| ((t - mean_time) - (i as f64 - mean_index) * mean).abs())
        .fold(0.0, f64::max);

    let mut text = String::new();
    let _ = writeln!(text, "  ticks received      {} (about {:.0} expected)", stamps_us.len(), secs * 1000.0 / expected_ms);
    let _ = writeln!(
        text,
        "  mean gap            {mean:.4} ms (expected {expected_ms:.4} ms: {:+.0} parts per million)",
        ((mean / expected_ms - 1.0) * 1e6).round() + 0.0
    );
    let _ = writeln!(text, "  gaps off by         {typical:.3} ms typically, {worst:.3} ms at worst");
    let _ = writeln!(
        text,
        "  gaps within         0.1 ms: {:.1} %   0.25 ms: {:.1} %   0.5 ms: {:.1} %   1 ms: {:.1} %",
        within(0.1),
        within(0.25),
        within(0.5),
        within(1.0)
    );
    let _ = writeln!(text, "  ticks off an even line by at most {wander:.3} ms");
    let _ = writeln!(text, "  sent late by        {:.3} ms at most", sent_late_s * 1000.0);
    let _ = writeln!(
        text,
        "{}",
        if worst < 1.0 { "Goal met: every gap within 1 ms." } else { "Goal NOT met: gaps off by 1 ms or more." }
    );
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_report_measures_gaps() {
        // 126 BPM: a tick every 19 841.27 µs. Even, but for one tick 300 µs late.
        let mut stamps: Vec<u64> = (0..200).map(|i| 5_000_000 + (i as f64 * 19_841.27) as u64).collect();
        stamps[100] += 300;
        let text = report(&stamps, 126.0, 4.0, 0.00005);
        assert!(text.contains("ticks received      200"), "{text}");
        assert!(text.contains("0.30") && text.contains("ms at worst"), "{text}");
        assert!(text.contains("0.1 ms: 99.0 %"), "{text}");
        assert!(text.contains("Goal met"), "{text}");
        assert!(text.contains("sent late by        0.050 ms"), "{text}");

        stamps[150] += 1500;
        assert!(report(&stamps, 126.0, 4.0, 0.0).contains("Goal NOT met"));
    }
}
