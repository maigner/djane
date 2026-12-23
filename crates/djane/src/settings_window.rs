//! The settings window: the few things that are set once and then left.

use std::path::{Path, PathBuf};

use djane_engine::Routing;
use djane_library::settings::{BUFFER_SIZES, Paths, Settings};
use eframe::egui::{self, RichText};

/// Something the user asked for in the window; the app carries it out.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// Choose another music folder (the app asks which).
    ChooseMusicFolder,
    /// Whether decks start with key-lock on.
    KeyLock(bool),
    /// "high" or "light".
    KeyLockQuality(&'static str),
    /// What goes to which outputs.
    Routing(Routing),
    BufferFrames(u32),
    /// Show a folder in the system's file manager.
    ShowFolder(PathBuf),
}

/// What the window shows.
pub struct Facts<'a> {
    pub settings: &'a Settings,
    pub music_folder: Option<&'a Path>,
    pub paths: &'a Paths,
    /// What goes to which outputs now.
    pub routing: Routing,
    /// Whether the device in use has outputs 3/4; `None` without a device.
    pub cue_outputs: Option<bool>,
    /// The buffer size in use and the device's sample rate, if it runs.
    pub buffer_frames: u32,
    pub sample_rate: Option<u32>,
    /// The key-lock quality the app was started with.
    pub running_quality: &'a str,
    /// The keyboard shortcuts: what they do, and the key.
    pub keys: &'a [(String, String)],
    /// A problem with the keys file.
    pub keys_error: Option<&'a str>,
}

#[derive(Default)]
pub struct SettingsWindow {
    pub open: bool,
}

impl SettingsWindow {
    pub fn show(&mut self, ctx: &egui::Context, facts: &Facts) -> Vec<Change> {
        let mut changes = Vec::new();
        let mut open = self.open;
        egui::Window::new("Settings")
            .open(&mut open)
            .default_width(460.0)
            .default_pos([340.0, 40.0])
            .default_height(640.0)
            .resizable(false)
            .show(ctx, |ui| contents(ui, facts, &mut changes));
        self.open = open;
        changes
    }
}

fn heading(ui: &mut egui::Ui, text: &str) {
    ui.add_space(4.0);
    ui.label(RichText::new(text).strong());
}

fn contents(ui: &mut egui::Ui, facts: &Facts, changes: &mut Vec<Change>) {
    let settings = facts.settings;

    heading(ui, "Music");
    ui.horizontal(|ui| {
        match facts.music_folder {
            Some(folder) => {
                ui.add(egui::Label::new(folder.display().to_string()).truncate());
            }
            None => {
                ui.weak("No music folder chosen");
            }
        }
    });
    if ui.button("Choose folder…").clicked() {
        changes.push(Change::ChooseMusicFolder);
    }

    ui.separator();
    heading(ui, "Decks");
    let mut key_lock = settings.key_lock;
    // Boxes and rings to tick are small: they get an outline.
    let ticked = ui.scope(|ui| {
        crate::theme::outline_tick_boxes(ui);
        ui.checkbox(&mut key_lock, "Decks start with KEY (key-lock) on")
            .on_hover_text("Applies when the app is started; KEY on each deck switches it at any time")
            .changed()
    });
    if ticked.inner {
        changes.push(Change::KeyLock(key_lock));
    }
    ui.horizontal(|ui| {
        ui.label("Key-lock quality");
        let light = settings.key_lock_quality.trim().eq_ignore_ascii_case("light");
        if ui
            .selectable_label(!light, "High")
            .on_hover_text("The better sound")
            .clicked()
        {
            changes.push(Change::KeyLockQuality("high"));
        }
        if ui
            .selectable_label(light, "Light")
            .on_hover_text("About half the processing power, for when the load runs high")
            .clicked()
        {
            changes.push(Change::KeyLockQuality("light"));
        }
        let running_light = facts.running_quality.trim().eq_ignore_ascii_case("light");
        if running_light != light {
            ui.weak("from the next start");
        }
    });

    ui.separator();
    heading(ui, "Audio");
    ui.label("Routing");
    for (routing, name, hint) in [
        (
            Routing::MasterCue,
            "Master on 1/2, headphone cue on 3/4",
            "The mix goes to outputs 1/2. Outputs 3/4 carry what the CUE buttons and the \
             cue/master slider choose, for headphones.",
        ),
        (
            Routing::TwoChannels,
            "Deck A on 1/2, deck B on 3/4",
            "Each deck on its own pair of outputs, for mixing on an external mixer. A \
             deck's level and the crossfader still apply; CUE lets a deck through \
             whatever the crossfader says.",
        ),
        (
            Routing::Stereo,
            "Master on 1/2 only",
            "For a device with two outputs: the mix, and no headphone cue.",
        ),
    ] {
        let chosen = ui.scope(|ui| {
            crate::theme::outline_tick_boxes(ui);
            ui.radio(facts.routing == routing, name).on_hover_text(hint).clicked()
        });
        if chosen.inner && facts.routing != routing {
            changes.push(Change::Routing(routing));
        }
    }
    if facts.routing != Routing::Stereo && facts.cue_outputs == Some(false) {
        ui.colored_label(ui.visuals().warn_fg_color, "The output device in use has no outputs 3/4.");
    }
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        ui.label("Buffer");
        for frames in BUFFER_SIZES {
            if ui.selectable_label(facts.buffer_frames == frames, frames.to_string()).clicked()
                && facts.buffer_frames != frames
            {
                changes.push(Change::BufferFrames(frames));
            }
        }
        ui.label("frames");
        if let Some(rate) = facts.sample_rate {
            ui.weak(format!("{:.1} ms", facts.buffer_frames as f32 * 1000.0 / rate as f32));
        }
    });
    ui.weak(
        "Smaller: less delay between hand and sound. Larger: less risk of dropouts. \
         Changing it interrupts the sound for a moment.",
    );
    ui.weak("The output device is chosen in the bar at the top.");

    ui.separator();
    heading(ui, "Keys");
    if let Some(message) = facts.keys_error {
        ui.colored_label(ui.visuals().warn_fg_color, message);
    }
    egui::ScrollArea::vertical().max_height(96.0).show(ui, |ui| {
        egui::Grid::new("settings-keys").num_columns(2).striped(true).show(ui, |ui| {
            for (what, key) in facts.keys {
                ui.label(what);
                ui.monospace(key);
                ui.end_row();
            }
        });
    });
    ui.weak("Typing anywhere searches the library. The keys are set in keys.toml (below).");

    ui.separator();
    heading(ui, "Files");
    ui.horizontal(|ui| {
        ui.label("Settings and playlists");
        if ui.button("Show folder").clicked() {
            changes.push(Change::ShowFolder(facts.paths.config_dir.clone()));
        }
    });
    ui.add(egui::Label::new(RichText::new(facts.paths.config_dir.display().to_string()).weak()).truncate());
}
