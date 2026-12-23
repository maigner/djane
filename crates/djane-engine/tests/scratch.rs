//! A hand on the record, rendered into memory: scratching and nudging.

use std::sync::Arc;

use djane_engine::{BeatGrid, Command, Controller, DeckId, Engine, GridSegment, Track};

const RATE: u32 = 44_100;
const A: DeckId = DeckId::A;
const B: DeckId = DeckId::B;
/// How much later than reported the hand's path is replayed: what the app
/// uses for the mouse.
const DELAY_S: f64 = 0.035;
/// A mouse reports about sixty times a second.
const REPORT_S: f64 = 1.0 / 60.0;
/// A 200 Hz tone at half scale moves at most this much per sample at
/// original speed.
const TONE_STEP: f32 = 0.0143;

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

struct Rig {
    engine: Engine,
    ctl: Controller,
    /// Left channel of the master, everything rendered so far.
    out: Vec<f32>,
    /// Seconds rendered so far: also the "controller clock" of the tests.
    now: f64,
}

impl Rig {
    /// Deck A alone on the master, with a 60-second tone loaded.
    fn new() -> Self {
        let (engine, ctl) = Engine::new(RATE);
        let mut rig = Rig { engine, ctl, out: Vec::new(), now: 0.0 };
        rig.send(Command::SetCrossfader(0.0));
        rig.send(Command::Load { deck: A, track: sine(60) });
        rig
    }

    fn playing() -> Self {
        let mut rig = Rig::new();
        rig.send(Command::SetPlaying { deck: A, playing: true });
        rig.render(1.0);
        rig
    }

    fn send(&mut self, command: Command) {
        assert!(self.ctl.send(command));
    }

    fn render(&mut self, seconds: f64) {
        let mut block = vec![0.0f32; 256 * 2];
        let mut left = (seconds * RATE as f64).round() as usize;
        while left > 0 {
            let frames = left.min(256);
            self.engine.process(&mut block[..frames * 2], 2);
            self.out.extend(block[..frames * 2].chunks_exact(2).map(|f| f[0]));
            left -= frames;
        }
        self.now = self.out.len() as f64 / RATE as f64;
    }

    fn position(&self, deck: DeckId) -> f64 {
        self.ctl.shared().deck(deck).position_s()
    }

    fn grab(&mut self, deck: DeckId) -> f64 {
        let at = self.position(deck);
        self.send(Command::ScratchStart { deck, at_s: self.now, delay_s: DELAY_S });
        at
    }

    /// With the hand down on `deck`, move the record at `speed` (1.0 is
    /// forward at original speed, negative is backward) for `seconds`,
    /// starting from `from`. Reports go out sixty times a second and reach
    /// the engine at its next buffer, as they do from the app. Returns
    /// where the hand ended up.
    fn drag(&mut self, deck: DeckId, from: f64, speed: f64, seconds: f64) -> f64 {
        let started = self.now;
        let mut next_report = started;
        while self.now < started + seconds {
            while next_report <= self.now {
                let position_s = from + speed * (next_report - started);
                self.send(Command::ScratchMove { deck, at_s: next_report, position_s });
                next_report += REPORT_S;
            }
            self.render(256.0 / RATE as f64);
        }
        from + speed * (self.now - started)
    }

    fn largest_jump_since(&self, seconds: f64) -> f32 {
        let from = (seconds * RATE as f64) as usize;
        self.out[from..].windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max)
    }

    /// The last `seconds` of output.
    fn tail(&self, seconds: f64) -> &[f32] {
        &self.out[self.out.len() - (seconds * RATE as f64) as usize..]
    }
}

/// Lengths of the tone's cycles, in samples, from upward zero crossings
/// located between samples.
fn cycles(samples: &[f32]) -> Vec<f64> {
    let crossings: Vec<f64> = samples
        .windows(2)
        .enumerate()
        .filter(|(_, w)| w[0] < 0.0 && w[1] >= 0.0)
        .map(|(i, w)| i as f64 + (-w[0] / (w[1] - w[0])) as f64)
        .collect();
    crossings.windows(2).map(|c| c[1] - c[0]).collect()
}

