//! The MIDI clock end to end: an engine playing a deck in real time, the
//! clock's thread, and a virtual MIDI port standing in for the sampler.
//!
//! These tests need the system's MIDI service. Where there is none they
//! report that and pass. They measure real time on a machine that may be
//! busy, so they go by what is usual, not by the single worst arrival;
//! `djane-cli clock-test` on a quiet machine is the fine measure.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use djane_engine::{BeatGrid, Command, Controller, DeckId, Engine, GridSegment, Track, now_ns};
use djane_midi::{ClockOut, MasterChoice, Transport, port_name};
use midir::os::unix::VirtualInput;
use midir::{Ignore, MidiInput, MidiInputConnection, MidiOutput};

const RATE: u32 = 44_100;
const BUFFER: usize = 256;
/// The deck plays a 120 BPM track at 1.05×: 2.1 beats a second.
const SPEED: f64 = 1.05;
const BEATS_PER_SECOND: f64 = 2.1;
const TICK_S: f64 = 1.0 / BEATS_PER_SECOND / 24.0;

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn my_turn() -> MutexGuard<'static, ()> {
    ONE_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What arrived, and when on the clock of `now_ns`.
type Received = Arc<Mutex<Vec<(u64, u8)>>>;

/// A virtual MIDI port that plays the part of the sampler: it notes what
/// it is sent. `None` if the system has no MIDI service.
fn sampler(name: &str) -> Option<(MidiInputConnection<()>, Received)> {
    let mut input = match MidiInput::new("djane test sampler") {
        Ok(input) => input,
        Err(e) => {
            eprintln!("skipped: no MIDI service ({e})");
            return None;
        }
    };
    input.ignore(Ignore::None);
    let received: Received = Arc::default();
    let sink = received.clone();
    let port = input.create_virtual(
        name,
        move |_, bytes, _| {
            let at = now_ns();
            sink.lock().unwrap().extend(bytes.iter().map(|b| (at, *b)));
        },
        (),
    );
    match port {
        Ok(port) => Some((port, received)),
        Err(e) => {
            eprintln!("skipped: cannot create a virtual MIDI port ({e})");
            None
        }
    }
}

