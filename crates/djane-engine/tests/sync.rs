//! Sync between the decks, rendered into memory.

use std::sync::Arc;

use djane_engine::{BeatGrid, Command, Controller, DeckId, Engine, GridSegment, Track};

/// A low sample rate keeps long test tracks small.
const RATE: u32 = 8000;
const A: DeckId = DeckId::A;
const B: DeckId = DeckId::B;

fn sine(seconds: usize) -> Arc<Track> {
    let step = std::f64::consts::TAU * 200.0 / RATE as f64;
    let samples = (0..seconds * RATE as usize)
        .flat_map(|i| {
            let v = (i as f64 * step).sin() as f32 * 0.5;
            [v, v]
        })
        .collect();
    Arc::new(Track { sample_rate: RATE, samples })
}

/// A steady grid: a beat at `first_s` and every 60/bpm seconds after.
fn grid(bpm: f64, first_s: f64, beats_per_bar: u32, one_beat: i64) -> Arc<BeatGrid> {
    let segment = GridSegment { start_s: first_s, period_s: 60.0 / bpm, beats: 100_000 };
    Arc::new(BeatGrid::new(vec![segment], beats_per_bar, one_beat).unwrap())
}

struct Rig {
    engine: Engine,
    ctl: Controller,
    grids: [Option<Arc<BeatGrid>>; 2],
    /// Everything rendered so far, channel 0 only.
    master: Vec<f32>,
}

impl Rig {
    fn new() -> Self {
        let (engine, ctl) = Engine::new(RATE);
        Rig { engine, ctl, grids: [None, None], master: Vec::new() }
    }

    fn send(&mut self, command: Command) {
        assert!(self.ctl.send(command));
    }

    fn load(&mut self, deck: DeckId, grid: Option<Arc<BeatGrid>>) {
        self.send(Command::Load { deck, track: sine(200) });
        self.send(Command::SetGrid { deck, grid: grid.clone() });
        self.grids[deck.index()] = grid;
    }

    fn play(&mut self, deck: DeckId) {
        self.send(Command::SetPlaying { deck, playing: true });
    }

    fn render(&mut self, seconds: f64) {
        let mut out = vec![0.0f32; (seconds * RATE as f64) as usize * 2];
        for block in out.chunks_mut(256 * 2) {
            self.engine.process(block, 2);
        }
        self.master.extend(out.chunks_exact(2).map(|f| f[0]));
    }

    fn position(&self, deck: DeckId) -> f64 {
        self.ctl.shared().deck(deck).position_s()
    }

    fn speed(&self, deck: DeckId) -> f64 {
        self.ctl.shared().deck(deck).speed()
    }

    /// How far apart the decks are within a cycle of `cycle` beats (1 for
    /// beats, the bar length for bars), in beats; 0 when in step.
    fn apart(&self, cycle: f64) -> f64 {
        let phase = |deck: DeckId| {
            let grid = self.grids[deck.index()].as_ref().unwrap();
            (grid.beat_position(self.position(deck)) - grid.one_beat as f64).rem_euclid(cycle)
        };
        let d = (phase(A) - phase(B)).rem_euclid(cycle);
        d.min(cycle - d)
    }

    fn largest_jump(&self) -> f32 {
        self.master.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max)
    }
}

/// Deck A at 120 BPM and deck B at 126 BPM, both playing, B started later
/// and out of step.
fn two_decks_out_of_step() -> Rig {
    let mut rig = Rig::new();
    rig.load(A, Some(grid(120.0, 0.10, 4, 0)));
    rig.load(B, Some(grid(126.0, 0.35, 4, 2)));
    rig.play(A);
    rig.render(1.0);
    rig.play(B);
    rig.render(0.73);
    assert!(rig.apart(1.0) > 0.05, "the decks should start out of step");
    rig
}

#[test]
fn sync_matches_the_tempo_and_lines_up_the_bars() {
    let mut rig = two_decks_out_of_step();
    rig.send(Command::Sync { deck: B });
    rig.render(0.2);

    assert!((rig.speed(B) - 120.0 / 126.0).abs() < 1e-12, "{}", rig.speed(B));
    assert_eq!(rig.speed(A), 1.0, "the other deck is left alone");
    assert!(rig.apart(4.0) < 1e-6, "bars apart by {} beats", rig.apart(4.0));
    assert!(rig.ctl.shared().deck(B).is_playing());
}

