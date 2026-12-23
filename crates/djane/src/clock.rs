//! The MIDI clock in the window: where it goes, what it follows, and the
//! buttons that start and stop the sampler.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use djane_engine::{DeckId, Shared};
use djane_midi::{ClockOut, ClockSettings, MasterChoice, Transport};
use eframe::egui::{self, RichText};

/// How often to look for MIDI outputs that were plugged in or pulled out.
const LOOK_FOR_PORTS_EVERY: Duration = Duration::from_secs(1);

pub struct ClockUi {
    out: ClockOut,
    file: PathBuf,
    settings: ClockSettings,
    /// The settings the clock has and the file holds.
    applied: ClockSettings,
    window_open: bool,
    looked_at: Option<Instant>,
    /// A problem with the settings file.
    file_error: Option<String>,
}

impl ClockUi {
    pub fn new(engine: Arc<Shared>, file: PathBuf) -> ClockUi {
        let (settings, file_error) = match ClockSettings::load(&file) {
            Ok(settings) => (settings, None),
            Err(e) => (ClockSettings::default(), Some(format!("{e:#}; the clock is off"))),
        };
        let mut out = ClockOut::start(engine);
        out.set_ports(settings.ports.clone());
        out.set_master(settings.master_choice());
        out.set_offset_ms(settings.offset_ms);
        let mut clock = ClockUi {
            out,
            file,
            applied: settings.clone(),
            settings,
            window_open: false,
            looked_at: None,
            file_error,
        };
        clock.look_for_ports();
        // For pictures of the window in a particular state.
        #[cfg(feature = "screenshot")]
        if std::env::var("DJANE_SHOT").is_ok_and(|show| show.contains("clock-window")) {
            clock.window_open = true;
        }
        clock
    }

    fn look_for_ports(&mut self) {
        self.looked_at = Some(Instant::now());
        self.out.refresh_ports();
    }

    /// Once a frame.
    pub fn poll(&mut self) {
        if self.looked_at.is_none_or(|at| at.elapsed() >= LOOK_FOR_PORTS_EVERY) {
            self.look_for_ports();
        }
        if self.settings != self.applied {
            self.out.set_ports(self.settings.ports.clone());
            self.out.set_master(self.settings.master_choice());
            self.out.set_offset_ms(self.settings.offset_ms);
            self.out.refresh_ports();
            self.applied = self.settings.clone();
            self.file_error = self.settings.save(&self.file).err().map(|e| format!("{e:#}"));
        }
    }

    /// The app is closing: stop the sampler if it was started.
    pub fn shut_down(&mut self) {
        self.out.shut_down();
    }

    /// Start the sampler on the master's next ONE.
    pub fn start(&self) {
        self.out.start_on_one();
    }

    pub fn stop(&self) {
        self.out.stop();
    }

    /// The clock's part of the mixer strip.
    pub fn strip(&mut self, ui: &mut egui::Ui) {
        let status = self.out.status();
        let sending = !self.out.open_ports().is_empty();
        ui.label("Clock");
        if !sending {
            let why = if self.settings.ports.is_empty() { "off" } else { "output not connected" };
            ui.weak(why);
        } else {
            let tempo = status.bpm.map_or("–".to_string(), |bpm| format!("{bpm:.1}"));
            let master = status.master.map_or("–", DeckId::letter);
            ui.label(RichText::new(format!("{tempo} BPM")).strong())
                .on_hover_text("The tempo being sent to the sampler");
            ui.label(format!("deck {master}")).on_hover_text(
                "The deck the clock follows. With no deck playing, the clock carries on at \
                 the last tempo.",
            );

            let armed = status.transport == Transport::Armed;
            let start = egui::Button::new(if armed { "Starting on ONE…" } else { "Start on ONE" })
                .selected(armed);
            if ui
                .add(start)
                .on_hover_text(
                    "Start the sampler on the followed deck's next ONE. If it is already \
                     running, it is stopped and started again on the ONE.",
                )
                .clicked()
            {
                self.start();
            }
            let running = status.transport == Transport::Running;
            if ui
                .add(egui::Button::new("Stop").selected(false))
                .on_hover_text(if running { "Stop the sampler" } else { "Send Stop to the sampler" })
                .clicked()
            {
                self.stop();
            }
            if running {
                ui.weak("running");
            }
        }
        if ui.add(egui::Button::new("Clock…").selected(self.window_open)).clicked() {
            self.window_open = !self.window_open;
        }
    }

    /// The clock's settings window, if it is open.
    pub fn window(&mut self, ctx: &egui::Context) {
        let mut open = self.window_open;
        egui::Window::new("MIDI clock")
            .open(&mut open)
            .default_width(380.0)
            .default_pos([790.0, 400.0])
            // Without this the window is taken to be taller than it is
            // and pushed up over the mixer strip.
            .default_height(220.0)
            .resizable(false)
            .show(ctx, |ui| self.window_contents(ui));
        self.window_open = open;
    }

    fn window_contents(&mut self, ui: &mut egui::Ui) {
        ui.label("Send the clock to");
        // The outputs there are, and chosen ones that are not there now.
        let mut names: Vec<String> = self.out.available_ports().to_vec();
        for wanted in &self.settings.ports {
            if !names.contains(wanted) {
                names.push(wanted.clone());
            }
        }
        if names.is_empty() {
            ui.weak("No MIDI output found. One is offered here when it is plugged in.");
        }
        for name in names {
            let present = self.out.available_ports().contains(&name);
            let mut chosen = self.settings.ports.contains(&name);
            let label = if present { name.clone() } else { format!("{name} (not connected)") };
            crate::theme::outline_tick_boxes(ui);
            if ui.checkbox(&mut chosen, label).changed() {
                if chosen {
                    self.settings.ports.push(name);
                } else {
                    self.settings.ports.retain(|n| *n != name);
                }
            }
        }
        if let Some(message) = &self.out.error {
            ui.colored_label(ui.visuals().warn_fg_color, message);
        }
        if let Some(message) = &self.file_error {
            ui.colored_label(ui.visuals().warn_fg_color, message);
        }
        ui.separator();

        ui.horizontal(|ui| {
            ui.label("Follow");
            let mut choice = self.settings.master_choice();
            let before = choice;
            ui.selectable_value(&mut choice, MasterChoice::Auto, "Auto")
                .on_hover_text("The playing deck that the crossfader favours");
            ui.selectable_value(&mut choice, MasterChoice::Deck(DeckId::A), "Deck A");
            ui.selectable_value(&mut choice, MasterChoice::Deck(DeckId::B), "Deck B");
            if choice != before {
                self.settings.set_master_choice(choice);
            }
        });

        ui.horizontal(|ui| {
            ui.label("Offset");
            let drag = egui::DragValue::new(&mut self.settings.offset_ms)
                .range(-200.0..=200.0)
                .speed(0.25)
                .fixed_decimals(1)
                .suffix(" ms");
            ui.add(drag).on_hover_text(
                "Moves the sampler against the decks: positive makes it later, negative \
                 earlier. Set it by ear with a sampler pattern running over a deck.",
            );
        });
        ui.separator();
        ui.weak(
            "The clock follows the deck's beat grid, not its sound, and keeps going while \
             a deck is paused or scratched. \"Start on ONE\" puts the sampler's bar on the \
             deck's bar.",
        );
    }
}
