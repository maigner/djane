//! MIDI controllers: what they send, what it is mapped to, and the touch
//! pad as crossfader and as a hand on a record.

pub mod clock;
pub mod input;
pub mod map;
pub mod message;
pub mod pad;
pub mod router;

pub use input::MidiIn;
pub use map::{DeckControl, Mapping, Source, Target};
pub use pad::{PadMode, PadSetup};
pub use router::Event;
