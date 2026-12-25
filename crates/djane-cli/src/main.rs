//! Command-line tools for checking the hardware djane runs on.

mod analyze;
mod audio;
mod clock_test;
mod midi;
mod mix;
mod sources;

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use anyhow::{Result, bail};
use clap::{Args, Parser, Subcommand};
use cpal::traits::{DeviceTrait, HostTrait};
use cpal::{Device, SupportedStreamConfig};

use crate::sources::{Tone, ToneStep, TrackPlayer};

#[derive(Parser)]
#[command(name = "djane-cli", version, about = "Hardware checks for djane")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List audio output devices and MIDI ports
    Devices,
    /// Play a test tone on chosen outputs
    Tone(ToneArgs),
    /// Decode an audio file and play it on a stereo pair
    Play(PlayArgs),
    /// Measure tempo, beat grid and key of audio files
    Analyze(analyze::AnalyzeArgs),
    /// Run two files through the engine with a crossfader sweep, without the UI
    Mix(mix::MixArgs),
    /// Print incoming MIDI messages
    MidiMonitor(MidiMonitorArgs),
    /// Measure how evenly the MIDI clock arrives, through a cable from a
    /// MIDI output back to an input
    ClockTest(clock_test::ClockTestArgs),
}

#[derive(Args)]
pub(crate) struct OutputArgs {
    /// Output device: any part of its name. Default: the system output
    #[arg(short, long)]
    pub(crate) device: Option<String>,

    /// Sample rate in Hz. Default: the device's current rate. Asking for
    /// another rate switches the device to it
    #[arg(long)]
    pub(crate) rate: Option<u32>,

    /// Buffer size in frames. Default: the device's own choice
    #[arg(long)]
    pub(crate) buffer: Option<u32>,
}

#[derive(Args)]
struct ToneArgs {
    #[command(flatten)]
    output: OutputArgs,

    /// Outputs to sound: a pair such as 1/2 or 3/4, or a single output such as 3
    #[arg(short, long, default_value = "1/2")]
    out: Outputs,

    /// Step through the device's outputs one at a time (the first 8 at most),
    /// instead of using --out
    #[arg(long)]
    walk: bool,

    /// Tone frequency in Hz
    #[arg(long, default_value_t = 440.0, value_parser = positive)]
    freq: f64,

    /// Length in seconds (per output with --walk)
    #[arg(long, default_value_t = 2.0, value_parser = positive)]
    secs: f64,

    /// Level in dB relative to full scale (0 or below)
    #[arg(long, default_value_t = -12.0, allow_negative_numbers = true, value_parser = level)]
    level_db: f32,
}

/// A number given on the command line that has to be one: "nan" and "inf"
/// are numbers to the parser, and would be played as noise or for ever.
fn number(text: &str) -> Result<f64, String> {
    match text.trim().replace(',', ".").parse::<f64>() {
        Ok(value) if value.is_finite() => Ok(value),
        _ => Err(format!("\"{text}\" is not a number")),
    }
}

fn positive(text: &str) -> Result<f64, String> {
    number(text).and_then(|v| if v > 0.0 { Ok(v) } else { Err("must be more than 0".into()) })
}

fn not_negative(text: &str) -> Result<f64, String> {
    number(text).and_then(|v| if v >= 0.0 { Ok(v) } else { Err("must not be negative".into()) })
}

fn level(text: &str) -> Result<f32, String> {
    number(text).map(|v| v as f32)
}

#[derive(Args)]
struct PlayArgs {
    /// Audio file to play
    file: PathBuf,

    #[command(flatten)]
    output: OutputArgs,

    /// Stereo pair to play on, such as 1/2 or 3/4
    #[arg(short, long, default_value = "1/2")]
    out: Outputs,

    /// Where to start, in seconds
    #[arg(long, default_value_t = 0.0, value_parser = not_negative)]
    start: f64,

    /// How long to play, in seconds. Default: to the end
    #[arg(long, value_parser = positive)]
    secs: Option<f64>,

    /// Level change in dB (0 or below)
    #[arg(long, default_value_t = 0.0, allow_negative_numbers = true, value_parser = level)]
    level_db: f32,
}

