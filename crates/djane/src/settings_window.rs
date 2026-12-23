//! The settings window: the few things that are set once and then left.

use std::path::{Path, PathBuf};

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
    BufferFrames(u32),
    /// Show a folder in the system's file manager.
    ShowFolder(PathBuf),
}

/// What the window shows.
pub struct Facts<'a> {
    pub settings: &'a Settings,
    pub music_folder: Option<&'a Path>,
    pub paths: &'a Paths,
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
            .default_pos([340.0, 90.0])
            .default_height(480.0)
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
    crate::theme::outline_tick_boxes(ui);
    if ui
        .checkbox(&mut key_lock, "Decks start with KEY (key-lock) on")
        .on_hover_text("Applies when the app is started; KEY on each deck switches it at any time")
        .changed()
    {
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
    ui.weak("The output device and the routing are chosen in the bar at the top.");

    ui.separator();
    heading(ui, "Keys");
    if let Some(message) = facts.keys_error {
        ui.colored_label(ui.visuals().warn_fg_color, message);
    }
    egui::ScrollArea::vertical().max_height(150.0).show(ui, |ui| {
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
