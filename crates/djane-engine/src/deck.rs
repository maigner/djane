//! One deck: a track, a playhead, and the deck's EQ, level and cue switch.

use std::sync::Arc;

use crate::eq::Eq3;
use crate::interp::read_stereo;
use crate::keylock::{KeyLock, KeyLockQuality};
use crate::scratch::Hand;
use crate::smooth::Smoothed;
use crate::{BeatGrid, Track};

/// Things a deck has let go of. Freeing memory can take long, so the audio
/// thread does not drop them itself: the caller passes them on to be freed
/// elsewhere.
#[derive(Default)]
pub struct Retired {
    pub track: Option<Arc<Track>>,
    pub grid: Option<Arc<BeatGrid>>,
}

/// Length of the fade that covers play, pause, seek and load.
const DECLICK_S: f64 = 0.004;
const CONTROL_SMOOTHING_S: f32 = 0.005;
/// Time constant of the crossfade between the plain and the key-locked
/// sound of a deck.
const KEYLOCK_FADE_S: f32 = 0.003;
/// Key-lock is used for speeds in this range; beyond it the deck plays
/// plainly, pitch moving with speed.
const KEYLOCK_SPEEDS: std::ops::RangeInclusive<f64> = 0.5..=2.0;
/// How closely the record follows the hand: the time constant with which
/// the playhead closes in on where the hand wants it.
const HAND_FOLLOW_S: f64 = 0.004;
/// How long the record takes to pick up the motor's speed after the hand
/// lets go.
const SPIN_UP_S: f64 = 0.08;
/// How quickly a speed bend comes and goes.
const BEND_SMOOTHING_S: f64 = 0.02;
/// The furthest a bend may go, as a fraction of the speed.
const MAX_BEND: f64 = 0.5;
/// The time constant with which a nudge is carried out.
const NUDGE_S: f64 = 0.03;
/// While a nudge is carried out the deck runs at no less and no more than
/// these multiples of its speed. With the pitch control anywhere within
/// ±16 % that stays inside what key-lock can follow.
const NUDGE_SPEEDS: (f64, f64) = (0.65, 1.7);
/// A deck that plays at exactly the track's own rate but with its playhead
/// between two samples (after a scratch or a nudge) is eased onto whole
/// samples, this fraction of a frame per frame: half a frame takes 23 ms
/// and shifts the pitch by less than a cent meanwhile.
const SETTLE_STEP: f64 = 1.0 / 2048.0;

/// The place in a track to jump to, within the track: a whole frame if
/// the deck plays the track at its own rate (`plain`).
///
/// Between two samples every sample played has to be worked out from its
/// neighbours, which costs treble (3.5 dB at 15 kHz half-way between two)
/// for as long as the deck stays there; on a sample the track is played as
/// it is. At any other speed the playhead is between samples most of the
/// time anyway, and the place is taken as given, to the last digit.
fn landing(frame: f64, track: &Track, plain: bool) -> f64 {
    let frame = if plain { frame.round() } else { frame };
    frame.clamp(0.0, track.frames() as f64)
}

/// What moves the record.
///
/// The hand's path is kept in place here, large as it is, and not behind a
/// pointer: a hand comes down while audio is running, and the audio thread
/// must not allocate.
#[allow(clippy::large_enum_variant)]
enum Drive {
    /// The motor: the playhead runs at the deck's speed.
    Motor,
    /// A hand: the playhead follows the path the hand reports.
    Hand(Hand),
    /// The hand has let go and the record is picking up the motor's speed.
    Coasting,
}

/// Something that must wait until the deck has faded to silence.
enum Pending {
    Seek(f64),
    /// A new track, and where in it (seconds) the playhead starts.
    Load(Arc<Track>, f64),
    /// Fade out and wait to be told where to carry on: for lining the deck
    /// up with the other one.
    Align,
    /// Go back to where the deck would be had the hand not touched it.
    Return,
}

