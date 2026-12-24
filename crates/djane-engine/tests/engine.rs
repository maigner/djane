//! The engine rendered into memory: what each control does to the outputs.

use std::sync::Arc;

use djane_engine::{Band, Command, Controller, Curve, DeckId, Engine, Routing, Track};

const RATE: u32 = 48_000;
/// Long enough for every fade and smoother to finish.
const SETTLE: usize = 4800;

/// A track whose left channel is a ramp counting frames and whose right
/// channel is its negative, so every output sample says where it came from.
/// Frame `i` holds `ramp_value(i)`, which stays inside full scale.
fn ramp(frames: usize, sample_rate: u32) -> Arc<Track> {
    assert!(frames < RAMP_SCALE as usize);
    let samples = (0..frames).flat_map(|i| [ramp_value(i), -ramp_value(i)]).collect();
    Arc::new(Track { sample_rate, samples })
}

const RAMP_SCALE: f32 = 1_048_576.0; // 2^20: frame numbers divide exactly

fn ramp_value(frame: usize) -> f32 {
    frame as f32 / RAMP_SCALE
}

/// A track holding a constant value on both channels.
fn constant(value: f32, frames: usize) -> Arc<Track> {
    Arc::new(Track { sample_rate: RATE, samples: vec![value; frames * 2] })
}

fn sine(freq: f64, amplitude: f32, frames: usize) -> Arc<Track> {
    let step = std::f64::consts::TAU * freq / RATE as f64;
    let samples = (0..frames)
        .flat_map(|i| {
            let v = (i as f64 * step).sin() as f32 * amplitude;
            [v, v]
        })
        .collect();
    Arc::new(Track { sample_rate: RATE, samples })
}

struct Rig {
    engine: Engine,
    ctl: Controller,
}

impl Rig {
    fn new() -> Self {
        let (engine, ctl) = Engine::new(RATE);
        Rig { engine, ctl }
    }

    fn send(&mut self, command: Command) {
        assert!(self.ctl.send(command));
    }

    /// Render `frames` frames on a 4-channel device.
    fn render(&mut self, frames: usize) -> Vec<[f32; 4]> {
        let mut out = vec![0.0f32; frames * 4];
        // In blocks, as a device would ask for it.
        for block in out.chunks_mut(256 * 4) {
            self.engine.process(block, 4);
        }
        out.chunks_exact(4).map(|f| [f[0], f[1], f[2], f[3]]).collect()
    }

    fn load_and_play(&mut self, deck: DeckId, track: Arc<Track>) {
        self.send(Command::Load { deck, track });
        self.send(Command::SetPlaying { deck, playing: true });
    }
}

fn largest_jump(frames: &[[f32; 4]], channel: usize) -> f32 {
    frames.windows(2).map(|w| (w[1][channel] - w[0][channel]).abs()).fold(0.0, f32::max)
}

#[test]
fn a_deck_at_unity_reaches_the_master_bit_for_bit() {
    let mut rig = Rig::new();
    rig.send(Command::SetCrossfader(0.0));
    rig.load_and_play(DeckId::A, ramp(20_000, RATE));
    let out = rig.render(10_000);

    // Find where the track's frame 5000 came out (by then the start fade and
    // the crossfader move are over), then compare from there: output must
    // equal the file exactly.
    let start = out.iter().position(|f| f[0] == ramp_value(5000)).expect("frame 5000 not found");
    for (n, frame) in out[start..start + 4000].iter().enumerate() {
        let v = ramp_value(5000 + n);
        assert_eq!(frame[..2], [v, -v]);
    }
}

#[test]
fn playback_starts_and_pauses_without_a_step() {
    let mut rig = Rig::new();
    rig.send(Command::SetCrossfader(0.0));
    rig.load_and_play(DeckId::A, constant(0.8, 100_000));
    let mut out = rig.render(SETTLE);
    rig.send(Command::SetPlaying { deck: DeckId::A, playing: false });
    out.extend(rig.render(SETTLE));

    assert_eq!(out[0][0], 0.0);
    assert_eq!(out[SETTLE - 1][0], 0.8);
    assert_eq!(out.last().unwrap()[0], 0.0);
    // A hard start or stop would jump by 0.8 at once.
    assert!(largest_jump(&out, 0) < 0.01, "{}", largest_jump(&out, 0));
    assert!(!rig.ctl.shared().deck(DeckId::A).is_playing());
}

