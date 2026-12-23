//! How the app looks: colours, rounded shapes, spacing and the font. One
//! place, so that the rest of the code only says what is shown.

use eframe::egui::{self, Color32, CornerRadius, FontFamily, FontId, Stroke, TextStyle};

/// Behind everything.
pub const BACKGROUND: Color32 = Color32::from_rgb(14, 16, 20);
/// The panels that sit on the background: decks, mixer, lists.
pub const CARD: Color32 = Color32::from_rgb(24, 27, 33);
/// Sunk-in areas: waveforms, meters, text fields.
pub const WELL: Color32 = Color32::from_rgb(10, 11, 14);
/// Buttons and sliders at rest, under the pointer, and pressed.
const CONTROL: Color32 = Color32::from_rgb(40, 44, 54);
const CONTROL_HOVERED: Color32 = Color32::from_rgb(52, 57, 69);
const CONTROL_PRESSED: Color32 = Color32::from_rgb(66, 72, 87);
const TEXT: Color32 = Color32::from_rgb(208, 213, 222);
const TEXT_WEAK: Color32 = Color32::from_rgb(122, 130, 145);
const TEXT_STRONG: Color32 = Color32::from_rgb(244, 246, 250);
/// A button that is switched on, where no deck's colour applies.
const SWITCHED_ON: Color32 = Color32::from_rgb(84, 96, 124);
/// Text on a button lit in a deck's colour.
const ON_COLOUR: Color32 = Color32::from_rgb(12, 14, 18);

const CARD_RADIUS: u8 = 10;
const CONTROL_RADIUS: u8 = 6;

/// Give the whole app its look. Call once, before the first frame.
pub fn apply(ctx: &egui::Context) {
    use_system_font(ctx);
    ctx.all_styles_mut(|style| {
        let visuals = &mut style.visuals;
        *visuals = egui::Visuals::dark();
        visuals.panel_fill = BACKGROUND;
        visuals.window_fill = CARD;
        visuals.extreme_bg_color = WELL;
        visuals.faint_bg_color = Color32::from_rgb(29, 32, 39);
        visuals.window_corner_radius = CornerRadius::same(CARD_RADIUS);
        visuals.menu_corner_radius = CornerRadius::same(8);
        visuals.window_stroke = Stroke::new(1.0, Color32::from_rgb(48, 53, 64));
        visuals.selection.bg_fill = SWITCHED_ON;
        visuals.selection.stroke = Stroke::new(1.0, TEXT_STRONG);
        visuals.hyperlink_color = Color32::from_rgb(120, 170, 255);
        visuals.warn_fg_color = Color32::from_rgb(240, 180, 70);
        visuals.error_fg_color = Color32::from_rgb(245, 95, 85);
        visuals.widgets.noninteractive.fg_stroke.color = TEXT;
        visuals.override_text_color = None;
        visuals.handle_shape = egui::style::HandleShape::Circle;

        let radius = CornerRadius::same(CONTROL_RADIUS);
        let widgets = &mut visuals.widgets;
        // Things that are only shown: text, separators, frames.
        widgets.noninteractive.bg_fill = CARD;
        widgets.noninteractive.weak_bg_fill = CARD;
        widgets.noninteractive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(42, 46, 56));
        widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
        widgets.noninteractive.corner_radius = radius;
        // Controls: flat, without outlines, a shade lighter when touched.
        for (state, fill, text) in [
            (&mut widgets.inactive, CONTROL, TEXT),
            (&mut widgets.hovered, CONTROL_HOVERED, TEXT_STRONG),
            (&mut widgets.active, CONTROL_PRESSED, TEXT_STRONG),
            (&mut widgets.open, CONTROL_HOVERED, TEXT_STRONG),
        ] {
            state.bg_fill = fill;
            state.weak_bg_fill = fill;
            state.bg_stroke = Stroke::NONE;
            state.fg_stroke = Stroke::new(1.0, text);
            state.corner_radius = radius;
            state.expansion = 0.0;
        }

        let spacing = &mut style.spacing;
        spacing.item_spacing = egui::vec2(8.0, 4.0);
        spacing.button_padding = egui::vec2(7.0, 2.0);
        spacing.interact_size.y = 20.0;
        // Scroll bars get a strip of their own beside the lists. The usual
        // kind floats over the right-hand end of the rows and widens under
        // the pointer, which is where the rows' buttons are.
        spacing.scroll = egui::style::ScrollStyle { bar_width: 8.0, ..egui::style::ScrollStyle::solid() };

        // The UI library's marks for its own developers (red boxes around
        // widgets it has a remark about) are not for the person playing:
        // they flashed over the library list while tracks were looked up.
        // (They exist in development builds only.)
        #[cfg(debug_assertions)]
        {
            style.debug.warn_if_rect_changes_id = false;
            style.debug.show_unaligned = false;
        }

        style.text_styles = [
            (TextStyle::Small, FontId::new(11.0, FontFamily::Proportional)),
            (TextStyle::Body, FontId::new(13.5, FontFamily::Proportional)),
            (TextStyle::Button, FontId::new(13.5, FontFamily::Proportional)),
            (TextStyle::Heading, FontId::new(19.0, FontFamily::Proportional)),
            (TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace)),
        ]
        .into();
    });
}

