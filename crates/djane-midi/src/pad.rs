//! The touch pad: a crossfader in one mode, a hand on a record in the other.

use djane_engine::{Command, DeckId};

/// How much later than the pad reports it the engine replays a scratch
/// movement. It has to cover the gap between two reports from the pad; the
/// sound follows the finger by this much.
pub const SCRATCH_DELAY_S: f64 = 0.03;
/// In scratch mode the pad's up–down axis works the crossfader over this
/// part of its travel, from the other deck's end. The scratched deck is cut
/// at the bottom of the pad; the deck playing along is never cut.
const CUT_TRAVEL: f32 = 0.5;

/// What the pad does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PadMode {
    /// Left–right is the crossfader.
    Fade,
    /// A finger on the pad is a hand on this deck's record: left–right
    /// moves it, up–down cuts it in and out.
    Scratch(DeckId),
}

impl PadMode {
    /// The next of the three modes: crossfade, scratch A, scratch B.
    pub fn next(self) -> PadMode {
        match self {
            PadMode::Fade => PadMode::Scratch(DeckId::A),
            PadMode::Scratch(DeckId::A) => PadMode::Scratch(DeckId::B),
            PadMode::Scratch(DeckId::B) => PadMode::Fade,
        }
    }
}

/// How the pad is set at the moment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PadSetup {
    pub mode: PadMode,
    /// How much track the full width of the pad stands for when scratching
    /// deck A and deck B, in seconds.
    pub width_s: [f64; 2],
}

impl Default for PadSetup {
    fn default() -> Self {
        PadSetup { mode: PadMode::Fade, width_s: [0.5; 2] }
    }
}

/// What a movement on the pad leads to.
#[derive(Default)]
pub struct PadOutput {
    /// For the engine, at once.
    pub commands: Vec<Command>,
    /// Where the crossfader has been put, for the window to show.
    pub crossfader: Option<f32>,
}

impl PadOutput {
    /// Whether nothing came of it.
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty() && self.crossfader.is_none()
    }
}

struct Scratch {
    deck: DeckId,
    /// Where the playhead was when the finger came down, in seconds.
    grabbed_position_s: f64,
    /// Where on the pad the finger came down; known from the first
    /// left–right report after the touch.
    grabbed_x: Option<u8>,
}

#[derive(Default)]
pub struct Pad {
    scratch: Option<Scratch>,
}

fn fraction(value: u8) -> f32 {
    value.min(127) as f32 / 127.0
}

impl Pad {
    /// Whether a finger holds a record.
    pub fn is_held(&self) -> bool {
        self.scratch.is_some()
    }

    /// The mode has changed, or the pad has gone away: a record held by a
    /// finger is let go.
    pub fn let_go(&mut self) -> PadOutput {
        let mut out = PadOutput::default();
        if let Some(scratch) = self.scratch.take() {
            out.commands.push(Command::ScratchEnd { deck: scratch.deck });
        }
        out
    }

    /// A finger comes down on the pad, or lifts. `at_s` is the time of the
    /// report on the controller's clock; `position_of` tells where a deck's
    /// playhead is, in seconds, or `None` for a deck without a track.
    pub fn touch(
        &mut self,
        down: bool,
        at_s: f64,
        setup: &PadSetup,
        position_of: &dyn Fn(DeckId) -> Option<f64>,
    ) -> PadOutput {
        let mut out = self.let_go();
        if let (true, PadMode::Scratch(deck)) = (down, setup.mode)
            && let Some(grabbed_position_s) = position_of(deck)
        {
            self.scratch = Some(Scratch { deck, grabbed_position_s, grabbed_x: None });
            out.commands.push(Command::ScratchStart { deck, at_s, delay_s: SCRATCH_DELAY_S });
        }
        out
    }

    /// The finger's left–right position, 0 (left) to 127.
    pub fn x(&mut self, value: u8, at_s: f64, setup: &PadSetup) -> PadOutput {
        let mut out = PadOutput::default();
        match setup.mode {
            PadMode::Fade => {
                let position = fraction(value);
                out.commands.push(Command::SetCrossfader(position));
                out.crossfader = Some(position);
            }
            PadMode::Scratch(_) => {
                // Only while a finger holds the record. Where the finger
                // came down is where the record was; from there the record
                // follows it, to the right being forward.
                if let Some(scratch) = &mut self.scratch {
                    let grabbed_x = *scratch.grabbed_x.get_or_insert(value);
                    let across = (value as f64 - grabbed_x as f64) / 127.0;
                    let width = setup.width_s[scratch.deck.index()];
                    let position_s = scratch.grabbed_position_s + across * width;
                    // A width that is no number moves the record nowhere.
                    if position_s.is_finite() {
                        out.commands.push(Command::ScratchMove { deck: scratch.deck, at_s, position_s });
                    }
                }
            }
        }
        out
    }