#[test]
fn crossfader_blend_curve() {
    let mut rig = Rig::new();
    rig.load_and_play(DeckId::A, constant(0.5, 500_000));
    rig.load_and_play(DeckId::B, constant(-0.25, 500_000));

    // Centre (the default): both at −3 dB.
    let centre = *rig.render(SETTLE).last().unwrap();
    let expected = (0.5 - 0.25) * std::f32::consts::FRAC_1_SQRT_2;
    assert!((centre[0] - expected).abs() < 1e-4, "{}", centre[0]);

    rig.send(Command::SetCrossfader(0.0));
    assert_eq!(rig.render(SETTLE).last().unwrap()[0], 0.5);

    rig.send(Command::SetCrossfader(1.0));
    assert_eq!(rig.render(SETTLE).last().unwrap()[0], -0.25);
}

#[test]
fn crossfader_cut_curve_keeps_both_decks_full_until_the_ends() {
    let mut rig = Rig::new();
    rig.send(Command::SetCurve(Curve::Cut));
    rig.load_and_play(DeckId::A, constant(0.5, 500_000));
    rig.load_and_play(DeckId::B, constant(0.25, 500_000));

    for position in [0.1, 0.5, 0.9] {
        rig.send(Command::SetCrossfader(position));
        let v = rig.render(SETTLE).last().unwrap()[0];
        assert!((v - 0.75).abs() < 1e-4, "at {position}: {v}");
    }
    rig.send(Command::SetCrossfader(0.0));
    assert_eq!(rig.render(SETTLE).last().unwrap()[0], 0.5);
    rig.send(Command::SetCrossfader(1.0));
    assert_eq!(rig.render(SETTLE).last().unwrap()[0], 0.25);
}

#[test]
fn moving_the_crossfader_does_not_click() {
    let mut rig = Rig::new();
    rig.send(Command::SetCurve(Curve::Cut));
    rig.send(Command::SetCrossfader(0.0));
    rig.load_and_play(DeckId::B, constant(0.8, 500_000));
    let mut out = rig.render(SETTLE);
    // Slam it across in one move.
    rig.send(Command::SetCrossfader(1.0));
    out.extend(rig.render(SETTLE));
    assert_eq!(out[SETTLE - 1][0], 0.0);
    assert_eq!(out.last().unwrap()[0], 0.8);
    assert!(largest_jump(&out, 0) < 0.01, "{}", largest_jump(&out, 0));
}

#[test]
fn cue_sends_a_faded_out_deck_to_outputs_3_and_4() {
    let mut rig = Rig::new();
    rig.send(Command::SetCrossfader(0.0)); // room hears deck A only
    rig.send(Command::SetLevel { deck: DeckId::B, gain: 0.2 });
    rig.load_and_play(DeckId::A, constant(0.5, 500_000));
    rig.load_and_play(DeckId::B, constant(-0.25, 500_000));
    rig.send(Command::SetCue { deck: DeckId::B, on: true });
    let last = *rig.render(SETTLE).last().unwrap();

    // Master on 1/2: deck A alone.
    assert_eq!(last[..2], [0.5, 0.5]);
    // Cue on 3/4: deck B at full level, whatever its level control says.
    assert_eq!(last[2..], [-0.25, -0.25]);

    // Without CUE the headphones are silent.
    rig.send(Command::SetCue { deck: DeckId::B, on: false });
    assert_eq!(rig.render(SETTLE).last().unwrap()[2..], [0.0, 0.0]);
}

#[test]
fn cue_mix_blends_the_master_into_the_headphones() {
    let mut rig = Rig::new();
    rig.send(Command::SetCrossfader(0.0));
    rig.load_and_play(DeckId::A, constant(0.5, 500_000));
    rig.load_and_play(DeckId::B, constant(-0.25, 500_000));
    rig.send(Command::SetCue { deck: DeckId::B, on: true });

    rig.send(Command::SetCueMix(1.0));
    assert_eq!(rig.render(SETTLE).last().unwrap()[2], 0.5);

    rig.send(Command::SetCueMix(0.5));
    let half = rig.render(SETTLE).last().unwrap()[2];
    assert!((half - 0.125).abs() < 1e-4, "{half}");
}

