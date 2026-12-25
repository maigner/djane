//! Where djane keeps its files, and the settings file.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use directories::{BaseDirs, ProjectDirs};
use serde::{Deserialize, Serialize};

use crate::arrange::Order;
use crate::scan::write_atomically;

/// The folders djane writes to.
#[derive(Clone, Debug)]
pub struct Paths {
    /// Settings.
    pub config_dir: PathBuf,
    /// Playlists.
    pub data_dir: PathBuf,
    /// Things that can be rebuilt, such as the library index.
    pub cache_dir: PathBuf,
}

impl Paths {
    /// The standard places for this system, for example
    /// `~/Library/Application Support/djane` on macOS and `~/.config/djane`,
    /// `~/.local/share/djane` and `~/.cache/djane` on Linux.
    pub fn standard() -> Result<Paths> {
        let dirs = ProjectDirs::from("", "", "djane")
            .context("cannot determine the home folder for djane's settings")?;
        Ok(Paths {
            config_dir: dirs.config_dir().to_path_buf(),
            data_dir: dirs.data_dir().to_path_buf(),
            cache_dir: dirs.cache_dir().to_path_buf(),
        })
    }

    /// Everything in one folder of the caller's choosing.
    pub fn all_in(dir: &Path) -> Paths {
        Paths { config_dir: dir.into(), data_dir: dir.into(), cache_dir: dir.into() }
    }

    pub fn settings_file(&self) -> PathBuf {
        self.config_dir.join("settings.toml")
    }

    /// Which key of the keyboard does what.
    pub fn keys_file(&self) -> PathBuf {
        self.config_dir.join("keys.toml")
    }

    /// Where the MIDI clock goes and how it is set.
    pub fn clock_settings_file(&self) -> PathBuf {
        self.config_dir.join("clock.toml")
    }

    /// Which control of a MIDI controller does what.
    pub fn midi_mapping_file(&self) -> PathBuf {
        self.config_dir.join("midi.toml")
    }

    /// Where the sidecars of tracks go whose own folder cannot be written
    /// to. The app and the command-line tool both look there.
    pub fn sidecar_fallback_dir(&self) -> PathBuf {
        self.cache_dir.join("sidecars")
    }

    pub fn library_index(&self) -> PathBuf {
        self.cache_dir.join("library-index.json")
    }

    /// The playlist file of a deck; `deck` is "a" or "b".
    pub fn playlist(&self, deck: &str) -> PathBuf {
        self.data_dir.join(format!("playlist-{}.m3u8", deck.to_lowercase()))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The folder the library is built from.
    pub music_folder: Option<PathBuf>,
    /// Whether the decks start with key-lock switched on.
    pub key_lock: bool,
    /// "high" for the better-sounding key-lock, "light" for the one that
    /// takes about half the processing power.
    pub key_lock_quality: String,
    /// Name of the audio output device to use. Not set: the system's
    /// default output.
    pub output_device: Option<String>,
    /// What goes to which outputs: "master+cue" (master on 1/2, headphone
    /// cue on 3/4), "decks" (deck A on 1/2, deck B on 3/4) or "stereo"
    /// (master on 1/2 only).
    pub routing: String,
    /// Buffer size asked of the audio device, in frames.
    pub buffer_frames: u32,
    /// How far the master is turned down, in dB (0 or below).
    pub headroom_db: f32,
    /// What the headphones carry: 0 is the cued decks, 1 the master.
    pub cue_mix: f32,
    /// The crossfader's curve: "blend" or "cut".
    pub crossfader_curve: String,
    /// What the library list is sorted by: "artist", "album", "folder",
    /// "newest", "tempo" or "key".
    pub library_order: Order,
    /// Whether the library has most of the window's width, with the two
    /// playlists one above the other beside it.
    pub library_wide: bool,
}

/// The buffer sizes offered, in frames.
pub const BUFFER_SIZES: [u32; 5] = [64, 128, 256, 512, 1024];

impl Default for Settings {
    fn default() -> Self {
        Settings {
            music_folder: None,
            key_lock: true,
            key_lock_quality: "high".into(),
            output_device: None,
            routing: "master+cue".into(),
            buffer_frames: 256,
            headroom_db: 0.0,
            cue_mix: 0.0,
            crossfader_curve: "blend".into(),
            library_order: Order::default(),
            library_wide: false,
        }
    }
}

impl Settings {
    /// Read the settings file. A missing file means default settings; a file
    /// that cannot be understood is an error, so that it is not silently
    /// overwritten with defaults.
    pub fn load(file: &Path) -> Result<Settings> {
        Settings::load_with_problems(file).map(|(settings, _)| settings)
    }