#[test]
fn synced_decks_stay_in_step_for_a_minute() {
    let mut rig = two_decks_out_of_step();
    rig.send(Command::Sync { deck: B });
    rig.render(60.0);
    // A thousandth of a beat at 120 BPM is half a millisecond.
    assert!(rig.apart(4.0) < 1e-3, "after a minute: {} beats apart", rig.apart(4.0));
}

#[test]
fn sync_jumps_the_short_way() {
    let mut rig = two_decks_out_of_step();
    let before = rig.position(B);
    rig.send(Command::Sync { deck: B });
    rig.render(0.1);
    // B has moved on by a tenth of a second of its own playing, plus a jump
    // of at most half a bar (two beats of 60/126 s).
    let moved = rig.position(B) - before - 0.1 * rig.speed(B);
    assert!(moved.abs() <= 2.0 * 60.0 / 126.0 + 0.01, "jumped {moved} s");
}

#[test]
fn sync_does_not_click() {
    let mut rig = Rig::new();
    rig.send(Command::SetCrossfader(1.0)); // listen to deck B
    rig.load(A, Some(grid(120.0, 0.10, 4, 0)));
    rig.load(B, Some(grid(126.0, 0.35, 4, 2)));
    rig.play(A);
    rig.play(B);
    rig.render(1.0);
    rig.send(Command::Sync { deck: B });
    rig.render(1.0);
    // A 200 Hz tone at half scale moves at most 0.08 per sample at 8 kHz;
    // a hard jump would be up to 1.0.
    assert!(rig.largest_jump() < 0.12, "{}", rig.largest_jump());
}

#[test]
fn half_and_double_tempo_are_matched_as_such() {
    for (a_bpm, b_bpm, expected) in [
        (140.0, 70.0, 1.0),   // B at half A's tempo: left as it is
        (70.0, 140.0, 1.0),   // and the other way round
        (128.0, 62.0, 128.0 / 124.0), // near half: brought to exactly half
        (100.0, 150.0, 200.0 / 150.0), // one and a half: nearer to double
    ] {
        let mut rig = Rig::new();
        rig.load(A, Some(grid(a_bpm, 0.0, 4, 0)));
        rig.load(B, Some(grid(b_bpm, 0.0, 4, 0)));
        rig.play(A);
        rig.play(B);
        rig.render(0.5);
        rig.send(Command::Sync { deck: B });
        rig.render(0.5);
        assert!(
            (rig.speed(B) - expected).abs() < 1e-9,
            "{b_bpm} to {a_bpm}: speed {}, expected {expected}",
            rig.speed(B)
        );
    }
}

#[test]
fn different_bar_lengths_are_lined_up_beat_to_beat() {
    let mut rig = Rig::new();
    rig.load(A, Some(grid(120.0, 0.10, 4, 0)));
    rig.load(B, Some(grid(126.0, 0.35, 3, 1)));
    rig.play(A);
    rig.render(1.0);
    rig.play(B);
    rig.render(0.73);
    rig.send(Command::Sync { deck: B });
    rig.render(5.0);
    assert!(rig.apart(1.0) < 1e-4, "beats apart by {}", rig.apart(1.0));
}

#[test]
fn syncing_a_stopped_deck_sets_its_tempo_only() {
    let mut rig = Rig::new();
    rig.load(A, Some(grid(120.0, 0.10, 4, 0)));
    rig.load(B, Some(grid(126.0, 0.35, 4, 0)));
    rig.play(A);
    rig.render(1.0);
    rig.send(Command::Sync { deck: B });
    rig.render(1.0);
    assert!((rig.speed(B) - 120.0 / 126.0).abs() < 1e-12);
    assert_eq!(rig.position(B), 0.0);
    assert!(!rig.ctl.shared().deck(B).is_playing());
}

#[test]
fn sync_needs_both_grids() {
    let mut rig = Rig::new();
    rig.load(A, Some(grid(120.0, 0.10, 4, 0)));
    rig.load(B, None);
    rig.play(A);
    rig.play(B);
    rig.render(1.0);
    let before = rig.position(B);
    rig.send(Command::Sync { deck: B });
    rig.send(Command::Sync { deck: A });
    rig.render(1.0);
    assert_eq!((rig.speed(A), rig.speed(B)), (1.0, 1.0));
    assert!((rig.position(B) - before - 1.0).abs() < 1e-9, "deck B was moved");
}