#[test]
fn level_and_headroom_scale_the_master() {
    let mut rig = Rig::new();
    rig.send(Command::SetCrossfader(0.0));
    rig.load_and_play(DeckId::A, constant(0.8, 500_000));
    rig.send(Command::SetLevel { deck: DeckId::A, gain: 0.5 });
    rig.send(Command::SetHeadroom(0.5));
    let v = rig.render(SETTLE).last().unwrap()[0];
    assert!((v - 0.2).abs() < 1e-5, "{v}");
}

#[test]
fn two_channel_routing_puts_each_deck_on_its_own_pair() {
    let mut rig = Rig::new();
    rig.send(Command::SetRouting(Routing::TwoChannels));
    rig.load_and_play(DeckId::A, constant(0.5, 500_000));
    rig.load_and_play(DeckId::B, constant(-0.25, 500_000));

    rig.send(Command::SetCrossfader(0.0));
    let last = *rig.render(SETTLE).last().unwrap();
    assert_eq!(last, [0.5, 0.5, 0.0, 0.0]);

    // CUE opens the crossfader for that deck.
    rig.send(Command::SetCue { deck: DeckId::B, on: true });
    let last = *rig.render(SETTLE).last().unwrap();
    assert_eq!(last, [0.5, 0.5, -0.25, -0.25]);
}

#[test]
fn stereo_routing_leaves_outputs_3_and_4_silent() {
    let mut rig = Rig::new();
    rig.send(Command::SetRouting(Routing::Stereo));
    rig.send(Command::SetCrossfader(0.0));
    rig.load_and_play(DeckId::A, constant(0.5, 500_000));
    rig.send(Command::SetCue { deck: DeckId::A, on: true });
    assert_eq!(*rig.render(SETTLE).last().unwrap(), [0.5, 0.5, 0.0, 0.0]);
}

#[test]
fn a_two_channel_device_gets_the_master_only() {
    let (mut engine, mut ctl) = Engine::new(RATE);
    ctl.send(Command::SetCrossfader(0.0));
    ctl.send(Command::Load { deck: DeckId::A, track: constant(0.5, 500_000) });
    ctl.send(Command::SetPlaying { deck: DeckId::A, playing: true });
    let mut out = vec![9.0f32; SETTLE * 2];
    engine.process(&mut out, 2);
    assert_eq!(out[out.len() - 2..], [0.5, 0.5]);
}

#[test]
fn speed_changes_how_fast_the_playhead_moves() {
    let mut rig = Rig::new();
    rig.load_and_play(DeckId::A, ramp(500_000, RATE));
    rig.send(Command::SetSpeed { deck: DeckId::A, speed: 1.06 });
    rig.render(RATE as usize);
    let pos = rig.ctl.shared().deck(DeckId::A).position_s();
    assert!((pos - 1.06).abs() < 0.001, "{pos}");
}

#[test]
fn a_track_at_another_sample_rate_plays_at_the_right_speed() {
    let mut rig = Rig::new();
    rig.send(Command::SetCrossfader(0.0));
    rig.load_and_play(DeckId::A, ramp(400_000, 44_100));
    let out = rig.render(RATE as usize);
    // One second of output covers one second of the track.
    let pos = rig.ctl.shared().deck(DeckId::A).position_s();
    assert!((pos - 1.0).abs() < 0.001, "{pos}");
    // The load takes effect on the first output frame, so output frame n
    // holds track frame (n − 1) · 44100 / 48000.
    let n = 24_000;
    let expected = ((n - 1) as f64 * 44_100.0 / 48_000.0) / RAMP_SCALE as f64;
    let got = out[n][0] as f64;
    assert!((got - expected).abs() < 2e-8, "{got} vs {expected}");
}

#[test]
fn seeking_jumps_without_a_click() {
    let mut rig = Rig::new();
    rig.send(Command::SetCrossfader(0.0));
    rig.load_and_play(DeckId::A, sine(200.0, 0.5, 500_000));
    let mut out = rig.render(SETTLE);
    rig.send(Command::Seek { deck: DeckId::A, seconds: 5.0 });
    out.extend(rig.render(SETTLE));

    let pos = rig.ctl.shared().deck(DeckId::A).position_s();
    let after_seek = 5.0 + SETTLE as f64 / RATE as f64;
    assert!((pos - after_seek).abs() < 0.02, "{pos}");
    assert!(rig.ctl.shared().deck(DeckId::A).is_playing());
    // The 200 Hz tone itself moves at most 0.013 per sample.
    assert!(largest_jump(&out, 0) < 0.02, "{}", largest_jump(&out, 0));
}

