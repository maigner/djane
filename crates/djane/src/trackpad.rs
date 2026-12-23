//! Two fingers on the trackpad over a deck's zoomed waveform: sideways
//! nudges the deck, up and down scratches it.
//!
//! The window's own scroll value is no use for this: it is smoothed over
//! several frames, and it includes the coasting macOS adds after the fingers
//! lift. So the raw scroll events are read here, stroke by stroke: from the
//! fingers coming down to their lifting.

use eframe::egui::{self, Event, MouseWheelUnit, TouchPhase, Vec2};

/// Sideways scrolling nudges the deck: each point scrolled moves it this
/// much against where it would otherwise be, in seconds.
pub const NUDGE_S_PER_POINT: f64 = 0.002;
/// Up-and-down scrolling moves the record under the fingers: this much
/// track per point scrolled, in seconds. A quick stroke of 100 points is
/// then 0.4 s of track, about a quarter turn of a record.
pub const SCRATCH_S_PER_POINT: f64 = 0.004;
/// A stroke counts as sideways or as up-and-down once the fingers have
/// travelled this far, in points; whichever way they went further decides.
const DECIDE_AFTER_POINTS: f32 = 3.0;
/// After the fingers lift, macOS goes on sending scroll events for a while,
/// as if the content were coasting. That coasting starts within this many
/// seconds of the fingers lifting, which is how it is told from a new
/// stroke.
const MOMENTUM_FOLLOWS_WITHIN_S: f64 = 0.05;
/// What one notch of a mouse wheel counts as, in points.
const WHEEL_NOTCH_POINTS: f32 = 10.0;
/// A record held by scrolling is let go after this long without any
/// movement, in case the fingers' lifting was never reported.
const HOLD_TIMEOUT_S: f64 = 10.0;

/// What scrolling there was in one frame of the window.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScrollFrame {
    /// How far the fingers travelled on the trackpad, in points.
    pub stroke: Vec2,
    /// Whether the fingers are on the trackpad at the end of the frame.
    pub fingers_down: bool,
    /// Whether the fingers lifted during the frame.
    pub lifted: bool,
    /// Scrolling that is not part of a stroke: a mouse wheel.
    pub wheel: Vec2,
}

/// Follows the strokes of two fingers through the window's raw events.
#[derive(Default)]
pub struct ScrollWatch {
    down: bool,
    /// Whether the events now arriving are the system's coasting.
    coasting: bool,
    /// When the fingers last lifted, by the window's clock.
    lifted_at: Option<f64>,
}

impl ScrollWatch {
    pub fn take(&mut self, events: &[Event], time: f64) -> ScrollFrame {
        let mut frame = ScrollFrame::default();
        for event in events {
            let Event::MouseWheel { unit, delta, phase, .. } = event else {
                continue;
            };
            let points = match unit {
                MouseWheelUnit::Point => *delta,
                MouseWheelUnit::Line | MouseWheelUnit::Page => *delta * WHEEL_NOTCH_POINTS,
            };
            if *phase == TouchPhase::Start {
                // A stroke that begins the moment the last one ended is the
                // system's coasting, not fingers.
                self.coasting =
                    self.lifted_at.is_some_and(|at| time - at < MOMENTUM_FOLLOWS_WITHIN_S);
                self.down = !self.coasting;
            }
            if self.coasting {
                // Nothing of it counts; it is over when it reports its end.
                if matches!(phase, TouchPhase::End | TouchPhase::Cancel) {
                    self.coasting = false;
                }
                continue;
            }
            if self.down {
                frame.stroke += points;
            } else {
                frame.wheel += points;
            }
            if self.down && matches!(phase, TouchPhase::End | TouchPhase::Cancel) {
                self.down = false;
                self.lifted_at = Some(time);
                frame.lifted = true;
            }
        }
        frame.fingers_down = self.down;
        frame
    }
}

/// How far a scroll pushes a deck forward along the waveform, in points.
/// The waveform runs from right to left as the track plays, so content
/// pushed to the left is "on with it".
fn sideways_push(scroll: Vec2) -> f32 {
    -scroll.x
}

