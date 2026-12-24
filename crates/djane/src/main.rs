//! djane: a two-deck DJ application.

mod analysis;
mod app;
mod audio;
mod browser;
mod clock;
mod dialogs;
mod keys;
mod loader;
mod midi;
mod settings_window;
mod theme;
#[cfg(feature = "screenshot")]
mod shot;
mod trackpad;
mod waveform;

use std::path::PathBuf;

use anyhow::{Result, anyhow, bail};
use clap::Parser;
use djane_library::settings::Paths;
use eframe::egui;

#[derive(Parser)]
#[command(name = "djane", version, about = "A two-deck DJ application")]
struct Cli {
    /// Output device: any part of its name. Default: the system output
    #[arg(short, long)]
    device: Option<String>,

    /// Music folder for this run, instead of the one chosen in the app
    #[arg(long, value_name = "FOLDER")]
    library: Option<PathBuf>,

    /// Keep settings, playlists and the library index in this folder instead
    /// of the standard place
    #[arg(long, value_name = "FOLDER")]
    data_dir: Option<PathBuf>,

    /// Up to two audio files: the first goes on deck A, the second on deck B
    files: Vec<PathBuf>,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if cli.files.len() > 2 {
        bail!("at most two files can be given: one for deck A and one for deck B");
    }
    let paths = match &cli.data_dir {
        Some(dir) => Paths::all_in(dir),
        None => Paths::standard()?,
    };
    let mut files = cli.files.into_iter();
    let options = app::Options {
        device: cli.device,
        files: [files.next(), files.next()],
        paths,
        music_folder: cli.library,
    };

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("djane")
            .with_inner_size([1180.0, 745.0])
            .with_min_inner_size([900.0, 520.0]),
        // The screenshot hook only exists in the OpenGL renderer.
        #[cfg(feature = "screenshot")]
        renderer: eframe::Renderer::Glow,
        // Without the menu bar's standard menu: its Quit (⌘Q) ends the app
        // at once, music and all, and ⌘Q is next to the keys that start
        // the decks. The app takes ⌘Q itself and asks first while a deck
        // is playing.
        #[cfg(target_os = "macos")]
        event_loop_builder: Some(Box::new(|builder| {
            use winit::platform::macos::EventLoopBuilderExtMacOS;
            builder.with_default_menu(false);
        })),
        ..Default::default()
    };

    eframe::run_native(
        "djane",
        native_options,
        Box::new(move |creation| Ok(Box::new(app::App::new(options, &creation.egui_ctx)))),
    )
    .map_err(|e| anyhow!("the window could not be opened: {e}"))
}
