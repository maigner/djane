//! Pictures of the window, to check its layout without a person looking:
//! with `DJANE_SHOT_TO=<file.png>` the app saves one frame and closes, the
//! way it does when its window is closed.
//! `DJANE_SHOT_AFTER=<frames>` says which frame (default 12), or
//! `DJANE_SHOT_AT_S=<seconds>` how long after the start.

use std::sync::Arc;

use eframe::egui;

/// Call once a frame.
pub fn step(ctx: &egui::Context) {
    let Ok(file) = std::env::var("DJANE_SHOT_TO") else {
        return;
    };
    let after = std::env::var("DJANE_SHOT_AFTER").ok().and_then(|n| n.parse().ok()).unwrap_or(12u64);

    let taken: Option<Arc<egui::ColorImage>> = ctx.input(|i| {
        i.events.iter().find_map(|event| match event {
            egui::Event::Screenshot { image, .. } => Some(image.clone()),
            _ => None,
        })
    });
    if let Some(picture) = taken {
        let [width, height] = picture.size;
        let saved = image::save_buffer(
            &file,
            picture.as_raw(),
            width as u32,
            height as u32,
            image::ColorType::Rgba8,
        );
        if let Err(e) = saved {
            eprintln!("cannot save the picture to {file}: {e}");
            std::process::exit(1);
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        return;
    }
    static ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let at_s: Option<f64> = std::env::var("DJANE_SHOT_AT_S").ok().and_then(|s| s.parse().ok());
    let now = match at_s {
        Some(at_s) => ctx.input(|i| i.time) >= at_s,
        None => ctx.cumulative_frame_nr() >= after,
    };
    if now && !ASKED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
    }
    ctx.request_repaint();
}
