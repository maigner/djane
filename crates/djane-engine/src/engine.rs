//! The mixer around the two decks, and the engine's link to the outside.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use rtrb::{Consumer, Producer, RingBuffer};

use crate::beat::{BeatFeed, BeatReport, DeckBeat};
use crate::deck::{Deck, Retired};
use crate::keylock::MAX_BLOCK;
use crate::smooth::Smoothed;
use crate::{BeatGrid, Command, Curve, DeckId, KeyLockQuality, Routing, Track};

const COMMAND_QUEUE: usize = 1024;
const RETIRED_QUEUE: usize = 64;
const MIX_SMOOTHING_S: f32 = 0.005;
/// Part of the crossfader's travel, at each end, over which the cut curve
/// takes a deck from full level to silence.
const CUT_EDGE: f32 = 0.1;
/// How fast the meters fall back, as a time constant.
const METER_FALL_S: f64 = 0.3;
/// Sync never bends a track further than this from its own tempo: a track
/// at about half or double the other's tempo is matched at that ratio.
const SYNC_SPEED_RANGE: (f64, f64) =
    (std::f64::consts::FRAC_1_SQRT_2, std::f64::consts::SQRT_2);
/// The most octaves sync moves a tempo by to bring it into that range;
/// tempi further apart than this are not matched.
const MAX_SYNC_OCTAVES: u32 = 8;
/// A held deck that is further than this from where it belongs, in beats,
/// is jumped into step; closer, it is eased in.
const HOLD_JUMP_BEATS: f64 = 0.05;
/// Two decks count as in step when their tempi, as they sound, are within
/// the first figure of each other (as a fraction) and their beats within
/// the second (in beats).
const IN_STEP_TEMPO: f64 = 0.003;
const IN_STEP_BEATS: f64 = 0.08;
/// How far a held deck's speed may be trimmed to ease out a drift, and the
/// time, in seconds, over which a drift is eased out.
const HOLD_MAX_TRIM: f64 = 0.01;
const HOLD_EASE_S: f64 = 1.0;

/// What the engine reports about one deck. Written by the audio thread, read
/// by anyone.
#[derive(Default)]
pub struct DeckState {
    position_s: AtomicU64,
    playing: AtomicBool,
    loads: AtomicU64,
    peak: AtomicU32,
    speed: AtomicU64,
    sync_hold: AtomicBool,
    key_lock: AtomicBool,
}

impl DeckState {
    /// Playhead in seconds from the start of the track.
    pub fn position_s(&self) -> f64 {
        f64::from_bits(self.position_s.load(Ordering::Relaxed))
    }

    pub fn is_playing(&self) -> bool {
        self.playing.load(Ordering::Relaxed)
    }

    /// How many tracks have been put on this deck; goes up by one each time a
    /// [`Command::Load`] has taken effect.
    pub fn loads(&self) -> u64 {
        self.loads.load(Ordering::Relaxed)
    }

    /// Recent peak level after the EQ and before the level control (1.0 is
    /// full scale).
    pub fn peak(&self) -> f32 {
        f32::from_bits(self.peak.load(Ordering::Relaxed))
    }

    /// The speed the deck plays at: what was set by hand, or by sync.
    pub fn speed(&self) -> f64 {
        f64::from_bits(self.speed.load(Ordering::Relaxed))
    }

    /// Whether the deck is being kept matched to the other one.
    pub fn sync_hold(&self) -> bool {
        self.sync_hold.load(Ordering::Relaxed)
    }

    /// Whether key-lock is switched on for the deck.
    pub fn key_lock(&self) -> bool {
        self.key_lock.load(Ordering::Relaxed)
    }
}

/// Engine state visible to the UI.
#[derive(Default)]
pub struct Shared {
    decks: [DeckState; 2],
    audition: DeckState,
    master_peak: [AtomicU32; 2],
    cue_peak: AtomicU32,
    clipped: AtomicBool,
    beats: BeatFeed,
}

impl Shared {
    /// Where the decks are on their beat grids, and when that is heard:
    /// for a clock that keeps in step with them.
    pub fn beats(&self) -> &BeatFeed {
        &self.beats
    }

    pub fn deck(&self, deck: DeckId) -> &DeckState {
        &self.decks[deck.index()]
    }

    /// The audition player: the track being previewed on the cue bus.
    pub fn audition(&self) -> &DeckState {
        &self.audition
    }