/// How far a scroll pushes the record forward when the fingers move up and
/// down. With natural scrolling, fingers moving up push the content up,
/// which arrives as a negative amount: up is forward, as when a hand pushes
/// a record away from the body.
fn lengthways_push(scroll: Vec2) -> f32 {
    -scroll.y
}

/// What a deck looks like to the gesture: where its playhead is, and how
/// long its track is, both in seconds.
#[derive(Clone, Copy, Debug)]
pub struct DeckView {
    pub position_s: f64,
    pub duration_s: f64,
}

/// What the gesture asks to be done; `deck` is the deck's index.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Nudge { deck: usize, seconds: f64 },
    ScratchStart { deck: usize },
    ScratchMove { deck: usize, position_s: f64 },
    ScratchEnd { deck: usize },
}

#[derive(Default)]
enum Stroke {
    /// No fingers on the trackpad.
    #[default]
    Idle,
    /// Fingers down somewhere that is not a loaded deck's waveform: nothing
    /// happens until they lift.
    Elsewhere,
    /// Fingers down on a deck, not yet clear which way they are going.
    Undecided { deck: usize, travelled: Vec2 },
    Nudging { deck: usize },
    Scratching { deck: usize, target_s: f64, moved_at: f64 },
}

/// Turns strokes on the trackpad into nudges and scratches.
#[derive(Default)]
pub struct ScrollGesture {
    stroke: Stroke,
}

impl ScrollGesture {
    /// The deck being scratched by scrolling, and where the fingers want
    /// its playhead.
    pub fn scratching(&self) -> Option<(usize, f64)> {
        match self.stroke {
            Stroke::Scratching { deck, target_s, .. } => Some((deck, target_s)),
            _ => None,
        }
    }

    /// Take in one frame's scrolling. `hovered` is the deck whose zoomed
    /// waveform the pointer is over, if any; `decks` describes the decks
    /// that have a track.
    pub fn step(
        &mut self,
        frame: ScrollFrame,
        now_s: f64,
        hovered: Option<usize>,
        decks: [Option<DeckView>; 2],
    ) -> Vec<Action> {
        let mut actions = Vec::new();
        let loaded = |deck: usize| decks.get(deck).copied().flatten();

        // A mouse wheel has no strokes: its notches nudge, whichever way
        // the wheel turns.
        if frame.wheel != Vec2::ZERO
            && let Some(deck) = hovered.filter(|&d| loaded(d).is_some())
        {
            let push = if frame.wheel.x.abs() > frame.wheel.y.abs() {
                sideways_push(frame.wheel)
            } else {
                frame.wheel.y
            };
            actions.push(Action::Nudge { deck, seconds: push as f64 * NUDGE_S_PER_POINT });
        }

        let touched = frame.fingers_down || frame.lifted || frame.stroke != Vec2::ZERO;
        if matches!(self.stroke, Stroke::Idle) && touched {
            self.stroke = match hovered.filter(|&d| loaded(d).is_some()) {
                Some(deck) => Stroke::Undecided { deck, travelled: Vec2::ZERO },
                None => Stroke::Elsewhere,
            };
        }

        match &mut self.stroke {
            Stroke::Undecided { deck, travelled } => {
                let deck = *deck;
                *travelled += frame.stroke;
                let (across, along) = (travelled.x.abs(), travelled.y.abs());
                if across.max(along) >= DECIDE_AFTER_POINTS {
                    if along > across {
                        // Up and down: a hand on the record.
                        if let Some(view) = loaded(deck) {
                            let moved = lengthways_push(*travelled) as f64 * SCRATCH_S_PER_POINT;
                            let target_s = (view.position_s + moved).clamp(0.0, view.duration_s);
                            actions.push(Action::ScratchStart { deck });
                            actions.push(Action::ScratchMove { deck, position_s: target_s });
                            self.stroke = Stroke::Scratching { deck, target_s, moved_at: now_s };
                        } else {
                            self.stroke = Stroke::Elsewhere;
                        }
                    } else {
                        let seconds = sideways_push(*travelled) as f64 * NUDGE_S_PER_POINT;
                        actions.push(Action::Nudge { deck, seconds });
                        self.stroke = Stroke::Nudging { deck };
                    }
                }
            }
            Stroke::Nudging { deck } => {
                // Only the sideways part counts once the stroke is a nudge.
                if frame.stroke.x != 0.0 {
                    let seconds = sideways_push(frame.stroke) as f64 * NUDGE_S_PER_POINT;
                    actions.push(Action::Nudge { deck: *deck, seconds });
                }
            }
            Stroke::Scratching { deck, target_s, moved_at } => {
                let deck = *deck;
                if frame.stroke != Vec2::ZERO {
                    *moved_at = now_s;
                }
                match loaded(deck) {
                    Some(view) if now_s - *moved_at <= HOLD_TIMEOUT_S => {
                        // Only the up-and-down part counts. Reported every
                        // frame, also while the fingers rest.
                        let moved = lengthways_push(frame.stroke) as f64 * SCRATCH_S_PER_POINT;
                        *target_s = (*target_s + moved).clamp(0.0, view.duration_s);
                        actions.push(Action::ScratchMove { deck, position_s: *target_s });
                    }
                    // The track is gone, or the fingers' lifting was never
                    // reported: let go.
                    _ => {
                        actions.push(Action::ScratchEnd { deck });
                        self.stroke = Stroke::Elsewhere;
                    }
                }
            }
            Stroke::Idle | Stroke::Elsewhere => {}
        }

        if frame.lifted || (!frame.fingers_down && !matches!(self.stroke, Stroke::Idle)) {
            if let Stroke::Scratching { deck, .. } = self.stroke {
                actions.push(Action::ScratchEnd { deck });
            }
            self.stroke = Stroke::Idle;
        }
        actions
    }
}

