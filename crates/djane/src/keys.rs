//! Keyboard shortcuts: which key does what, and the file that says so.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::str::FromStr;

use djane_engine::DeckId;
use djane_midi::{DeckControl, Target};
use eframe::egui::{self, Key};
use serde::Deserialize;

/// A key with the modifier keys held with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Combo {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// The ⌘ key on a Mac. Elsewhere there is no such key.
    pub cmd: bool,
    pub key: Key,
}

impl Combo {
    fn ctrl(key: Key) -> Combo {
        Combo { ctrl: true, alt: false, shift: false, cmd: false, key }
    }

    /// Whether this is a key as it is typed: alone, or with Shift.
    fn types(&self) -> bool {
        !(self.ctrl || self.alt || self.cmd)
    }

    /// Whether a key press with these modifiers held is this combination.
    fn matches(&self, key: Key, modifiers: &egui::Modifiers) -> bool {
        key == self.key
            && modifiers.ctrl == self.ctrl
            && modifiers.alt == self.alt
            && modifiers.shift == self.shift
            && modifiers.mac_cmd == self.cmd
    }
}

impl fmt::Display for Combo {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        for (held, name) in [(self.ctrl, "Ctrl"), (self.alt, "Alt"), (self.shift, "Shift"), (self.cmd, "Cmd")] {
            if held {
                write!(f, "{name}+")?;
            }
        }
        write!(f, "{}", self.key.name())
    }
}

impl FromStr for Combo {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let mut combo = Combo { ctrl: false, alt: false, shift: false, cmd: false, key: Key::Space };
        let mut parts: Vec<&str> = text.split('+').map(str::trim).collect();
        let key = parts.pop().filter(|k| !k.is_empty()).ok_or_else(|| format!("\"{text}\" names no key"))?;
        for modifier in parts {
            match modifier.to_lowercase().as_str() {
                "ctrl" | "control" => combo.ctrl = true,
                "alt" | "option" | "opt" => combo.alt = true,
                "shift" => combo.shift = true,
                "cmd" | "command" => combo.cmd = true,
                other => return Err(format!("\"{other}\" in \"{text}\" is not Ctrl, Alt, Shift or Cmd")),
            }
        }
        // Key names are written with a capital: "Q", "F5", "Space".
        let named = Key::from_name(key).or_else(|| {
            let mut capital = key.to_string();
            if let Some(first) = capital.get_mut(0..1) {
                first.make_ascii_uppercase();
            }
            Key::from_name(&capital)
        });
        combo.key = named.ok_or_else(|| format!("\"{key}\" in \"{text}\" is not a key"))?;
        Ok(combo)
    }
}

/// The key map in force.
#[derive(Clone, Debug, PartialEq)]
pub struct KeyMap {
    entries: Vec<(Target, Combo)>,
}

impl Default for KeyMap {
    /// The keys the app comes with. All with Ctrl, so that plain typing is
    /// free for searching; laid out for the left hand (deck A) and the
    /// right hand (deck B), on keys that sit in the same place on English
    /// and German keyboards.
    fn default() -> Self {
        use DeckControl::*;
        let deck = |id, keys: [Key; 6]| {
            [Play, Cue, Sync, KeyLock, One, LoadNext]
                .into_iter()
                .zip(keys)
                .map(move |(control, key)| (Target::Deck(id, control), Combo::ctrl(key)))
        };
        let mut entries: Vec<(Target, Combo)> = Vec::new();
        entries.extend(deck(DeckId::A, [Key::Q, Key::W, Key::E, Key::R, Key::T, Key::G]));
        entries.extend(deck(DeckId::B, [Key::U, Key::I, Key::O, Key::P, Key::J, Key::L]));
        entries.extend([
            (Target::CrossfaderA, Combo::ctrl(Key::B)),
            (Target::CrossfaderCentre, Combo::ctrl(Key::N)),
            (Target::CrossfaderB, Combo::ctrl(Key::M)),
        ]);
        in_order(&mut entries);
        KeyMap { entries }
    }
}