#[test]
fn a_held_deck_follows_the_other_decks_speed() {
    let mut rig = two_decks_out_of_step();
    rig.send(Command::SetSyncHold { deck: B, on: true });
    rig.render(2.0);
    assert!(rig.ctl.shared().deck(B).sync_hold());
    assert!(rig.apart(1.0) < 1e-3);

    // Deck A is pitched up 5 %: B follows, and they are in step again
    // within a few seconds.
    rig.send(Command::SetSpeed { deck: A, speed: 1.05 });
    rig.render(5.0);
    assert!((rig.speed(B) - 1.05 * 120.0 / 126.0).abs() < 1e-3, "{}", rig.speed(B));
    assert!(rig.apart(1.0) < 0.01, "beats apart by {}", rig.apart(1.0));
    assert!(rig.largest_jump() < 0.12, "{}", rig.largest_jump());
}

#[test]
fn a_held_deck_starts_in_step() {
    let mut rig = Rig::new();
    rig.load(A, Some(grid(120.0, 0.10, 4, 0)));
    rig.load(B, Some(grid(126.0, 0.35, 4, 2)));
    rig.send(Command::SetSyncHold { deck: B, on: true });
    rig.play(A);
    rig.render(3.21);
    rig.play(B);
    rig.render(0.5);
    assert!(rig.ctl.shared().deck(B).is_playing());
    assert!(rig.apart(4.0) < 1e-3, "bars apart by {} beats", rig.apart(4.0));
}

#[test]
fn setting_the_speed_by_hand_ends_the_hold() {
    let mut rig = two_decks_out_of_step();
    rig.send(Command::SetSyncHold { deck: B, on: true });
    rig.render(0.5);
    rig.send(Command::SetSpeed { deck: B, speed: 1.02 });
    rig.render(0.5);
    assert!(!rig.ctl.shared().deck(B).sync_hold());
    assert_eq!(rig.speed(B), 1.02);
}

#[test]
fn a_held_deck_follows_a_tempo_change_in_the_other_track() {
    // Deck A's track goes from 120 to 130 BPM after 20 beats, at 10 s.
    let changing = Arc::new(
        BeatGrid::new(
            vec![
                GridSegment { start_s: 0.0, period_s: 0.5, beats: 20 },
                GridSegment { start_s: 10.0, period_s: 60.0 / 130.0, beats: 100_000 },
            ],
            4,
            0,
        )
        .unwrap(),
    );
    let mut rig = Rig::new();
    rig.load(A, Some(changing));
    rig.load(B, Some(grid(125.0, 0.2, 4, 0)));
    rig.send(Command::SetSyncHold { deck: B, on: true });
    rig.play(A);
    rig.play(B);
    rig.render(8.0);
    assert!((rig.speed(B) - 120.0 / 125.0).abs() < 1e-3);
    rig.render(6.0); // across the change
    assert!((rig.speed(B) - 130.0 / 125.0).abs() < 1e-3, "{}", rig.speed(B));
    assert!(rig.apart(1.0) < 0.01, "beats apart by {}", rig.apart(1.0));
}

#[test]
fn a_grid_belongs_to_its_track() {
    let mut rig = Rig::new();
    let first = grid(120.0, 0.0, 4, 0);
    rig.load(A, Some(first.clone()));
    rig.load(B, Some(grid(126.0, 0.0, 4, 0)));
    rig.play(A);
    rig.play(B);
    rig.render(0.5);

    // A new track without a grid on deck A: the old grid goes back to be
    // freed, and sync no longer has anything to go by.
    rig.send(Command::Load { deck: A, track: sine(10) });
    rig.grids[0] = None; // the test's own copy
    rig.render(0.5);
    assert_eq!(Arc::strong_count(&first), 2, "waiting in the return queue");
    rig.ctl.free_retired_tracks();
    assert_eq!(Arc::strong_count(&first), 1);

    rig.play(A);
    rig.send(Command::Sync { deck: B });
    rig.render(0.5);
    assert_eq!(rig.speed(B), 1.0);

    // A corrected grid replaces the one on the deck; the old one is handed
    // back too.
    let second = grid(100.0, 0.0, 4, 0);
    rig.send(Command::SetGrid { deck: A, grid: Some(first.clone()) });
    rig.send(Command::SetGrid { deck: A, grid: Some(second) });
    rig.render(0.1);
    rig.ctl.free_retired_tracks();
    assert_eq!(Arc::strong_count(&first), 1);
    rig.send(Command::Sync { deck: B });
    rig.render(0.1);
    assert!((rig.speed(B) - 100.0 / 126.0).abs() < 1e-12);
}

