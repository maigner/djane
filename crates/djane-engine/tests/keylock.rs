//! Key-lock, rendered into memory: tempo changes, pitch stays.

use std::sync::Arc;

use djane_engine::{Command, Controller, DeckId, Engine, KeyLockQuality, Track};

const RATE: u32 = 44_100;
const A: DeckId = DeckId::A;

fn sine(freq: f64, seconds: usize, sample_rate: u32) -> Arc<Track> {
    let step = std::f64::consts::TAU * freq / sample_rate as f64;
    let samples = (0..seconds * sample_rate as usize)
        .flat_map(|i| {
            let v = (i as f64 * step).sin() as f32 * 0.5;
            [v, v]
        })
        .collect();
    Arc::new(Track { sample_rate, samples })
}

/// Clicks every half second of track time, the first at 0.5 s. Returns the
/// track and the click times.
fn clicks(seconds: usize) -> (Arc<Track>, Vec<f64>) {
    let mut samples = vec![0.0f32; seconds * RATE as usize * 2];
    let mut times = Vec::new();
    let mut t = 0.5;
    while t < seconds as f64 - 0.5 {
        let at = (t * RATE as f64).round() as usize;
        for i in 0..90 {
            let v = (i as f32 * 0.9).sin() * (-(i as f32) / 12.0).exp() * 0.8;
            samples[(at + i) * 2] = v;
            samples[(at + i) * 2 + 1] = v;
        }
        times.push(at as f64 / RATE as f64);
        t += 0.5;
    }
    (Arc::new(Track { sample_rate: RATE, samples }), times)
}

struct Rig {
    engine: Engine,
    ctl: Controller,
    /// Left channel of the master, everything rendered so far.
    out: Vec<f32>,
}

impl Rig {
    /// Deck A alone on the master, with `track` loaded.
    fn with(track: Arc<Track>) -> Self {
        let (engine, ctl) = Engine::new(RATE);
        let mut rig = Rig { engine, ctl, out: Vec::new() };
        rig.send(Command::SetCrossfader(0.0));
        rig.send(Command::Load { deck: A, track });
        rig
    }

    fn send(&mut self, command: Command) {
        assert!(self.ctl.send(command));
    }

    fn render(&mut self, seconds: f64) {
        let mut block = vec![0.0f32; 256 * 2];
        let mut left = (seconds * RATE as f64) as usize;
        while left > 0 {
            let frames = left.min(256);
            self.engine.process(&mut block[..frames * 2], 2);
            self.out.extend(block[..frames * 2].chunks_exact(2).map(|f| f[0]));
            left -= frames;
        }
    }

    fn largest_jump(&self) -> f32 {
        self.out.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max)
    }
}

/// Frequency of a tone, from its upward zero crossings.
fn frequency(samples: &[f32]) -> f64 {
    let crossings = samples.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
    crossings as f64 * RATE as f64 / samples.len() as f64
}

fn rms(samples: &[f32]) -> f32 {
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
}

fn play_at(speed: f64, key_lock: bool, track: Arc<Track>) -> Rig {
    let mut rig = Rig::with(track);
    rig.send(Command::SetKeyLock { deck: A, on: key_lock });
    rig.send(Command::SetSpeed { deck: A, speed });
    rig.send(Command::SetPlaying { deck: A, playing: true });
    rig
}

#[test]
fn a_tone_keeps_its_pitch_when_sped_up_or_slowed_down() {
    for speed in [1.06, 0.94, 1.16, 0.84] {
        let mut rig = play_at(speed, true, sine(440.0, 12, RATE));
        rig.render(5.0);
        let heard = frequency(&rig.out[RATE as usize..]);
        assert!((heard - 440.0).abs() < 1.0, "at {speed}: {heard:.1} Hz");
        // The tempo did change: the playhead has moved on by speed × time.
        let pos = rig.ctl.shared().deck(A).position_s();
        assert!((pos - 5.0 * speed).abs() < 0.01, "at {speed}: playhead at {pos}");
        // And the level is what it was.
        let level = rms(&rig.out[RATE as usize..]);
        assert!((level - 0.3536).abs() < 0.02, "at {speed}: level {level}");
    }
}