#[test]
fn a_deck_stops_at_the_end_and_restarts_from_the_top() {
    let mut rig = Rig::new();
    rig.load_and_play(DeckId::A, ramp(1000, RATE));
    rig.render(SETTLE);
    let state = rig.ctl.shared().deck(DeckId::A);
    assert!(!state.is_playing());
    assert!((state.position_s() - 1000.0 / RATE as f64).abs() < 1e-9);

    rig.send(Command::SetPlaying { deck: DeckId::A, playing: true });
    rig.render(100);
    let pos = rig.ctl.shared().deck(DeckId::A).position_s();
    assert!(pos < 0.01, "{pos}");
}

#[test]
fn play_on_an_empty_deck_does_nothing() {
    let mut rig = Rig::new();
    rig.send(Command::SetPlaying { deck: DeckId::A, playing: true });
    let out = rig.render(1000);
    assert!(out.iter().all(|f| *f == [0.0; 4]));
    assert!(!rig.ctl.shared().deck(DeckId::A).is_playing());
}

#[test]
fn loading_over_a_playing_track_fades_it_and_hands_it_back() {
    let mut rig = Rig::new();
    rig.send(Command::SetCrossfader(0.0));
    let first = constant(0.8, 500_000);
    rig.load_and_play(DeckId::A, first.clone());
    let mut out = rig.render(SETTLE);

    rig.send(Command::Load { deck: DeckId::A, track: constant(0.3, 500_000) });
    out.extend(rig.render(SETTLE));

    // The old track faded out, and the new one waits, stopped.
    assert_eq!(out.last().unwrap()[0], 0.0);
    assert!(largest_jump(&out, 0) < 0.01, "{}", largest_jump(&out, 0));
    let state = rig.ctl.shared().deck(DeckId::A);
    assert!(!state.is_playing());
    assert_eq!(state.loads(), 2);
    assert_eq!(state.position_s(), 0.0);

    // The engine did not free the old track itself: it is waiting in the
    // return queue until the UI side collects it.
    assert_eq!(Arc::strong_count(&first), 2);
    rig.ctl.free_retired_tracks();
    assert_eq!(Arc::strong_count(&first), 1);

    rig.send(Command::SetPlaying { deck: DeckId::A, playing: true });
    assert_eq!(rig.render(SETTLE).last().unwrap()[0], 0.3);
}

#[test]
fn audition_plays_on_the_cue_outputs_only() {
    let mut rig = Rig::new();
    rig.send(Command::SetCrossfader(0.0));
    rig.load_and_play(DeckId::A, constant(0.5, 500_000));
    let first = constant(-0.3, 500_000);
    rig.send(Command::Audition { track: first.clone(), start_s: 2.0 });
    let last = *rig.render(SETTLE).last().unwrap();
    assert_eq!(last, [0.5, 0.5, -0.3, -0.3]);

    let state = rig.ctl.shared().audition();
    assert!(state.is_playing());
    let expected = 2.0 + SETTLE as f64 / RATE as f64;
    assert!((state.position_s() - expected).abs() < 0.01, "{}", state.position_s());

    // Seeking moves it; a second audition replaces the first without a
    // click and hands the first track back.
    rig.send(Command::SeekAudition { seconds: 5.0 });
    rig.render(SETTLE);
    assert!(rig.ctl.shared().audition().position_s() > 5.0);

    rig.send(Command::Audition { track: constant(0.2, 500_000), start_s: 0.0 });
    let out = rig.render(SETTLE);
    assert_eq!(out.last().unwrap()[2..], [0.2, 0.2]);
    assert!(largest_jump(&out, 2) < 0.01, "{}", largest_jump(&out, 2));
    rig.ctl.free_retired_tracks();
    assert_eq!(Arc::strong_count(&first), 1);

    rig.send(Command::StopAudition);
    let out = rig.render(SETTLE);
    assert_eq!(*out.last().unwrap(), [0.5, 0.5, 0.0, 0.0]);
    assert!(largest_jump(&out, 2) < 0.01);
    assert!(!rig.ctl.shared().audition().is_playing());
}

#[test]
fn audition_stops_by_itself_at_the_end_of_the_track() {
    let mut rig = Rig::new();
    rig.send(Command::Audition { track: constant(0.3, 1000), start_s: 0.0 });
    let out = rig.render(SETTLE);
    assert!(out[500][2] > 0.29);
    assert_eq!(out.last().unwrap()[2], 0.0);
    assert!(!rig.ctl.shared().audition().is_playing());
}

