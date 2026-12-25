//! MIDI port listing and a monitor that prints incoming messages.

use std::io::BufRead;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use djane_midi::port_name;
use midir::{Ignore, MidiInput, MidiOutput};

const CLIENT_NAME: &str = "djane";

pub fn input_port_names() -> Result<Vec<String>> {
    let midi = MidiInput::new(CLIENT_NAME).context("cannot open the MIDI system")?;
    Ok(midi.ports().iter().filter_map(|p| midi.port_name(p).ok()).map(|name| port_name(&name)).collect())
}

pub fn output_port_names() -> Result<Vec<String>> {
    let midi = MidiOutput::new(CLIENT_NAME).context("cannot open the MIDI system")?;
    Ok(midi.ports().iter().filter_map(|p| midi.port_name(p).ok()).map(|name| port_name(&name)).collect())
}

#[derive(Default)]
struct ClockStats {
    ticks: u64,
    first_us: u64,
    last_us: u64,
    active_sensing: u64,
}

/// Print every message arriving on the input ports whose name contains
/// `filter` (all ports without a filter). Runs for `secs`, or until Enter.
///
/// MIDI clock ticks and active-sensing bytes arrive many times a second, so
/// unless `show_realtime` is set they are only counted and summarised.
pub fn monitor(filter: Option<&str>, secs: Option<f64>, show_realtime: bool) -> Result<()> {
    let names = input_port_names()?;
    if names.is_empty() {
        bail!("no MIDI input ports found");
    }
    let needle = filter.map(str::to_lowercase);
    let wanted: Vec<&String> = names
        .iter()
        .filter(|n| needle.as_ref().is_none_or(|needle| n.to_lowercase().contains(needle)))
        .collect();
    if wanted.is_empty() {
        bail!("no MIDI input port matches \"{}\" (found: {})", filter.unwrap(), names.join(", "));
    }

    let stats = Arc::new(Mutex::new(ClockStats::default()));
    let mut connections = Vec::new();
    for name in wanted {
        // midir hands the client over to each connection, so open one per port.
        let mut midi = MidiInput::new(CLIENT_NAME).context("cannot open the MIDI system")?;
        midi.ignore(Ignore::None);
        let port = midi
            .ports()
            .into_iter()
            .find(|p| midi.port_name(p).is_ok_and(|n| port_name(&n) == *name))
            .with_context(|| format!("MIDI port \"{name}\" disappeared"))?;

        let label = name.clone();
        let stats = stats.clone();
        let mut first_stamp: Option<u64> = None;
        let connection = midi
            .connect(
                &port,
                "djane-monitor",
                move |stamp_us, message, _| {
                    let t0 = *first_stamp.get_or_insert(stamp_us);
                    match message.first() {
                        Some(0xF8) if !show_realtime => {
                            let mut s = stats.lock().unwrap();
                            if s.ticks == 0 {
                                s.first_us = stamp_us;
                            }
                            s.ticks += 1;
                            s.last_us = stamp_us;
                        }
                        Some(0xFE) if !show_realtime => {
                            stats.lock().unwrap().active_sensing += 1;
                        }
                        _ => {
                            let secs = stamp_us.saturating_sub(t0) as f64 / 1e6;
                            println!("{secs:9.3}s  {label}:  {}", describe(message));
                        }
                    }
                },
                (),
            )
            .map_err(|e| anyhow!("cannot connect to MIDI port \"{name}\": {e}"))?;
        println!("listening on: {name}");
        connections.push(connection);
    }

    match secs {
        Some(secs) => std::thread::sleep(Duration::from_secs_f64(secs)),
        None => {
            println!("press Enter to stop");
            let mut line = String::new();
            std::io::stdin().lock().read_line(&mut line).ok();
        }
    }
    drop(connections);

    let stats = stats.lock().unwrap();
    if stats.ticks > 1 {
        let span_s = stats.last_us.saturating_sub(stats.first_us).max(1) as f64 / 1e6;
        let bpm = (stats.ticks - 1) as f64 / 24.0 / span_s * 60.0;
        println!("clock: {} ticks, about {bpm:.1} BPM", stats.ticks);
    }
    if stats.active_sensing > 0 {
        println!("active sensing: {} messages (hidden)", stats.active_sensing);
    }
    Ok(())
}