/// The frame of a panel: a soft-cornered card, without an outline.
pub fn card() -> egui::Frame {
    egui::Frame::new().fill(CARD).corner_radius(CornerRadius::same(CARD_RADIUS)).inner_margin(egui::Margin::same(8))
}

/// Within `ui`, buttons that are switched on light up in `colour` (a
/// deck's), with dark text.
pub fn light_up_in(ui: &mut egui::Ui, colour: Color32) {
    let selection = &mut ui.visuals_mut().selection;
    selection.bg_fill = colour;
    selection.stroke = Stroke::new(1.0, ON_COLOUR);
}

/// Within `ui`, boxes to tick get a thin outline: they are small, and
/// without one they hardly show against a panel.
pub fn outline_tick_boxes(ui: &mut egui::Ui) {
    let outline = Stroke::new(1.0, TEXT_WEAK);
    let widgets = &mut ui.visuals_mut().widgets;
    widgets.inactive.bg_stroke = outline;
    widgets.hovered.bg_stroke = outline;
    widgets.active.bg_stroke = outline;
}

/// Where the system's own typeface for text and for figures is found,
/// most wanted first.
fn system_fonts() -> (&'static [&'static str], &'static [&'static str]) {
    if cfg!(target_os = "macos") {
        (&["/System/Library/Fonts/SFNS.ttf"], &["/System/Library/Fonts/SFNSMono.ttf"])
    } else {
        (
            &[
                "/usr/share/fonts/truetype/inter/Inter-Regular.ttf",
                "/usr/share/fonts/opentype/inter/Inter-Regular.otf",
                "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
                "/usr/share/fonts/noto/NotoSans-Regular.ttf",
            ],
            &[],
        )
    }
}

/// Use the system's typeface where there is one, with the built-in fonts
/// behind it for whatever characters it lacks. A font file that cannot be
/// used is passed over: the built-in fonts always work.
fn use_system_font(ctx: &egui::Context) {
    let read = |paths: &[&str]| paths.iter().find_map(|path| std::fs::read(path).ok());
    let (text, figures) = system_fonts();
    let mut fonts = egui::FontDefinitions::default();
    let mut changed = false;
    for (name, family, data) in [
        ("system-text", FontFamily::Proportional, read(text)),
        ("system-figures", FontFamily::Monospace, read(figures)),
    ] {
        let Some(data) = data else {
            continue;
        };
        if !font_is_usable(&data) {
            continue;
        }
        fonts.font_data.insert(name.into(), egui::FontData::from_owned(data).into());
        fonts.families.entry(family).or_default().insert(0, name.into());
        changed = true;
    }
    if changed {
        ctx.set_fonts(fonts);
    }
}

/// Whether text can be laid out with this font file: tried on the side,
/// because a file the font code cannot read would otherwise stop the app.
fn font_is_usable(data: &[u8]) -> bool {
    let data = data.to_vec();
    std::panic::catch_unwind(move || {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert("trial".into(), egui::FontData::from_owned(data).into());
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "trial".into());
        ctx.set_fonts(fonts);
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.label("Deck A 0123456789 ÄÖÜ é");
        });
    })
    .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_look_applies_without_a_hitch() {
        let ctx = egui::Context::default();
        apply(&ctx);
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            card().show(ui, |ui| {
                light_up_in(ui, Color32::from_rgb(79, 163, 255));
                let _ = ui.button("Play");
                ui.monospace("0:00.0");
            });
        });
        assert_eq!(ctx.global_style().visuals.panel_fill, BACKGROUND);
    }

    #[test]
    fn a_font_file_that_is_no_font_is_passed_over() {
        assert!(!font_is_usable(b"this is not a font"));
    }
}