    /// As [`Settings::load`], and says which values in the file it could
    /// not use ("buffer_frames = -1"); those keep their defaults, the rest
    /// of the file counts. Only a file that is no settings file at all
    /// (not TOML) is an error.
    pub fn load_with_problems(file: &Path) -> Result<(Settings, Vec<String>)> {
        let text = match std::fs::read_to_string(file) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok((Settings::default(), Vec::new()));
            }
            Err(e) => return Err(e).with_context(|| format!("cannot read {}", file.display())),
        };
        let mut table: toml::Table = text
            .parse()
            .with_context(|| format!("the settings file {} is not valid", file.display()))?;

        // Value by value, so that one that makes no sense (a hand-edited
        // file) does not take the others with it.
        let mut settings = Settings::default();
        let mut problems = Vec::new();
        fn take<T: serde::de::DeserializeOwned>(
            table: &mut toml::Table,
            key: &str,
            into: &mut T,
            problems: &mut Vec<String>,
        ) {
            if let Some(value) = table.remove(key) {
                match value.clone().try_into() {
                    Ok(understood) => *into = understood,
                    Err(_) => problems.push(format!("{key} = {value}")),
                }
            }
        }
        let (t, p) = (&mut table, &mut problems);
        take(t, "music_folder", &mut settings.music_folder, p);
        take(t, "key_lock", &mut settings.key_lock, p);
        take(t, "key_lock_quality", &mut settings.key_lock_quality, p);
        take(t, "output_device", &mut settings.output_device, p);
        take(t, "routing", &mut settings.routing, p);
        take(t, "buffer_frames", &mut settings.buffer_frames, p);
        take(t, "headroom_db", &mut settings.headroom_db, p);
        take(t, "cue_mix", &mut settings.cue_mix, p);
        take(t, "crossfader_curve", &mut settings.crossfader_curve, p);
        take(t, "library_order", &mut settings.library_order, p);
        take(t, "library_wide", &mut settings.library_wide, p);
        Ok((settings, problems))
    }

    pub fn save(&self, file: &Path) -> Result<()> {
        let text = toml::to_string_pretty(self).context("cannot encode the settings")?;
        write_atomically(file, &text, djane_files::Sync::Yes)
    }

    /// The same settings with every value brought into its allowed range:
    /// a settings file is edited by hand, too.
    pub fn within_limits(mut self) -> Settings {
        // "~/Music", as one writes it by hand, is the home folder's Music.
        if let Some(folder) = &self.music_folder
            && let Ok(below_home) = folder.strip_prefix("~")
            && let Some(dirs) = BaseDirs::new()
        {
            self.music_folder = Some(dirs.home_dir().join(below_home));
        }
        if !BUFFER_SIZES.contains(&self.buffer_frames) {
            self.buffer_frames = Settings::default().buffer_frames;
        }
        let number = |value: f32, low: f32, high: f32, default: f32| {
            if value.is_finite() { value.clamp(low, high) } else { default }
        };
        self.headroom_db = number(self.headroom_db, -12.0, 0.0, 0.0);
        self.cue_mix = number(self.cue_mix, 0.0, 1.0, 0.0);
        self
    }
}