/// An engine kept running in real time by a thread of its own, the way an
/// audio device would, with deck A playing from `started_ns` on.
struct Player {
    ctl: Controller,
    /// When the deck's first beat (a ONE) is heard.
    started_ns: u64,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Player {
    fn start() -> Player {
        let (mut engine, mut ctl) = Engine::new(RATE);
        let track = Arc::new(Track { sample_rate: RATE, samples: vec![0.0; RATE as usize * 2 * 60] });
        let grid =
            BeatGrid::new(vec![GridSegment { start_s: 0.0, period_s: 0.5, beats: 4000 }], 4, 0).unwrap();
        ctl.send(Command::Load { deck: DeckId::A, track });
        ctl.send(Command::SetGrid { deck: DeckId::A, grid: Some(Arc::new(grid)) });
        ctl.send(Command::SetSpeed { deck: DeckId::A, speed: SPEED });
        let mut out = vec![0.0f32; BUFFER * 2];
        engine.process(&mut out, 2);
        ctl.send(Command::SetPlaying { deck: DeckId::A, playing: true });

        // Buffers are computed 20 ms before they are heard.
        let started_ns = now_ns() + 100_000_000;
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = std::thread::spawn(move || {
            let mut frames = 0u64;
            while !stopped.load(Ordering::Relaxed) {
                let heard_ns = started_ns + frames * 1_000_000_000 / RATE as u64;
                let compute_at = heard_ns.saturating_sub(20_000_000);
                let now = now_ns();
                if now < compute_at {
                    std::thread::sleep(Duration::from_nanos(compute_at - now));
                }
                engine.set_heard_time(Some(heard_ns));
                engine.process(&mut out, 2);
                frames += BUFFER as u64;
            }
        });
        Player { ctl, started_ns, stop, thread: Some(thread) }
    }

    /// How far `ns` is from the nearest ONE of the deck, in seconds.
    fn off_the_one_s(&self, ns: u64) -> f64 {
        let bars = (ns as f64 - self.started_ns as f64) / 1e9 * BEATS_PER_SECOND / 4.0;
        (bars - bars.round()) * 4.0 / BEATS_PER_SECOND
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(8), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// How long a message usually takes from being sent to being noted by the
/// pretend sampler, in seconds: how good a stopwatch this test has. On a
/// quiet machine it is some hundredths of a millisecond; on a busy one the
/// thread that notes arrivals can be kept waiting for milliseconds.
fn usual_delivery_s(name: &str, received: &Received) -> f64 {
    let output = MidiOutput::new("djane test stopwatch").unwrap();
    let port = output
        .ports()
        .into_iter()
        .find(|p| output.port_name(p).is_ok_and(|n| port_name(&n) == name))
        .expect("the pretend sampler's port");
    let mut connection = output.connect(&port, "stopwatch").unwrap();
    let mut sent = Vec::new();
    for _ in 0..40 {
        sent.push(now_ns());
        connection.send(&[0xFE]).unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(50));
    let arrived = times_of(received, 0xFE);
    received.lock().unwrap().clear();
    assert_eq!(arrived.len(), sent.len(), "every message arrives");
    let took: Vec<f64> = sent.iter().zip(&arrived).map(|(s, a)| a.saturating_sub(*s) as f64 / 1e9).collect();
    usual_of(&took)
}

/// The middle one of some measurements: what is usual among them.
fn usual_of(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted[sorted.len() / 2]
}

fn times_of(received: &Received, byte: u8) -> Vec<u64> {
    received.lock().unwrap().iter().filter(|(_, b)| *b == byte).map(|(t, _)| *t).collect()
}

#[test]
fn the_sampler_gets_even_ticks_and_start_on_the_one() {
    let _turn = my_turn();
    let name = format!("Test sampler {}", std::process::id());
    let Some((port, received)) = sampler(&name) else {
        return;
    };
    let player = Player::start();
    let mut clock = ClockOut::start(player.ctl.shared().clone());

    // Not chosen yet: the clock runs, but sends nowhere.
    clock.refresh_ports();
    assert!(clock.available_ports().contains(&name));
    // How fine a measure of time this test has just now.
    let delivery = usual_delivery_s(&name, &received);
    let fine = delivery < 0.0005;
    eprintln!(
        "a message takes {:.3} ms to be noted: {}",
        delivery * 1e3,
        if fine { "timing is checked to the millisecond" } else { "the machine is busy, timing is checked roughly" }
    );
    wait_until("the clock to find the tempo", || clock.status().bpm.is_some());
    assert!(received.lock().unwrap().is_empty());
    assert_eq!(clock.status().master, Some(DeckId::A));
    assert!((clock.status().bpm.unwrap() - 126.0).abs() < 0.01);

    clock.set_ports(vec![name.clone()]);
    assert!(clock.refresh_ports());
    assert_eq!(clock.open_ports(), std::slice::from_ref(&name));
    assert!(clock.error.is_none(), "{:?}", clock.error);

    // Three seconds of ticks.
    std::thread::sleep(Duration::from_secs(3));
    let ticks = times_of(&received, 0xF8);
    assert!(received.lock().unwrap().iter().all(|(_, b)| *b == 0xF8), "nothing but ticks so far");
    let gaps: Vec<f64> = ticks.windows(2).map(|w| (w[1] - w[0]) as f64 / 1e9).collect();
    let mean = gaps.iter().sum::<f64>() / gaps.len() as f64;
    // What is timed here is the arrival in this test, on a thread like any
    // other. On a busy machine single arrivals are held up by milliseconds
    // though they were sent on time, so the limits are on what is usual,
    // and on when the clock itself sent.
    let gaps_off: Vec<f64> = gaps.iter().map(|g| (g - TICK_S).abs()).collect();
    let (usual, worst) = (usual_of(&gaps_off), gaps_off.iter().copied().fold(0.0, f64::max));
    let sent_late = clock.take_worst_lateness_s();
    eprintln!(
        "{} ticks, mean gap {:.4} ms (expected {:.4}), usually off by {:.3} ms, at worst {:.3} ms; sent at most {:.3} ms late",
        ticks.len(),
        mean * 1e3,
        TICK_S * 1e3,
        usual * 1e3,
        worst * 1e3,
        sent_late * 1e3
    );
    assert!((ticks.len() as f64 - 3.0 / TICK_S).abs() < 4.0, "{} ticks in 3 s", ticks.len());
    assert!((mean / TICK_S - 1.0).abs() < 0.005, "mean gap {mean}");
    assert!(usual < if fine { 0.001 } else { 0.003 }, "gaps are usually {usual} s off");
    assert!(sent_late < 0.005, "a tick was sent {sent_late} s late");
    // Every 24th tick is on a beat: the ticks are on the beat's 24ths.
    let off_the_beat: Vec<f64> = ticks
        .iter()
        .map(|tick| {
            let beats = (*tick as f64 - player.started_ns as f64) / 1e9 * BEATS_PER_SECOND * 24.0;
            ((beats - beats.round()) * TICK_S).abs()
        })
        .collect();
    // (Roughly: nearer to the right 24th than to the next one.)
    let limit = if fine { 0.001 } else { TICK_S / 2.0 - 0.001 };
    assert!(usual_of(&off_the_beat) < limit, "ticks are usually {} s off the beat", usual_of(&off_the_beat));

    // Start on the ONE.
    clock.start_on_one();
    wait_until("Start to be sent", || !times_of(&received, 0xFA).is_empty());
    assert_eq!(clock.status().transport, Transport::Running);
    std::thread::sleep(Duration::from_millis(100));
    let start = times_of(&received, 0xFA)[0];
    let first_tick = *times_of(&received, 0xF8).iter().find(|t| **t > start).unwrap();
    let off = player.off_the_one_s(first_tick);
    eprintln!("first tick after Start {:.3} ms from the ONE, Start {:.3} ms before it", off * 1e3, (first_tick - start) as f64 / 1e6);
    // One arrival, which may have been held up: within 3 ms when timing is
    // fine, and otherwise at least nearer to the ONE than any other tick.
    let limit = if fine { 0.003 } else { TICK_S / 2.0 };
    assert!(off.abs() < limit, "the first tick after Start is {off} s from the ONE");
    assert!((first_tick - start) as f64 / 1e9 > TICK_S / 4.0, "Start goes ahead of its tick");

    // Stop.
    clock.stop();
    wait_until("Stop to be sent", || !times_of(&received, 0xFC).is_empty());
    assert_eq!(clock.status().transport, Transport::Stopped);

    // Started again and then the app closes: the sampler is not left running.
    clock.start_on_one();
    wait_until("Start to be sent again", || times_of(&received, 0xFA).len() == 2);
    drop(clock);
    wait_until("Stop on the way out", || times_of(&received, 0xFC).len() == 2);
    drop(port);
}

#[test]
fn outputs_are_opened_when_they_turn_up_and_closed_when_they_go() {
    let _turn = my_turn();
    if let Err(e) = MidiInput::new("djane test") {
        eprintln!("skipped: no MIDI service ({e})");
        return;
    }
    let name = format!("Test sampler late {}", std::process::id());
    let player = Player::start();
    let mut clock = ClockOut::start(player.ctl.shared().clone());
    clock.set_master(MasterChoice::Deck(DeckId::A));

    // Chosen, but not there: nothing is wrong, nothing is open.
    clock.set_ports(vec![name.clone()]);
    clock.refresh_ports();
    assert!(clock.open_ports().is_empty());
    assert!(clock.error.is_none());
    assert!(!clock.start_on_one(), "there is nowhere to send a Start to");
    assert_eq!(clock.status().transport, Transport::Stopped);

    // It turns up: opened at the next look, and ticks arrive.
    let Some((port, received)) = sampler(&name) else {
        return;
    };
    wait_until("the output to be opened", || {
        clock.refresh_ports();
        clock.open_ports() == [name.clone()]
    });
    wait_until("ticks to arrive", || times_of(&received, 0xF8).len() > 10);

    // It goes: closed, without a fuss.
    drop(port);
    wait_until("the output to be closed", || {
        clock.refresh_ports();
        clock.open_ports().is_empty()
    });
    assert!(clock.error.is_none(), "{:?}", clock.error);
    assert_eq!(clock.wanted_ports(), std::slice::from_ref(&name), "still chosen, for when it comes back");

    // No longer chosen while open: closed too.
    let Some((_port, received)) = sampler(&name) else {
        return;
    };
    wait_until("the output to be opened again", || {
        clock.refresh_ports();
        clock.open_ports() == [name.clone()]
    });
    // Its sampler is running at that moment: it is stopped first, not
    // left standing in play.
    wait_until("the clock to find the tempo", || clock.status().bpm.is_some());
    assert!(clock.start_on_one());
    wait_until("Start to be sent", || !times_of(&received, 0xFA).is_empty());
    clock.set_ports(Vec::new());
    assert!(clock.refresh_ports());
    assert!(clock.open_ports().is_empty());
    wait_until("Stop to arrive", || !times_of(&received, 0xFC).is_empty());
    wait_until("the clock to say it is stopped", || clock.status().transport == Transport::Stopped);
    std::thread::sleep(Duration::from_millis(50));
    let so_far = received.lock().unwrap().len();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(received.lock().unwrap().len(), so_far, "nothing more arrives");
}