#[derive(Args)]
struct MidiMonitorArgs {
    /// Input port: any part of its name. Default: all input ports
    #[arg(short, long)]
    port: Option<String>,

    /// Stop after this many seconds. Default: run until Enter is pressed
    #[arg(long, value_parser = positive)]
    secs: Option<f64>,

    /// Also print clock ticks and active-sensing messages
    #[arg(long)]
    realtime: bool,
}

/// One output or a stereo pair, as written on the interface (counted from 1).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Outputs {
    Single(usize),
    Pair(usize),
}

impl Outputs {
    /// Channel indices, counted from 0.
    fn channels(self) -> Vec<usize> {
        match self {
            Outputs::Single(n) => vec![n - 1],
            Outputs::Pair(left) => vec![left - 1, left],
        }
    }

    fn channels_needed(self) -> usize {
        match self {
            Outputs::Single(n) => n,
            Outputs::Pair(left) => left + 1,
        }
    }
}

impl FromStr for Outputs {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let number = |part: &str| -> Result<usize, String> {
            match part.trim().parse::<usize>() {
                Ok(n) if n >= 1 => Ok(n),
                _ => Err(format!("\"{part}\" is not an output number (outputs count from 1)")),
            }
        };
        match s.split_once(['/', '-']) {
            None => Ok(Outputs::Single(number(s)?)),
            Some((left, right)) => {
                let (left, right) = (number(left)?, number(right)?);
                if left % 2 == 1 && right == left + 1 {
                    Ok(Outputs::Pair(left))
                } else {
                    Err(format!("\"{s}\" is not a stereo pair (expected 1/2, 3/4, 5/6, …)"))
                }
            }
        }
    }
}

impl std::fmt::Display for Outputs {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Outputs::Single(n) => write!(f, "{n}"),
            Outputs::Pair(left) => write!(f, "{left}/{}", left + 1),
        }
    }
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Devices => devices(),
        Command::Tone(args) => tone(args),
        Command::Play(args) => play(args),
        Command::Analyze(args) => analyze::run(args),
        Command::Mix(args) => mix::run(args),
        Command::ClockTest(args) => clock_test::run(args),
        Command::MidiMonitor(args) => {
            midi::monitor(args.port.as_deref(), args.secs, args.realtime)
        }
    }
}

const STANDARD_RATES: [u32; 6] = [44_100, 48_000, 88_200, 96_000, 176_400, 192_000];

fn devices() -> Result<()> {
    let host = cpal::default_host();
    let default_id = host.default_output_device().and_then(|d| d.id().ok());

    println!("Audio outputs");
    let mut found = false;
    // The devices there are to choose from, and the system's default where
    // it is not one of them (on Linux, where it is no sound card).
    let mut devices = djane_audio::output_devices(&host)?;
    if let Some(default) = host.default_output_device()
        && !devices.iter().any(|d| d.id().ok() == default_id)
    {
        devices.insert(0, default);
    }
    for device in devices {
        let is_default = default_id.is_some() && device.id().ok() == default_id;
        let Ok(config) = device.default_output_config() else {
            // On Linux: a sound card a program is playing on.
            if cfg!(target_os = "linux") {
                found = true;
                println!("    {:<34} in use", djane_audio::device_name(&device));
            }
            continue;
        };
        found = true;
        println!(
            "  {} {:<34} {:>2} outputs  {:>6} Hz  {}",
            if is_default { "*" } else { " " },
            djane_audio::device_name(&device),
            config.channels(),
            config.sample_rate(),
            config.sample_format(),
        );

        if let Ok(ranges) = device.supported_output_configs() {
            let ranges: Vec<_> = ranges.collect();
            let rates: Vec<String> = STANDARD_RATES
                .iter()
                .filter(|&&r| ranges.iter().any(|c| c.contains_rate(r)))
                .map(u32::to_string)
                .collect();
            if !rates.is_empty() {
                println!("      rates: {}", rates.join(", "));
            }
        }
        println!(
            "      {}",
            if config.channels() >= 4 {
                "fits master + cue (master on 1/2, cue on 3/4)"
            } else {
                "stereo only (no separate cue output)"
            }
        );
    }
    if !found {
        println!("  (none)");
    } else {
        println!("  (* = system default)");
    }

    for (title, names) in
        [("MIDI inputs", midi::input_port_names()), ("MIDI outputs", midi::output_port_names())]
    {
        println!("\n{title}");
        match names {
            Ok(names) if names.is_empty() => println!("    (none)"),
            Ok(names) => names.iter().for_each(|n| println!("    {n}")),
            Err(e) => println!("    error: {e:#}"),
        }
    }
    Ok(())
}