/// The tone's frequency, and how much its cycles vary in length (largest
/// over smallest, minus one).
fn pitch(samples: &[f32]) -> (f64, f64) {
    let lengths = cycles(samples);
    let mean = lengths.iter().sum::<f64>() / lengths.len() as f64;
    let (min, max) = lengths.iter().fold((f64::MAX, 0.0f64), |(lo, hi), &l| (lo.min(l), hi.max(l)));
    (RATE as f64 / mean, max / min - 1.0)
}

#[test]
fn a_hand_on_the_record_stops_it_and_letting_go_starts_it_again() {
    let mut rig = Rig::playing();
    let grabbed_at = rig.grab(A);
    rig.drag(A, grabbed_at, 0.0, 0.5);

    // Held: the playhead stays where it was grabbed, give or take the few
    // milliseconds it took to stop.
    assert!((rig.position(A) - grabbed_at).abs() < 0.01, "{}", rig.position(A));
    let held = rig.position(A);
    rig.drag(A, grabbed_at, 0.0, 0.2);
    assert!((rig.position(A) - held).abs() < 1e-6, "the record crept on");
    assert!(rig.ctl.shared().deck(A).is_playing(), "the deck is still switched to play");

    // Let go: within a quarter of a second it runs at its speed again.
    rig.send(Command::ScratchEnd { deck: A });
    rig.render(0.25);
    let before = rig.position(A);
    rig.render(1.0);
    assert!((rig.position(A) - before - 1.0).abs() < 1e-4, "{}", rig.position(A) - before);
    let (heard, _) = pitch(rig.tail(0.5));
    assert!((heard - 200.0).abs() < 0.5, "{heard:.1} Hz");

    // Stopping and starting were smooth: no step bigger than the tone's own.
    assert!(rig.largest_jump_since(0.5) < TONE_STEP * 1.5, "{}", rig.largest_jump_since(0.5));
}

#[test]
fn the_record_follows_the_hand_at_a_steady_pitch() {
    for (speed, expected_hz) in [(1.0, 200.0), (0.5, 100.0), (2.0, 400.0), (-1.0, 200.0), (-1.7, 340.0)] {
        let mut rig = Rig::playing();
        rig.send(Command::Seek { deck: A, seconds: 20.0 });
        rig.render(0.3);
        let from = rig.grab(A);
        let end = rig.drag(A, from, speed, 1.5);

        // The playhead is where the hand is, the replay delay behind.
        let behind = (end - rig.position(A)) / speed;
        assert!((behind - DELAY_S).abs() < 0.012, "at {speed}: {:.1} ms behind the hand", behind * 1e3);

        // The pitch is the tone's times the speed, and steady: no cycle
        // more than 2 % longer than another, though the reports reach the
        // engine at uneven moments.
        let (heard, wobble) = pitch(rig.tail(1.0));
        assert!((heard - expected_hz).abs() < expected_hz * 0.005, "at {speed}: {heard:.1} Hz");
        assert!(wobble < 0.02, "at {speed}: cycle lengths vary by {:.1} %", wobble * 100.0);

        let limit = TONE_STEP * speed.abs() as f32 * 1.5 + 0.005;
        assert!(rig.largest_jump_since(1.0) < limit, "at {speed}: {}", rig.largest_jump_since(1.0));
    }
}

#[test]
fn back_and_forth_is_smooth() {
    let mut rig = Rig::playing();
    rig.send(Command::Seek { deck: A, seconds: 20.0 });
    rig.render(0.3);
    let mut at = rig.grab(A);
    for speed in [-2.0, 2.5, -1.0, 3.0, -3.0, 0.0, 1.0] {
        at = rig.drag(A, at, speed, 0.12);
    }
    rig.send(Command::ScratchEnd { deck: A });
    rig.render(0.5);
    // Nothing steeper than the tone at the fastest stroke, three times
    // original speed.
    assert!(rig.largest_jump_since(1.0) < TONE_STEP * 3.0 * 1.5, "{}", rig.largest_jump_since(1.0));
    assert!(rig.ctl.shared().deck(A).is_playing());
}

