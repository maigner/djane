//! A pretend MIDI controller, for trying the app without one: a virtual
//! MIDI port that sends what the steps on the command line say.
//!
//!     cargo run -p djane-midi --example pretend_pad -- 12=100 wait=20 loop
//!
//! Steps: `12=100` sends controller 12 at value 100, `n36` presses and lets
//! go of key 36, `wait=20` waits 20 ms, and a final `loop` starts over
//! until the program is stopped. Without `loop` the port stays open for a
//! second after the last step.

use std::time::Duration;

use midir::MidiOutput;
use midir::os::unix::VirtualOutput;

fn main() -> Result<(), String> {
    let steps: Vec<String> = std::env::args().skip(1).collect();
    let output = MidiOutput::new("pretend pad").map_err(|e| e.to_string())?;
    let mut port = output.create_virtual("Pretend pad").map_err(|e| e.to_string())?;
    // Give listeners a moment to find the port.
    std::thread::sleep(Duration::from_millis(1500));

    let repeat = steps.last().is_some_and(|s| s == "loop");
    loop {
        for step in steps.iter().filter(|s| *s != "loop") {
            let number = |text: &str| text.parse::<u8>().map_err(|_| format!("bad step \"{step}\""));
            if let Some(ms) = step.strip_prefix("wait=") {
                let ms: u64 = ms.parse().map_err(|_| format!("bad step \"{step}\""))?;
                std::thread::sleep(Duration::from_millis(ms));
            } else if let Some(note) = step.strip_prefix('n') {
                let note = number(note)?;
                port.send(&[0x90, note, 100]).map_err(|e| e.to_string())?;
                port.send(&[0x80, note, 0]).map_err(|e| e.to_string())?;
            } else if let Some((controller, value)) = step.split_once('=') {
                port.send(&[0xB0, number(controller)?, number(value)?]).map_err(|e| e.to_string())?;
            } else {
                return Err(format!("bad step \"{step}\""));
            }
        }
        if !repeat {
            break;
        }
    }
    std::thread::sleep(Duration::from_secs(1));
    Ok(())
}