    /// The finger's up–down position, 0 (bottom) to 127.
    pub fn y(&mut self, value: u8, setup: &PadSetup) -> PadOutput {
        let mut out = PadOutput::default();
        if let PadMode::Scratch(deck) = setup.mode {
            // From the other deck's end of the crossfader (the scratched
            // deck silent) to the middle (both decks in).
            let travel = fraction(value) * CUT_TRAVEL;
            let position = match deck {
                DeckId::A => 1.0 - travel,
                DeckId::B => travel,
            };
            out.commands.push(Command::SetCrossfader(position));
            out.crossfader = Some(position);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: DeckId = DeckId::A;
    const B: DeckId = DeckId::B;

    /// Deck A's playhead at 40 s, deck B without a track.
    fn positions(deck: DeckId) -> Option<f64> {
        (deck == A).then_some(40.0)
    }

    fn scratch(deck: DeckId) -> PadSetup {
        PadSetup { mode: PadMode::Scratch(deck), width_s: [0.5, 2.0] }
    }

    fn moves(out: &PadOutput) -> Vec<(DeckId, f64)> {
        out.commands
            .iter()
            .filter_map(|c| match c {
                Command::ScratchMove { deck, position_s, .. } => {
                    Some((*deck, (position_s * 1e4).round() / 1e4))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn in_fade_mode_left_to_right_is_the_crossfader() {
        let (mut pad, setup) = (Pad::default(), PadSetup::default());
        let out = pad.x(0, 1.0, &setup);
        assert!(matches!(out.commands[..], [Command::SetCrossfader(p)] if p == 0.0));
        assert_eq!(pad.x(127, 1.0, &setup).crossfader, Some(1.0));
        let half = pad.x(64, 1.0, &setup).crossfader.unwrap();
        assert!((half - 0.504).abs() < 0.001);
        // Touching and up–down do nothing in this mode.
        assert!(pad.touch(true, 1.0, &setup, &positions).is_empty());
        assert!(pad.y(90, &setup).is_empty());
    }

    #[test]
    fn in_scratch_mode_a_finger_is_a_hand_on_the_record() {
        let (mut pad, setup) = (Pad::default(), scratch(A));
        // Movement without a touch does nothing.
        assert!(pad.x(10, 0.9, &setup).is_empty());

        let out = pad.touch(true, 1.0, &setup, &positions);
        assert!(matches!(
            out.commands[..],
            [Command::ScratchStart { deck: A, at_s, delay_s }] if at_s == 1.0 && delay_s == SCRATCH_DELAY_S
        ));
        // Where the finger came down, the record stays where it was.
        assert_eq!(moves(&pad.x(60, 1.01, &setup)), [(A, 40.0)]);
        // The full pad width is half a second of deck A's track: 127 steps.
        assert_eq!(moves(&pad.x(123, 1.02, &setup)), [(A, 40.248)]);
        assert_eq!(moves(&pad.x(0, 1.03, &setup)), [(A, 39.7638)]);

        let out = pad.touch(false, 1.04, &setup, &positions);
        assert!(matches!(out.commands[..], [Command::ScratchEnd { deck: A }]));
        assert!(pad.x(50, 1.05, &setup).is_empty(), "let go: no more movement");
    }

    #[test]
    fn up_and_down_cuts_the_scratched_deck_only() {
        let mut pad = Pad::default();
        // Scratching deck A: bottom of the pad is deck B's end of the
        // crossfader (A silent), top is the middle (both in).
        assert_eq!(pad.y(0, &scratch(A)).crossfader, Some(1.0));
        assert_eq!(pad.y(127, &scratch(A)).crossfader, Some(0.5));
        // Scratching deck B: the other way round.
        assert_eq!(pad.y(0, &scratch(B)).crossfader, Some(0.0));
        assert_eq!(pad.y(127, &scratch(B)).crossfader, Some(0.5));
    }

    #[test]
    fn a_deck_without_a_track_is_not_grabbed() {
        let (mut pad, setup) = (Pad::default(), scratch(B));
        assert!(pad.touch(true, 1.0, &setup, &positions).is_empty());
        assert!(pad.x(90, 1.1, &setup).is_empty());
    }

    #[test]
    fn a_record_is_let_go_when_the_mode_changes_or_the_touch_repeats() {
        let (mut pad, setup) = (Pad::default(), scratch(A));
        pad.touch(true, 1.0, &setup, &positions);
        assert!(matches!(pad.let_go().commands[..], [Command::ScratchEnd { deck: A }]));
        assert!(pad.let_go().is_empty(), "only once");

        // A second "finger down" without a "finger up" between starts afresh.
        pad.touch(true, 2.0, &setup, &positions);
        let out = pad.touch(true, 2.5, &setup, &positions);
        assert!(matches!(
            out.commands[..],
            [Command::ScratchEnd { deck: A }, Command::ScratchStart { deck: A, .. }]
        ));
    }

    #[test]
    fn the_modes_go_round() {
        let fade = PadMode::Fade;
        assert_eq!(fade.next(), PadMode::Scratch(A));
        assert_eq!(fade.next().next(), PadMode::Scratch(B));
        assert_eq!(fade.next().next().next(), fade);
    }
}