#[test]
fn eq_kill_reaches_the_output() {
    let mut rig = Rig::new();
    rig.send(Command::SetCrossfader(0.0));
    rig.load_and_play(DeckId::A, sine(60.0, 0.5, 500_000));
    let before = rig.render(RATE as usize / 2);
    rig.send(Command::SetEq { deck: DeckId::A, band: Band::Low, gain: 0.0 });
    let after = rig.render(RATE as usize);

    let peak = |frames: &[[f32; 4]]| frames.iter().map(|f| f[0].abs()).fold(0.0, f32::max);
    assert!((peak(&before[SETTLE..]) - 0.5).abs() < 0.001);
    assert!(peak(&after[RATE as usize / 2..]) < 0.005);
    assert!(largest_jump(&after, 0) < 0.01, "{}", largest_jump(&after, 0));
}

#[test]
fn clipping_is_flagged_and_the_output_stays_within_full_scale() {
    let mut rig = Rig::new();
    rig.send(Command::SetCurve(Curve::Cut));
    rig.load_and_play(DeckId::A, constant(0.8, 500_000));
    rig.load_and_play(DeckId::B, constant(0.7, 500_000));
    let out = rig.render(SETTLE);
    assert_eq!(out.last().unwrap()[0], 1.0);
    assert!(rig.ctl.shared().take_clipped());
    assert!(!rig.ctl.shared().take_clipped(), "the flag resets when read");
    assert!(rig.ctl.shared().master_peak()[0] > 1.4);

    rig.send(Command::SetHeadroom(0.5));
    rig.render(SETTLE);
    rig.ctl.shared().take_clipped();
    rig.render(SETTLE);
    assert!(!rig.ctl.shared().take_clipped());
}

#[test]
fn meters_follow_the_decks() {
    let mut rig = Rig::new();
    rig.send(Command::SetLevel { deck: DeckId::B, gain: 0.0 });
    rig.render(SETTLE);
    rig.load_and_play(DeckId::B, constant(0.6, 500_000));
    rig.render(SETTLE);
    let shared = rig.ctl.shared();
    // The deck meter shows the track even with its level control down.
    assert!((shared.deck(DeckId::B).peak() - 0.6).abs() < 1e-3);
    assert!(shared.deck(DeckId::A).peak() < 1e-3);
    assert!(shared.master_peak()[0] < 1e-3);
}

#[test]
fn commands_take_effect_without_audio_running() {
    let (mut engine, mut ctl) = Engine::new(RATE);
    let first = constant(0.1, 1000);
    ctl.send(Command::Load { deck: DeckId::A, track: first.clone() });
    engine.idle();
    assert_eq!(ctl.shared().deck(DeckId::A).loads(), 1);

    ctl.send(Command::Load { deck: DeckId::A, track: constant(0.2, 1000) });
    ctl.send(Command::Seek { deck: DeckId::A, seconds: 0.01 });
    engine.idle();
    assert_eq!(ctl.shared().deck(DeckId::A).loads(), 2);
    ctl.free_retired_tracks();
    assert_eq!(Arc::strong_count(&first), 1);
}

/// Whether every one of these frames holds a value of the ramp track as it
/// is stored: nothing worked out between two samples.
fn straight_off_the_ramp(frames: &[[f32; 4]]) -> bool {
    frames.iter().all(|f| (f[0] * RAMP_SCALE).fract() == 0.0 && f[0] != 0.0)
}

#[test]
fn a_seek_to_between_two_samples_still_plays_the_samples_as_they_are() {
    let mut rig = Rig::new();
    rig.send(Command::SetCrossfader(0.0));
    rig.load_and_play(DeckId::A, ramp(400_000, RATE));
    rig.render(SETTLE);
    // Half-way between frames 100 000 and 100 001: played from there, each
    // sample would be the mean of two, and a track would lose its treble.
    rig.send(Command::Seek { deck: DeckId::A, seconds: 100_000.5 / RATE as f64 });
    let out = rig.render(SETTLE);
    assert!(straight_off_the_ramp(&out[SETTLE - 100..]));
}

