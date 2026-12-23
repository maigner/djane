//! MIDI input end to end, with a virtual port standing in for a controller:
//! messages sent to the port reach the engine, and the port can come and go.
//!
//! These tests need the system's MIDI service. Where there is none (a build
//! machine without sound, say) they report that and pass.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use djane_engine::{Command, Controller, DeckId, Engine, Track};
use djane_midi::{Event, Mapping, MidiIn, PadMode, PadSetup};
use midir::os::unix::VirtualOutput;
use midir::{MidiOutput, MidiOutputConnection};

const RATE: u32 = 8000;

/// The app listens to every MIDI port there is, so a test would hear the
/// other tests' controllers too. They take turns.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn my_turn() -> MutexGuard<'static, ()> {
    ONE_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A virtual port that plays the part of a controller. `None` if the system
/// has no MIDI service.
fn controller(name: &str) -> Option<MidiOutputConnection> {
    let output = match MidiOutput::new("djane test controller") {
        Ok(output) => output,
        Err(e) => {
            eprintln!("skipped: no MIDI service ({e})");
            return None;
        }
    };
    match output.create_virtual(name) {
        Ok(port) => Some(port),
        Err(e) => {
            eprintln!("skipped: cannot create a virtual MIDI port ({e})");
            None
        }
    }
}

struct Rig {
    engine: Engine,
    ctl: Controller,
    midi: MidiIn,
    events: Vec<Event>,
}

impl Rig {
    fn new() -> Rig {
        let (engine, mut ctl) = Engine::new(RATE);
        let sender = ctl.take_second_sender().unwrap();
        let midi = MidiIn::start(sender, ctl.shared().clone(), Mapping::kp3(), || {});
        Rig { engine, ctl, midi, events: Vec::new() }
    }

    fn constant(value: f32) -> Arc<Track> {
        Arc::new(Track { sample_rate: RATE, samples: vec![value; RATE as usize * 60 * 2] })
    }

    /// Render `seconds` of audio; returns the last frame's left channel.
    fn render(&mut self, seconds: f64) -> f32 {
        let mut out = vec![0.0f32; (seconds * RATE as f64) as usize * 2];
        for block in out.chunks_mut(512) {
            self.engine.process(block, 2);
        }
        out[out.len() - 2]
    }

