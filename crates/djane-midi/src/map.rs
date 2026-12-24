//! Which control on the controller does what in the app, and the file that
//! remembers it.

use std::fmt;
use std::path::Path;
use std::str::FromStr;

use anyhow::{Context, Result};
use djane_engine::DeckId;
use serde::{Deserialize, Serialize};

use crate::message::Message;

/// A control on a controller: a knob, slider or pad axis (a "CC"), or a key
/// or button (a note). The MIDI channel is not looked at: one controller is
/// assumed, and it works whatever channel it is set to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    Control(u8),
    Note(u8),
}

impl Source {
    /// The control a message comes from.
    pub fn of(message: &Message) -> Source {
        match *message {
            Message::Control { controller, .. } => Source::Control(controller),
            Message::NoteOn { note, .. } | Message::NoteOff { note, .. } => Source::Note(note),
        }
    }
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Source::Control(n) => write!(f, "cc {n}"),
            Source::Note(n) => write!(f, "note {n}"),
        }
    }
}

impl FromStr for Source {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let bad = || format!("\"{text}\" is not a control: expected \"cc 12\" or \"note 36\"");
        let (kind, number) = text.trim().split_once(' ').ok_or_else(bad)?;
        let number: u8 = number.trim().parse().ok().filter(|n| *n < 128).ok_or_else(bad)?;
        match kind.to_lowercase().as_str() {
            "cc" => Ok(Source::Control(number)),
            "note" => Ok(Source::Note(number)),
            _ => Err(bad()),
        }
    }
}

/// A control of a deck that a controller can be mapped to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DeckControl {
    Play,
    Cue,
    Sync,
    Hold,
    KeyLock,
    /// The beat nearest the playhead becomes the ONE.
    One,
    LoadNext,
    Pitch,
    Level,
    EqLow,
    EqMid,
    EqHigh,
    KillLow,
    KillMid,
    KillHigh,
}

const DECK_CONTROLS: [(DeckControl, &str, &str); 15] = [
    (DeckControl::Play, "play", "play / pause"),
    (DeckControl::Cue, "cue", "CUE (headphones)"),
    (DeckControl::Sync, "sync", "SYNC"),
    (DeckControl::Hold, "hold", "Hold"),
    (DeckControl::KeyLock, "key_lock", "KEY (key-lock)"),
    (DeckControl::One, "one", "set the ONE"),
    (DeckControl::LoadNext, "load_next", "load next from playlist"),
    (DeckControl::Pitch, "pitch", "pitch"),
    (DeckControl::Level, "level", "level"),
    (DeckControl::EqLow, "eq_low", "EQ low"),
    (DeckControl::EqMid, "eq_mid", "EQ mid"),
    (DeckControl::EqHigh, "eq_high", "EQ high"),
    (DeckControl::KillLow, "kill_low", "kill low"),
    (DeckControl::KillMid, "kill_mid", "kill mid"),
    (DeckControl::KillHigh, "kill_high", "kill high"),
];

/// Something in the app that a controller can be mapped to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    Crossfader,
    /// Buttons that put the crossfader at deck A's end, in the middle, and
    /// at deck B's end.
    CrossfaderA,
    CrossfaderCentre,
    CrossfaderB,
    CueMix,
    Headroom,
    /// Start the sampler on the next ONE, and stop it.
    ClockStart,
    ClockStop,
    /// The touch pad: its two axes, and whether a finger is on it.
    PadX,
    PadY,
    PadTouch,
    /// What the pad does: crossfade, or scratch deck A or B; and a button
    /// that steps through the three.
    PadFade,
    PadScratchA,
    PadScratchB,
    PadNext,
    Deck(DeckId, DeckControl),
}