    /// Recent peak of the master bus, left and right, before clipping.
    pub fn master_peak(&self) -> [f32; 2] {
        [
            f32::from_bits(self.master_peak[0].load(Ordering::Relaxed)),
            f32::from_bits(self.master_peak[1].load(Ordering::Relaxed)),
        ]
    }

    pub fn cue_peak(&self) -> f32 {
        f32::from_bits(self.cue_peak.load(Ordering::Relaxed))
    }

    /// Whether the master bus has exceeded full scale since the last call.
    pub fn take_clipped(&self) -> bool {
        self.clipped.swap(false, Ordering::Relaxed)
    }
}

/// A second way in for commands, next to the [`Controller`]'s: for a source
/// that should not wait for the UI, such as a MIDI controller's thread.
/// Each sender must stay with one thread at a time.
pub struct CommandSender {
    commands: Producer<Command>,
}

impl CommandSender {
    /// Queue a command for the engine. Returns `false` if the queue is full.
    pub fn send(&mut self, command: Command) -> bool {
        self.commands.push(command).is_ok()
    }
}

/// The UI's handle on the engine.
pub struct Controller {
    commands: Producer<Command>,
    second: Option<Producer<Command>>,
    retired: Consumer<Arc<Track>>,
    retired_grids: Consumer<Arc<BeatGrid>>,
    shared: Arc<Shared>,
}

impl Controller {
    /// Queue a command for the engine. Returns `false` if the queue is full,
    /// which only happens when nothing is running the engine.
    pub fn send(&mut self, command: Command) -> bool {
        self.commands.push(command).is_ok()
    }

    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    /// The second way in for commands; there is one, so this gives it out
    /// once.
    pub fn take_second_sender(&mut self) -> Option<CommandSender> {
        self.second.take().map(|commands| CommandSender { commands })
    }

    /// Free the tracks and beat grids the engine has finished with. Call
    /// this regularly from a thread that may take its time, such as the UI
    /// thread.
    pub fn free_retired_tracks(&mut self) {
        while self.retired.pop().is_ok() {}
        while self.retired_grids.pop().is_ok() {}
    }
}

pub struct Engine {
    sample_rate: u32,
    decks: [Deck; 2],
    /// Plays a track on the cue bus only, for previewing.
    audition: Deck,
    crossfader: f32,
    curve: Curve,
    fader_gain: [Smoothed; 2],
    cue_mix: Smoothed,
    headroom: Smoothed,
    routing: Routing,

    /// Frames rendered since the engine was made: its clock.
    clock: u64,
    /// When the next frame to be rendered will be heard, on the clock of
    /// [`now_ns`](crate::now_ns), if the engine runs on a device.
    heard_ns: Option<f64>,
    /// Decks that are kept matched to the other deck.
    hold: [bool; 2],
    /// Decks that are fading out to be jumped into step with the other.
    align_wanted: [bool; 2],
    /// Where a held deck is kept relative to the other deck's beat, in
    /// beats: zero until the user nudges it somewhere else.
    hold_offset: [f64; 2],


    commands: Consumer<Command>,
    second_commands: Consumer<Command>,
    retired: Producer<Arc<Track>>,
    retired_grids: Producer<Arc<BeatGrid>>,
    shared: Arc<Shared>,

    deck_peak: [f32; 2],
    master_peak: [f32; 2],
    cue_peak: f32,
}

