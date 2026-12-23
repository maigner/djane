//! The real-time audio engine: two decks, EQ, levels, crossfader, cue bus and
//! output routing.
//!
//! The engine knows nothing about audio devices or the UI. It is driven by
//! calling [`Engine::process`] with an output buffer, which makes it testable
//! by rendering into memory.
//!
//! Rules for everything reachable from [`Engine::process`]: no allocation, no
//! locks, no I/O. The UI talks to the engine through [`Controller`]: commands
//! go in over a lock-free queue, state comes back through atomics, and tracks
//! that the engine is done with are handed back to be freed off the audio
//! thread.

mod beat;
pub mod controls;
mod deck;
mod engine;
mod eq;
mod grid;
mod interp;
mod keylock;
mod scratch;
mod smooth;

use std::sync::Arc;

pub use beat::{BeatFeed, BeatReport, DeckBeat, now_ns};
pub use engine::{CommandSender, Controller, DeckState, Engine, Shared};
pub use eq::{EQ_MAX_GAIN, HIGH_CROSSOVER_HZ, LOW_CROSSOVER_HZ};
pub use grid::{BeatGrid, GridSegment};
pub use interp::hermite;
pub use keylock::KeyLockQuality;

/// A decoded track, ready to play: interleaved stereo `f32`.
pub struct Track {
    pub sample_rate: u32,
    /// L R L R …
    pub samples: Vec<f32>,
}

impl Track {
    pub fn frames(&self) -> usize {
        self.samples.len() / 2
    }

    pub fn duration_s(&self) -> f64 {
        self.frames() as f64 / self.sample_rate as f64
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DeckId {
    A = 0,
    B = 1,
}

impl DeckId {
    pub const ALL: [DeckId; 2] = [DeckId::A, DeckId::B];

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn letter(self) -> &'static str {
        match self {
            DeckId::A => "A",
            DeckId::B => "B",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Band {
    Low = 0,
    Mid = 1,
    High = 2,
}

impl Band {
    pub const ALL: [Band; 3] = [Band::Low, Band::Mid, Band::High];
}

/// Shape of the crossfader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Curve {
    /// Constant power: a smooth blend, both decks at −3 dB in the middle.
    Blend,
    /// Both decks at full level except near the ends: for cutting.
    Cut,
}

/// Which bus goes to which output pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Routing {
    /// Master on outputs 1/2, cue on outputs 3/4.
    MasterCue,
    /// Deck A on outputs 1/2, deck B on outputs 3/4, for an external mixer.
    TwoChannels,
    /// Master on outputs 1/2 only.
    Stereo,
}

/// Instructions from the UI (or a controller) to the engine.
pub enum Command {
    /// Put a track on a deck. The deck stops and rewinds to the start.
    Load { deck: DeckId, track: Arc<Track> },
    SetPlaying { deck: DeckId, playing: bool },
    /// Jump to a position in seconds from the start of the track.
    Seek { deck: DeckId, seconds: f64 },
    /// Playback speed: 1.0 is original, 1.06 is +6 %. Setting the speed by
    /// hand ends a sync hold on that deck.
    SetSpeed { deck: DeckId, speed: f64 },
    /// Tell the engine where the beats of the deck's track are (or, with
    /// `None`, that this is not known). Sent after [`Command::Load`], it
    /// belongs to the track being loaded.
    SetGrid { deck: DeckId, grid: Option<Arc<BeatGrid>> },
    /// Match this deck to the other one, once: set its speed so that both
    /// play at the same tempo and, if both are playing, jump it the short
    /// way to where its beats (and bars, if both have the same number of
    /// beats to the bar) fall together with the other deck's. Does nothing
    /// unless both decks have a beat grid.
    Sync { deck: DeckId },
    /// Keep this deck matched to the other one: its tempo follows the other
    /// deck's, small drifts are corrected, and it starts in step when play
    /// is pressed.
    SetSyncHold { deck: DeckId, on: bool },
    /// Key-lock: with it on, changing a deck's speed changes its tempo but
    /// not its pitch. At original speed the track is passed through
    /// untouched either way.
    SetKeyLock { deck: DeckId, on: bool },
    /// A hand comes down on the record: the motor lets go, and the
    /// playhead goes where [`Command::ScratchMove`] says, whether the deck
    /// is playing or not. `at_s` is the controller's own time, in seconds
    /// on any clock that runs steadily; the path through the reports is
    /// replayed `delay_s` later, which has to cover the longest gap between
    /// two reports for the movement to be smooth.
    ScratchStart { deck: DeckId, at_s: f64, delay_s: f64 },
    /// Where the hand wants the playhead, in seconds of track, at
    /// controller time `at_s`. Send these steadily while the hand is down,
    /// also when it holds still.
    ScratchMove { deck: DeckId, at_s: f64, position_s: f64 },
    /// The hand lets go. A deck that was playing in step with the other
    /// one when the hand came down (or is held to it) goes back to where it
    /// would have been had it not been touched, and so is in step again.
    /// Any other playing deck picks up its motor's speed from where the
    /// hand left it; a deck that is not playing comes to rest there.
    ScratchEnd { deck: DeckId },
    /// Bend the deck's speed for as long as the bend is in force: 0.03 is
    /// 3 % faster. The pitch setting stays as it is; send 0 to end the bend.
    SetBend { deck: DeckId, bend: f64 },
    /// Nudge the deck: move it by `seconds` of track (forward if positive)
    /// against where it would otherwise be. A playing deck gets there by
    /// running faster or slower for a moment (at most 70 % faster, 35 %
    /// slower): a small nudge is done within a tenth of a second. A stopped
    /// deck is moved at once. Nudges add up.
    Nudge { deck: DeckId, seconds: f64 },
    /// Deck level as linear gain, 0 to 1.
    SetLevel { deck: DeckId, gain: f32 },
    /// EQ band gain as linear gain: 0 is kill, 1 is flat, up to [`EQ_MAX_GAIN`].
    SetEq { deck: DeckId, band: Band, gain: f32 },
    /// Send the deck to the cue bus (headphones).
    SetCue { deck: DeckId, on: bool },
    /// 0 is fully deck A, 1 is fully deck B.
    SetCrossfader(f32),
    SetCurve(Curve),
    /// What the cue output carries: 0 is cued decks only, 1 is the master mix.
    SetCueMix(f32),
    /// Gain on the master bus, 0 to 1, to leave room for two decks at once.
    SetHeadroom(f32),
    SetRouting(Routing),
    /// Play a track on the cue bus only, starting `start_s` seconds in,
    /// without putting it on a deck. Replaces any audition in progress.
    Audition { track: Arc<Track>, start_s: f64 },
    SeekAudition { seconds: f64 },
    StopAudition,
}