#[test]
fn scratching_a_stopped_deck_sounds_and_leaves_it_stopped() {
    let mut rig = Rig::new();
    rig.render(0.05);
    rig.send(Command::Seek { deck: A, seconds: 10.0 });
    rig.render(0.2);
    assert!((rig.position(A) - 10.0).abs() < 1e-9);
    assert!(rig.out.iter().all(|&s| s == 0.0), "a stopped deck is silent");

    let from = rig.grab(A);
    let end = rig.drag(A, from, 1.0, 1.0);
    let (heard, _) = pitch(rig.tail(0.5));
    assert!((heard - 200.0).abs() < 1.0, "{heard:.1} Hz");

    rig.send(Command::ScratchEnd { deck: A });
    rig.render(0.5);
    assert!(!rig.ctl.shared().deck(A).is_playing());
    // It came to rest a little past where the hand left it, and is silent.
    let rest = rig.position(A);
    assert!(rest > end - DELAY_S - 0.01 && rest < end + 0.1, "{rest} vs {end}");
    assert!(rig.tail(0.1).iter().all(|&s| s == 0.0));
    assert!(rig.largest_jump_since(0.0) < TONE_STEP * 1.5);
}

#[test]
fn the_ends_of_the_track_stop_the_hand() {
    let mut rig = Rig::playing();
    let from = rig.grab(A);
    // Dragged back to well before the start …
    rig.drag(A, from, -10.0, 0.5);
    assert!(rig.position(A) < 1e-6, "{}", rig.position(A));
    // … and forward to well past the end.
    rig.drag(A, 0.0, 200.0, 0.6);
    rig.render(0.1);
    assert!((rig.position(A) - 60.0).abs() < 1e-6, "{}", rig.position(A));
    assert!(rig.ctl.shared().deck(A).is_playing(), "the hand does not switch the deck off");

    // Let go at the end: the deck stops there, as at the end of any track.
    rig.send(Command::ScratchEnd { deck: A });
    rig.render(0.5);
    assert!(!rig.ctl.shared().deck(A).is_playing());
}

#[test]
fn key_lock_steps_aside_for_the_hand_and_comes_back() {
    let mut rig = Rig::new();
    rig.send(Command::SetKeyLock { deck: A, on: true });
    rig.send(Command::SetSpeed { deck: A, speed: 1.06 });
    rig.send(Command::SetPlaying { deck: A, playing: true });
    rig.render(1.5);
    let (before, _) = pitch(rig.tail(0.5));
    assert!((before - 200.0).abs() < 0.5, "{before:.1} Hz");

    // Under the hand the record sounds as a record: at twice the speed, an
    // octave up, key-lock or not.
    let from = rig.grab(A);
    rig.drag(A, from, 2.0, 1.0);
    let (under_hand, _) = pitch(rig.tail(0.5));
    assert!((under_hand - 400.0).abs() < 2.0, "{under_hand:.1} Hz");

    rig.send(Command::ScratchEnd { deck: A });
    rig.render(1.0);
    let (after, _) = pitch(rig.tail(0.5));
    assert!((after - 200.0).abs() < 0.5, "{after:.1} Hz");
    // No clicks on the way in or out.
    assert!(rig.largest_jump_since(1.0) < TONE_STEP * 2.0 * 1.5 + 0.01, "{}", rig.largest_jump_since(1.0));
}

#[test]
fn a_bend_nudges_the_speed_and_goes_away_again() {
    let mut rig = Rig::playing();
    rig.send(Command::SetBend { deck: A, bend: 0.04 });
    rig.render(0.3); // the bend comes in gradually
    let before = rig.position(A);
    rig.render(1.0);
    assert!((rig.position(A) - before - 1.04).abs() < 1e-3, "{}", rig.position(A) - before);
    assert_eq!(rig.ctl.shared().deck(A).speed(), 1.0, "the pitch setting is untouched");

    rig.send(Command::SetBend { deck: A, bend: 0.0 });
    rig.render(0.3);
    let before = rig.position(A);
    rig.render(1.0);
    assert!((rig.position(A) - before - 1.0).abs() < 1e-6);
    assert!(rig.largest_jump_since(0.5) < TONE_STEP * 1.1);

    // With key-lock, a bend changes the tempo only.
    let mut rig = Rig::new();
    rig.send(Command::SetKeyLock { deck: A, on: true });
    rig.send(Command::SetPlaying { deck: A, playing: true });
    rig.send(Command::SetBend { deck: A, bend: 0.05 });
    rig.render(2.0);
    let (heard, _) = pitch(rig.tail(1.0));
    assert!((heard - 200.0).abs() < 0.5, "{heard:.1} Hz");
}