impl Engine {
    pub fn new(sample_rate: u32) -> (Engine, Controller) {
        let (command_tx, command_rx) = RingBuffer::new(COMMAND_QUEUE);
        let (second_tx, second_rx) = RingBuffer::new(COMMAND_QUEUE);
        let (retired_tx, retired_rx) = RingBuffer::new(RETIRED_QUEUE);
        let (grids_tx, grids_rx) = RingBuffer::new(RETIRED_QUEUE);
        let shared = Arc::new(Shared::default());
        for deck in &shared.decks {
            deck.speed.store(1.0f64.to_bits(), Ordering::Relaxed);
        }

        let smoothed = |value| Smoothed::new(value, MIX_SMOOTHING_S, sample_rate);
        let mut engine = Engine {
            sample_rate,
            decks: [Deck::new(sample_rate, true), Deck::new(sample_rate, true)],
            audition: Deck::new(sample_rate, false),
            crossfader: 0.5,
            curve: Curve::Blend,
            fader_gain: [smoothed(1.0), smoothed(1.0)],
            cue_mix: smoothed(0.0),
            headroom: smoothed(1.0),
            routing: Routing::MasterCue,
            clock: 0,
            heard_ns: None,
            hold: [false; 2],
            align_wanted: [false; 2],
            hold_offset: [0.0; 2],
            commands: command_rx,
            second_commands: second_rx,
            retired: retired_tx,
            retired_grids: grids_tx,
            shared: shared.clone(),
            deck_peak: [0.0; 2],
            master_peak: [0.0; 2],
            cue_peak: 0.0,
        };
        let [a, b] = fader_gains(engine.crossfader, engine.curve);
        engine.fader_gain = [smoothed(a), smoothed(b)];

        let controller = Controller {
            commands: command_tx,
            second: Some(second_tx),
            retired: retired_rx,
            retired_grids: grids_rx,
            shared,
        };
        (engine, controller)
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Choose the setting of the decks' time-stretchers. Call while no
    /// audio is being processed: it allocates.
    pub fn set_key_lock_quality(&mut self, quality: KeyLockQuality) {
        for deck in &mut self.decks {
            deck.set_key_lock_quality(quality);
        }
    }

    /// Tell the engine the rate it is being run at. Call while no audio is
    /// being processed, for example before starting a stream.
    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        self.sample_rate = sample_rate;
        for deck in &mut self.decks {
            deck.set_sample_rate(sample_rate);
        }
        self.audition.set_sample_rate(sample_rate);
        for gain in &mut self.fader_gain {
            gain.set_sample_rate(sample_rate);
        }
        self.cue_mix.set_sample_rate(sample_rate);
        self.headroom.set_sample_rate(sample_rate);
    }

    /// Tell the engine when the first frame of the next [`Engine::process`]
    /// will be heard, on the clock of [`now_ns`](crate::now_ns). Whoever
    /// runs the engine on a device calls this before every buffer; it is
    /// what puts a time on the beat reports. `None`: not known.
    pub fn set_heard_time(&mut self, at_ns: Option<u64>) {
        self.heard_ns = at_ns.map(|ns| ns as f64);
    }

    /// Fill `out` (interleaved, `channels` per frame) with the next stretch
    /// of audio. This is the audio callback.
    pub fn process(&mut self, out: &mut [f32], channels: usize) {
        self.apply_commands();
        for deck in 0..2 {
            if self.hold[deck] {
                self.follow(deck);
            }
        }
        if channels == 0 {
            return;
        }

        let frames = out.len() / channels;
        let fall = (-(frames as f64) / (METER_FALL_S * self.sample_rate as f64)).exp() as f32;
        for peak in self.deck_peak.iter_mut().chain(&mut self.master_peak) {
            *peak *= fall;
        }
        self.cue_peak *= fall;
        let mut clipped = false;

        // In blocks of a fixed largest size: key-lock produces its sound a
        // block at a time.
        for block in out.chunks_mut(channels * MAX_BLOCK) {
            let block_frames = block.len() / channels;
            // Only one deck per block may start its stretcher afresh, so
            // that two such bursts of work never fall into one buffer.
            let mut may_start = true;
            for deck in &mut self.decks {
                if deck.prepare(block_frames, may_start) {
                    may_start = false;
                }
            }
            clipped |= self.render_block(block, channels);
        }

        // The positions now are those after this buffer, heard when its
        // last frame has been.
        if let Some(heard_ns) = &mut self.heard_ns {
            *heard_ns += frames as f64 * 1e9 / self.sample_rate as f64;
        }
        self.publish(clipped);
    }

