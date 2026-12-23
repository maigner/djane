//! A pretend sampler, for trying the MIDI clock without one: a virtual MIDI
//! port called "Pretend sampler" that says what it is sent. Choose it under
//! "Clock…" in the app.
//!
//!     cargo run -p djane-midi --example pretend_sampler
//!
//! Once a second it prints the tempo of the clock it gets; Start, Stop and
//! Continue are printed as they arrive. An argument is the number of
//! seconds to run for (default: until stopped with Ctrl-C).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use midir::os::unix::VirtualInput;
use midir::{Ignore, MidiInput};

fn main() -> Result<(), String> {
    let seconds: Option<u64> = std::env::args().nth(1).and_then(|s| s.parse().ok());
    let mut input = MidiInput::new("pretend sampler").map_err(|e| e.to_string())?;
    input.ignore(Ignore::None);

    // Arrival times of ticks, in microseconds.
    let ticks: Arc<Mutex<Vec<u64>>> = Arc::default();
    let sink = ticks.clone();
    let started = Instant::now();
    let _port = input
        .create_virtual(
            "Pretend sampler",
            move |stamp_us, bytes, _| {
                let at = started.elapsed().as_secs_f64();
                match bytes.first() {
                    Some(0xF8) => sink.lock().unwrap().push(stamp_us),
                    Some(0xFA) => println!("{at:8.3} s  START"),
                    Some(0xFB) => println!("{at:8.3} s  CONTINUE"),
                    Some(0xFC) => println!("{at:8.3} s  STOP"),
                    _ => {}
                }
            },
            (),
        )
        .map_err(|e| e.to_string())?;
    println!("\"Pretend sampler\" is listening.");

    loop {
        std::thread::sleep(Duration::from_secs(1));
        let at = started.elapsed().as_secs_f64();
        let got: Vec<u64> = std::mem::take(&mut *ticks.lock().unwrap());
        if got.len() >= 2 {
            let gap_us = (got[got.len() - 1] - got[0]) as f64 / (got.len() - 1) as f64;
            println!("{at:8.3} s  {} ticks, {:.2} BPM", got.len(), 60e6 / gap_us / 24.0);
        } else {
            println!("{at:8.3} s  no clock");
        }
        if seconds.is_some_and(|s| at >= s as f64) {
            return Ok(());
        }
    }
}