#[test]
fn a_held_deck_is_left_to_the_hand_and_rejoins_afterwards() {
    let grid = |bpm: f64, first: f64| {
        let segment = GridSegment { start_s: first, period_s: 60.0 / bpm, beats: 100_000 };
        Arc::new(BeatGrid::new(vec![segment], 4, 0).unwrap())
    };
    let (grid_a, grid_b) = (grid(120.0, 0.1), grid(126.0, 0.3));
    let mut rig = Rig::new();
    rig.send(Command::SetGrid { deck: A, grid: Some(grid_a.clone()) });
    rig.send(Command::Load { deck: B, track: sine(60) });
    rig.send(Command::SetGrid { deck: B, grid: Some(grid_b.clone()) });
    rig.send(Command::SetPlaying { deck: A, playing: true });
    rig.send(Command::SetPlaying { deck: B, playing: true });
    rig.send(Command::SetSyncHold { deck: B, on: true });
    rig.render(2.0);
    let apart = |rig: &Rig| {
        let d = (grid_a.beat_position(rig.position(A)) - grid_b.beat_position(rig.position(B)))
            .rem_euclid(1.0);
        d.min(1.0 - d)
    };
    assert!(apart(&rig) < 1e-3);

    // The hand holds deck B still for a second: sync does not pull it away.
    let from = rig.grab(B);
    rig.drag(B, from, 0.0, 1.0);
    assert!((rig.position(B) - from).abs() < 0.01, "sync moved a record that was being held");

    // Let go: it comes back up to speed and into step.
    rig.send(Command::ScratchEnd { deck: B });
    rig.render(2.0);
    assert!(apart(&rig) < 0.01, "beats apart by {}", apart(&rig));
    assert!(rig.ctl.shared().deck(B).sync_hold());
}

#[test]
fn a_nudge_on_a_held_deck_stays_where_it_was_put() {
    let grid = |bpm: f64, first: f64| {
        let segment = GridSegment { start_s: first, period_s: 60.0 / bpm, beats: 100_000 };
        Arc::new(BeatGrid::new(vec![segment], 4, 0).unwrap())
    };
    let (grid_a, grid_b) = (grid(120.0, 0.1), grid(126.0, 0.3));
    let mut rig = Rig::new();
    rig.send(Command::SetGrid { deck: A, grid: Some(grid_a.clone()) });
    rig.send(Command::Load { deck: B, track: sine(60) });
    rig.send(Command::SetGrid { deck: B, grid: Some(grid_b.clone()) });
    rig.send(Command::SetPlaying { deck: A, playing: true });
    rig.send(Command::SetPlaying { deck: B, playing: true });
    rig.send(Command::SetSyncHold { deck: B, on: true });
    rig.render(2.0);
    // How far deck B is ahead of deck A, in beats.
    let ahead = |rig: &Rig| {
        let d = (grid_b.beat_position(rig.position(B)) - grid_a.beat_position(rig.position(A)))
            .rem_euclid(1.0);
        if d > 0.5 { d - 1.0 } else { d }
    };
    assert!(ahead(&rig).abs() < 1e-3);

    // The user runs deck B 3 % fast for a second: about 0.06 beats ahead.
    rig.send(Command::SetBend { deck: B, bend: 0.03 });
    rig.render(1.0);
    rig.send(Command::SetBend { deck: B, bend: 0.0 });
    rig.render(0.5);
    let moved = ahead(&rig);
    assert!(moved > 0.04 && moved < 0.08, "{moved}");

    // Hold keeps the tempo matched and leaves the deck where it was put.
    rig.render(10.0);
    assert!((ahead(&rig) - moved).abs() < 0.003, "{} then {}", moved, ahead(&rig));
}