    /// Render one block that the decks have been prepared for. Returns
    /// whether the master clipped.
    fn render_block(&mut self, out: &mut [f32], channels: usize) -> bool {
        let mut clipped = false;
        for frame in out.chunks_exact_mut(channels) {
            // A deck that has faded out to be lined up is placed now, in
            // the same frame the other deck's position is read in.
            for deck in 0..2 {
                if self.align_wanted[deck] && self.decks[deck].awaiting_align() {
                    self.align(deck);
                }
            }

            let now_s = self.clock as f64 / self.sample_rate as f64;
            self.clock += 1;
            // Each player's leavings are handed on before the next one
            // renders: there is room for one track and one grid, and two
            // players may change track in the same frame.
            let mut retired = Retired::default();
            let a = self.decks[0].render(&mut retired, now_s);
            self.retire(std::mem::take(&mut retired));
            let b = self.decks[1].render(&mut retired, now_s);
            self.retire(std::mem::take(&mut retired));
            let preview = self.audition.render(&mut retired, now_s);
            self.retire(retired);

            let level = [self.decks[0].level.next(), self.decks[1].level.next()];
            let cue = [self.decks[0].cue.next(), self.decks[1].cue.next()];
            let fader = [self.fader_gain[0].next(), self.fader_gain[1].next()];
            let headroom = self.headroom.next();
            let cue_mix = self.cue_mix.next();

            let mut master = [0.0f32; 2];
            let mut cue_out = [0.0f32; 2];
            // A deck's own feed, for the two-channel routing: its level and
            // the crossfader apply, except that CUE opens the crossfader.
            let mut own = [[0.0f32; 2]; 2];
            for ch in 0..2 {
                let (da, db) = (a[ch] * level[0], b[ch] * level[1]);
                master[ch] = (da * fader[0] + db * fader[1]) * headroom;
                let cued = a[ch] * cue[0] + b[ch] * cue[1] + preview[ch];
                cue_out[ch] = cued + (master[ch] - cued) * cue_mix;
                own[0][ch] = da * (fader[0] + (1.0 - fader[0]) * cue[0]);
                own[1][ch] = db * (fader[1] + (1.0 - fader[1]) * cue[1]);
            }

            self.deck_peak[0] = self.deck_peak[0].max(a[0].abs()).max(a[1].abs());
            self.deck_peak[1] = self.deck_peak[1].max(b[0].abs()).max(b[1].abs());
            self.cue_peak = self.cue_peak.max(cue_out[0].abs()).max(cue_out[1].abs());
            for ch in 0..2 {
                self.master_peak[ch] = self.master_peak[ch].max(master[ch].abs());
                if master[ch].abs() > 1.0 {
                    clipped = true;
                    master[ch] = master[ch].clamp(-1.0, 1.0);
                }
                cue_out[ch] = cue_out[ch].clamp(-1.0, 1.0);
            }

            let (first, second) = match self.routing {
                Routing::MasterCue => (master, cue_out),
                Routing::TwoChannels => (own[0], own[1]),
                Routing::Stereo => (master, [0.0; 2]),
            };
            // Whatever went wrong further up, nothing but numbers goes out.
            let sound = |pair: [f32; 2]| pair.map(|v| if v.is_finite() { v } else { 0.0 });
            let (first, second) = (sound(first), sound(second));
            frame.fill(0.0);
            match channels {
                1 => frame[0] = (first[0] + first[1]) * 0.5,
                2 | 3 => frame[..2].copy_from_slice(&first),
                _ => {
                    frame[..2].copy_from_slice(&first);
                    frame[2..4].copy_from_slice(&second);
                }
            }
        }
        clipped
    }

    /// Apply queued commands without producing audio. For use while no
    /// stream is running, so the UI stays responsive.
    pub fn idle(&mut self) {
        self.apply_commands();
        for i in 0..2 {
            let mut retired = Retired::default();
            self.decks[i].settle(&mut retired);
            self.retire(retired);
            if self.align_wanted[i] && self.decks[i].awaiting_align() {
                self.align(i);
            }
        }
        let mut retired = Retired::default();
        self.audition.settle(&mut retired);
        self.retire(retired);
        self.heard_ns = None;
        self.publish(false);
    }