    /// Keep looking until `done` says so, for at most two seconds.
    fn wait_until(&mut self, what: &str, mut done: impl FnMut(&mut Rig) -> bool) {
        let started = Instant::now();
        loop {
            let new = self.midi.take_events();
            self.events.extend(new);
            if done(self) {
                return;
            }
            assert!(started.elapsed() < Duration::from_secs(2), "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn listen_to(&mut self, name: &str) {
        self.wait_until("the port to be found", |rig| {
            rig.midi.refresh_ports();
            rig.midi.port_names().iter().any(|n| n.contains(name))
        });
    }
}

#[test]
fn the_pad_moves_the_crossfader_through_a_real_port() {
    let _turn = my_turn();
    let name = format!("Test pad fade {}", std::process::id());
    let Some(mut pad) = controller(&name) else {
        return;
    };
    let mut rig = Rig::new();
    rig.listen_to(&name);

    // Deck A plays a steady +0.5, deck B a steady −0.25.
    for (deck, value) in [(DeckId::A, 0.5), (DeckId::B, -0.25)] {
        rig.ctl.send(Command::Load { deck, track: Rig::constant(value) });
        rig.ctl.send(Command::SetPlaying { deck, playing: true });
    }
    rig.render(0.2);

    // The pad's X, hard right: the crossfader is at deck B.
    pad.send(&[0xB0, 12, 127]).unwrap();
    rig.wait_until("the crossfader to move", |rig| rig.events.contains(&Event::Crossfader(1.0)));
    assert_eq!(rig.render(0.2), -0.25);

    // Hard left: deck A. No window was involved: the command went straight
    // from the MIDI thread to the engine.
    pad.send(&[0xB0, 12, 0]).unwrap();
    rig.wait_until("the crossfader to move back", |rig| rig.events.contains(&Event::Crossfader(0.0)));
    assert_eq!(rig.render(0.2), 0.5);
}

#[test]
fn the_pad_scratches_through_a_real_port() {
    let _turn = my_turn();
    let name = format!("Test pad scratch {}", std::process::id());
    let Some(mut pad) = controller(&name) else {
        return;
    };
    let mut rig = Rig::new();
    rig.listen_to(&name);
    rig.midi.set_pad(PadSetup { mode: PadMode::Scratch(DeckId::A), width_s: [1.0, 1.0] });

    rig.ctl.send(Command::Load { deck: DeckId::A, track: Rig::constant(0.1) });
    rig.render(0.1);
    rig.ctl.send(Command::Seek { deck: DeckId::A, seconds: 20.0 });
    rig.render(0.1);
    let position = |rig: &Rig| rig.ctl.shared().deck(DeckId::A).position_s();
    assert_eq!(position(&rig), 20.0);

    // A finger comes down in the middle of the pad and slides to the right
    // edge: half the pad's width, which is set to one second of track.
    pad.send(&[0xB0, 92, 127]).unwrap();
    for x in [64u8, 80, 96, 112, 127] {
        pad.send(&[0xB0, 12, x]).unwrap();
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(50));
    rig.render(0.5);
    let moved = position(&rig) - 20.0;
    assert!((moved - 63.0 / 127.0).abs() < 0.01, "the record moved {moved} s");

    // The finger lifts: the deck was not playing, so it stays there.
    pad.send(&[0xB0, 92, 0]).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    rig.render(0.5);
    assert!((position(&rig) - 20.0 - moved).abs() < 0.02);
    assert!(!rig.ctl.shared().deck(DeckId::A).is_playing());
}

#[test]
fn a_controller_can_be_plugged_in_and_pulled_out() {
    let _turn = my_turn();
    let name = format!("Test pad plug {}", std::process::id());
    let mut rig = Rig::new();
    rig.midi.refresh_ports();
    assert!(!rig.midi.port_names().iter().any(|n| n.contains(&name)));

    // Plugged in while the app runs: found at the next look.
    let Some(mut pad) = controller(&name) else {
        return;
    };
    rig.listen_to(&name);
    pad.send(&[0xB0, 12, 127]).unwrap();
    rig.wait_until("its first message", |rig| rig.events.contains(&Event::Crossfader(1.0)));

    // Pulled out: noticed, and nothing else happens.
    drop(pad);
    rig.wait_until("the port to be dropped", |rig| {
        rig.midi.refresh_ports();
        !rig.midi.port_names().iter().any(|n| n.contains(&name))
    });
    assert!(rig.midi.error.is_none(), "{:?}", rig.midi.error);

    // Pulled out in the middle of a scratch, the finger still on the pad:
    // the record is let go and the deck plays on.
    let Some(mut pad) = controller(&name) else {
        return;
    };
    rig.listen_to(&name);
    rig.midi.set_pad(PadSetup { mode: PadMode::Scratch(DeckId::A), width_s: [1.0, 1.0] });
    rig.ctl.send(Command::Load { deck: DeckId::A, track: Rig::constant(0.1) });
    rig.ctl.send(Command::SetPlaying { deck: DeckId::A, playing: true });
    rig.render(0.5);
    pad.send(&[0xB0, 92, 127]).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    rig.render(0.5);
    let held = rig.ctl.shared().deck(DeckId::A).position_s();
    rig.render(0.5);
    assert!((rig.ctl.shared().deck(DeckId::A).position_s() - held).abs() < 1e-6, "held by the finger");
    drop(pad);
    rig.wait_until("the port to be dropped again", |rig| {
        rig.midi.refresh_ports();
        !rig.midi.port_names().iter().any(|n| n.contains(&name))
    });
    std::thread::sleep(Duration::from_millis(50));
    rig.render(1.0);
    let moved = rig.ctl.shared().deck(DeckId::A).position_s() - held;
    assert!(moved > 0.8, "the deck should be playing on, moved {moved} s");
    rig.midi.set_pad(PadSetup::default());

    // And plugged in again.
    let Some(mut pad) = controller(&name) else {
        return;
    };
    rig.listen_to(&name);
    rig.events.clear();
    pad.send(&[0xB0, 12, 0]).unwrap();
    rig.wait_until("a message after replugging", |rig| rig.events.contains(&Event::Crossfader(0.0)));
}