#[test]
fn loading_a_track_takes_the_record_out_of_the_hand() {
    let mut rig = Rig::playing();
    let from = rig.grab(A);
    rig.drag(A, from, 1.0, 0.2);
    rig.send(Command::Load { deck: A, track: sine(5) });
    rig.render(0.2);
    // Reports for the old track are ignored; the new one sits at its start.
    rig.send(Command::ScratchMove { deck: A, at_s: rig.now, position_s: 3.0 });
    rig.render(0.3);
    assert_eq!(rig.position(A), 0.0);
    assert!(!rig.ctl.shared().deck(A).is_playing());
    assert!(rig.tail(0.1).iter().all(|&s| s == 0.0));
}

#[test]
fn scratch_commands_on_an_empty_deck_do_nothing() {
    let (mut engine, mut ctl) = Engine::new(RATE);
    ctl.send(Command::ScratchStart { deck: A, at_s: 0.0, delay_s: DELAY_S });
    ctl.send(Command::ScratchMove { deck: A, at_s: 0.1, position_s: 5.0 });
    ctl.send(Command::ScratchEnd { deck: A });
    ctl.send(Command::SetBend { deck: A, bend: f64::NAN });
    let mut out = vec![0.0f32; 2 * 4410];
    engine.process(&mut out, 2);
    assert!(out.iter().all(|&s| s == 0.0));
}

fn steady_grid(bpm: f64, first: f64) -> Arc<BeatGrid> {
    let segment = GridSegment { start_s: first, period_s: 60.0 / bpm, beats: 100_000 };
    Arc::new(BeatGrid::new(vec![segment], 4, 0).unwrap())
}

/// Deck A at 120 BPM and deck B at 126 BPM, both playing.
fn two_decks() -> (Rig, Arc<BeatGrid>, Arc<BeatGrid>) {
    let (grid_a, grid_b) = (steady_grid(120.0, 0.1), steady_grid(126.0, 0.3));
    let mut rig = Rig::new();
    rig.send(Command::SetGrid { deck: A, grid: Some(grid_a.clone()) });
    rig.send(Command::Load { deck: B, track: sine(60) });
    rig.send(Command::SetGrid { deck: B, grid: Some(grid_b.clone()) });
    rig.send(Command::SetPlaying { deck: A, playing: true });
    rig.send(Command::SetPlaying { deck: B, playing: true });
    rig.render(1.0);
    (rig, grid_a, grid_b)
}

#[test]
fn a_synced_deck_is_back_in_step_when_the_hand_lets_go() {
    let (mut rig, grid_a, grid_b) = two_decks();
    // Synced once, with the SYNC button; no hold.
    rig.send(Command::Sync { deck: B });
    rig.render(1.0);
    let bars_apart = |rig: &Rig| {
        let d = (grid_a.bar_position(rig.position(A)) - grid_b.bar_position(rig.position(B)))
            .rem_euclid(4.0);
        d.min(4.0 - d)
    };
    assert!(bars_apart(&rig) < 1e-6);
    let (before, speed, started) = (rig.position(B), rig.ctl.shared().deck(B).speed(), rig.now);

    // The hand takes deck B well away from where it was: back, forth, held.
    let mut at = rig.grab(B);
    for stroke in [-3.0, 2.0, -1.0, 0.0, 4.0] {
        at = rig.drag(B, at, stroke, 0.26);
    }
    assert!(bars_apart(&rig) > 0.05, "the hand should have taken it out of step");

    rig.send(Command::ScratchEnd { deck: B });
    rig.render(0.1);
    // Where it would have been had nobody touched it, to the sample; and
    // so in step, bar for bar.
    let untouched = before + (rig.now - started) * speed;
    assert!((rig.position(B) - untouched).abs() < 1e-4, "{} vs {untouched}", rig.position(B));
    assert!(bars_apart(&rig) < 1e-4, "bars apart by {}", bars_apart(&rig));
    assert!(rig.ctl.shared().deck(B).is_playing());
    rig.render(20.0);
    assert!(bars_apart(&rig) < 1e-3, "after 20 s: {}", bars_apart(&rig));
}