/// The order shortcuts are listed in: the decks' first, then the rest as
/// the mapping window has them.
fn in_order(entries: &mut [(Target, Combo)]) {
    let order = Target::all();
    entries.sort_by_key(|(target, _)| {
        (!matches!(target, Target::Deck(..)), order.iter().position(|t| t == target))
    });
}

#[derive(Deserialize)]
struct Stored {
    #[serde(default)]
    keys: BTreeMap<String, String>,
}

impl KeyMap {
    /// Read the keys file. A missing file gives the keys the app comes
    /// with. Lines that cannot be understood are left out and named in the
    /// second value.
    pub fn load(file: &Path) -> (KeyMap, Option<String>) {
        let text = match std::fs::read_to_string(file) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (KeyMap::default(), None),
            Err(e) => return (KeyMap::default(), Some(format!("cannot read {}: {e}", file.display()))),
        };
        KeyMap::parse(&text)
    }

    fn parse(text: &str) -> (KeyMap, Option<String>) {
        let stored: Stored = match toml::from_str(text) {
            Ok(stored) => stored,
            Err(e) => {
                let first = e.to_string().lines().next().unwrap_or_default().to_string();
                return (KeyMap::default(), Some(format!("keys.toml is not valid ({first}); using the usual keys")));
            }
        };
        let mut entries: Vec<(Target, Combo)> = Vec::new();
        let mut problems = Vec::new();
        for (what, key) in stored.keys {
            // An empty key means: no shortcut for this.
            if key.trim().is_empty() {
                continue;
            }
            let Some(target) = Target::from_key(&what).filter(Target::is_button) else {
                problems.push(format!("\"{what}\" is not something a key can do"));
                continue;
            };
            match key.parse::<Combo>() {
                Ok(combo) if entries.iter().any(|(_, c)| *c == combo) => {
                    problems.push(format!("{combo} is given to two things"));
                }
                Ok(combo) => entries.push((target, combo)),
                Err(problem) => problems.push(problem),
            }
        }
        in_order(&mut entries);
        let problem = (!problems.is_empty()).then(|| format!("keys.toml: {}", problems.join("; ")));
        (KeyMap { entries }, problem)
    }

    /// The keys file's text for this map, with the instructions for
    /// changing it.
    pub fn file_text(&self) -> String {
        let mut text = String::from(
            "# djane's keyboard shortcuts:  what = \"key\"\n\
             #\n\
             # A key is written like \"Ctrl+Q\", \"Alt+Shift+F1\", \"Cmd+K\" or \"F5\".\n\
             # Keys without Ctrl, Alt or Cmd are better left alone: typing searches the library.\n\
             # For no shortcut, leave the line out or write \"\". Changes apply at the next start.\n\
             #\n\
             # What a key can do:\n",
        );
        let names: Vec<String> = Target::all().iter().filter(|t| t.is_button()).map(Target::key).collect();
        for line in names.chunks(4) {
            text.push_str(&format!("#   {}\n", line.join("  ")));
        }
        text.push_str("\n[keys]\n");
        for (target, combo) in &self.entries {
            text.push_str(&format!("\"{}\" = \"{combo}\"\n", target.key()));
        }
        text
    }

    /// Write the keys file if there is none yet, so that there is
    /// something to edit.
    pub fn write_if_missing(&self, file: &Path) {
        if !file.exists() {
            if let Some(dir) = file.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(file, self.file_text());
        }
    }

    /// What each shortcut does and its key, for display.
    pub fn listing(&self) -> Vec<(String, String)> {
        self.entries.iter().map(|(target, combo)| (target.label(), combo.to_string())).collect()
    }

    /// The shortcuts pressed in this frame, taken out of the frame's input
    /// so that nothing else acts on them as well.
    ///
    /// With `typing` (the cursor is in a text field), shortcuts on keys
    /// that type are left to the field.
    pub fn take_pressed(&self, input: &mut egui::InputState, typing: bool) -> Vec<Target> {
        let mut pressed = Vec::new();
        let mut with_alt = false;
        input.events.retain(|event| {
            let egui::Event::Key { key, pressed: true, repeat, modifiers, .. } = event else {
                return true;
            };
            match self.entries.iter().find(|(_, combo)| combo.matches(*key, modifiers)) {
                Some((_, combo)) if typing && combo.types() => true,
                Some((target, combo)) => {
                    // A key held down acts once.
                    if !repeat {
                        pressed.push(*target);
                    }
                    with_alt |= combo.alt;
                    false
                }
                None => true,
            }
        });
        // On a Mac, Alt with a key also types a character (Alt+S: "ß").
        // It belongs to the shortcut and is not text for anybody.
        if with_alt {
            input.events.retain(|event| !matches!(event, egui::Event::Text(_)));
        }
        pressed
    }
}