pub struct Deck {
    sample_rate: u32,
    track: Option<Arc<Track>>,
    /// Playhead in track frames.
    pos: f64,
    /// Playback speed set by the user; 1.0 is original.
    speed: f64,
    /// Whether the deck is meant to be running.
    playing: bool,
    /// Fade gain, 0..1: follows `playing` over [`DECLICK_S`].
    run: f32,
    run_step: f32,
    pending: Option<Pending>,
    /// Whether play was pressed while a load was still waiting.
    play_after_load: bool,
    /// How many tracks have been put on this deck so far.
    loads: u64,
    /// Where the beats of the track on the deck are, if known.
    grid: Option<Arc<BeatGrid>>,
    /// The grid of a track that is waiting to be loaded.
    grid_for_load: Option<Arc<BeatGrid>>,
    drive: Drive,
    /// While a hand has a playing record that is to go back afterwards:
    /// where the playhead would be had the hand not touched it, in track
    /// frames. It runs on at the motor's speed.
    untouched: Option<f64>,
    /// How fast the record moves under the hand or while coasting, in
    /// track frames per output frame.
    velocity: f64,
    follow_k: f64,
    coast_k: f64,
    /// The speed bend in force, and the one asked for.
    bend: f64,
    bend_target: f64,
    /// What is left of a nudge to carry out, in track frames, and how much
    /// of it each frame of the current block carries out.
    nudge_owed: f64,
    nudge_step: f64,
    /// The time-stretcher, on decks that have key-lock.
    keylock: Option<KeyLock>,
    quality: KeyLockQuality,
    /// Whether key-lock is switched on.
    key_lock: bool,
    /// 0 = the plain sound, 1 = the key-locked sound.
    lock_mix: Smoothed,
    /// Whether the stretcher holds output for the block being rendered.
    block_stretched: bool,
    pub eq: Eq3,
    pub level: Smoothed,
    pub cue: Smoothed,
}

impl Deck {
    /// `with_key_lock` gives the deck a time-stretcher. Creating one
    /// allocates: decks are made away from the audio thread.
    pub fn new(sample_rate: u32, with_key_lock: bool) -> Self {
        let mut deck = Deck {
            sample_rate,
            track: None,
            pos: 0.0,
            speed: 1.0,
            playing: false,
            run: 0.0,
            run_step: 0.0,
            pending: None,
            play_after_load: false,
            loads: 0,
            grid: None,
            grid_for_load: None,
            drive: Drive::Motor,
            untouched: None,
            velocity: 0.0,
            follow_k: 1.0,
            coast_k: 1.0,
            bend: 0.0,
            bend_target: 0.0,
            nudge_owed: 0.0,
            nudge_step: 0.0,
            keylock: with_key_lock.then(|| KeyLock::new(sample_rate, KeyLockQuality::default())),
            quality: KeyLockQuality::default(),
            key_lock: false,
            lock_mix: Smoothed::new(0.0, KEYLOCK_FADE_S, sample_rate),
            block_stretched: false,
            eq: Eq3::new(sample_rate),
            level: Smoothed::new(1.0, CONTROL_SMOOTHING_S, sample_rate),
            cue: Smoothed::new(0.0, CONTROL_SMOOTHING_S, sample_rate),
        };
        deck.set_sample_rate(sample_rate);
        deck
    }

