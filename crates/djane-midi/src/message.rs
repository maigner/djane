//! The MIDI messages a controller sends, as far as the app acts on them.

/// A message from a controller. Channels count from 1, as on the devices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Message {
    /// A control (knob, slider, pad axis) at a value 0..=127.
    Control { channel: u8, controller: u8, value: u8 },
    /// A key or button pressed.
    NoteOn { channel: u8, note: u8, velocity: u8 },
    /// A key or button let go.
    NoteOff { channel: u8, note: u8 },
}

/// Read a message from its bytes. `None` for anything the app does not act
/// on (clock, pitch bend, system messages) and for damaged messages.
pub fn parse(bytes: &[u8]) -> Option<Message> {
    let (&status, data) = bytes.split_first()?;
    let channel = (status & 0x0F) + 1;
    let byte = |i: usize| data.get(i).copied().filter(|b| *b < 0x80);
    match status & 0xF0 {
        0xB0 => Some(Message::Control { channel, controller: byte(0)?, value: byte(1)? }),
        0x90 => {
            let (note, velocity) = (byte(0)?, byte(1)?);
            // By convention a note-on at velocity 0 is a note-off.
            if velocity == 0 {
                Some(Message::NoteOff { channel, note })
            } else {
                Some(Message::NoteOn { channel, note, velocity })
            }
        }
        0x80 => Some(Message::NoteOff { channel, note: byte(0)? }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_and_notes_are_read() {
        assert_eq!(parse(&[0xB0, 12, 64]), Some(Message::Control { channel: 1, controller: 12, value: 64 }));
        assert_eq!(parse(&[0xB3, 92, 127]), Some(Message::Control { channel: 4, controller: 92, value: 127 }));
        assert_eq!(parse(&[0x90, 36, 100]), Some(Message::NoteOn { channel: 1, note: 36, velocity: 100 }));
        assert_eq!(parse(&[0x9F, 36, 0]), Some(Message::NoteOff { channel: 16, note: 36 }));
        assert_eq!(parse(&[0x81, 36, 40]), Some(Message::NoteOff { channel: 2, note: 36 }));
    }

    #[test]
    fn everything_else_is_passed_over() {
        assert_eq!(parse(&[0xF8]), None, "clock");
        assert_eq!(parse(&[0xE0, 0, 64]), None, "pitch bend");
        assert_eq!(parse(&[0xF0, 1, 2, 0xF7]), None, "system exclusive");
        assert_eq!(parse(&[]), None);
        assert_eq!(parse(&[0xB0, 12]), None, "cut short");
        assert_eq!(parse(&[0xB0, 12, 200]), None, "a data byte out of range");
    }
}