const PLAIN_TARGETS: [(Target, &str, &str); 15] = [
    (Target::PadX, "pad.x", "Pad: left–right"),
    (Target::PadY, "pad.y", "Pad: up–down"),
    (Target::PadTouch, "pad.touch", "Pad: touched"),
    (Target::PadFade, "pad.fade", "Pad mode: crossfade"),
    (Target::PadScratchA, "pad.scratch_a", "Pad mode: scratch deck A"),
    (Target::PadScratchB, "pad.scratch_b", "Pad mode: scratch deck B"),
    (Target::PadNext, "pad.next", "Pad mode: next"),
    (Target::Crossfader, "crossfader", "Crossfader"),
    (Target::CrossfaderA, "crossfader.a", "Crossfader: to deck A"),
    (Target::CrossfaderCentre, "crossfader.centre", "Crossfader: to the middle"),
    (Target::CrossfaderB, "crossfader.b", "Crossfader: to deck B"),
    (Target::CueMix, "cue_mix", "Headphones: cue / master"),
    (Target::Headroom, "headroom", "Headroom"),
    (Target::ClockStart, "clock.start", "Clock: start sampler on ONE"),
    (Target::ClockStop, "clock.stop", "Clock: stop sampler"),
];

impl Target {
    /// Every target, in the order a mapping list shows them.
    pub fn all() -> Vec<Target> {
        let mut all: Vec<Target> = PLAIN_TARGETS.iter().map(|(t, ..)| *t).collect();
        for deck in DeckId::ALL {
            all.extend(DECK_CONTROLS.iter().map(|(c, ..)| Target::Deck(deck, *c)));
        }
        all
    }

    /// The name used in the mapping file, such as `pad.x` or `deck_a.play`.
    pub fn key(&self) -> String {
        match self {
            Target::Deck(deck, control) => {
                let name = DECK_CONTROLS.iter().find(|(c, ..)| c == control).map_or("?", |(_, k, _)| k);
                format!("deck_{}.{name}", deck.letter().to_lowercase())
            }
            plain => PLAIN_TARGETS.iter().find(|(t, ..)| t == plain).map_or("?", |(_, k, _)| k).into(),
        }
    }

    pub fn from_key(key: &str) -> Option<Target> {
        Target::all().into_iter().find(|t| t.key() == key.trim())
    }

    /// The name shown to the user.
    pub fn label(&self) -> String {
        match self {
            Target::Deck(deck, control) => {
                let name = DECK_CONTROLS.iter().find(|(c, ..)| c == control).map_or("?", |(.., l)| l);
                format!("Deck {}: {name}", deck.letter())
            }
            plain => PLAIN_TARGETS.iter().find(|(t, ..)| t == plain).map_or("?", |(.., l)| l).into(),
        }
    }

    /// Whether this is something pressed (a button) and not something set
    /// to a value (a knob or slider).
    pub fn is_button(&self) -> bool {
        match self {
            Target::PadFade | Target::PadScratchA | Target::PadScratchB | Target::PadNext => true,
            Target::ClockStart | Target::ClockStop => true,
            Target::CrossfaderA | Target::CrossfaderCentre | Target::CrossfaderB => true,
            Target::Deck(_, control) => !matches!(
                control,
                DeckControl::Pitch
                    | DeckControl::Level
                    | DeckControl::EqLow
                    | DeckControl::EqMid
                    | DeckControl::EqHigh
            ),
            _ => false,
        }
    }
}

/// The mapping in force: which control does what. A control does at most
/// one thing, and a thing is done by at most one control.
#[derive(Clone, Debug, PartialEq)]
pub struct Mapping {
    entries: Vec<(Source, Target)>,
    /// How much track the full width of the pad stands for when scratching,
    /// in beats of the track.
    pub pad_width_beats: f64,
}

impl Default for Mapping {
    fn default() -> Self {
        Mapping::kp3()
    }
}