#[test]
fn the_light_setting_keeps_pitch_and_time_as_well() {
    let (track, times) = clicks(40);
    let mut rig = Rig::with(track);
    rig.engine.set_key_lock_quality(KeyLockQuality::Light);
    rig.send(Command::SetKeyLock { deck: A, on: true });
    rig.send(Command::SetSpeed { deck: A, speed: 0.94 });
    rig.send(Command::SetPlaying { deck: A, playing: true });
    rig.render(30.0);
    for &t in times.iter().filter(|&&t| t / 0.94 < 29.0) {
        let centre = (t / 0.94 * RATE as f64) as usize;
        let window = &rig.out[centre - 441..centre + 441];
        let (peak, _) = window.iter().enumerate().max_by(|a, b| a.1.abs().total_cmp(&b.1.abs())).unwrap();
        let off = (peak as f64 - 441.0) / RATE as f64;
        assert!(off.abs() < 0.001, "click at {t} s is {:.2} ms off", off * 1000.0);
    }

    let mut rig = Rig::with(sine(440.0, 12, RATE));
    rig.engine.set_key_lock_quality(KeyLockQuality::Light);
    rig.send(Command::SetKeyLock { deck: A, on: true });
    rig.send(Command::SetSpeed { deck: A, speed: 1.06 });
    rig.send(Command::SetPlaying { deck: A, playing: true });
    rig.render(5.0);
    let heard = frequency(&rig.out[RATE as usize..]);
    assert!((heard - 440.0).abs() < 1.0, "{heard:.1} Hz");
}

#[test]
fn two_decks_never_start_their_stretchers_in_the_same_block() {
    // Both decks are started at once with key-lock in use. One begins
    // key-locked a block later than the other; both end up in tune.
    let (mut engine, mut ctl) = Engine::new(RATE);
    ctl.send(Command::SetRouting(djane_engine::Routing::TwoChannels));
    ctl.send(Command::SetCurve(djane_engine::Curve::Cut));
    for deck in DeckId::ALL {
        ctl.send(Command::Load { deck, track: sine(440.0, 8, RATE) });
        ctl.send(Command::SetKeyLock { deck, on: true });
        ctl.send(Command::SetSpeed { deck, speed: 1.06 });
        ctl.send(Command::SetPlaying { deck, playing: true });
    }
    let mut out = vec![0.0f32; 3 * RATE as usize * 4];
    for block in out.chunks_mut(256 * 4) {
        engine.process(block, 4);
    }
    for channel in [0, 2] {
        let deck: Vec<f32> = out.chunks_exact(4).skip(RATE as usize).map(|f| f[channel]).collect();
        assert!((frequency(&deck) - 440.0).abs() < 1.0, "output {channel}: {:.1} Hz", frequency(&deck));
    }
}

#[test]
fn without_key_lock_the_pitch_moves_with_the_speed() {
    let mut rig = play_at(1.06, false, sine(440.0, 12, RATE));
    rig.render(5.0);
    let heard = frequency(&rig.out[RATE as usize..]);
    assert!((heard - 440.0 * 1.06).abs() < 1.0, "{heard:.1} Hz");
}

#[test]
fn at_original_speed_key_lock_leaves_the_track_untouched() {
    let track = sine(440.0, 5, RATE);
    let mut rig = play_at(1.0, true, track.clone());
    rig.render(2.0);
    // Find the track's frame 20 000 in the output; from there on the
    // output is the file, bit for bit.
    let wanted = track.samples[20_000 * 2];
    let start = (19_000..22_000)
        .find(|&i| rig.out[i] == wanted && rig.out[i + 1] == track.samples[20_001 * 2])
        .expect("frame not found");
    for n in 0..30_000 {
        assert_eq!(rig.out[start + n], track.samples[(20_000 + n) * 2]);
    }
}

#[test]
fn a_track_at_another_sample_rate_keeps_its_pitch_too() {
    let mut rig = play_at(1.06, true, sine(440.0, 12, 48_000));
    rig.render(5.0);
    let heard = frequency(&rig.out[RATE as usize..]);
    assert!((heard - 440.0).abs() < 1.0, "{heard:.1} Hz");
    let pos = rig.ctl.shared().deck(A).position_s();
    assert!((pos - 5.0 * 1.06).abs() < 0.01, "playhead at {pos}");
}