#[test]
fn a_deck_left_between_two_samples_by_a_hand_or_a_nudge_settles_onto_them() {
    for by_hand in [true, false] {
        let mut rig = Rig::new();
        rig.send(Command::SetCrossfader(0.0));
        rig.load_and_play(DeckId::A, ramp(400_000, RATE));
        rig.render(SETTLE);
        if by_hand {
            rig.send(Command::ScratchStart { deck: DeckId::A, at_s: 0.0, delay_s: 0.03 });
            rig.send(Command::ScratchMove { deck: DeckId::A, at_s: 0.1, position_s: 2.000_013 });
            rig.render(RATE as usize / 4);
            rig.send(Command::ScratchEnd { deck: DeckId::A });
        } else {
            rig.send(Command::Nudge { deck: DeckId::A, seconds: 0.010_003_7 });
        }
        // Back at its own speed within a quarter of a second, and on the
        // samples 23 ms after that at most.
        let out = rig.render(RATE as usize / 2);
        assert!(straight_off_the_ramp(&out[out.len() - 100..]), "by hand: {by_hand}");
        assert!(rig.ctl.shared().deck(DeckId::A).is_playing());
    }
}

#[test]
fn tracks_changed_on_two_players_in_one_buffer_are_both_handed_back() {
    let mut rig = Rig::new();
    let (first, second) = (constant(0.1, 1000), constant(0.2, 1000));
    rig.send(Command::Load { deck: DeckId::A, track: first.clone() });
    rig.send(Command::Load { deck: DeckId::B, track: second.clone() });
    rig.render(256);
    rig.send(Command::Load { deck: DeckId::A, track: constant(0.3, 1000) });
    rig.send(Command::Load { deck: DeckId::B, track: constant(0.4, 1000) });
    rig.send(Command::Audition { track: constant(0.5, 1000), start_s: 0.0 });
    rig.render(256);
    // Neither was let go of by the engine itself, which would free its
    // memory on the audio thread: both wait to be collected.
    assert_eq!((Arc::strong_count(&first), Arc::strong_count(&second)), (2, 2));
    rig.ctl.free_retired_tracks();
    assert_eq!((Arc::strong_count(&first), Arc::strong_count(&second)), (1, 1));
}

#[test]
fn values_that_are_not_numbers_do_no_lasting_harm() {
    let nan = f32::NAN;
    let deck = DeckId::A;
    let mut rig = Rig::new();
    rig.send(Command::SetCrossfader(0.0));
    // A track with samples that are not numbers, played with the EQ at work.
    let mut faulty = vec![0.25f32; 20_000];
    faulty[5000] = nan;
    faulty[5001] = f32::INFINITY;
    rig.send(Command::SetEq { deck, band: Band::Low, gain: 0.5 });
    rig.load_and_play(deck, Arc::new(Track { sample_rate: RATE, samples: faulty }));
    let mut out = rig.render(SETTLE);

    rig.load_and_play(deck, sine(200.0, 0.5, 500_000));
    out.extend(rig.render(SETTLE));
    for command in [
        Command::Seek { deck, seconds: f64::NAN },
        Command::SetSpeed { deck, speed: f64::NAN },
        Command::SetLevel { deck, gain: nan },
        Command::SetEq { deck, band: Band::Mid, gain: nan },
        Command::SetCrossfader(nan),
        Command::SetCueMix(nan),
        Command::SetHeadroom(nan),
        Command::Nudge { deck, seconds: f64::NAN },
        Command::ScratchStart { deck, at_s: 0.0, delay_s: f64::NAN },
        Command::ScratchMove { deck, at_s: 0.01, position_s: f64::NAN },
        Command::ScratchMove { deck, at_s: f64::NAN, position_s: 1.0 },
        Command::ScratchEnd { deck },
        Command::ScratchStart { deck, at_s: f64::NAN, delay_s: 0.03 },
        Command::ScratchEnd { deck },
        Command::SeekAudition { seconds: f64::NAN },
    ] {
        rig.send(command);
        out.extend(rig.render(2000));
    }
    assert!(out.iter().flatten().all(|v| v.is_finite()));

    // And the deck still plays: at its speed, from where it was.
    let state = rig.ctl.shared().deck(deck);
    assert!(state.is_playing());
    assert_eq!(state.speed(), 1.0);
    assert!(state.position_s() > 0.3, "{}", state.position_s());
    let tail = rig.render(SETTLE);
    let loudest = tail.iter().map(|f| f[0].abs()).fold(0.0, f32::max);
    assert!(loudest > 0.2 && loudest <= 1.0, "{loudest}");
}