impl Mapping {
    /// What a Korg KP3 sends with its factory settings: the pad's X on
    /// controller 12, its Y on 13, and touch on/off on 92.
    pub fn kp3() -> Mapping {
        Mapping {
            entries: vec![
                (Source::Control(12), Target::PadX),
                (Source::Control(13), Target::PadY),
                (Source::Control(92), Target::PadTouch),
            ],
            pad_width_beats: 1.0,
        }
    }

    pub fn target_of(&self, source: Source) -> Option<Target> {
        self.entries.iter().find(|(s, _)| *s == source).map(|(_, t)| *t)
    }

    pub fn source_of(&self, target: Target) -> Option<Source> {
        self.entries.iter().find(|(_, t)| *t == target).map(|(s, _)| *s)
    }

    /// Give `target` to `source`. Whatever the control did before, and
    /// whatever did the thing before, is unmapped.
    pub fn assign(&mut self, target: Target, source: Source) {
        self.entries.retain(|(s, t)| *s != source && *t != target);
        self.entries.push((source, target));
    }

    pub fn clear(&mut self, target: Target) {
        self.entries.retain(|(_, t)| *t != target);
    }

    /// Read a mapping file. A missing file gives the KP3 preset.
    pub fn load(file: &Path) -> Result<Mapping> {
        let text = match std::fs::read_to_string(file) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Mapping::kp3()),
            Err(e) => return Err(e).with_context(|| format!("cannot read {}", file.display())),
        };
        let stored: Stored = toml::from_str(&text)
            .with_context(|| format!("the MIDI mapping file {} is not valid", file.display()))?;
        // The width as it may stand in a hand-edited file: any number, or
        // none at all ("nan" is a number to TOML).
        let width = stored.pad_width_beats;
        let pad_width_beats = if width.is_finite() {
            width.clamp(PAD_WIDTH_BEATS.0, PAD_WIDTH_BEATS.1)
        } else {
            one()
        };
        let mut mapping = Mapping { entries: Vec::new(), pad_width_beats };
        for entry in stored.map {
            // An entry this version does not know is left out, not fatal.
            if let (Ok(source), Some(target)) = (entry.control.parse(), Target::from_key(&entry.does)) {
                mapping.assign(target, source);
            }
        }
        Ok(mapping)
    }

    pub fn save(&self, file: &Path) -> Result<()> {
        let stored = Stored {
            pad_width_beats: self.pad_width_beats,
            map: self
                .entries
                .iter()
                .map(|(s, t)| StoredEntry { control: s.to_string(), does: t.key() })
                .collect(),
        };
        let text = toml::to_string_pretty(&stored).context("cannot encode the MIDI mapping")?;
        write_settings(file, &text)
    }
}

/// Write one of the settings files, whole or not at all: a file cut short
/// would read as "no mappings" the next time.
pub(crate) fn write_settings(file: &Path, text: &str) -> Result<()> {
    djane_files::create_folder_of(file)
        .with_context(|| format!("cannot create the folder for {}", file.display()))?;
    djane_files::write_atomically(file, text.as_bytes(), djane_files::Sync::Yes)
        .with_context(|| format!("cannot write {}", file.display()))
}

#[derive(Serialize, Deserialize)]
struct Stored {
    #[serde(default = "one")]
    pad_width_beats: f64,
    #[serde(default)]
    map: Vec<StoredEntry>,
}

/// The narrowest and the widest the pad can be set when scratching, in
/// beats of track across its width.
pub const PAD_WIDTH_BEATS: (f64, f64) = (0.25, 8.0);

fn one() -> f64 {
    1.0
}

#[derive(Serialize, Deserialize)]
struct StoredEntry {
    control: String,
    does: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kp3_preset_maps_the_pad() {
        let map = Mapping::kp3();
        assert_eq!(map.target_of(Source::Control(12)), Some(Target::PadX));
        assert_eq!(map.target_of(Source::Control(13)), Some(Target::PadY));
        assert_eq!(map.target_of(Source::Control(92)), Some(Target::PadTouch));
        assert_eq!(map.target_of(Source::Control(7)), None);
        assert_eq!(map.source_of(Target::Crossfader), None);
    }