    fn apply_commands(&mut self) {
        while let Ok(command) = self.commands.pop().or_else(|_| self.second_commands.pop()) {
            match command {
                Command::Load { deck, track } => {
                    let mut retired = Retired::default();
                    self.decks[deck.index()].load_at(track, 0.0, &mut retired);
                    self.retire(retired);
                    self.align_wanted[deck.index()] = false;
                }
                Command::SetPlaying { deck, playing } => {
                    let d = deck.index();
                    self.decks[d].set_playing(playing);
                    // A held deck starts in step with the other one.
                    if playing && self.hold[d] && self.can_follow(d) {
                        self.match_tempo(d);
                        self.decks[d].request_align();
                        self.align_wanted[d] = true;
                    }
                }
                Command::Seek { deck, seconds } => {
                    self.decks[deck.index()].seek(seconds);
                    self.align_wanted[deck.index()] = false;
                }
                Command::SetSpeed { deck, speed } => {
                    self.decks[deck.index()].set_speed(speed);
                    self.hold[deck.index()] = false;
                }
                Command::SetGrid { deck, grid } => {
                    let replaced = self.decks[deck.index()].set_grid(grid);
                    self.retire(Retired { track: None, grid: replaced });
                }
                Command::SetKeyLock { deck, on } => self.decks[deck.index()].set_key_lock(on),
                Command::ScratchStart { deck, at_s, delay_s } => {
                    let d = deck.index();
                    let now_s = self.clock as f64 / self.sample_rate as f64;
                    // A deck that is in step with the other one, or held to
                    // it, is to be in step again when the hand lets go.
                    let return_after = (self.hold[d] && self.can_follow(d)) || self.in_step(d);
                    self.decks[d].grab(at_s, now_s, delay_s, return_after);
                    self.align_wanted[d] = false;
                }
                Command::ScratchMove { deck, at_s, position_s } => {
                    self.decks[deck.index()].hand_to(at_s, position_s)
                }
                Command::ScratchEnd { deck } => self.decks[deck.index()].release(),
                Command::SetBend { deck, bend } => self.decks[deck.index()].set_bend(bend),
                Command::Nudge { deck, seconds } => self.decks[deck.index()].nudge(seconds),
                Command::Sync { deck } => self.sync(deck.index()),
                Command::SetSyncHold { deck, on } => {
                    self.hold[deck.index()] = on;
                    if on {
                        self.sync(deck.index());
                    }
                }
                // A value that is not a number is not acted on, here and
                // below: it would stay in the signal path for good.
                Command::SetLevel { deck, gain } if gain.is_finite() => {
                    self.decks[deck.index()].level.set(gain.clamp(0.0, 1.0))
                }
                Command::SetEq { deck, band, gain } if gain.is_finite() => {
                    self.decks[deck.index()].eq.set_gain(band, gain)
                }
                Command::SetCue { deck, on } => {
                    self.decks[deck.index()].cue.set(if on { 1.0 } else { 0.0 })
                }
                Command::SetCrossfader(position) if position.is_finite() => {
                    self.crossfader = position.clamp(0.0, 1.0);
                    self.update_fader();
                }
                Command::SetCurve(curve) => {
                    self.curve = curve;
                    self.update_fader();
                }
                Command::SetCueMix(mix) if mix.is_finite() => self.cue_mix.set(mix.clamp(0.0, 1.0)),
                Command::SetHeadroom(gain) if gain.is_finite() => {
                    self.headroom.set(gain.clamp(0.0, 1.0))
                }
                Command::SetLevel { .. }
                | Command::SetEq { .. }
                | Command::SetCrossfader(_)
                | Command::SetCueMix(_)
                | Command::SetHeadroom(_) => {}
                Command::SetRouting(routing) => self.routing = routing,
                Command::Audition { track, start_s } => {
                    let mut retired = Retired::default();
                    let start_s = if start_s.is_finite() { start_s } else { 0.0 };
                    self.audition.load_at(track, start_s, &mut retired);
                    self.retire(retired);
                    self.audition.set_playing(true);
                }
                Command::SeekAudition { seconds } => self.audition.seek(seconds),
                Command::StopAudition => self.audition.set_playing(false),
            }
        }
    }

    fn update_fader(&mut self) {
        let [a, b] = fader_gains(self.crossfader, self.curve);
        self.fader_gain[0].set(a);
        self.fader_gain[1].set(b);
    }

    /// Hand what a deck has let go of back to the UI side to be freed
    /// there. Freeing memory can take long, so it must not happen on the
    /// audio thread.
    fn retire(&mut self, retired: Retired) {
        // If a queue is full the item is dropped here after all. That needs
        // 64 of them without the UI collecting once.
        if let Some(track) = retired.track {
            let _ = self.retired.push(track);
        }
        if let Some(grid) = retired.grid {
            let _ = self.retired_grids.push(grid);
        }
    }

    /// Whether deck `d` has what it takes to be matched to the other deck:
    /// both have a beat grid, and the other one is playing under its motor.
    fn can_follow(&self, d: usize) -> bool {
        let other = &self.decks[1 - d];
        self.decks[d].grid().is_some()
            && other.grid().is_some()
            && other.is_playing()
            && !other.is_hand_driven()
    }