#[test]
fn the_way_back_into_step_does_not_click() {
    let (mut rig, ..) = two_decks();
    rig.send(Command::SetCrossfader(1.0)); // listen to deck B
    rig.send(Command::Sync { deck: B });
    rig.render(1.0);
    let from = rig.grab(B);
    rig.drag(B, from, -1.0, 0.5);
    rig.send(Command::ScratchEnd { deck: B });
    rig.render(0.5);
    assert!(rig.largest_jump_since(2.0) < TONE_STEP * 1.5, "{}", rig.largest_jump_since(2.0));
}

#[test]
fn a_deck_that_was_not_in_step_carries_on_from_where_it_was_let_go() {
    // Both decks play, at their own tempi: nothing to go back to.
    let (mut rig, ..) = two_decks();
    let from = rig.grab(B);
    let end = rig.drag(B, from, -1.0, 1.0);
    rig.send(Command::ScratchEnd { deck: B });
    rig.render(0.5);
    // About a second before where it was grabbed, plus the half second
    // played since; not two and a half seconds further on.
    let expected = end + 0.5;
    assert!((rig.position(B) - expected).abs() < 0.1, "{} vs {expected}", rig.position(B));
}

#[test]
fn decks_matched_by_hand_count_as_in_step_too() {
    // Two tracks at the same tempo, started together, no SYNC pressed.
    let grid = steady_grid(120.0, 0.1);
    let mut rig = Rig::new();
    rig.send(Command::SetGrid { deck: A, grid: Some(grid.clone()) });
    rig.send(Command::Load { deck: B, track: sine(60) });
    rig.send(Command::SetGrid { deck: B, grid: Some(grid.clone()) });
    rig.send(Command::SetPlaying { deck: A, playing: true });
    rig.send(Command::SetPlaying { deck: B, playing: true });
    rig.render(2.0);

    let from = rig.grab(B);
    rig.drag(B, from, 3.0, 0.7);
    rig.send(Command::ScratchEnd { deck: B });
    rig.render(0.2);
    assert!((rig.position(B) - rig.position(A)).abs() < 1e-4, "{} vs {}", rig.position(B), rig.position(A));
}

#[test]
fn pausing_under_the_hand_leaves_the_deck_where_the_hand_does() {
    let (mut rig, ..) = two_decks();
    rig.send(Command::Sync { deck: B });
    rig.render(1.0);
    let from = rig.grab(B);
    let end = rig.drag(B, from, 1.0, 0.3);
    rig.send(Command::SetPlaying { deck: B, playing: false });
    rig.drag(B, end, 0.0, 0.3);
    rig.send(Command::ScratchEnd { deck: B });
    rig.render(0.5);
    assert!(!rig.ctl.shared().deck(B).is_playing());
    assert!((rig.position(B) - end).abs() < 0.05, "{} vs {end}", rig.position(B));
}

#[test]
fn a_nudge_moves_a_playing_deck_by_what_was_asked_and_promptly() {
    for seconds in [0.02, -0.02, 0.15, -0.15] {
        let mut rig = Rig::playing();
        let (before, started) = (rig.position(A), rig.now);
        rig.send(Command::Nudge { deck: A, seconds });

        // A small nudge is as good as done after a tenth of a second.
        rig.render(0.1);
        let moved = rig.position(A) - before - (rig.now - started);
        if seconds.abs() < 0.05 {
            assert!((moved - seconds).abs() < 0.002, "{seconds}: {moved} after 0.1 s");
        }
        // Any of them is done, exactly, within a second (going back is
        // the slower way: the deck does not drop below 0.65 of its speed) …
        rig.render(0.9);
        let moved = rig.position(A) - before - (rig.now - started);
        assert!((moved - seconds).abs() < 1e-4, "{seconds}: moved {moved}");
        // … and then the deck runs at its own speed again.
        let (at, then) = (rig.position(A), rig.now);
        rig.render(1.0);
        assert!((rig.position(A) - at - (rig.now - then)).abs() < 1e-9);

        // On the way the deck never ran faster than 1.7 times its speed or
        // slower than 0.65 times, and the sound has no step in it.
        assert!(rig.largest_jump_since(1.0) < TONE_STEP * 1.7 * 1.1, "{seconds}: {}", rig.largest_jump_since(1.0));
        assert_eq!(rig.ctl.shared().deck(A).speed(), 1.0, "the pitch setting is untouched");
    }
}