/// What a KP3 sends for this controller number with its factory settings.
fn kp3_hint(controller: u8) -> Option<&'static str> {
    Some(match controller {
        12 => "KP3 pad X",
        13 => "KP3 pad Y",
        92 => "KP3 pad touch",
        93 => "KP3 level slider",
        94 => "KP3 FX depth",
        95 => "KP3 hold",
        _ => return None,
    })
}

/// A one-line, human-readable form of a MIDI message.
pub fn describe(message: &[u8]) -> String {
    let hex = || message.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ");
    let Some(&status) = message.first() else {
        return "(empty)".into();
    };
    let channel = (status & 0x0F) + 1;
    let data = |i: usize| message.get(i).copied().unwrap_or(0);

    match status {
        0x80..=0x8F => format!("ch {channel:2}  note off  {:3}", data(1)),
        0x90..=0x9F if data(2) == 0 => format!("ch {channel:2}  note off  {:3}", data(1)),
        0x90..=0x9F => {
            format!("ch {channel:2}  note on   {:3}  velocity {:3}", data(1), data(2))
        }
        0xA0..=0xAF => format!("ch {channel:2}  key pressure {:3} = {:3}", data(1), data(2)),
        0xB0..=0xBF => {
            let hint = kp3_hint(data(1)).map(|h| format!("   [{h}]")).unwrap_or_default();
            format!("ch {channel:2}  CC {:3} = {:3}{hint}", data(1), data(2))
        }
        0xC0..=0xCF => format!("ch {channel:2}  program {:3}", data(1)),
        0xD0..=0xDF => format!("ch {channel:2}  channel pressure {:3}", data(1)),
        0xE0..=0xEF => {
            let bend = (data(2) as i32) << 7 | data(1) as i32;
            format!("ch {channel:2}  pitch bend {:+}", bend - 8192)
        }
        0xF0 => format!("sysex, {} bytes", message.len()),
        0xF2 => format!("song position {}", (data(2) as u32) << 7 | data(1) as u32),
        0xF8 => "clock tick".into(),
        0xFA => "START".into(),
        0xFB => "CONTINUE".into(),
        0xFC => "STOP".into(),
        0xFE => "active sensing".into(),
        _ => format!("raw {}", hex()),
    }
}

#[cfg(test)]
mod tests {
    use super::describe;

    #[test]
    fn kp3_pad_messages_are_labelled() {
        assert_eq!(describe(&[0xB0, 12, 64]), "ch  1  CC  12 =  64   [KP3 pad X]");
        assert_eq!(describe(&[0xB0, 13, 0]), "ch  1  CC  13 =   0   [KP3 pad Y]");
        assert_eq!(describe(&[0xB0, 92, 127]), "ch  1  CC  92 = 127   [KP3 pad touch]");
        assert_eq!(describe(&[0xB3, 7, 100]), "ch  4  CC   7 = 100");
    }

    #[test]
    fn notes_and_transport() {
        assert_eq!(describe(&[0x90, 36, 100]), "ch  1  note on    36  velocity 100");
        assert_eq!(describe(&[0x90, 36, 0]), "ch  1  note off   36");
        assert_eq!(describe(&[0x89, 36, 0]), "ch 10  note off   36");
        assert_eq!(describe(&[0xFA]), "START");
        assert_eq!(describe(&[0xF8]), "clock tick");
        assert_eq!(describe(&[0xE0, 0, 64]), "ch  1  pitch bend +0");
    }

    #[test]
    fn odd_input_does_not_panic() {
        assert_eq!(describe(&[]), "(empty)");
        assert_eq!(describe(&[0xB0]), "ch  1  CC   0 =   0");
        assert_eq!(describe(&[0xF1, 0x23]), "raw F1 23");
    }
}