    /// Whether deck `d` is playing in step with the other deck right now:
    /// both playing with a beat grid, at the same tempo as they sound, their
    /// beats falling together. However that came about: by SYNC, or by hand.
    fn in_step(&self, d: usize) -> bool {
        if !self.can_follow(d) || !self.decks[d].is_playing() {
            return false;
        }
        let (this, other) = (&self.decks[d], &self.decks[1 - d]);
        let (Some(own_grid), Some(other_grid)) = (this.grid(), other.grid()) else {
            return false;
        };
        let own = own_grid.period_at(this.position_s()) / this.motor_speed();
        let others = other_grid.period_at(other.position_s()) / other.motor_speed();
        if !(own / others - 1.0).abs().le(&IN_STEP_TEMPO) {
            return false;
        }
        self.behind(d, false).is_some_and(|(behind, _)| behind.abs() <= IN_STEP_BEATS)
    }

    /// Set deck `d`'s speed so that its tempo equals the other deck's as
    /// that deck plays now. Returns `false` if either has no beat grid.
    fn match_tempo(&mut self, d: usize) -> bool {
        let (this, other) = (&self.decks[d], &self.decks[1 - d]);
        let (Some(own_grid), Some(other_grid)) = (this.grid(), other.grid()) else {
            return false;
        };
        // The other deck's beat length as it sounds, at its speed.
        let heard = other_grid.period_at(other.position_s()) / other.motor_speed();
        if !heard.is_finite() || heard <= 0.0 {
            return false;
        }
        let mut speed = own_grid.period_at(this.position_s()) / heard;
        if !speed.is_finite() || speed <= 0.0 {
            return false;
        }
        // By octaves into the range. The count is limited so that the audio
        // thread comes out of here whatever the numbers are.
        let mut octaves = 0;
        while speed > SYNC_SPEED_RANGE.1 && octaves < MAX_SYNC_OCTAVES {
            speed /= 2.0;
            octaves += 1;
        }
        while speed < SYNC_SPEED_RANGE.0 && octaves < MAX_SYNC_OCTAVES {
            speed *= 2.0;
            octaves += 1;
        }
        if !(SYNC_SPEED_RANGE.0..=SYNC_SPEED_RANGE.1).contains(&speed) {
            return false;
        }
        self.decks[d].set_speed(speed);
        true
    }

    /// How far deck `d` is behind the other deck, in beats, counted round a
    /// cycle of `cycle` beats: the shorter way, so between −cycle/2 and
    /// +cycle/2. Bars are compared with `cycle` = beats per bar, beats with 1.
    fn behind(&self, d: usize, bars: bool) -> Option<(f64, f64)> {
        let (this, other) = (&self.decks[d], &self.decks[1 - d]);
        let (own_grid, other_grid) = (this.grid()?, other.grid()?);
        let cycle = if bars && own_grid.beats_per_bar == other_grid.beats_per_bar {
            own_grid.beats_per_bar as f64
        } else {
            1.0
        };
        let phase = |grid: &BeatGrid, time_s: f64| {
            (grid.beat_position(time_s) - grid.one_beat as f64).rem_euclid(cycle)
        };
        let mut behind =
            phase(other_grid, other.position_s()) - phase(own_grid, this.position_s());
        if behind >= cycle / 2.0 {
            behind -= cycle;
        } else if behind < -cycle / 2.0 {
            behind += cycle;
        }
        Some((behind, cycle))
    }

    /// Place deck `d`, which has faded out for this, where its beats and
    /// bars fall together with the other deck's.
    fn align(&mut self, d: usize) {
        self.align_wanted[d] = false;
        let target = self.behind(d, true).and_then(|(behind, cycle)| {
            let grid = self.decks[d].grid()?;
            let mut beats = grid.beat_position(self.decks[d].position_s()) + behind;
            // Not to before the start of the track: a whole cycle later
            // is in step just the same.
            let mut tries = 0;
            while grid.time_at(beats) < 0.0 && tries < 1000 {
                beats += cycle;
                tries += 1;
            }
            Some(grid.time_at(beats))
        });
        match target {
            Some(seconds) => self.decks[d].align_to(seconds),
            None => self.decks[d].cancel_align(),
        }
    }

    /// Match deck `d` to the other deck, once.
    fn sync(&mut self, d: usize) {
        self.hold_offset[d] = 0.0;
        if !self.match_tempo(d) {
            return;
        }
        if self.decks[d].is_playing()
            && self.decks[1 - d].is_playing()
            && !self.decks[d].is_hand_driven()
        {
            self.decks[d].request_align();
            self.align_wanted[d] = true;
        }
    }

