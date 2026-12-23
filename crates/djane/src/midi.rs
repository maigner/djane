//! MIDI controllers in the window: which ports are listened to, what the
//! pad does, and the mapping window with its "learn" buttons.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use djane_engine::{CommandSender, DeckId, Shared};
use djane_midi::{Event, Mapping, MidiIn, PadMode, PadSetup, Target};
use eframe::egui::{self, Color32, Sense, vec2};

/// How often to look for controllers that were plugged in or pulled out.
const LOOK_FOR_PORTS_EVERY: Duration = Duration::from_secs(1);
/// How long the lamp stays lit after a message.
const LAMP_HOLD: Duration = Duration::from_millis(150);
const LAMP_LIT: Color32 = Color32::from_rgb(110, 220, 120);

pub struct Midi {
    /// `None` if MIDI could not be set up at all.
    input: Option<MidiIn>,
    file: PathBuf,
    mapping: Mapping,
    /// The mapping the listener has, and the file holds.
    applied: Mapping,
    pub pad_mode: PadMode,
    /// The thing waiting for a control to be moved, while learning.
    learning: Option<Target>,
    window_open: bool,
    ports: Vec<String>,
    looked_at: Option<Instant>,
    /// A problem with the mapping file.
    file_error: Option<String>,
    received: u64,
    received_at: Option<Instant>,
}

impl Midi {
    /// `sender` is the engine's second way in for commands; without it
    /// (it can be given out only once) there is no MIDI.
    pub fn new(
        sender: Option<CommandSender>,
        engine: Arc<Shared>,
        file: PathBuf,
        wake: impl Fn() + Send + 'static,
    ) -> Midi {
        let (mapping, file_error) = match Mapping::load(&file) {
            Ok(mapping) => (mapping, None),
            // A broken file is left alone until the user changes a mapping.
            Err(e) => (Mapping::kp3(), Some(format!("{e:#}; using the KP3 preset"))),
        };
        let input = sender.map(|sender| MidiIn::start(sender, engine, mapping.clone(), wake));
        let mut midi = Midi {
            input,
            file,
            applied: mapping.clone(),
            mapping,
            pad_mode: PadMode::Fade,
            learning: None,
            window_open: false,
            ports: Vec::new(),
            looked_at: None,
            file_error,
            received: 0,
            received_at: None,
        };
        midi.look_for_ports();
        // For pictures of the window in a particular state.
        #[cfg(feature = "screenshot")]
        if let Ok(show) = std::env::var("DJANE_SHOT") {
            midi.window_open = show.contains("midi-window");
            if show.contains("midi-learn") {
                midi.learn(Some(Target::Crossfader));
            }
            if show.contains("settle") {
                std::thread::sleep(Duration::from_millis(600));
            }
        }
        midi
    }

    /// Start listening to controllers that have been plugged in, stop
    /// listening to ones that have gone.
    fn look_for_ports(&mut self) {
        self.looked_at = Some(Instant::now());
        if let Some(input) = &mut self.input {
            input.refresh_ports();
            self.ports = input.port_names();
        }
    }

    /// How much track the full width of the pad stands for, in beats.
    pub fn pad_width_beats(&self) -> f64 {
        self.mapping.pad_width_beats
    }

    /// Once a frame: look for controllers now and then, pass on how the pad
    /// is set, and return what the controller asked of the window.
    /// `pad_width_s` is the pad's width in seconds of each deck's track.
    pub fn poll(&mut self, pad_width_s: [f64; 2]) -> Vec<Event> {
        if self.looked_at.is_none_or(|at| at.elapsed() >= LOOK_FOR_PORTS_EVERY) {
            self.look_for_ports();
        }
        let Some(input) = &mut self.input else {
            return Vec::new();
        };
        input.set_pad(PadSetup { mode: self.pad_mode, width_s: pad_width_s });

        let received = input.received();
        if received != self.received {
            self.received = received;
            self.received_at = Some(Instant::now());
        }

        let mut events = input.take_events();
        // A control named itself while learning: it is the answer to the
        // question the mapping window asked.
        let mut learned = false;
        events.retain(|event| match event {
            Event::Learned(source) => {
                if let Some(target) = self.learning.take() {
                    self.mapping.assign(target, *source);
                    learned = true;
                }
                false
            }
            _ => true,
        });
        if learned {
            self.learn(None);
        }
        self.apply_mapping_if_changed();
        events
    }

    /// Start waiting for a control to give to `target`, or stop waiting.
    fn learn(&mut self, target: Option<Target>) {
        self.learning = target;
        if let Some(input) = &self.input {
            input.set_learning(target.is_some());
        }
    }

    /// Hand a changed mapping to the listener and write it to its file.
    fn apply_mapping_if_changed(&mut self) {
        if self.mapping == self.applied {
            return;
        }
        self.applied = self.mapping.clone();
        if let Some(input) = &self.input {
            input.set_mapping(self.mapping.clone());
        }
        self.file_error = self.mapping.save(&self.file).err().map(|e| format!("{e:#}"));
    }

    fn lamp_lit(&self) -> bool {
        self.received_at.is_some_and(|at| at.elapsed() < LAMP_HOLD)
    }

