//! `mix`: run the real engine on a device without the UI. Two files play on
//! the two decks while the crossfader sweeps from A to B and back, with deck
//! B on the cue bus. A check of the whole audio path, and of its load.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use clap::{Args, ValueEnum};
use djane_engine::{Command, DeckId, Engine, Routing, Track};

use crate::OutputArgs;

#[derive(Args)]
pub struct MixArgs {
    /// Audio file for deck A
    a: PathBuf,
    /// Audio file for deck B
    b: PathBuf,

    #[command(flatten)]
    output: OutputArgs,

    /// How long to run, in seconds
    #[arg(long, default_value_t = 20.0, value_parser = crate::positive)]
    secs: f64,

    /// Which bus goes to which outputs
    #[arg(long, value_enum, default_value_t = RoutingArg::MasterCue)]
    routing: RoutingArg,

    /// Speed change in percent: deck A is set this much faster, deck B this
    /// much slower
    #[arg(long, default_value_t = 0.0, allow_negative_numbers = true)]
    pitch: f64,

    /// Switch key-lock on, so that the speed change leaves the pitch alone
    #[arg(long)]
    key_lock: bool,

    /// Use key-lock's light setting instead of the better-sounding one
    #[arg(long)]
    light: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum RoutingArg {
    /// Master on 1/2, cue on 3/4
    MasterCue,
    /// Deck A on 1/2, deck B on 3/4
    TwoChannels,
    /// Master on 1/2 only
    Stereo,
}

fn load(path: &Path) -> Result<Arc<Track>> {
    let decoded = djane_analysis::decode::decode_file(path)?;
    Ok(Arc::new(Track { sample_rate: decoded.sample_rate, samples: decoded.samples }))
}

pub fn run(args: MixArgs) -> Result<()> {
    if args.secs <= 0.0 {
        bail!("--secs must be positive");
    }
    let (track_a, track_b) = (load(&args.a)?, load(&args.b)?);

    let host = djane_audio::cpal::default_host();
    let device = djane_audio::find_output(&host, args.output.device.as_deref())?;
    let wants_four = !matches!(args.routing, RoutingArg::Stereo);
    let (config, routing) = match djane_audio::pick_config(&device, 4, args.output.rate) {
        Ok(config) if wants_four => (config, args.routing),
        _ => {
            if wants_four {
                println!("note: this device has no outputs 3/4; playing the master on 1/2 only");
            }
            (djane_audio::pick_config(&device, 1, args.output.rate)?, RoutingArg::Stereo)
        }
    };
    let routing = match routing {
        RoutingArg::MasterCue => Routing::MasterCue,
        RoutingArg::TwoChannels => Routing::TwoChannels,
        RoutingArg::Stereo => Routing::Stereo,
    };

    let (mut engine, mut ctl) = Engine::new(config.sample_rate());
    if args.light {
        engine.set_key_lock_quality(djane_engine::KeyLockQuality::Light);
    }
    let engine = Arc::new(Mutex::new(engine));
    let buffer = args.output.buffer.or(Some(256));
    let stream = djane_audio::start_engine(&device, &config, buffer, engine)?;
    println!(
        "device: {} ({} outputs, {} Hz), routing: {routing:?}",
        stream.device_name, stream.channels, stream.sample_rate
    );

    ctl.send(Command::SetRouting(routing));
    ctl.send(Command::SetCrossfader(0.0));
    ctl.send(Command::Load { deck: DeckId::A, track: track_a });
    ctl.send(Command::Load { deck: DeckId::B, track: track_b });
    ctl.send(Command::SetCue { deck: DeckId::B, on: true });
    for (deck, sign) in [(DeckId::A, 1.0), (DeckId::B, -1.0)] {
        ctl.send(Command::SetKeyLock { deck, on: args.key_lock });
        ctl.send(Command::SetSpeed { deck, speed: 1.0 + sign * args.pitch / 100.0 });
        ctl.send(Command::SetPlaying { deck, playing: true });
    }
    if args.pitch != 0.0 {
        println!(
            "deck A at {:+.1} %, deck B at {:+.1} %, key-lock {}",
            args.pitch,
            -args.pitch,
            if args.key_lock { "on" } else { "off" }
        );
    }
    println!("crossfader sweeps A → B → A; deck B is on the cue bus throughout");

    let started = Instant::now();
    let mut next_report = 1.0;
    let mut worst_load = 0.0f32;
    let mut clipped = false;
    loop {
        let t = started.elapsed().as_secs_f64();
        if t >= args.secs {
            break;
        }
        // 0 → 1 → 0 over the run.
        let phase = t / args.secs;
        let fader = 1.0 - (2.0 * phase - 1.0).abs();
        ctl.send(Command::SetCrossfader(fader as f32));
        ctl.free_retired_tracks();

        if t >= next_report {
            next_report += 1.0;
            let load = stream.stats.take_peak_load();
            worst_load = worst_load.max(load);
            clipped |= ctl.shared().take_clipped();
            let [left, right] = ctl.shared().master_peak();
            println!(
                "  {t:5.1}s  fader {fader:4.2}  A {:6.1}s  B {:6.1}s  master peak {:5.1} dB  load {:4.1} %",
                ctl.shared().deck(DeckId::A).position_s(),
                ctl.shared().deck(DeckId::B).position_s(),
                20.0 * left.max(right).max(1e-6).log10(),
                load * 100.0
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    for deck in DeckId::ALL {
        ctl.send(Command::SetPlaying { deck, playing: false });
    }
    std::thread::sleep(Duration::from_millis(150));
    worst_load = worst_load.max(stream.stats.take_peak_load());
    clipped |= ctl.shared().take_clipped();

    let stats = &stream.stats;
    println!(
        "buffer: up to {} frames ({:.1} ms); callbacks: {}; stream errors: {}; skipped buffers: {}",
        stats.max_callback_frames(),
        stats.max_callback_frames() as f64 * 1000.0 / stream.sample_rate as f64,
        stats.callbacks(),
        stats.errors(),
        stats.skipped()
    );
    println!(
        "worst load: {:.1} % of the time available per buffer{}",
        worst_load * 100.0,
        if clipped { "; the master clipped at some point" } else { "" }
    );
    Ok(())
}
