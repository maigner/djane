//! From a controller's messages to what happens: commands for the engine
//! where time matters, events for the window for everything else.

use djane_engine::{Command, DeckId, Shared};

use crate::map::{Mapping, Source, Target};
use crate::message::Message;
use crate::pad::{Pad, PadMode, PadSetup};

/// Something for the window to act on or to show.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    /// A knob or slider was moved: its position, 0..1.
    Control { target: Target, value: f32 },
    /// A button was pressed.
    Press { target: Target },
    /// The crossfader has been moved (the engine has been told already).
    Crossfader(f32),
    /// While learning: this control was moved or pressed.
    Learned(Source),
}

/// What the router goes by; set from the window.
#[derive(Clone, Debug, Default)]
pub struct Setup {
    pub mapping: Mapping,
    pub pad: PadSetup,
    /// While set, controls are reported as [`Event::Learned`] and do nothing.
    pub learning: bool,
}

#[derive(Default)]
pub struct Output {
    pub commands: Vec<Command>,
    pub events: Vec<Event>,
}

impl Output {
    /// Whether nothing came of it.
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty() && self.events.is_empty()
    }
}

/// Where the decks' playheads are: the engine's shared state in the app, a
/// stand-in in tests.
pub trait Decks {
    /// A deck's playhead in seconds; `None` for a deck without a track.
    fn position_s(&self, deck: DeckId) -> Option<f64>;
}

impl Decks for Shared {
    fn position_s(&self, deck: DeckId) -> Option<f64> {
        let state = self.deck(deck);
        (state.loads() > 0).then(|| state.position_s())
    }
}

pub struct Router {
    pad: Pad,
    pad_mode: PadMode,
    /// The control whose touch holds the record, while one does.
    touched_by: Option<Source>,
    /// The last value seen from each controller, to tell a button's press
    /// from its being held.
    last_value: [u8; 128],
}

impl Default for Router {
    fn default() -> Self {
        Router { pad: Pad::default(), pad_mode: PadMode::Fade, touched_by: None, last_value: [0; 128] }
    }
}

impl Router {
    /// The controller has gone (unplugged, perhaps with a finger on the
    /// pad): a record it was holding is let go.
    pub fn release(&mut self) -> Output {
        self.touched_by = None;
        Output { commands: self.pad.let_go().commands, events: Vec::new() }
    }

    /// Whether a finger on the pad holds a record.
    pub fn holds_a_record(&self) -> bool {
        self.pad.is_held()
    }