/// The deck, by index, whose zoomed waveform is under `pointer`.
pub fn deck_under(pointer: Option<egui::Pos2>, waveforms: [egui::Rect; 2]) -> Option<usize> {
    let pointer = pointer?;
    waveforms.iter().position(|rect| rect.contains(pointer))
}

#[cfg(test)]
mod tests {
    use eframe::egui::vec2;

    use super::*;

    fn wheel(x: f32, y: f32, phase: TouchPhase) -> Event {
        Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            delta: vec2(x, y),
            phase,
            modifiers: Default::default(),
        }
    }

    const LOADED: [Option<DeckView>; 2] = [
        Some(DeckView { position_s: 30.0, duration_s: 200.0 }),
        Some(DeckView { position_s: 60.0, duration_s: 200.0 }),
    ];

    /// Run frames of raw events through the watch and the gesture, with the
    /// pointer over deck A's waveform; one frame every 16 ms from time 1.0.
    fn play(frames: Vec<Vec<Event>>) -> Vec<Vec<Action>> {
        let (mut watch, mut gesture) = (ScrollWatch::default(), ScrollGesture::default());
        frames
            .into_iter()
            .enumerate()
            .map(|(n, events)| {
                let time = 1.0 + n as f64 * 0.016;
                gesture.step(watch.take(&events, time), time, Some(0), LOADED)
            })
            .collect()
    }

    fn round(actions: &[Action]) -> Vec<Action> {
        let r = |v: f64| (v * 1e6).round() / 1e6;
        actions
            .iter()
            .map(|a| match *a {
                Action::Nudge { deck, seconds } => Action::Nudge { deck, seconds: r(seconds) },
                Action::ScratchMove { deck, position_s } => {
                    Action::ScratchMove { deck, position_s: r(position_s) }
                }
                other => other,
            })
            .collect()
    }

    #[test]
    fn strokes_are_followed_and_coasting_is_left_out() {
        let mut watch = ScrollWatch::default();
        let frames = [
            (1.000, vec![wheel(0.0, 0.0, TouchPhase::Start), wheel(-10.0, 0.0, TouchPhase::Move)]),
            (1.016, vec![wheel(-12.0, 1.0, TouchPhase::Move)]),
            (1.033, vec![wheel(-8.0, 0.0, TouchPhase::Move), wheel(0.0, 0.0, TouchPhase::End)]),
            // The system coasts on: a new "stroke" right away.
            (1.040, vec![wheel(0.0, 0.0, TouchPhase::Start), wheel(-7.0, 0.0, TouchPhase::Move)]),
            (1.056, vec![wheel(-5.0, 0.0, TouchPhase::Move)]),
            (1.300, vec![wheel(-1.0, 0.0, TouchPhase::Move), wheel(0.0, 0.0, TouchPhase::End)]),
            // The fingers come back a moment later.
            (1.320, vec![wheel(0.0, 0.0, TouchPhase::Start), wheel(6.0, 0.0, TouchPhase::Move)]),
            (1.336, vec![]),
        ];
        let seen: Vec<ScrollFrame> = frames.iter().map(|(t, e)| watch.take(e, *t)).collect();
        let strokes: Vec<(f32, f32)> = seen.iter().map(|f| (f.stroke.x, f.stroke.y)).collect();
        assert_eq!(
            strokes,
            [(-10.0, 0.0), (-12.0, 1.0), (-8.0, 0.0), (0.0, 0.0), (0.0, 0.0), (0.0, 0.0), (6.0, 0.0), (0.0, 0.0)]
        );
        let down: Vec<bool> = seen.iter().map(|f| f.fingers_down).collect();
        assert_eq!(down, [true, true, false, false, false, false, true, true]);
        let lifted: Vec<bool> = seen.iter().map(|f| f.lifted).collect();
        assert_eq!(lifted, [false, false, true, false, false, false, false, false]);
        assert!(seen.iter().all(|f| f.wheel == Vec2::ZERO));
    }

    #[test]
    fn a_mouse_wheel_is_not_a_stroke() {
        let notch = Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta: vec2(0.0, 1.0),
            phase: TouchPhase::Move,
            modifiers: Default::default(),
        };
        let frame = ScrollWatch::default().take(&[notch], 5.0);
        assert_eq!((frame.wheel, frame.stroke, frame.fingers_down), (vec2(0.0, 10.0), Vec2::ZERO, false));
        // It nudges the deck under the pointer.
        let actions = ScrollGesture::default().step(frame, 5.0, Some(1), LOADED);
        assert_eq!(round(&actions), [Action::Nudge { deck: 1, seconds: 0.02 }]);
    }

    #[test]
    fn a_sideways_stroke_nudges() {
        let out = play(vec![
            vec![wheel(0.0, 0.0, TouchPhase::Start)],
            vec![wheel(-2.0, 0.5, TouchPhase::Move)], // not far enough to tell yet
            vec![wheel(-6.0, 1.0, TouchPhase::Move)],
            vec![wheel(-5.0, -4.0, TouchPhase::Move)], // wandering upward: still a nudge
            vec![wheel(4.0, 0.0, TouchPhase::Move)],
            vec![wheel(0.0, 0.0, TouchPhase::End)],
        ]);
        assert_eq!(out[0], []);
        assert_eq!(out[1], []);
        // The first eight points to the left: 16 ms forward.
        assert_eq!(round(&out[2]), [Action::Nudge { deck: 0, seconds: 0.016 }]);
        assert_eq!(round(&out[3]), [Action::Nudge { deck: 0, seconds: 0.01 }]);
        assert_eq!(round(&out[4]), [Action::Nudge { deck: 0, seconds: -0.008 }]);
        assert_eq!(out[5], []);
    }

    #[test]
    fn an_up_and_down_stroke_scratches() {
        let out = play(vec![
            vec![wheel(0.0, 0.0, TouchPhase::Start)],
            vec![wheel(0.5, -5.0, TouchPhase::Move)], // fingers up: forward
            vec![wheel(3.0, -10.0, TouchPhase::Move)],
            vec![], // the fingers rest: the record is held
            vec![wheel(0.0, 25.0, TouchPhase::Move)], // and pull back
            vec![wheel(0.0, 0.0, TouchPhase::End)],
            vec![],
        ]);
        assert_eq!(out[0], []);
        // Decided after 5 points up: grabbed, and 20 ms forward of 30 s.
        assert_eq!(
            round(&out[1]),
            [Action::ScratchStart { deck: 0 }, Action::ScratchMove { deck: 0, position_s: 30.02 }]
        );
        // The sideways part of a scratch stroke does nothing.
        assert_eq!(round(&out[2]), [Action::ScratchMove { deck: 0, position_s: 30.06 }]);
        assert_eq!(round(&out[3]), [Action::ScratchMove { deck: 0, position_s: 30.06 }]);
        assert_eq!(round(&out[4]), [Action::ScratchMove { deck: 0, position_s: 29.96 }]);
        // Lifted: the last report, and the record is let go.
        assert_eq!(
            round(&out[5]),
            [Action::ScratchMove { deck: 0, position_s: 29.96 }, Action::ScratchEnd { deck: 0 }]
        );
        assert_eq!(out[6], []);
    }

    #[test]
    fn coasting_after_a_scratch_does_not_grab_the_record_again() {
        let out = play(vec![
            vec![wheel(0.0, 0.0, TouchPhase::Start), wheel(0.0, -20.0, TouchPhase::Move)],
            vec![wheel(0.0, -20.0, TouchPhase::Move), wheel(0.0, 0.0, TouchPhase::End)],
            vec![wheel(0.0, 0.0, TouchPhase::Start), wheel(0.0, -15.0, TouchPhase::Move)],
            vec![wheel(0.0, -9.0, TouchPhase::Move)],
            vec![wheel(0.0, 0.0, TouchPhase::End)],
        ]);
        assert!(out[1].contains(&Action::ScratchEnd { deck: 0 }));
        assert_eq!(out[2..], [vec![], vec![], vec![]]);
    }

    #[test]
    fn the_track_ends_stop_a_scroll_scratch() {
        let mut gesture = ScrollGesture::default();
        let frame = |y: f32, lifted: bool| ScrollFrame {
            stroke: vec2(0.0, y),
            fingers_down: !lifted,
            lifted,
            wheel: Vec2::ZERO,
        };
        let near_start = [Some(DeckView { position_s: 0.1, duration_s: 200.0 }), None];
        let out = gesture.step(frame(500.0, false), 1.0, Some(0), near_start);
        assert_eq!(out[1], Action::ScratchMove { deck: 0, position_s: 0.0 });
        assert_eq!(gesture.scratching(), Some((0, 0.0)));
        gesture.step(frame(0.0, true), 1.1, Some(0), near_start);
        assert_eq!(gesture.scratching(), None);
    }

    #[test]
    fn fingers_down_away_from_a_loaded_deck_do_nothing() {
        let mut gesture = ScrollGesture::default();
        let frame = ScrollFrame { stroke: vec2(0.0, -40.0), fingers_down: true, ..Default::default() };
        // Over nothing, and over a deck without a track.
        assert_eq!(gesture.step(frame, 1.0, None, LOADED), []);
        let mut gesture = ScrollGesture::default();
        assert_eq!(gesture.step(frame, 1.0, Some(1), [LOADED[0], None]), []);
        // Moving the pointer onto a deck mid-stroke does not start anything.
        assert_eq!(gesture.step(frame, 1.1, Some(0), LOADED), []);
    }

    #[test]
    fn a_held_record_is_let_go_if_the_lifting_never_arrives() {
        let mut gesture = ScrollGesture::default();
        let down = |y: f32| ScrollFrame { stroke: vec2(0.0, y), fingers_down: true, ..Default::default() };
        gesture.step(down(-10.0), 1.0, Some(0), LOADED);
        assert!(gesture.scratching().is_some());
        assert_eq!(gesture.step(down(0.0), 5.0, Some(0), LOADED).len(), 1, "still held");
        let out = gesture.step(down(0.0), 12.0, Some(0), LOADED);
        assert_eq!(out, [Action::ScratchEnd { deck: 0 }]);
        assert_eq!(gesture.scratching(), None);
    }

    #[test]
    fn the_deck_under_the_pointer() {
        use eframe::egui::{Rect, pos2};
        let waveforms = [
            Rect::from_min_max(pos2(10.0, 100.0), pos2(500.0, 160.0)),
            Rect::from_min_max(pos2(600.0, 100.0), pos2(1100.0, 160.0)),
        ];
        assert_eq!(deck_under(Some(pos2(50.0, 120.0)), waveforms), Some(0));
        assert_eq!(deck_under(Some(pos2(700.0, 120.0)), waveforms), Some(1));
        assert_eq!(deck_under(Some(pos2(550.0, 120.0)), waveforms), None);
        assert_eq!(deck_under(None, waveforms), None);
    }
}