    /// The controller's part of the mixer strip.
    pub fn strip(&mut self, ui: &mut egui::Ui) {
        {
            let lamp = if self.lamp_lit() { LAMP_LIT } else { ui.visuals().weak_text_color() };
            let (dot, response) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
            ui.painter().circle_filled(dot.center(), 4.0, lamp);
            response.on_hover_text("Lights up when a controller sends");
            // What is wrong goes into the hover text: the strip is short.
            let problem = self.input.as_ref().and_then(|i| i.error.clone());
            match (&self.input, self.ports.as_slice(), problem) {
                (None, _, _) => {
                    ui.colored_label(ui.visuals().error_fg_color, "MIDI is not available");
                }
                (Some(_), [], Some(problem)) => {
                    ui.colored_label(ui.visuals().warn_fg_color, "MIDI is not available")
                        .on_hover_text(problem);
                }
                (Some(_), [], None) => {
                    ui.weak("No MIDI controller");
                }
                (Some(_), ports, problem) => {
                    let names = ui.add(egui::Label::new(format!("MIDI: {}", ports.join(", "))).truncate());
                    if let Some(problem) = problem {
                        ui.colored_label(ui.visuals().warn_fg_color, "!").on_hover_text(problem);
                        names.on_hover_text("One controller could not be listened to");
                    }
                }
            }

            ui.separator();
            ui.label("Pad");
            let modes = [
                (PadMode::Fade, "Crossfade", "The pad is the crossfader: left is deck A"),
                (
                    PadMode::Scratch(DeckId::A),
                    "Scratch A",
                    "A finger on the pad holds deck A's record: left and right move it, \
                     down cuts it out",
                ),
                (
                    PadMode::Scratch(DeckId::B),
                    "Scratch B",
                    "A finger on the pad holds deck B's record: left and right move it, \
                     down cuts it out",
                ),
            ];
            for (mode, name, hint) in modes {
                ui.selectable_value(&mut self.pad_mode, mode, name).on_hover_text(hint);
            }

            ui.separator();
            if ui.add(egui::Button::new("Mapping…").selected(self.window_open)).clicked() {
                self.window_open = !self.window_open;
            }
        }
    }

    /// The mapping window, if it is open.
    pub fn window(&mut self, ctx: &egui::Context) {
        let mut open = self.window_open;
        egui::Window::new("MIDI controller")
            .open(&mut open)
            .default_width(430.0)
            // Over the library, so that the decks and the mixer stay in view.
            .default_pos([400.0, 400.0])
            // Without this the window is taken to be taller than it is
            // and pushed up over the mixer strip.
            .default_height(300.0)
            .resizable(false)
            .show(ctx, |ui| self.window_contents(ui));
        self.window_open = open;
        if !open && self.learning.is_some() {
            self.learn(None);
        }
        // While waiting for a control, nothing else wakes the window.
        if self.learning.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    fn window_contents(&mut self, ui: &mut egui::Ui) {
        if self.ports.is_empty() {
            ui.weak("No MIDI input found. A controller is picked up when it is plugged in.");
        } else {
            ui.label(format!("Listening to: {}", self.ports.join(", ")));
        }
        if let Some(message) = &self.file_error {
            ui.colored_label(ui.visuals().warn_fg_color, message);
        }

        ui.horizontal(|ui| {
            ui.label("Pad width when scratching");
            let mut beats = self.mapping.pad_width_beats;
            let drag = egui::DragValue::new(&mut beats).range(0.25..=8.0).speed(0.05).suffix(" beats");
            if ui
                .add(drag)
                .on_hover_text("How much of the track the full width of the pad moves the record")
                .changed()
            {
                self.mapping.pad_width_beats = beats;
            }
            ui.separator();
            if ui.button("KP3 preset").on_hover_text("Forget this mapping and start from the KP3's").clicked() {
                self.mapping = Mapping::kp3();
                self.learn(None);
            }
        });
        ui.separator();
        ui.weak("Press Learn, then move the knob or press the button on the controller.");

        egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
            egui::Grid::new("midi-mapping").num_columns(3).striped(true).show(ui, |ui| {
                for target in Target::all() {
                    ui.label(target.label());
                    match self.mapping.source_of(target) {
                        Some(source) => ui.monospace(source.to_string()),
                        None => ui.weak("–"),
                    };
                    ui.horizontal(|ui| {
                        let waiting = self.learning == Some(target);
                        let name = if waiting { "Waiting… (cancel)" } else { "Learn" };
                        if ui.selectable_label(waiting, name).clicked() {
                            self.learn(if waiting { None } else { Some(target) });
                        }
                        if self.mapping.source_of(target).is_some() && ui.small_button("Clear").clicked() {
                            self.mapping.clear(target);
                        }
                    });
                    ui.end_row();
                }
            });
        });
    }
}

/// A knob's position, 0..1 as it arrives (in 127 steps), as −1..1 with the
/// knob's middle step at exactly 0.
pub fn bipolar(value: f32) -> f32 {
    let step = (value * 127.0).round();
    if step <= 64.0 { (step - 64.0) / 64.0 } else { (step - 64.0) / 63.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_knob_in_the_middle_is_exactly_zero() {
        assert_eq!(bipolar(64.0 / 127.0), 0.0);
        assert_eq!(bipolar(0.0), -1.0);
        assert_eq!(bipolar(1.0), 1.0);
        assert!((bipolar(32.0 / 127.0) + 0.5).abs() < 1e-6);
    }
}