    /// Take in one message that arrived at `at_s` on the controller's clock.
    pub fn handle(
        &mut self,
        at_s: f64,
        message: Message,
        setup: &Setup,
        decks: &dyn Decks,
    ) -> Output {
        let mut out = Output::default();

        // A change of mode takes the finger off the record.
        if setup.pad.mode != self.pad_mode {
            self.pad_mode = setup.pad.mode;
            out.commands.extend(self.pad.let_go().commands);
        }

        // So does learning, and the touch no longer being the pad's touch
        // (the mapping was changed under the finger): the lift of the
        // finger would not be taken for one, and the record stay held.
        if self.pad.is_held()
            && (setup.learning
                || self.touched_by.is_some_and(|s| setup.mapping.target_of(s) != Some(Target::PadTouch)))
        {
            out.commands.extend(self.pad.let_go().commands);
            self.touched_by = None;
        }

        let source = Source::of(&message);
        // What the control is at, 0..=127, and whether this is a press: a
        // key going down, or a controller crossing its middle upward.
        let (value, pressed) = match message {
            Message::Control { controller, value, .. } => {
                let before = std::mem::replace(&mut self.last_value[controller as usize & 127], value);
                (value, value >= 64 && before < 64)
            }
            Message::NoteOn { velocity, .. } => (velocity, true),
            Message::NoteOff { .. } => (0, false),
        };

        if setup.learning {
            // Any movement of a knob, or a key going down, names the control.
            if !matches!(message, Message::NoteOff { .. }) {
                out.events.push(Event::Learned(source));
            }
            return out;
        }
        let Some(target) = setup.mapping.target_of(source) else {
            return out;
        };

        let position = |deck: DeckId| decks.position_s(deck);
        // A place on the pad or the crossfader comes from a knob or
        // slider. A key has no place: its going down would be "all the
        // way" and its coming up "none", and is left out.
        let is_control = matches!(message, Message::Control { .. });
        let pad = match target {
            Target::PadTouch => {
                // A slider is down in its upper half; a key when pressed,
                // however softly.
                let down = match message {
                    Message::Control { value, .. } => value >= 64,
                    Message::NoteOn { .. } => true,
                    Message::NoteOff { .. } => false,
                };
                let touch = self.pad.touch(down, at_s, &setup.pad, &position);
                self.touched_by = self.pad.is_held().then_some(source);
                Some(touch)
            }
            Target::PadX if is_control => Some(self.pad.x(value, at_s, &setup.pad)),
            Target::PadY if is_control => Some(self.pad.y(value, &setup.pad)),
            Target::PadX | Target::PadY => return out,
            _ => None,
        };
        if let Some(pad) = pad {
            out.commands.extend(pad.commands);
            out.events.extend(pad.crossfader.map(Event::Crossfader));
            return out;
        }

        let fraction = value.min(127) as f32 / 127.0;
        if target == Target::Crossfader {
            if !is_control {
                return out;
            }
            // 0..=127 has no step in the middle; 64 is taken for it, so
            // that a crossfader at rest there sits at the centre exactly.
            let fraction = if value == 64 { 0.5 } else { fraction };
            // Straight to the engine: a crossfader has to be quick.
            out.commands.push(Command::SetCrossfader(fraction));
            out.events.push(Event::Crossfader(fraction));
        } else if target.is_button() {
            if pressed {
                out.events.push(Event::Press { target });
            }
        } else if matches!(message, Message::Control { .. }) {
            out.events.push(Event::Control { target, value: fraction });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::map::DeckControl;

    const A: DeckId = DeckId::A;

    /// Both decks loaded, playheads at 40 s and 80 s.
    struct Loaded;
    impl Decks for Loaded {
        fn position_s(&self, deck: DeckId) -> Option<f64> {
            Some(if deck == A { 40.0 } else { 80.0 })
        }
    }

    fn cc(controller: u8, value: u8) -> Message {
        Message::Control { channel: 1, controller, value }
    }

    fn setup(mode: PadMode) -> Setup {
        let mut mapping = Mapping::kp3();
        mapping.assign(Target::Crossfader, Source::Control(1));
        mapping.assign(Target::Deck(A, DeckControl::EqLow), Source::Control(2));
        mapping.assign(Target::Deck(A, DeckControl::Play), Source::Note(36));
        mapping.assign(Target::PadNext, Source::Control(95));
        Setup { mapping, pad: PadSetup { mode, width_s: [0.5, 0.5] }, learning: false }
    }

    #[test]
    fn the_kp3_pad_fades_in_fade_mode() {
        let (mut router, setup) = (Router::default(), setup(PadMode::Fade));
        let out = router.handle(1.0, cc(12, 127), &setup, &Loaded);
        assert!(matches!(out.commands[..], [Command::SetCrossfader(p)] if p == 1.0));
        assert_eq!(out.events, [Event::Crossfader(1.0)]);
        // Touch and Y do nothing here.
        assert!(router.handle(1.0, cc(92, 127), &setup, &Loaded).is_empty());
        assert!(router.handle(1.0, cc(13, 50), &setup, &Loaded).is_empty());
    }

    #[test]
    fn the_kp3_pad_scratches_in_scratch_mode() {
        let (mut router, setup) = (Router::default(), setup(PadMode::Scratch(A)));
        let out = router.handle(2.0, cc(92, 127), &setup, &Loaded);
        assert!(matches!(out.commands[..], [Command::ScratchStart { deck: A, .. }]));
        router.handle(2.01, cc(12, 64), &setup, &Loaded);
        let out = router.handle(2.02, cc(12, 127), &setup, &Loaded);
        assert!(matches!(
            out.commands[..],
            [Command::ScratchMove { deck: A, at_s, position_s }]
                if at_s == 2.02 && (position_s - 40.248).abs() < 1e-3
        ));
        // Y cuts, and the window is told where the crossfader went.
        let out = router.handle(2.03, cc(13, 0), &setup, &Loaded);
        assert_eq!(out.events, [Event::Crossfader(1.0)]);
        let out = router.handle(2.04, cc(92, 0), &setup, &Loaded);
        assert!(matches!(out.commands[..], [Command::ScratchEnd { deck: A }]));
    }

    #[test]
    fn changing_the_mode_lets_the_record_go() {
        let mut router = Router::default();
        router.handle(1.0, cc(92, 127), &setup(PadMode::Scratch(A)), &Loaded);
        // The mode is switched in the window; the next message, whatever it
        // is, finds the record let go.
        let out = router.handle(1.5, cc(2, 10), &setup(PadMode::Fade), &Loaded);
        assert!(matches!(out.commands[..], [Command::ScratchEnd { deck: A }]));
    }

    #[test]
    fn knobs_report_their_position_and_buttons_their_press() {
        let (mut router, setup) = (Router::default(), setup(PadMode::Fade));
        let eq = Target::Deck(A, DeckControl::EqLow);
        let play = Target::Deck(A, DeckControl::Play);

        let out = router.handle(1.0, cc(2, 127), &setup, &Loaded);
        assert_eq!(out.events, [Event::Control { target: eq, value: 1.0 }]);
        assert!(out.commands.is_empty(), "the window carries it out");

        // A key: pressed once when it goes down, nothing when it comes up.
        let down = Message::NoteOn { channel: 1, note: 36, velocity: 90 };
        let up = Message::NoteOff { channel: 1, note: 36 };
        assert_eq!(router.handle(1.0, down, &setup, &Loaded).events, [Event::Press { target: play }]);
        assert!(router.handle(1.1, up, &setup, &Loaded).is_empty());

        // A button that sends a controller: pressed when it goes over the
        // middle, not again while held or when let go.
        let press = Event::Press { target: Target::PadNext };
        assert_eq!(router.handle(1.2, cc(95, 127), &setup, &Loaded).events, [press]);
        assert!(router.handle(1.3, cc(95, 127), &setup, &Loaded).is_empty());
        assert!(router.handle(1.4, cc(95, 0), &setup, &Loaded).is_empty());
        assert_eq!(router.handle(1.5, cc(95, 127), &setup, &Loaded).events, [press]);

        // The crossfader goes straight to the engine.
        let out = router.handle(1.6, cc(1, 0), &setup, &Loaded);
        assert!(matches!(out.commands[..], [Command::SetCrossfader(p)] if p == 0.0));
        assert_eq!(out.events, [Event::Crossfader(0.0)]);
    }

    #[test]
    fn a_controller_that_goes_away_lets_the_record_go() {
        let (mut router, setup) = (Router::default(), setup(PadMode::Scratch(A)));
        router.handle(1.0, cc(92, 127), &setup, &Loaded);
        assert!(matches!(router.release().commands[..], [Command::ScratchEnd { deck: A }]));
        assert!(router.release().is_empty(), "only once");
    }

    #[test]
    fn learning_or_a_new_mapping_under_the_finger_lets_the_record_go() {
        let (mut router, mut setup) = (Router::default(), setup(PadMode::Scratch(A)));
        router.handle(1.0, cc(92, 127), &setup, &Loaded);
        assert!(router.holds_a_record());
        // Learn is switched on with the finger down. Its lifting names the
        // control and is not a lift: the record must be let go before.
        setup.learning = true;
        let out = router.handle(1.5, cc(92, 0), &setup, &Loaded);
        assert!(matches!(out.commands[..], [Command::ScratchEnd { deck: A }]));
        assert_eq!(out.events, [Event::Learned(Source::Control(92))]);
        assert!(!router.holds_a_record());

        // The pad's touch is given to another control with the finger down.
        setup.learning = false;
        router.handle(2.0, cc(92, 127), &setup, &Loaded);
        setup.mapping.assign(Target::PadTouch, Source::Control(50));
        let out = router.handle(2.5, cc(12, 30), &setup, &Loaded);
        assert!(matches!(out.commands[..], [Command::ScratchEnd { deck: A }]));
    }

    #[test]
    fn keys_given_to_the_pad_or_the_crossfader_do_no_harm() {
        let (mut router, mut setup) = (Router::default(), setup(PadMode::Scratch(A)));
        let key = |note: u8, velocity: u8| Message::NoteOn { channel: 1, note, velocity };
        let up = |note: u8| Message::NoteOff { channel: 1, note };
        // The touch on a key: down when pressed, however softly.
        setup.mapping.assign(Target::PadTouch, Source::Note(60));
        let out = router.handle(1.0, key(60, 20), &setup, &Loaded);
        assert!(matches!(out.commands[..], [Command::ScratchStart { deck: A, .. }]));
        let out = router.handle(1.2, up(60), &setup, &Loaded);
        assert!(matches!(out.commands[..], [Command::ScratchEnd { deck: A }]));
        // A place cannot come from a key: it would throw the crossfader to
        // one end on the press and to the other on the release.
        setup.mapping.assign(Target::Crossfader, Source::Note(61));
        setup.mapping.assign(Target::PadY, Source::Note(62));
        for message in [key(61, 100), up(61), key(62, 100), up(62)] {
            assert!(router.handle(2.0, message, &setup, &Loaded).is_empty());
        }
    }

    #[test]
    fn the_middle_step_of_a_crossfader_is_the_middle() {
        let (mut router, setup) = (Router::default(), setup(PadMode::Fade));
        let at = |router: &mut Router, value: u8| match router.handle(1.0, cc(1, value), &setup, &Loaded).commands[..] {
            [Command::SetCrossfader(position)] => position,
            _ => panic!("no crossfader command"),
        };
        assert_eq!(at(&mut router, 64), 0.5);
        assert!(at(&mut router, 63) < 0.5 && at(&mut router, 65) > 0.5);
        assert_eq!((at(&mut router, 0), at(&mut router, 127)), (0.0, 1.0));
    }

    #[test]
    fn a_pad_width_that_is_no_number_moves_nothing() {
        let mut router = Router::default();
        let mut setup = setup(PadMode::Scratch(A));
        setup.pad.width_s = [f64::NAN, f64::INFINITY];
        router.handle(1.0, cc(92, 127), &setup, &Loaded);
        router.handle(1.01, cc(12, 64), &setup, &Loaded);
        assert!(router.handle(1.02, cc(12, 100), &setup, &Loaded).commands.is_empty());
    }

    #[test]
    fn unmapped_controls_do_nothing() {
        let (mut router, setup) = (Router::default(), setup(PadMode::Fade));
        assert!(router.handle(1.0, cc(77, 100), &setup, &Loaded).is_empty());
    }

    #[test]
    fn while_learning_controls_only_name_themselves() {
        let mut router = Router::default();
        let mut setup = setup(PadMode::Scratch(A));
        setup.learning = true;
        let out = router.handle(1.0, cc(92, 127), &setup, &Loaded);
        assert!(out.commands.is_empty(), "nothing is carried out while learning");
        assert_eq!(out.events, [Event::Learned(Source::Control(92))]);
        let key = Message::NoteOn { channel: 3, note: 40, velocity: 1 };
        assert_eq!(router.handle(1.0, key, &setup, &Loaded).events, [Event::Learned(Source::Note(40))]);
        let up = Message::NoteOff { channel: 3, note: 40 };
        assert!(router.handle(1.0, up, &setup, &Loaded).is_empty());
    }
}