#[test]
fn nudges_add_up() {
    let mut rig = Rig::playing();
    let (before, started) = (rig.position(A), rig.now);
    // As a scroll delivers them: a little every frame.
    for _ in 0..20 {
        rig.send(Command::Nudge { deck: A, seconds: 0.004 });
        rig.render(1.0 / 60.0);
    }
    rig.render(0.3);
    let moved = rig.position(A) - before - (rig.now - started);
    assert!((moved - 0.08).abs() < 1e-4, "moved {moved}");
}

#[test]
fn the_deck_follows_a_scroll_closely_and_stops_when_it_stops() {
    let mut rig = Rig::playing();
    let (before, started) = (rig.position(A), rig.now);
    for _ in 0..30 {
        rig.send(Command::Nudge { deck: A, seconds: 0.003 });
        rig.render(1.0 / 60.0);
    }
    // The fingers have just stopped, 90 ms of nudge asked for in all: the
    // deck is within 10 ms of it already.
    let moved = rig.position(A) - before - (rig.now - started);
    assert!((moved - 0.09).abs() < 0.010, "moved {moved} by the time the scroll ended");
    // A tenth of a second later it has arrived.
    rig.render(0.1);
    let moved = rig.position(A) - before - (rig.now - started);
    assert!((moved - 0.09).abs() < 0.001, "moved {moved} a moment later");
}

#[test]
fn a_nudge_moves_a_stopped_deck_at_once() {
    let mut rig = Rig::new();
    rig.render(0.05);
    rig.send(Command::Seek { deck: A, seconds: 10.0 });
    rig.render(0.1);
    rig.send(Command::Nudge { deck: A, seconds: 0.25 });
    rig.render(0.01);
    assert!((rig.position(A) - 10.25).abs() < 1e-9, "{}", rig.position(A));
    rig.send(Command::Nudge { deck: A, seconds: -20.0 });
    rig.render(0.01);
    assert_eq!(rig.position(A), 0.0, "not past the start");
    assert!(rig.out.iter().all(|&s| s == 0.0), "and without a sound");
}

#[test]
fn with_key_lock_a_nudge_leaves_the_pitch_alone() {
    let mut rig = Rig::new();
    rig.send(Command::SetKeyLock { deck: A, on: true });
    rig.send(Command::SetSpeed { deck: A, speed: 1.04 });
    rig.send(Command::SetPlaying { deck: A, playing: true });
    rig.render(1.0);
    for seconds in [0.05, -0.05, 0.1, -0.1] {
        rig.send(Command::Nudge { deck: A, seconds });
        rig.render(0.5);
    }
    let (heard, wobble) = pitch(rig.tail(2.0));
    assert!((heard - 200.0).abs() < 0.5, "{heard:.1} Hz");
    assert!(wobble < 0.05, "cycle lengths vary by {:.1} %", wobble * 100.0);
    assert!(rig.largest_jump_since(1.0) < 0.04, "{}", rig.largest_jump_since(1.0));
}

#[test]
fn nudging_either_deck_of_a_held_pair_moves_them_apart_for_good() {
    let (mut rig, grid_a, grid_b) = two_decks();
    rig.send(Command::SetSyncHold { deck: B, on: true });
    rig.render(2.0);
    // How far deck B is ahead of deck A, in beats.
    let ahead = |rig: &Rig| {
        let d = (grid_b.beat_position(rig.position(B)) - grid_a.beat_position(rig.position(A)))
            .rem_euclid(1.0);
        if d > 0.5 { d - 1.0 } else { d }
    };
    assert!(ahead(&rig).abs() < 1e-3);

    // The held deck is nudged forward by 0.04 of a beat of its track.
    rig.send(Command::Nudge { deck: B, seconds: 0.04 * 60.0 / 126.0 });
    rig.render(5.0);
    assert!((ahead(&rig) - 0.04).abs() < 0.004, "{}", ahead(&rig));

    // Then the other deck is nudged 30 ms forward, 0.06 of a beat: B is now
    // 0.02 behind, and hold does not pull it after A.
    rig.send(Command::Nudge { deck: A, seconds: 0.03 });
    rig.render(5.0);
    assert!((ahead(&rig) + 0.02).abs() < 0.004, "{}", ahead(&rig));
}