    /// Keep a held deck matched: called once per buffer.
    fn follow(&mut self, d: usize) {
        // A deck under a hand is the hand's. When the hand lets go the
        // deck goes back to where it would have been, which is in step.
        if self.decks[d].is_hand_driven() {
            return;
        }
        if !self.can_follow(d) || !self.match_tempo(d) {
            return;
        }
        if !self.decks[d].is_playing() || self.align_wanted[d] {
            return;
        }
        let Some((behind, _)) = self.behind(d, false) else {
            return;
        };
        // A nudge by the user, of either deck, moves the two against each
        // other on purpose: where they are left is where they are kept from
        // then on.
        if self.decks[d].is_bending() || self.decks[1 - d].is_bending() {
            self.hold_offset[d] = behind;
            return;
        }
        let mut error = behind - self.hold_offset[d];
        if error >= 0.5 {
            error -= 1.0;
        } else if error < -0.5 {
            error += 1.0;
        }
        if error.abs() > HOLD_JUMP_BEATS {
            self.hold_offset[d] = 0.0;
            self.decks[d].request_align();
            self.align_wanted[d] = true;
            return;
        }
        // Ease out a small drift: run a touch faster or slower for a while.
        let other = &self.decks[1 - d];
        let Some(other_grid) = other.grid() else {
            return;
        };
        let heard = other_grid.period_at(other.position_s()) / other.motor_speed();
        let trim = (error * heard / HOLD_EASE_S).clamp(-HOLD_MAX_TRIM, HOLD_MAX_TRIM);
        let speed = self.decks[d].speed() * (1.0 + trim);
        self.decks[d].set_speed(speed);
    }

    fn publish(&self, clipped: bool) {
        let all = self.decks.iter().zip(&self.shared.decks);
        for (deck, state) in all.chain([(&self.audition, &self.shared.audition)]) {
            state.position_s.store(deck.position_s().to_bits(), Ordering::Relaxed);
            state.playing.store(deck.is_playing(), Ordering::Relaxed);
            state.loads.store(deck.loads(), Ordering::Relaxed);
            state.speed.store(deck.speed().to_bits(), Ordering::Relaxed);
        }
        for i in 0..2 {
            self.shared.decks[i].sync_hold.store(self.hold[i], Ordering::Relaxed);
            self.shared.decks[i].key_lock.store(self.decks[i].key_lock(), Ordering::Relaxed);
            self.shared.decks[i].peak.store(self.deck_peak[i].to_bits(), Ordering::Relaxed);
            self.shared.master_peak[i].store(self.master_peak[i].to_bits(), Ordering::Relaxed);
        }
        self.shared.cue_peak.store(self.cue_peak.to_bits(), Ordering::Relaxed);
        if clipped {
            self.shared.clipped.store(true, Ordering::Relaxed);
        }
        self.shared.beats.write(&self.beat_report());
    }

    /// Where the decks are on their beat grids right now.
    fn beat_report(&self) -> BeatReport {
        let mut report = BeatReport {
            at_ns: self.heard_ns.unwrap_or(0.0) as u64,
            timed: self.heard_ns.is_some(),
            crossfader: self.crossfader,
            decks: [DeckBeat::default(); 2],
        };
        for (deck, beat) in self.decks.iter().zip(&mut report.decks) {
            let Some(grid) = deck.grid() else {
                continue;
            };
            let position_s = deck.position_s();
            *beat = DeckBeat {
                beat: grid.beat_position(position_s) - grid.one_beat as f64,
                beats_per_second: deck.motor_speed() / grid.period_at(position_s),
                beats_per_bar: grid.beats_per_bar,
                steady: deck.is_playing() && !deck.is_hand_driven(),
            };
        }
        report
    }
}

/// Gains for deck A and deck B at a crossfader position (0 = A, 1 = B).
pub(crate) fn fader_gains(position: f32, curve: Curve) -> [f32; 2] {
    match curve {
        Curve::Blend => {
            // Exact at the ends, so a deck that is faded out is truly silent.
            if position <= 0.0 {
                [1.0, 0.0]
            } else if position >= 1.0 {
                [0.0, 1.0]
            } else {
                let angle = position * std::f32::consts::FRAC_PI_2;
                [angle.cos(), angle.sin()]
            }
        }
        Curve::Cut => {
            [((1.0 - position) / CUT_EDGE).clamp(0.0, 1.0), (position / CUT_EDGE).clamp(0.0, 1.0)]
        }
    }
}