    #[test]
    fn a_control_does_one_thing_and_a_thing_has_one_control() {
        let mut map = Mapping::kp3();
        let play_a = Target::Deck(DeckId::A, DeckControl::Play);
        map.assign(play_a, Source::Note(36));
        assert_eq!(map.source_of(play_a), Some(Source::Note(36)));

        // The same button given to something else: it no longer plays.
        map.assign(Target::PadNext, Source::Note(36));
        assert_eq!(map.source_of(play_a), None);
        // Another control given to the same thing: the first is free again.
        map.assign(Target::PadNext, Source::Note(37));
        assert_eq!(map.target_of(Source::Note(36)), None);
        assert_eq!(map.target_of(Source::Note(37)), Some(Target::PadNext));

        map.clear(Target::PadX);
        assert_eq!(map.target_of(Source::Control(12)), None);
    }

    #[test]
    fn every_target_has_its_own_name_and_label() {
        let all = Target::all();
        assert_eq!(all.len(), 15 + 2 * 15);
        for target in &all {
            assert_eq!(Target::from_key(&target.key()), Some(*target), "{}", target.key());
            assert!(!target.label().contains('?') && !target.key().contains('?'));
        }
        let mut keys: Vec<String> = all.iter().map(Target::key).collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), all.len());
        assert_eq!(Target::Deck(DeckId::B, DeckControl::KillMid).key(), "deck_b.kill_mid");
        assert_eq!(Target::Deck(DeckId::A, DeckControl::Play).label(), "Deck A: play / pause");
        assert!(Target::PadNext.is_button() && !Target::PadX.is_button());
        assert!(!Target::Deck(DeckId::A, DeckControl::Pitch).is_button());
    }

    #[test]
    fn controls_are_written_and_read_as_text() {
        assert_eq!(Source::Control(12).to_string(), "cc 12");
        assert_eq!("cc 12".parse(), Ok(Source::Control(12)));
        assert_eq!(" NOTE 36 ".parse(), Ok(Source::Note(36)));
        assert!("cc 200".parse::<Source>().is_err());
        assert!("knob 3".parse::<Source>().is_err());
        assert!("cc".parse::<Source>().is_err());
    }

    #[test]
    fn the_mapping_file_round_trips() {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp/tests/midi-map");
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("midi.toml");

        // No file yet: the KP3 preset.
        assert_eq!(Mapping::load(&file).unwrap(), Mapping::kp3());

        let mut map = Mapping::kp3();
        map.assign(Target::Deck(DeckId::B, DeckControl::EqHigh), Source::Control(94));
        map.assign(Target::PadNext, Source::Note(36));
        map.pad_width_beats = 2.0;
        map.save(&file).unwrap();
        assert_eq!(Mapping::load(&file).unwrap(), map);

        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("control = \"cc 12\"") && text.contains("does = \"pad.x\""), "{text}");

        // An entry from a later version is skipped; a broken file is reported.
        std::fs::write(&file, "[[map]]\ncontrol = \"cc 1\"\ndoes = \"something.new\"\n").unwrap();
        let loaded = Mapping::load(&file).unwrap();
        assert_eq!(loaded.target_of(Source::Control(1)), None);
        assert_eq!(loaded.pad_width_beats, 1.0);
        std::fs::write(&file, "map = 3").unwrap();
        assert!(Mapping::load(&file).is_err());

        // A pad width as a hand-edited file may hold it.
        for (written, read) in [("nan", 1.0), ("inf", 1.0), ("-2", 0.25), ("0", 0.25), ("100", 8.0), ("2", 2.0)] {
            std::fs::write(&file, format!("pad_width_beats = {written}\n")).unwrap();
            assert_eq!(Mapping::load(&file).unwrap().pad_width_beats, read, "{written}");
        }
    }
}