#[test]
fn clicks_stay_on_time_for_five_minutes() {
    let speed = 1.06;
    let (track, times) = clicks(330);
    let mut rig = play_at(speed, true, track);
    rig.render(300.0);

    let mut worst = 0.0f64;
    let mut checked = 0;
    for &t in &times {
        let expected = t / speed;
        if expected > 299.0 {
            break;
        }
        // The loudest sample within 20 ms of where the click belongs.
        let centre = (expected * RATE as f64) as usize;
        let window = &rig.out[centre - 882..centre + 882];
        let (peak, value) =
            window.iter().enumerate().max_by(|a, b| a.1.abs().total_cmp(&b.1.abs())).unwrap();
        assert!(value.abs() > 0.2, "the click at {t} s is missing");
        let found = (centre - 882 + peak) as f64 / RATE as f64;
        worst = worst.max((found - expected).abs());
        checked += 1;
    }
    assert!(checked > 600);
    assert!(worst < 0.001, "furthest from its place: {:.2} ms", worst * 1000.0);
}

#[test]
fn switching_key_lock_while_playing_does_not_click() {
    let mut rig = play_at(1.06, false, sine(200.0, 20, RATE));
    rig.render(1.0);
    for on in [true, false, true, false, true] {
        rig.send(Command::SetKeyLock { deck: A, on });
        rig.render(0.7);
    }
    // A 200 Hz tone at half scale moves at most 0.015 per sample; at the
    // crossfade two such tones overlap.
    assert!(rig.largest_jump() < 0.04, "{}", rig.largest_jump());
    // After the last switch the pitch is locked again.
    let tail = &rig.out[rig.out.len() - RATE as usize / 2..];
    assert!((frequency(tail) - 200.0).abs() < 2.0, "{:.1} Hz", frequency(tail));
    assert!(rig.ctl.shared().deck(A).key_lock());
}

#[test]
fn moving_the_pitch_control_with_key_lock_on_does_not_click() {
    let mut rig = play_at(1.0, true, sine(200.0, 30, RATE));
    rig.render(1.0);
    // Away from original speed in small steps, as a hand does it, and back.
    for step in (1..=40).chain((0..40).rev()) {
        rig.send(Command::SetSpeed { deck: A, speed: 1.0 + step as f64 * 0.002 });
        rig.render(0.05);
    }
    rig.render(0.5);
    assert!(rig.largest_jump() < 0.04, "{}", rig.largest_jump());
    let all = &rig.out[RATE as usize..];
    assert!((frequency(all) - 200.0).abs() < 1.0, "{:.1} Hz", frequency(all));
}

#[test]
fn pause_seek_and_play_work_with_key_lock() {
    let mut rig = play_at(1.06, true, sine(200.0, 30, RATE));
    rig.render(2.0);
    rig.send(Command::SetPlaying { deck: A, playing: false });
    rig.render(0.5);
    rig.send(Command::SetPlaying { deck: A, playing: true });
    rig.render(1.0);
    rig.send(Command::Seek { deck: A, seconds: 12.0 });
    rig.render(1.5);

    assert!(rig.largest_jump() < 0.04, "{}", rig.largest_jump());
    let pos = rig.ctl.shared().deck(A).position_s();
    assert!((pos - (12.0 + 1.5 * 1.06)).abs() < 0.03, "playhead at {pos}");
    // Sounding at full level again soon after the jump, and in tune.
    let tail = &rig.out[rig.out.len() - RATE as usize..];
    assert!((rms(tail) - 0.3536).abs() < 0.03, "level {}", rms(tail));
    assert!((frequency(tail) - 200.0).abs() < 1.5, "{:.1} Hz", frequency(tail));
}

#[test]
fn the_sound_is_there_right_after_a_start() {
    // Start in the middle of the tone with key-lock in use: no gap or dip
    // while the stretcher finds its feet.
    let mut rig = Rig::with(sine(200.0, 30, RATE));
    rig.send(Command::SetKeyLock { deck: A, on: true });
    rig.send(Command::SetSpeed { deck: A, speed: 1.06 });
    rig.send(Command::Seek { deck: A, seconds: 5.0 });
    rig.send(Command::SetPlaying { deck: A, playing: true });
    rig.render(1.0);
    // From 20 ms on (the start fade is over), in slices of 20 ms.
    for (n, slice) in rig.out[882..].chunks(882).take(40).enumerate() {
        let level = rms(slice);
        assert!((level - 0.3536).abs() < 0.06, "slice {n}: level {level}");
    }
}