fn open(output: &OutputArgs, min_channels: usize) -> Result<(Device, SupportedStreamConfig)> {
    let host = cpal::default_host();
    let device = djane_audio::find_output(&host, output.device.as_deref())?;
    let config = djane_audio::pick_config(&device, min_channels, output.rate)?;
    println!(
        "device: {} ({} outputs, {} Hz, {})",
        djane_audio::device_name(&device),
        config.channels(),
        config.sample_rate(),
        config.sample_format()
    );
    Ok((device, config))
}

fn gain_from_db(db: f32) -> Result<f32> {
    if db > 0.0 {
        bail!("--level-db must be 0 or below");
    }
    Ok(10f32.powf(db / 20.0))
}

fn print_report(report: &audio::StreamReport, sample_rate: u32) {
    println!(
        "buffer: up to {} frames per callback ({:.1} ms); stream errors: {}",
        report.max_callback_frames,
        report.max_callback_frames as f64 * 1000.0 / sample_rate as f64,
        report.stream_errors
    );
}

fn tone(args: ToneArgs) -> Result<()> {
    let amplitude = gain_from_db(args.level_db)?;
    if args.secs <= 0.0 || args.freq <= 0.0 {
        bail!("--secs and --freq must be positive");
    }
    let needed = if args.walk { 1 } else { args.out.channels_needed() };
    let (device, config) = open(&args.output, needed)?;
    let rate = config.sample_rate();
    let frames = (args.secs * rate as f64) as u64;

    // Each step has a label; silent gaps between outputs have none.
    let mut steps = Vec::new();
    let mut labels: Vec<Option<String>> = Vec::new();
    if args.walk {
        for ch in 0..(config.channels() as usize).min(8) {
            if ch > 0 {
                steps.push(ToneStep { channels: vec![], frames: rate as u64 / 4 });
                labels.push(None);
            }
            steps.push(ToneStep { channels: vec![ch], frames });
            labels.push(Some(format!("output {}", ch + 1)));
        }
    } else {
        steps.push(ToneStep { channels: args.out.channels(), frames });
        labels.push(Some(format!("output {}", args.out)));
    }

    let current = Arc::new(AtomicUsize::new(0));
    let source = Tone::new(steps, args.freq, amplitude, rate, current.clone());
    let mut announced = None;
    let report = audio::run(&device, &config, args.output.buffer, source, || {
        let step = current.load(Ordering::Relaxed);
        if announced != Some(step) {
            announced = Some(step);
            if let Some(Some(label)) = labels.get(step) {
                println!("  {} Hz on {label}", args.freq);
            }
        }
    })?;
    print_report(&report, rate);
    Ok(())
}

fn play(args: PlayArgs) -> Result<()> {
    let gain = gain_from_db(args.level_db)?;
    let Outputs::Pair(left) = args.out else {
        bail!("--out must be a stereo pair such as 1/2 or 3/4");
    };

    let started = Instant::now();
    let track = djane_analysis::decode::decode_file(&args.file)?;
    let decode_s = started.elapsed().as_secs_f64();
    println!(
        "decoded: {} at {} Hz, {:.0} MB in memory, in {:.2} s ({:.0}x real time)",
        clock(track.duration_s()),
        track.sample_rate,
        (track.samples.len() * 4) as f64 / 1e6,
        decode_s,
        track.duration_s() / decode_s
    );
    if track.skipped_packets > 0 {
        println!("note: {} damaged packets were skipped", track.skipped_packets);
    }
    if args.start >= track.duration_s() {
        bail!("--start is past the end of the file ({})", clock(track.duration_s()));
    }

    let (device, config) = open(&args.output, args.out.channels_needed())?;
    let rate = config.sample_rate();
    if rate != track.sample_rate {
        println!(
            "note: converting {} Hz to {rate} Hz (pass --rate {} to avoid the conversion)",
            track.sample_rate, track.sample_rate
        );
    }

    let track = Arc::new(track);
    let position = Arc::new(AtomicU64::new(0));
    let source = TrackPlayer::new(
        track.clone(),
        rate,
        left - 1,
        args.start,
        args.secs,
        gain,
        position.clone(),
    );

    println!("playing on output {}", args.out);
    let show_progress = std::io::stdout().is_terminal();
    let mut last_shown = u64::MAX;
    let report = audio::run(&device, &config, args.output.buffer, source, || {
        let second = position.load(Ordering::Relaxed) / track.sample_rate as u64;
        if show_progress && second != last_shown {
            last_shown = second;
            print!("\r  {} / {}", clock(second as f64), clock(track.duration_s()));
            std::io::stdout().flush().ok();
        }
    })?;
    if show_progress {
        println!();
    }
    print_report(&report, rate);
    Ok(())
}