/// The beat report a clock goes by: where a deck is on its grid, how fast
/// its beats come, and when that is heard.
#[test]
fn the_engine_reports_its_decks_beats() {
    use djane_engine::BeatReport;

    const RATE: u32 = 8000;
    let (mut engine, mut ctl) = Engine::new(RATE);
    let track = Arc::new(Track { sample_rate: RATE, samples: vec![0.0; RATE as usize * 2 * 120] });
    // Beats every half second from 1.0 s on; the third beat is a ONE.
    let grid = BeatGrid::new(vec![GridSegment { start_s: 1.0, period_s: 0.5, beats: 200 }], 4, 2).unwrap();
    let mut out = vec![0.0f32; RATE as usize * 2];

    // Nothing loaded, no device: an empty report without a time.
    engine.process(&mut out, 2);
    assert_eq!(ctl.shared().beats().read(), BeatReport { crossfader: 0.5, ..Default::default() });

    ctl.send(Command::Load { deck: DeckId::B, track });
    ctl.send(Command::SetGrid { deck: DeckId::B, grid: Some(Arc::new(grid)) });
    ctl.send(Command::SetSpeed { deck: DeckId::B, speed: 1.25 });
    ctl.send(Command::SetCrossfader(0.75));
    engine.process(&mut out[..64], 2);
    let report = ctl.shared().beats().read();
    assert!(!report.decks[1].steady, "a stopped deck is not steady");
    assert_eq!(report.decks[1].beats_per_bar, 4);
    assert_eq!(report.decks[0].beats_per_bar, 0, "deck A has no grid");

    // Playing, on a device that says when each buffer is heard.
    ctl.send(Command::SetPlaying { deck: DeckId::B, playing: true });
    engine.set_heard_time(Some(5_000_000_000));
    engine.process(&mut out, 2); // one second
    let report = ctl.shared().beats().read();
    let position_s = ctl.shared().deck(DeckId::B).position_s();
    assert!((position_s - 1.25).abs() < 0.01, "{position_s}");
    assert!(report.timed);
    assert_eq!(report.at_ns, 6_000_000_000, "the end of the buffer is heard a second later");
    assert_eq!(report.crossfader, 0.75);
    let deck = report.decks[1];
    assert!(deck.steady);
    // 1.25 s is half a beat after the first beat, and the ONE is beat 2.
    assert!((deck.beat - ((position_s - 1.0) / 0.5 - 2.0)).abs() < 1e-9, "{}", deck.beat);
    assert!((deck.beat + 1.5).abs() < 0.03, "{}", deck.beat);
    assert!((deck.beats_per_second - 2.5).abs() < 1e-9, "2 beats a second, at 1.25×");

    // Without a new time from the device, the next buffer follows on.
    engine.process(&mut out[..RATE as usize], 2); // half a second
    assert_eq!(ctl.shared().beats().read().at_ns, 6_500_000_000);

    // A hand on the record: not steady.
    ctl.send(Command::ScratchStart { deck: DeckId::B, at_s: 0.0, delay_s: 0.03 });
    engine.process(&mut out[..64], 2);
    assert!(!ctl.shared().beats().read().decks[1].steady);
}

#[test]
fn a_grid_with_an_absurd_tempo_is_left_alone_and_does_not_hold_up_the_audio() {
    // A beat every 10^200 seconds, as a damaged file might claim. Matching
    // it by octaves would take hundreds of steps on the audio thread, and
    // for ever with a beat that never ends (which a grid does not accept).
    let mut rig = Rig::new();
    rig.load(A, Some(grid(120.0, 0.0, 4, 0)));
    let absurd = GridSegment { start_s: 0.0, period_s: 1e200, beats: 10 };
    rig.load(B, Some(Arc::new(BeatGrid::new(vec![absurd], 4, 0).unwrap())));
    rig.play(A);
    rig.play(B);
    rig.render(0.5);
    rig.send(Command::Sync { deck: B });
    rig.send(Command::SetSyncHold { deck: B, on: true });
    rig.render(0.5);
    assert_eq!(rig.speed(B), 1.0);
    assert!(rig.master.iter().all(|v| v.is_finite()));
}