    /// Call away from the audio thread: a deck with key-lock gets a new
    /// stretcher for the new rate, which allocates.
    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        if self.keylock.is_some() && sample_rate != self.sample_rate {
            self.keylock = Some(KeyLock::new(sample_rate, self.quality));
            self.block_stretched = false;
            self.lock_mix.jump(0.0);
        }
        self.lock_mix.set_sample_rate(sample_rate);
        self.sample_rate = sample_rate;
        self.follow_k = 1.0 - (-1.0 / (HAND_FOLLOW_S * sample_rate as f64)).exp();
        self.coast_k = 1.0 - (-1.0 / (SPIN_UP_S / 3.0 * sample_rate as f64)).exp();
        self.run_step = (1.0 / (DECLICK_S * sample_rate as f64)) as f32;
        self.eq.set_sample_rate(sample_rate);
        self.level.set_sample_rate(sample_rate);
        self.cue.set_sample_rate(sample_rate);
    }

    /// Stop the deck and put a track on it once it has faded to silence,
    /// with the playhead `start_s` seconds in. A track that was still
    /// waiting to be loaded is superseded and goes to `retired`.
    pub fn load_at(&mut self, track: Arc<Track>, start_s: f64, retired: &mut Retired) {
        self.playing = false;
        self.play_after_load = false;
        self.drive = Drive::Motor;
        self.untouched = None;
        if let Some(Pending::Load(superseded, _)) =
            self.pending.replace(Pending::Load(track, start_s))
        {
            retired.track = Some(superseded);
        }
        retired.grid = self.grid_for_load.take();
    }

    /// Say where the beats are: of the track that is waiting to be loaded
    /// if there is one, else of the track on the deck. Returns the grid
    /// this replaces.
    pub fn set_grid(&mut self, grid: Option<Arc<BeatGrid>>) -> Option<Arc<BeatGrid>> {
        if self.load_pending() {
            std::mem::replace(&mut self.grid_for_load, grid)
        } else {
            std::mem::replace(&mut self.grid, grid)
        }
    }

    pub fn grid(&self) -> Option<&BeatGrid> {
        self.grid.as_deref()
    }

    pub fn set_key_lock(&mut self, on: bool) {
        self.key_lock = on;
    }

    /// Choose the stretcher's setting. This makes a new stretcher, which
    /// allocates: call it away from the audio thread.
    pub fn set_key_lock_quality(&mut self, quality: KeyLockQuality) {
        if self.keylock.is_some() && quality != self.quality {
            self.keylock = Some(KeyLock::new(self.sample_rate, quality));
            self.block_stretched = false;
            self.lock_mix.jump(0.0);
        }
        self.quality = quality;
    }

    pub fn key_lock(&self) -> bool {
        self.key_lock
    }

    /// The playhead has jumped: what the stretcher holds no longer belongs
    /// to what plays. Jumps happen while the deck is silent, so switching
    /// to the plain sound at once is not heard.
    fn drop_stretched(&mut self) {
        if let Some(lock) = &mut self.keylock {
            lock.invalidate();
        }
        self.block_stretched = false;
        self.lock_mix.jump(0.0);
    }

    /// Get ready to render the next `frames` frames (at most
    /// [`crate::keylock::MAX_BLOCK`]): if key-lock is in use, have the
    /// stretcher produce them. The deck's speed must not change until they
    /// have been rendered.
    ///
    /// Starting the stretcher afresh, after a jump, takes a burst of work.
    /// With `may_start` false a deck that would have to do that waits a
    /// block, playing its plain sound meanwhile. Returns whether the
    /// stretcher was started afresh.
    pub fn prepare(&mut self, frames: usize, may_start: bool) -> bool {
        self.block_stretched = false;
        // A speed bend comes and goes gradually, a block at a time: within
        // a block the speed has to stay put.
        if self.bend != self.bend_target {
            let k = 1.0 - (-(frames as f64) / (BEND_SMOOTHING_S * self.sample_rate as f64)).exp();
            self.bend += (self.bend_target - self.bend) * k;
            if (self.bend_target - self.bend).abs() < 1e-6 {
                self.bend = self.bend_target;
            }
        }
        // A nudge, likewise: this block carries out a share of what is left
        // of it, the same amount in each frame.
        self.nudge_step = 0.0;
        if self.nudge_owed != 0.0 {
            match &self.track {
                Some(track) if self.playing && matches!(self.drive, Drive::Motor) => {
                    let usual = self.speed * (1.0 + self.bend) * track.sample_rate as f64
                        / self.sample_rate as f64;
                    let share = 1.0 - (-(frames as f64) / (NUDGE_S * self.sample_rate as f64)).exp();
                    let mut step = self.nudge_owed * share / frames.max(1) as f64;
                    // The last little bit in one go.
                    if self.nudge_owed.abs() < 1.0 {
                        step = self.nudge_owed / frames.max(1) as f64;
                    }
                    let step = step.clamp(usual * (NUDGE_SPEEDS.0 - 1.0), usual * (NUDGE_SPEEDS.1 - 1.0));
                    self.nudge_step = step;
                    self.nudge_owed -= step * frames as f64;
                }
                Some(track) if !self.playing && !self.is_hand_driven() => {
                    // A stopped deck is simply moved.
                    let plain = self.speed == 1.0 && track.sample_rate == self.sample_rate;
                    self.pos = landing(self.pos + self.nudge_owed, track, plain);
                    self.nudge_owed = 0.0;
                    if let Some(lock) = &mut self.keylock {
                        lock.invalidate();
                    }
                }
                // Under a hand, or with no track, a nudge means nothing.
                _ => self.nudge_owed = 0.0,
            }
        }
        let mut speed = self.speed * (1.0 + self.bend);
        let (Some(lock), Some(track)) = (&mut self.keylock, &self.track) else {
            return false;
        };
        // The speed this block is played at, nudge included.
        speed += self.nudge_step * self.sample_rate as f64 / track.sample_rate as f64;
        // At original speed there is nothing to correct, and the track is
        // passed through untouched. Under a hand the record sounds as a
        // record does: pitch and speed together.
        let wanted = self.key_lock
            && matches!(self.drive, Drive::Motor)
            && (speed - 1.0).abs() > 1e-9
            && KEYLOCK_SPEEDS.contains(&speed);
        let audible = self.playing || self.run > 0.0;
        let fading_out = self.lock_mix.value() > 0.0;
        self.lock_mix.set(if wanted { 1.0 } else { 0.0 });

        if !wanted && !fading_out {
            lock.invalidate();
            return false;
        }
        if !audible {
            // Paused: the stretcher keeps what it has and carries on from
            // there when the deck starts again.
            return false;
        }
        let starting = lock.needs_start();
        if starting && !may_start {
            return false;
        }
        let rate_ratio = track.sample_rate as f64 / self.sample_rate as f64;
        lock.fill(track, self.pos, speed * rate_ratio, frames, rate_ratio as f32);
        self.block_stretched = true;
        starting
    }

    pub fn speed(&self) -> f64 {
        self.speed
    }

    /// The speed the motor runs at right now: the set speed with any bend.
    pub fn motor_speed(&self) -> f64 {
        self.speed * (1.0 + self.bend)
    }

    /// Whether the deck is being moved against its usual course right
    /// now: by a bend of its speed, or by a nudge.
    pub fn is_bending(&self) -> bool {
        self.bend != 0.0
            || self.bend_target != 0.0
            || self.nudge_owed != 0.0
            || self.nudge_step != 0.0
    }

    /// Move the deck by `seconds` of track against where it would otherwise
    /// be; see [`crate::Command::Nudge`].
    pub fn nudge(&mut self, seconds: f64) {
        if let Some(track) = &self.track
            && seconds.is_finite()
        {
            self.nudge_owed += seconds * track.sample_rate as f64;
        }
    }

    /// Fade out, then wait for [`Deck::align_to`]. Ignored while a track is
    /// waiting to be loaded.
    pub fn request_align(&mut self) {
        if !self.load_pending() && !self.is_hand_driven() {
            self.pending = Some(Pending::Align);
        }
    }

    /// A hand comes down on the record at controller time `at_s`; see
    /// [`crate::Command::ScratchStart`]. `now_s` is the engine's time.
    ///
    /// With `return_after`, a playing deck goes back, when the hand lets
    /// go, to where it would be had it not been touched: for a deck that is
    /// in step with the other one and should be so again afterwards. A deck
    /// that is not playing always stays where the hand leaves it.
    pub fn grab(&mut self, at_s: f64, now_s: f64, delay_s: f64, return_after: bool) {
        if self.track.is_none() || self.load_pending() || !at_s.is_finite() {
            return;
        }
        let delay_s = if delay_s.is_finite() { delay_s } else { 0.0 };
        self.cancel_align();
        if matches!(self.pending, Some(Pending::Seek(_) | Pending::Return)) {
            self.pending = None;
        }
        // Grabbed again while still on the way back: the place to go back
        // to stays the same.
        if self.untouched.is_none() && return_after && self.playing {
            self.untouched = Some(self.pos);
        } else if !return_after || !self.playing {
            self.untouched = None;
        }
        self.drive = Drive::Hand(Hand::grab(at_s, self.position_s(), now_s, delay_s));
    }

    /// The hand reports where it wants the playhead.
    pub fn hand_to(&mut self, at_s: f64, position_s: f64) {
        // A report that is not a number (a controller setting gone wrong)
        // is left out: the record stays where the last good one put it.
        if !at_s.is_finite() || !position_s.is_finite() {
            return;
        }
        if let Drive::Hand(hand) = &mut self.drive {
            hand.move_to(at_s, position_s);
        }
    }

    /// The hand lets go.
    pub fn release(&mut self) {
        if !matches!(self.drive, Drive::Hand(_)) {
            return;
        }
        if self.untouched.is_some() && self.playing {
            // Back to where it would have been: a short fade, and on.
            self.drive = Drive::Motor;
            self.pending = Some(Pending::Return);
        } else {
            self.untouched = None;
            self.drive = Drive::Coasting;
        }
    }

    /// Whether a hand is on the record, or the record is still picking up
    /// speed after one.
    pub fn is_hand_driven(&self) -> bool {
        !matches!(self.drive, Drive::Motor)
    }

    pub fn set_bend(&mut self, bend: f64) {
        self.bend_target = if bend.is_finite() { bend.clamp(-MAX_BEND, MAX_BEND) } else { 0.0 };
    }

    /// Whether the deck has faded out and waits to be told where to go on.
    pub fn awaiting_align(&self) -> bool {
        matches!(self.pending, Some(Pending::Align)) && self.run == 0.0
    }

    /// Carry on from `seconds` into the track, after [`Deck::request_align`].
    pub fn align_to(&mut self, seconds: f64) {
        if let Some(track) = &self.track {
            let plain = self.speed == 1.0 && track.sample_rate == self.sample_rate;
            self.pos = landing(seconds * track.sample_rate as f64, track, plain);
        }
        self.drop_stretched();
        self.cancel_align();
    }

    /// Carry on where the deck was.
    pub fn cancel_align(&mut self) {
        if matches!(self.pending, Some(Pending::Align)) {
            self.pending = None;
        }
    }

    pub fn set_playing(&mut self, playing: bool) {
        if self.load_pending() {
            // The new track is not on the deck yet; remember the wish.
            self.play_after_load = playing;
            return;
        }
        self.playing = playing && self.track.is_some();
        // Starting again from the very end would be silent: rewind instead.
        if self.playing && self.at_end() {
            self.pos = 0.0;
        }
    }

    pub fn seek(&mut self, seconds: f64) {
        // A seek aimed at a track that is about to be replaced is dropped,
        // and so is one while a hand holds the record, or to nowhere.
        if !self.load_pending() && !matches!(self.drive, Drive::Hand(_)) && seconds.is_finite() {
            self.pending = Some(Pending::Seek(seconds));
        }
    }

    pub fn set_speed(&mut self, speed: f64) {
        if speed.is_finite() {
            self.speed = speed.clamp(0.0, 4.0);
        }
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    pub fn loads(&self) -> u64 {
        self.loads
    }

    /// Playhead in seconds from the start of the track.
    pub fn position_s(&self) -> f64 {
        match &self.track {
            Some(track) => self.pos / track.sample_rate as f64,
            None => 0.0,
        }
    }

    fn load_pending(&self) -> bool {
        matches!(self.pending, Some(Pending::Load(..)))
    }

    fn at_end(&self) -> bool {
        self.track.as_ref().is_some_and(|t| self.pos >= t.frames() as f64)
    }

    /// Produce one stereo frame, after the EQ and before the level control.
    /// What the deck lets go of is put in `retired`. `now_s` is the engine's
    /// time, by which a hand's path is replayed.
    #[inline]
    pub fn render(&mut self, retired: &mut Retired, now_s: f64) -> [f32; 2] {
        // A record moved by hand sounds whether the deck is playing or not.
        let running = (self.playing || self.is_hand_driven()) && self.pending.is_none();
        self.run = if running {
            (self.run + self.run_step).min(1.0)
        } else {
            (self.run - self.run_step).max(0.0)
        };

        if self.run == 0.0 {
            // Silent: this is the moment to jump or change track.
            self.apply_pending(retired);
            return self.eq.process([0.0, 0.0]);
        }

        let Some(track) = &self.track else {
            return self.eq.process([0.0, 0.0]);
        };
        let [mut left, mut right] = read_stereo(&track.samples, self.pos);
        if self.block_stretched
            && let Some(lock) = &mut self.keylock
        {
            let [locked_left, locked_right] = lock.next();
            let mix = self.lock_mix.next();
            if mix > 0.0 {
                left += (locked_left - left) * mix;
                right += (locked_right - right) * mix;
            }
        }
        let end = track.frames() as f64;
        let motor = self.speed * (1.0 + self.bend) * track.sample_rate as f64
            / self.sample_rate as f64;
        if let Some(untouched) = &mut self.untouched {
            *untouched += motor;
        }
        match &mut self.drive {
            Drive::Motor => {
                let off = self.pos - self.pos.round();
                if motor == 1.0 && self.nudge_step == 0.0 && off != 0.0 {
                    // At the track's own rate, but between two samples:
                    // ease onto them (see `SETTLE_STEP`).
                    self.pos = if off.abs() <= SETTLE_STEP {
                        self.pos.round() + 1.0
                    } else {
                        self.pos + 1.0 - SETTLE_STEP.copysign(off)
                    };
                } else {
                    self.pos = (self.pos + motor + self.nudge_step).max(0.0);
                }
                if self.pos >= end {
                    self.pos = end;
                    self.playing = false;
                    self.run = 0.0;
                }
            }
            Drive::Hand(hand) => {
                // Close in on where the hand wants the playhead; the small
                // lag rounds off the corners of its path.
                let wanted = (hand.position_at(now_s) * track.sample_rate as f64).clamp(0.0, end);
                let next = self.pos + (wanted - self.pos) * self.follow_k;
                self.velocity = next - self.pos;
                self.pos = next;
            }
            Drive::Coasting => {
                let target = if self.playing { motor } else { 0.0 };
                self.velocity += (target - self.velocity) * self.coast_k;
                let arrived = (target - self.velocity).abs() < 1e-5;
                self.pos = (self.pos + self.velocity).clamp(0.0, end);
                if arrived {
                    self.drive = Drive::Motor;
                }
            }
        }
        self.eq.process([left * self.run, right * self.run])
    }

    /// Carry out a waiting seek or load right now. Only for when no audio is
    /// flowing, where there is nothing to fade.
    pub fn settle(&mut self, retired: &mut Retired) {
        if self.pending.is_some() && !matches!(self.pending, Some(Pending::Align)) {
            self.run = 0.0;
            self.apply_pending(retired);
        }
    }

    fn apply_pending(&mut self, retired: &mut Retired) {
        if matches!(self.pending, Some(Pending::Seek(_) | Pending::Load(..) | Pending::Return)) {
            self.drop_stretched();
        }
        if !matches!(self.pending, Some(Pending::Return)) && !matches!(self.drive, Drive::Hand(_)) {
            // Any other jump, and there is no "where it would have been".
            self.untouched = None;
        }
        match self.pending.take() {
            Some(Pending::Seek(seconds)) => {
                if let Some(track) = &self.track {
                    let plain = self.speed == 1.0 && track.sample_rate == self.sample_rate;
                    self.pos = landing(seconds * track.sample_rate as f64, track, plain);
                }
            }
            Some(Pending::Load(track, start_s)) => {
                let plain = self.speed == 1.0 && track.sample_rate == self.sample_rate;
                self.pos = landing(start_s * track.sample_rate as f64, &track, plain);
                retired.track = self.track.replace(track);
                // The grid goes with its track.
                retired.grid = std::mem::replace(&mut self.grid, self.grid_for_load.take());
                self.playing = std::mem::take(&mut self.play_after_load);
                self.loads += 1;
            }
            // Stays until the engine says where to go on.
            Some(Pending::Align) => self.pending = Some(Pending::Align),
            Some(Pending::Return) => {
                if let (Some(untouched), Some(track)) = (self.untouched.take(), &self.track) {
                    let end = track.frames() as f64;
                    let plain = self.speed == 1.0 && track.sample_rate == self.sample_rate;
                    self.pos = landing(untouched, track, plain);
                    // The track has run out in the meantime.
                    if self.pos >= end {
                        self.playing = false;
                    }
                }
            }
            None => {}
        }
    }
}