/// Seconds as `m:ss`.
fn clock(seconds: f64) -> String {
    let whole = seconds as u64;
    format!("{}:{:02}", whole / 60, whole % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outputs_parse_as_written_on_the_interface() {
        assert_eq!("1/2".parse(), Ok(Outputs::Pair(1)));
        assert_eq!("3/4".parse(), Ok(Outputs::Pair(3)));
        assert_eq!("3-4".parse(), Ok(Outputs::Pair(3)));
        assert_eq!("3".parse(), Ok(Outputs::Single(3)));
        assert!("2/3".parse::<Outputs>().is_err());
        assert!("1/4".parse::<Outputs>().is_err());
        assert!("0".parse::<Outputs>().is_err());
        assert!("left".parse::<Outputs>().is_err());
    }

    #[test]
    fn outputs_map_to_zero_based_channels() {
        assert_eq!(Outputs::Pair(3).channels(), [2, 3]);
        assert_eq!(Outputs::Pair(3).channels_needed(), 4);
        assert_eq!(Outputs::Single(3).channels(), [2]);
        assert_eq!(Outputs::Single(3).channels_needed(), 3);
        assert_eq!(Outputs::Pair(3).to_string(), "3/4");
    }

    #[test]
    fn arguments_that_are_not_numbers_are_turned_away() {
        let parses = |args: &[&str]| Cli::try_parse_from([&["djane-cli"], args].concat()).is_ok();
        assert!(parses(&["tone", "--secs", "1.5", "--freq", "1000", "--level-db", "-20"]));
        assert!(parses(&["midi-monitor", "--secs", "3"]));
        // "nan" and "inf" are numbers to the parser: a tone of that length
        // never ends, one at that level is noise at full scale.
        for bad in ["nan", "inf", "-inf", "0", "-1", "soon"] {
            assert!(!parses(&["tone", "--secs", bad]), "tone --secs {bad}");
            assert!(!parses(&["tone", "--freq", bad]), "tone --freq {bad}");
            assert!(!parses(&["midi-monitor", "--secs", bad]), "midi-monitor --secs {bad}");
            assert!(!parses(&["mix", "a.mp3", "b.mp3", "--secs", bad]), "mix --secs {bad}");
            assert!(!parses(&["play", "a.mp3", "--secs", bad]), "play --secs {bad}");
        }
        for bad in ["nan", "inf", "-inf", "loud"] {
            assert!(!parses(&["tone", "--level-db", bad]), "tone --level-db {bad}");
            assert!(!parses(&["play", "a.mp3", "--level-db", bad]), "play --level-db {bad}");
            assert!(!parses(&["play", "a.mp3", "--start", bad]), "play --start {bad}");
        }
        assert!(!parses(&["play", "a.mp3", "--start", "-1"]));
        assert!(parses(&["play", "a.mp3", "--start", "0", "--level-db", "-3"]));
    }

    #[test]
    fn levels() {
        assert_eq!(gain_from_db(0.0).unwrap(), 1.0);
        assert!((gain_from_db(-6.0).unwrap() - 0.501).abs() < 0.001);
        assert!(gain_from_db(3.0).is_err());
    }
}