/// The text typed in this frame, taken out of the frame's input.
pub fn take_typed(input: &mut egui::InputState) -> String {
    let mut typed = String::new();
    input.events.retain(|event| match event {
        egui::Event::Text(text) => {
            typed.push_str(text);
            false
        }
        _ => true,
    });
    typed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_event(key: Key, modifiers: egui::Modifiers, repeat: bool) -> egui::Event {
        egui::Event::Key { key, physical_key: None, pressed: true, repeat, modifiers }
    }

    /// Run one frame with these events and return what `take` makes of them.
    fn frame<T>(events: Vec<egui::Event>, take: impl FnOnce(&mut egui::InputState) -> T) -> (T, usize) {
        let ctx = egui::Context::default();
        let mut taken = None;
        let mut take = Some(take);
        let _ = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
            if let Some(take) = take.take() {
                taken = Some(ui.ctx().input_mut(|i| {
                    let value = take(i);
                    (value, i.events.len())
                }));
            }
        });
        taken.unwrap()
    }

    #[test]
    fn keys_are_written_and_read_as_text() {
        let combo: Combo = "Ctrl+Q".parse().unwrap();
        assert_eq!(combo, Combo::ctrl(Key::Q));
        assert_eq!(combo.to_string(), "Ctrl+Q");
        let combo: Combo = " alt + shift+f5 ".parse().unwrap();
        assert_eq!((combo.alt, combo.shift, combo.ctrl, combo.key), (true, true, false, Key::F5));
        assert_eq!(combo.to_string(), "Alt+Shift+F5");
        assert_eq!("Cmd+k".parse::<Combo>().unwrap().to_string(), "Cmd+K");
        assert_eq!("Space".parse::<Combo>().unwrap().key, Key::Space);
        assert!("Ctrl+".parse::<Combo>().is_err());
        assert!("Hyper+Q".parse::<Combo>().is_err());
        assert!("Ctrl+Banana".parse::<Combo>().is_err());
    }

    #[test]
    fn the_usual_keys_are_all_different_and_all_with_ctrl() {
        let map = KeyMap::default();
        assert_eq!(map.entries.len(), 15);
        for (i, (_, combo)) in map.entries.iter().enumerate() {
            assert!(combo.ctrl && !combo.alt && !combo.shift && !combo.cmd);
            assert!(map.entries[i + 1..].iter().all(|(_, other)| other != combo), "{combo} twice");
            // Not keys that edit text in the search field on Linux, and
            // not ones that move between an English and a German keyboard.
            assert!(![Key::A, Key::C, Key::V, Key::X, Key::Z, Key::Y, Key::F].contains(&combo.key));
        }
        assert_eq!(map.listing()[0], ("Deck A: play / pause".to_string(), "Ctrl+Q".to_string()));
    }

    #[test]
    fn the_keys_file_round_trips_and_explains_itself() {
        let map = KeyMap::default();
        let text = map.file_text();
        assert!(text.contains("\"deck_a.play\" = \"Ctrl+Q\""), "{text}");
        assert!(text.contains("#   ") && text.contains("clock.start"), "the names are listed: {text}");
        let (read, problem) = KeyMap::parse(&text);
        assert_eq!(problem, None);
        assert_eq!(read.listing(), map.listing());
    }

    #[test]
    fn a_keys_file_can_change_and_remove_keys_and_its_mistakes_are_named() {
        let (map, problem) = KeyMap::parse(
            "[keys]\n\
             \"deck_b.play\" = \"F8\"\n\
             \"clock.start\" = \"Alt+S\"\n\
             \"deck_a.play\" = \"\"\n",
        );
        assert_eq!(problem, None);
        assert_eq!(
            map.listing(),
            [
                ("Deck B: play / pause".to_string(), "F8".to_string()),
                ("Clock: start sampler on ONE".to_string(), "Alt+S".to_string()),
            ]
        );

        let (map, problem) = KeyMap::parse(
            "[keys]\n\
             \"deck_a.play\" = \"Ctrl+Q\"\n\
             \"deck_a.pitch\" = \"Ctrl+W\"\n\
             \"deck_a.fly\" = \"Ctrl+E\"\n\
             \"deck_b.play\" = \"Ctrl+Q\"\n\
             \"deck_b.cue\" = \"Ctrl+Wrong\"\n",
        );
        assert_eq!(map.listing().len(), 1, "only the first line is usable");
        let problem = problem.unwrap();
        for part in ["deck_a.pitch", "deck_a.fly", "Ctrl+Q is given to two things", "Wrong"] {
            assert!(problem.contains(part), "{problem}");
        }

        // A file that is not TOML at all: the usual keys, and a word why.
        let (map, problem) = KeyMap::parse("keys = [");
        assert_eq!(map, KeyMap::default());
        assert!(problem.unwrap().contains("not valid"));
    }

    #[test]
    fn a_shortcut_is_taken_out_of_the_input_and_acts_once() {
        let map = KeyMap::default();
        let ctrl = egui::Modifiers { ctrl: true, ..Default::default() };
        let play_a = Target::Deck(DeckId::A, DeckControl::Play);

        let events = vec![
            key_event(Key::Q, ctrl, false),
            // Held down: the system repeats it.
            key_event(Key::Q, ctrl, true),
            // Not shortcuts: Q without Ctrl, and Ctrl+Q with Shift as well.
            key_event(Key::Q, egui::Modifiers::default(), false),
            key_event(Key::Q, egui::Modifiers { ctrl: true, shift: true, ..Default::default() }, false),
            key_event(Key::M, ctrl, false),
        ];
        let (pressed, left) = frame(events, |i| map.take_pressed(i, false));
        assert_eq!(pressed, [play_a, Target::CrossfaderB]);
        assert_eq!(left, 2, "the two that are no shortcuts stay for others");
    }

    #[test]
    fn keys_that_type_are_left_to_a_text_field() {
        // Play on the space bar and on Alt+S, as one may set them oneself.
        let play_a = Target::Deck(DeckId::A, DeckControl::Play);
        let play_b = Target::Deck(DeckId::B, DeckControl::Play);
        let space = Combo { ctrl: false, alt: false, shift: false, cmd: false, key: Key::Space };
        let alt_s = Combo { ctrl: false, alt: true, shift: false, cmd: false, key: Key::S };
        let map = KeyMap { entries: vec![(play_a, space), (play_b, alt_s)] };
        let alt = egui::Modifiers { alt: true, ..Default::default() };
        let events = || {
            vec![
                key_event(Key::Space, egui::Modifiers::default(), false),
                egui::Event::Text(" ".into()),
                key_event(Key::S, alt, false),
                // What Alt+S types on a Mac.
                egui::Event::Text("ß".into()),
            ]
        };

        // With the cursor in the search field, the space is a space; the
        // Alt shortcut still acts, and its character is nobody's text.
        let (pressed, left) = frame(events(), |i| map.take_pressed(i, true));
        assert_eq!(pressed, [play_b]);
        assert_eq!(left, 1, "the space bar's key press stays for the field");

        // With the cursor nowhere, both act.
        let (pressed, left) = frame(events(), |i| map.take_pressed(i, false));
        assert_eq!(pressed, [play_a, play_b]);
        assert_eq!(left, 0);
    }

    #[test]
    fn typed_text_is_collected() {
        let events = vec![
            egui::Event::Text("bl".into()),
            key_event(Key::ArrowDown, egui::Modifiers::default(), false),
            egui::Event::Text("ue".into()),
        ];
        let (typed, left) = frame(events, take_typed);
        assert_eq!(typed, "blue");
        assert_eq!(left, 1);
    }
}
