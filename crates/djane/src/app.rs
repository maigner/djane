//! The window: a bar for the audio device, two decks, the mixer strip, and
//! below them the library between the two playlists.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use djane_analysis::key::Key;
use djane_analysis::sidecar::{Sidecar, Source, Store};
use djane_engine::controls::{eq_gain, level_gain, speed_from_percent};
use djane_engine::{
    Band, BeatGrid, Command, Curve, DeckId, GridSegment, KeyLockQuality, Routing,
};
use djane_library::meta::file_stem;
use djane_library::settings::Paths;
use djane_midi::{DeckControl, Event as MidiEvent, PadMode, Target};
use eframe::egui::{self, Align, Color32, Layout, Rect, RichText, Sense, pos2, vec2};

use crate::analysis::{Analyser, Status};
use crate::audio::Audio;
use crate::clock::ClockUi;
use crate::dialogs::{Asked, Dialogs};
use crate::keys::{self, KeyMap};
use crate::browser::{AuditionView, Browser, DragItem, Reference, Request, TrackFacts, View};
use crate::loader::{self, LoadResult, Loaded, Purpose, Tickets};
use crate::midi::{Midi, bipolar};
use crate::settings_window::{Change, Facts, SettingsWindow};
use crate::trackpad::{self, DeckView, ScrollGesture, ScrollWatch};
use crate::waveform::{self, Peaks};

const DECK_COLOURS: [Color32; 2] =
    [Color32::from_rgb(79, 163, 255), Color32::from_rgb(255, 159, 67)];
/// The pitch control's ranges, in percent either way; the button next to
/// it steps through them.
const PITCH_RANGES: [f32; 3] = [8.0, 16.0, 50.0];
/// The output delay is not trusted beyond this, in seconds.
const MAX_OUTPUT_DELAY_S: f64 = 0.25;
const WAVEFORM_HEIGHT: f32 = 40.0;
const ZOOM_HEIGHT: f32 = 60.0;
/// How far the grid arrows move the beat grid, and with Shift held.
const GRID_STEP_S: f64 = 0.005;
const GRID_FINE_STEP_S: f64 = 0.001;
/// Taps further apart than this start a new tempo measurement.
const TAP_TIMEOUT: Duration = Duration::from_secs(2);
/// How much later than the mouse reports it the engine replays a scratch
/// movement. It has to cover the gap between two frames of the window with
/// some to spare; the sound follows the hand by this much.
const MOUSE_SCRATCH_DELAY_S: f64 = 0.04;
/// The meters' bottom end, in dB below full scale.
const METER_FLOOR_DB: f32 = -48.0;
/// How long the clip lamp stays lit after the master last clipped.
const CLIP_HOLD: Duration = Duration::from_millis(1500);
/// How long a deck says that it has turned a track away.
const REFUSAL_SHOWN: Duration = Duration::from_secs(3);
/// How long a deck's error stands in place of the track's name.
const ERROR_SHOWN: Duration = Duration::from_secs(8);

/// What the app was started with.
pub struct Options {
    /// Output device to use: any part of its name.
    pub device: Option<String>,
    /// Files to put on deck A and deck B.
    pub files: [Option<PathBuf>; 2],
    /// Where settings, playlists and the library index are kept.
    pub paths: Paths,
    /// Music folder for this run, instead of the one in the settings.
    pub music_folder: Option<PathBuf>,
}

/// The track being previewed on the headphones.
struct Audition {
    path: PathBuf,
    name: String,
    duration_s: f64,
    /// The engine's count of auditions before this one started; once the
    /// count has passed it, "not playing" means this one has ended.
    loads_before: u64,
}

/// Decoded tracks kept ready for each deck's next playlist entry, so that
/// loading it takes no time.
#[derive(Default)]
struct Preload {
    ready: [Option<(PathBuf, Loaded)>; 2],
    /// What is being decoded right now.
    pending: [Option<PathBuf>; 2],
    /// A file that could not be decoded; not tried again until the next
    /// entry changes.
    failed: [Option<PathBuf>; 2],
}

/// The track on a deck, as far as the UI needs to know it.
struct TrackInfo {
    path: PathBuf,
    duration_s: f64,
    /// The whole track at a glance, and in detail for the zoomed view.
    peaks: Peaks,
    detail: Peaks,
    /// Tempo, beat grid and key, if known.
    sidecar: Option<Sidecar>,
}

/// The mouse dragging a deck's zoomed waveform.
#[derive(Clone, Copy)]
struct MouseScratch {
    /// Where the pointer came down, and where the playhead was then.
    grabbed_x: f32,
    grabbed_position_s: f64,
    /// Where the hand wants the playhead now.
    target_s: f64,
}

/// A correction to a deck's beat grid or key, made with the grid tools.
#[derive(Clone, Copy)]
enum GridEdit {
    /// The beat nearest the playhead becomes the ONE.
    One,
    /// Move the grid by this many seconds.
    Shift(f64),
    HalfBeat,
    Double,
    Halve,
    /// One tap of the tempo button.
    Tap,
    BeatsPerBar(u32),
    Key(Key),
}

/// One deck's controls as shown in the window.
struct DeckUi {
    id: DeckId,
    title: String,
    track: Option<TrackInfo>,
    /// Name of a file that is being decoded for this deck.
    loading: Option<String>,
    error: Option<String>,
    /// When `error` came up: after a while it makes room for the title.
    error_at: Option<Instant>,
    /// When a track was last turned away because the deck was playing.
    refused_at: Option<Instant>,
    pitch_percent: f32,
    /// How far the pitch control reaches, in percent either way.
    pitch_range: f32,
    /// Whether the pitch control is being moved with the mouse right now.
    pitch_held: bool,
    /// Level fader position, 0..1.
    level: f32,
    /// EQ knob positions, 0..1 with 0.5 as flat.
    eq: [f32; 3],
    kill: [bool; 3],
    cue: bool,
    /// Recent taps of the tempo button: when, and where the playhead was.
    taps: Vec<(Instant, f64)>,
    /// The mouse's hold on the record, while the zoomed waveform is dragged.
    scratch: Option<MouseScratch>,

    /// Where the deck was drawn last frame, for files dropped onto it.
    rect: Rect,
    /// Where its zoomed waveform was drawn last frame, for scrolling on it,
    /// and on which layer of the window: a window lying over it is on
    /// another.
    zoom_rect: Rect,
    zoom_layer: Option<egui::LayerId>,
}

impl DeckUi {
    fn new(id: DeckId) -> Self {
        DeckUi {
            id,
            title: String::new(),
            track: None,
            loading: None,
            error: None,
            error_at: None,
            refused_at: None,
            pitch_percent: 0.0,
            pitch_range: PITCH_RANGES[0],
            pitch_held: false,
            level: 1.0,
            eq: [0.5; 3],
            kill: [false; 3],
            cue: false,
            taps: Vec::new(),
            scratch: None,
            rect: Rect::NOTHING,
            zoom_rect: Rect::NOTHING,
            zoom_layer: None,
        }
    }

    fn colour(&self) -> Color32 {
        DECK_COLOURS[self.id.index()]
    }
}

pub struct App {
    audio: Audio,
    decks: [DeckUi; 2],
    browser: Browser,
    analyser: Analyser,
    preload: Preload,
    /// Which decode for each deck is the one still wanted.
    tickets: Tickets,
    audition: Option<Audition>,
    audition_loading: Option<PathBuf>,
    /// Whether each deck was playing a frame ago, to notice a track ending.
    was_playing: [bool; 2],
    /// Two fingers on the trackpad: the strokes, and what they do to a deck.
    scroll: ScrollWatch,
    gesture: ScrollGesture,
    /// MIDI controllers.
    midi: Midi,
    /// The MIDI clock for a sampler.
    clock: ClockUi,
    crossfader: f32,
    curve: Curve,
    cue_mix: f32,
    headroom_db: f32,
    /// The output device the user chose by name, to be remembered. `None`:
    /// the system's default.
    chosen_device: Option<String>,
    /// The key-lock quality this run was started with.
    running_quality: String,
    settings_window: SettingsWindow,
    /// The MIDI window, and which of its pages is shown.
    midi_window_open: bool,
    midi_page: MidiPage,
    /// The keyboard shortcuts, the same as shown in the settings window,
    /// and what is wrong with their file, if anything.
    keys: KeyMap,
    keys_listing: Vec<(String, String)>,
    keys_problem: Option<String>,
    /// When the settings were last looked over for something to save.
    remembered_at: Instant,
    loads_tx: Sender<LoadResult>,
    loads_rx: Receiver<LoadResult>,
    /// The system's file dialog, while one is open.
    dialogs: Dialogs,
    /// Closing the window: asked for while a deck plays, and agreed to.
    quit_asked: bool,
    quit_agreed: bool,
    clipped_at: Option<Instant>,
    /// Highest engine load over the last second or so, for display.
    load: f32,
    load_sampled_at: Instant,
}

impl App {
    pub fn new(options: Options, ctx: &egui::Context) -> Self {
        crate::theme::apply(ctx);

        // Sidecars go next to the tracks; this folder is for tracks whose
        // own folder cannot be written to.
        let store = Store { fallback_dir: Some(options.paths.sidecar_fallback_dir()) };
        let wake = ctx.clone();
        let analyser = Analyser::new(store, move || wake.request_repaint());

        let midi_mapping_file = options.paths.midi_mapping_file();
        let keys_file = options.paths.keys_file();
        let (keys, keys_problem) = KeyMap::load(&keys_file);
        // So that there is a file to edit, with the instructions in it.
        keys.write_if_missing(&keys_file);
        let clock_settings_file = options.paths.clock_settings_file();
        let browser = Browser::new(options.paths, options.music_folder, ctx);
        let quality = match browser.settings().key_lock_quality.trim().to_lowercase().as_str() {
            "light" => KeyLockQuality::Light,
            _ => KeyLockQuality::High,
        };
        let settings = browser.settings().clone();
        let mut audio = Audio::new(quality, settings.buffer_frames);
        // A device named on the command line is for this run only.
        let device = options.device.clone().or_else(|| settings.output_device.clone());
        audio.start(device.as_deref());
        audio.set_routing(routing_from_name(&settings.routing));
        let curve = if settings.crossfader_curve.trim().eq_ignore_ascii_case("cut") {
            Curve::Cut
        } else {
            Curve::Blend
        };
        audio.send(Command::SetCurve(curve));
        audio.send(Command::SetCueMix(settings.cue_mix));
        audio.send(Command::SetHeadroom(10f32.powf(settings.headroom_db / 20.0)));

        let wake = ctx.clone();
        let midi = Midi::new(
            audio.take_second_sender(),
            audio.shared().clone(),
            midi_mapping_file,
            move || wake.request_repaint(),
        );

        let clock = ClockUi::new(audio.shared().clone(), clock_settings_file);

        let (loads_tx, loads_rx) = channel();
        let mut app = App {
            audio,
            decks: [DeckUi::new(DeckId::A), DeckUi::new(DeckId::B)],
            browser,
            analyser,
            preload: Preload::default(),
            tickets: Tickets::default(),
            audition: None,
            audition_loading: None,
            was_playing: [false; 2],
            scroll: ScrollWatch::default(),
            gesture: ScrollGesture::default(),
            midi,
            clock,
            crossfader: 0.5,
            curve,
            cue_mix: settings.cue_mix,
            headroom_db: settings.headroom_db,
            chosen_device: settings.output_device.clone(),
            running_quality: settings.key_lock_quality.clone(),
            settings_window: SettingsWindow { open: shown_for_a_picture("settings-window") },
            midi_window_open: shown_for_a_picture("midi-window") || shown_for_a_picture("clock-window"),
            midi_page: if shown_for_a_picture("clock-window") { MidiPage::Clock } else { MidiPage::Controller },
            keys_listing: keys.listing(),
            keys,
            keys_problem,
            remembered_at: Instant::now(),
            loads_tx,
            loads_rx,
            dialogs: Dialogs::default(),
            quit_asked: shown_for_a_picture("quit-question"),
            quit_agreed: false,
            clipped_at: None,
            load: 0.0,
            load_sampled_at: Instant::now(),
        };

        let key_lock = app.browser.settings().key_lock;
        for deck in DeckId::ALL {
            app.audio.send(Command::SetKeyLock { deck, on: key_lock });
        }

        // Files named on the command line are decoded before the window
        // opens, so the decks are ready in the first frame.
        for (deck, path) in DeckId::ALL.into_iter().zip(options.files) {
            if let Some(path) = path {
                let result = loader::load(&path, Some(app.analyser.store()));
                let ticket = app.tickets.issue(deck);
                app.finish_load(LoadResult { purpose: Purpose::Deck { deck, ticket }, path, result });
            }
        }
        app
    }

    fn decode(&mut self, purpose: Purpose, path: PathBuf, ctx: &egui::Context) {
        let ctx = ctx.clone();
        // Previews are only listened to; they need no analysis.
        let store = (purpose != Purpose::Audition).then(|| self.analyser.store().clone());
        loader::load_in_background(purpose, path, store, self.loads_tx.clone(), move || {
            ctx.request_repaint()
        });
    }

    /// Whether a track may be put on `deck` now: not while it plays.
    /// Loading stops a deck, and a slip of the hand (a double-click in the
    /// playlist, a key next to the one meant) must not stop the music. The
    /// deck says so for a moment when a track is turned away.
    fn deck_takes_a_track(&mut self, deck: DeckId) -> bool {
        let playing = self.audio.shared().deck(deck).is_playing();
        if playing {
            self.decks[deck.index()].refused_at = Some(Instant::now());
        }
        !playing
    }

    /// Put a file on a deck: at once if it is the preloaded one, otherwise
    /// after decoding it in the background. Not on a deck that is playing;
    /// returns whether the deck took it.
    fn load_to_deck(&mut self, deck: DeckId, path: PathBuf, ctx: &egui::Context) -> bool {
        if !self.deck_takes_a_track(deck) {
            return false;
        }
        let d = deck.index();
        if self.preload.ready[d].as_ref().is_some_and(|(ready, _)| *ready == path)
            && let Some((path, loaded)) = self.preload.ready[d].take()
        {
            // Whatever is still being decoded for this deck is not wanted
            // any more.
            self.tickets.cancel(deck);
            self.put_on_deck(deck, &path, Ok(loaded));
            return true;
        }
        self.decks[d].loading = Some(self.browser.name_of(&path));
        self.decks[d].error = None;
        let ticket = self.tickets.issue(deck);
        self.decode(Purpose::Deck { deck, ticket }, path, ctx);
        true
    }

    /// Put the next entry of a deck's playlist on the deck.
    fn load_next(&mut self, deck: DeckId, ctx: &egui::Context) {
        if self.deck_takes_a_track(deck)
            && let Some(path) = self.browser.advance(deck)
        {
            self.load_to_deck(deck, path, ctx);
        }
    }

    fn put_on_deck(&mut self, deck: DeckId, path: &Path, result: Result<Loaded, String>) {
        let ui_deck = &mut self.decks[deck.index()];
        ui_deck.loading = None;
        match result {
            Ok(Loaded { track, peaks, detail, name, sidecar }) => {
                if let Some(sidecar) = &sidecar {
                    self.analyser.note(path, sidecar);
                }
                ui_deck.title = name;
                ui_deck.track = Some(TrackInfo {
                    path: path.to_path_buf(),
                    duration_s: track.duration_s(),
                    peaks,
                    detail,
                    sidecar,
                });
                ui_deck.taps.clear();
                ui_deck.error = None;
                let grid = ui_deck.track.as_ref().and_then(|t| t.sidecar.as_ref()).and_then(engine_grid);
                self.audio.send(Command::Load { deck, track });
                self.audio.send(Command::SetGrid { deck, grid });
                // The track that was on the deck did not "play to its end"
                // by being replaced; see `auto_load`.
                self.was_playing[deck.index()] = false;
            }
            Err(message) => {
                ui_deck.error = Some(format!("{}: {message}", file_stem(path)));
                ui_deck.error_at = Some(Instant::now());
            }
        }
    }

    fn finish_load(&mut self, load: LoadResult) {
        match load.purpose {
            Purpose::Deck { deck, ticket } => {
                // Asked for before something else was put on the deck, and
                // only now decoded: it has been overtaken. A deck that has
                // been started in the meantime is left alone, too.
                if !self.tickets.is_current(deck, ticket) {
                    return;
                }
                if self.audio.shared().deck(deck).is_playing() {
                    self.decks[deck.index()].loading = None;
                    self.decks[deck.index()].refused_at = Some(Instant::now());
                    return;
                }
                self.put_on_deck(deck, &load.path, load.result);
            }
            Purpose::Preload(deck) => {
                let d = deck.index();
                if self.preload.pending[d].as_ref() != Some(&load.path) {
                    return; // no longer wanted
                }
                self.preload.pending[d] = None;
                match load.result {
                    Ok(loaded) => self.preload.ready[d] = Some((load.path, loaded)),
                    Err(_) => self.preload.failed[d] = Some(load.path),
                }
            }
            Purpose::Audition => {
                if self.audition_loading.as_ref() != Some(&load.path) {
                    return; // another preview was asked for meanwhile
                }
                self.audition_loading = None;
                // A file that cannot be decoded simply does not play.
                if let Ok(Loaded { track, name, .. }) = load.result {
                    self.audition = Some(Audition {
                        path: load.path,
                        name,
                        duration_s: track.duration_s(),
                        loads_before: self.audio.shared().audition().loads(),
                    });
                    self.audio.send(Command::Audition { track, start_s: 0.0 });
                }
            }
        }
    }

    /// Keep each deck's next playlist entry decoded and ready.
    fn maintain_preloads(&mut self, ctx: &egui::Context) {
        for deck in DeckId::ALL {
            let d = deck.index();
            let want = self.browser.playlists[d].list.next().map(Path::to_path_buf);
            if self.preload.ready[d].as_ref().map(|(path, _)| path) != want.as_ref() {
                self.preload.ready[d] = None;
            }
            if self.preload.failed[d] != want {
                self.preload.failed[d] = None;
            }
            let Some(want) = want else {
                continue;
            };
            let idle = self.preload.ready[d].is_none()
                && self.preload.pending[d].as_ref() != Some(&want)
                && self.preload.failed[d].as_ref() != Some(&want);
            if idle {
                self.preload.pending[d] = Some(want.clone());
                self.decode(Purpose::Preload(deck), want, ctx);
            }
        }
    }

    /// When a deck's track has played to its end and its playlist is set to
    /// auto-load, put the next entry on the deck.
    fn auto_load(&mut self, ctx: &egui::Context) {
        for deck in DeckId::ALL {
            let d = deck.index();
            let state = self.audio.shared().deck(deck);
            let (playing, position_s) = (state.is_playing(), state.position_s());
            let was_playing = std::mem::replace(&mut self.was_playing[d], playing);
            let duration = self.decks[d].track.as_ref().map_or(0.0, |t| t.duration_s);
            let ended = was_playing && !playing && duration > 0.0 && position_s >= duration - 0.25;
            if ended
                && self.browser.playlists[d].auto_load
                && let Some(path) = self.browser.advance(deck)
            {
                self.load_to_deck(deck, path, ctx);
            }
        }
    }

    fn handle(&mut self, request: Request, ctx: &egui::Context) {
        match request {
            Request::Load { deck, path, entry } => {
                // An entry of the deck's own playlist becomes the current
                // one, if the deck takes it.
                if self.load_to_deck(deck, path, ctx)
                    && let Some(entry) = entry
                {
                    self.browser.playlists[deck.index()].list.set_current(Some(entry));
                }
            }
            Request::LoadNext(deck) => self.load_next(deck, ctx),
            Request::Ask(what) => self.dialogs.ask(what),
            Request::Audition(path) => {
                // Asked for again: stop it, also while it is still being
                // decoded.
                let on_its_way = self.audition_loading.as_ref() == Some(&path);
                if on_its_way || self.audition.as_ref().is_some_and(|a| a.path == path) {
                    self.stop_audition();
                } else {
                    self.audition_loading = Some(path.clone());
                    self.decode(Purpose::Audition, path, ctx);
                }
            }
            Request::StopAudition => self.stop_audition(),
            Request::SeekAudition(seconds) => self.audio.send(Command::SeekAudition { seconds }),
            Request::AnalyseAll => {
                for path in self.browser.library_paths() {
                    self.analyser.want(&path);
                }
            }
        }
    }

    /// The mouse on a deck's zoomed waveform: press and drag to move the
    /// record by hand.
    fn mouse_scratch(
        &mut self,
        ui: &egui::Ui,
        index: usize,
        zoomed: &waveform::Zoomed,
        position_s: f64,
        duration_s: f64,
    ) {
        let id = self.decks[index].id;
        let response = &zoomed.response;
        // The clock the reports are stamped with: the window's own.
        let now = ui.input(|i| i.time);

        if self.decks[index].scratch.is_none() && pressed(response) {
            let grabbed_x = response.interact_pointer_pos().map_or(response.rect.center().x, |p| p.x);
            self.decks[index].scratch =
                Some(MouseScratch { grabbed_x, grabbed_position_s: position_s, target_s: position_s });
            self.audio.send(Command::ScratchStart {
                deck: id,
                at_s: now,
                delay_s: MOUSE_SCRATCH_DELAY_S,
            });
        }
        if let Some(mut scratch) = self.decks[index].scratch {
            if response.is_pointer_button_down_on() {
                if let Some(pointer) = response.interact_pointer_pos() {
                    scratch.target_s = waveform::dragged_position(
                        scratch.grabbed_position_s,
                        scratch.grabbed_x,
                        pointer.x,
                        zoomed.seconds_per_point,
                        duration_s,
                    );
                }
                self.decks[index].scratch = Some(scratch);
                // Reported every frame, also while the hand holds still, so
                // that the engine always knows where the hand is.
                self.audio.send(Command::ScratchMove {
                    deck: id,
                    at_s: now,
                    position_s: scratch.target_s,
                });
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                ui.ctx().request_repaint();
            } else {
                self.decks[index].scratch = None;
                self.audio.send(Command::ScratchEnd { deck: id });
            }
        } else if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        }

    }

    /// Where a deck's playhead is by ear: the engine reports where it has
    /// computed up to, and what is heard lags by the output delay.
    fn heard_position_s(&self, deck: DeckId) -> f64 {
        let state = self.audio.shared().deck(deck);
        let lag = if state.is_playing() { self.output_delay_s() * state.speed() } else { 0.0 };
        (state.position_s() - lag).max(0.0)
    }

    /// Two fingers on the trackpad over a deck's zoomed waveform: sideways
    /// nudges the deck, up and down scratches it.
    fn trackpad(&mut self, ctx: &egui::Context) {
        let (frame, now) = ctx.input(|i| (self.scroll.take(&i.events, i.time), i.time));
        // The waveform under the pointer, if it is the waveform that is
        // there and not a window (settings, MIDI, a menu) lying over it:
        // two fingers scrolling in such a window must not take hold of the
        // record underneath.
        let pointer = ctx.pointer_hover_pos();
        let on_top = pointer.and_then(|at| ctx.layer_id_at(at));
        let hovered = trackpad::deck_under(pointer, [self.decks[0].zoom_rect, self.decks[1].zoom_rect])
            .filter(|&deck| on_top.is_some() && on_top == self.decks[deck].zoom_layer);
        let views = DeckId::ALL.map(|deck| {
            let ui_deck = &self.decks[deck.index()];
            // A deck the mouse is scratching is left to the mouse.
            let track = ui_deck.track.as_ref().filter(|_| ui_deck.scratch.is_none())?;
            Some(DeckView {
                position_s: self.heard_position_s(deck),
                duration_s: track.duration_s,
            })
        });
        let actions = self.gesture.step(frame, now, hovered, views);
        for action in &actions {
            let command = match *action {
                trackpad::Action::Nudge { deck, seconds } => {
                    Command::Nudge { deck: DeckId::ALL[deck], seconds }
                }
                trackpad::Action::ScratchStart { deck } => Command::ScratchStart {
                    deck: DeckId::ALL[deck],
                    at_s: now,
                    delay_s: MOUSE_SCRATCH_DELAY_S,
                },
                trackpad::Action::ScratchMove { deck, position_s } => {
                    Command::ScratchMove { deck: DeckId::ALL[deck], at_s: now, position_s }
                }
                trackpad::Action::ScratchEnd { deck } => {
                    Command::ScratchEnd { deck: DeckId::ALL[deck] }
                }
            };
            self.audio.send(command);
        }
        // While a record is held by the fingers, frames have to keep
        // coming: to show it, and to notice when it is let go.
        if !actions.is_empty() || self.gesture.scratching().is_some() {
            ctx.request_repaint();
        }
    }

    /// Carry out a grid or key correction on a deck's track and save it.
    /// What a MIDI controller asked for since the last frame.
    fn midi(&mut self, ctx: &egui::Context) {
        // The pad's width is set in beats; a beat's length is the track's.
        let beats = self.midi.pad_width_beats();
        let pad_width_s = DeckId::ALL.map(|deck| {
            let tempo = self.decks[deck.index()]
                .track
                .as_ref()
                .and_then(|t| t.sidecar.as_ref())
                .and_then(|s| s.tempo.as_ref());
            beats * 60.0 / tempo.map_or(120.0, |t| t.bpm).max(30.0)
        });
        for event in self.midi.poll(pad_width_s) {
            match event {
                MidiEvent::Crossfader(position) => self.crossfader = position,
                MidiEvent::Control { target, value } => self.midi_control(target, value),
                MidiEvent::Press { target } => self.press(target, ctx),
                MidiEvent::Learned(_) => {}
            }
        }
    }

    /// A knob or slider on the controller was moved to `value`, 0..1.
    fn midi_control(&mut self, target: Target, value: f32) {
        match target {
            Target::CueMix => {
                self.cue_mix = value;
                self.audio.send(Command::SetCueMix(value));
            }
            Target::Headroom => {
                self.headroom_db = -12.0 * (1.0 - value);
                self.audio.send(Command::SetHeadroom(10f32.powf(self.headroom_db / 20.0)));
            }
            Target::Deck(id, control) => {
                let deck = &mut self.decks[id.index()];
                let band = match control {
                    DeckControl::EqLow => Some(Band::Low),
                    DeckControl::EqMid => Some(Band::Mid),
                    DeckControl::EqHigh => Some(Band::High),
                    _ => None,
                };
                if let Some(band) = band {
                    // The knob's middle is flat, exactly.
                    let b = band as usize;
                    deck.eq[b] = 0.5 + 0.5 * bipolar(value);
                    let gain = if deck.kill[b] { 0.0 } else { eq_gain(deck.eq[b]) };
                    self.audio.send(Command::SetEq { deck: id, band, gain });
                } else if control == DeckControl::Level {
                    deck.level = value;
                    self.audio.send(Command::SetLevel { deck: id, gain: level_gain(value) });
                } else if control == DeckControl::Pitch {
                    // The knob covers the range the pitch control is set to.
                    deck.pitch_percent = bipolar(value) * deck.pitch_range;
                    let speed = speed_from_percent(deck.pitch_percent);
                    self.audio.send(Command::SetSpeed { deck: id, speed });
                }
            }
            _ => {}
        }
    }

    /// The keyboard: shortcuts, and typing to search.
    fn keyboard(&mut self, ctx: &egui::Context) {
        // With the cursor in a text field, keys that type (a shortcut of
        // one's own on a plain key, say Space for play) are for the field.
        let typing = ctx.text_edit_focused();
        for target in ctx.input_mut(|i| self.keys.take_pressed(i, typing)) {
            self.press(target, ctx);
        }
        // ⌘Q asks the window to close, which asks first while a deck plays
        // (see `closing`). The system's own Quit would end the app there
        // and then; it is switched off where the window is made.
        #[cfg(target_os = "macos")]
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::MAC_CMD, egui::Key::Q)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        #[cfg(target_os = "macos")]
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::MAC_CMD, egui::Key::M)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
        // With the cursor in no field, what is typed is a search.
        if ctx.memory(|m| m.focused().is_none()) {
            let typed = ctx.input_mut(keys::take_typed);
            if !typed.is_empty() {
                self.browser.type_ahead(&typed);
            }
        }
    }

    /// A button was pressed: on a controller, or as a keyboard shortcut.
    fn press(&mut self, target: Target, ctx: &egui::Context) {
        let to = |position: f32| Some(position);
        let fader = match target {
            Target::CrossfaderA => to(0.0),
            Target::CrossfaderCentre => to(0.5),
            Target::CrossfaderB => to(1.0),
            _ => None,
        };
        if let Some(position) = fader {
            self.crossfader = position;
            self.audio.send(Command::SetCrossfader(position));
            return;
        }
        let (id, control) = match target {
            Target::PadFade => return self.midi.pad_mode = PadMode::Fade,
            Target::PadScratchA => return self.midi.pad_mode = PadMode::Scratch(DeckId::A),
            Target::PadScratchB => return self.midi.pad_mode = PadMode::Scratch(DeckId::B),
            Target::PadNext => return self.midi.pad_mode = self.midi.pad_mode.next(),
            Target::ClockStart => return self.clock.start(),
            Target::ClockStop => return self.clock.stop(),
            Target::Deck(id, control) => (id, control),
            _ => return,
        };
        let index = id.index();
        let state = self.audio.shared().deck(id);
        let (playing, held, key_lock) = (state.is_playing(), state.sync_hold(), state.key_lock());
        let can_sync = self.can_sync();
        let kill = match control {
            DeckControl::KillLow => Some(Band::Low),
            DeckControl::KillMid => Some(Band::Mid),
            DeckControl::KillHigh => Some(Band::High),
            _ => None,
        };
        match control {
            DeckControl::Play if self.decks[index].track.is_some() => {
                self.audio.send(Command::SetPlaying { deck: id, playing: !playing });
            }
            DeckControl::Cue => {
                let deck = &mut self.decks[index];
                deck.cue = !deck.cue;
                let on = deck.cue;
                self.audio.send(Command::SetCue { deck: id, on });
            }
            DeckControl::Sync if can_sync => self.audio.send(Command::Sync { deck: id }),
            DeckControl::Hold if can_sync || held => {
                self.audio.send(Command::SetSyncHold { deck: id, on: !held });
            }
            DeckControl::KeyLock => {
                self.audio.send(Command::SetKeyLock { deck: id, on: !key_lock });
            }
            DeckControl::LoadNext => self.load_next(id, ctx),
            DeckControl::One => {
                // Where the ears are, as for the ONE button on the screen.
                let position_s = self.heard_position_s(id);
                self.apply_edit(index, GridEdit::One, position_s, playing);
            }
            _ => {
                if let Some(band) = kill {
                    let deck = &mut self.decks[index];
                    let b = band as usize;
                    deck.kill[b] = !deck.kill[b];
                    let gain = if deck.kill[b] { 0.0 } else { eq_gain(deck.eq[b]) };
                    self.audio.send(Command::SetEq { deck: id, band, gain });
                }
            }
        }
    }

    /// Whether both decks have a tempo and a beat grid, so that one can be
    /// matched to the other.
    fn can_sync(&self) -> bool {
        self.decks.iter().all(|d| {
            d.track.as_ref().and_then(|t| t.sidecar.as_ref()).is_some_and(|s| s.tempo.is_some() && s.grid.is_some())
        })
    }

    fn apply_edit(&mut self, index: usize, edit: GridEdit, position_s: f64, playing: bool) {
        let deck = &mut self.decks[index];
        let Some(track) = &mut deck.track else {
            return;
        };
        // A track without a sidecar (nothing could be written when it was
        // loaded) gets one now, to hold the correction.
        if track.sidecar.is_none() {
            track.sidecar = Source::of(&track.path, track.duration_s).ok().map(Sidecar::new);
        }
        let Some(sidecar) = &mut track.sidecar else {
            return;
        };
        let changed = match edit {
            GridEdit::One => sidecar.set_one(position_s),
            GridEdit::Shift(seconds) => sidecar.shift_grid(seconds),
            GridEdit::HalfBeat => sidecar.shift_grid_half_a_beat(),
            GridEdit::Double => sidecar.double_tempo(),
            GridEdit::Halve => sidecar.halve_tempo(),
            GridEdit::BeatsPerBar(beats) => sidecar.set_beats_per_bar(beats),
            GridEdit::Key(key) => {
                sidecar.set_key(key);
                true
            }
            GridEdit::Tap => {
                match tapped_tempo(&mut deck.taps, Instant::now(), position_s, playing) {
                    Some((bpm, one_s)) => sidecar.set_steady_tempo(bpm, one_s),
                    None => false,
                }
            }
        };
        if !changed {
            return;
        }
        match self.analyser.store().write(&track.path, sidecar) {
            Ok(_) => self.analyser.note(&track.path, sidecar),
            Err(e) => {
                deck.error = Some(format!("The correction could not be saved: {e:#}"));
                deck.error_at = Some(Instant::now());
            }
        }
        // Sync goes by the grid as it is now.
        let grid = engine_grid(sidecar);
        self.audio.send(Command::SetGrid { deck: deck.id, grid });
        self.browser.mark_facts_changed();
    }

    /// How far the engine's positions run ahead of what is heard, in seconds.
    fn output_delay_s(&self) -> f64 {
        self.audio
            .stream()
            .map_or(0.0, |s| s.stats.output_delay_s(s.sample_rate))
            .clamp(0.0, MAX_OUTPUT_DELAY_S)
    }

    /// The deck's tempo and key as they sound now, for marking tracks that
    /// would go with it: the deck that is playing; if both are, the one the
    /// crossfader favours.
    fn reference(&self) -> Option<Reference> {
        let shared = self.audio.shared();
        let playing = DeckId::ALL.map(|d| shared.deck(d).is_playing());
        let deck = match playing {
            [true, false] => DeckId::A,
            [false, true] => DeckId::B,
            [true, true] => {
                if self.crossfader <= 0.5 {
                    DeckId::A
                } else {
                    DeckId::B
                }
            }
            [false, false] => return None,
        };
        let state = shared.deck(deck);
        let ui_deck = &self.decks[deck.index()];
        let sidecar = ui_deck.track.as_ref()?.sidecar.as_ref()?;
        let speed = state.speed();
        let bpm = sidecar.tempo.as_ref()?.map.bpm_at(state.position_s()) * speed;
        let shift = if state.key_lock() { 0 } else { semitones_of(speed) };
        let key = sidecar.key.as_ref().and_then(|k| k.key()).map(|k| k.transposed(shift));
        Some(Reference { bpm, key, range_percent: PITCH_RANGES[0] as f64 })
    }

    /// The window is asked to close (its red button, or ⌘Q): not while a
    /// deck plays, without asking first. Ending the music is one key away
    /// from starting a deck.
    fn closing(&mut self, ctx: &egui::Context) {
        if !ctx.input(|i| i.viewport().close_requested()) || self.quit_agreed {
            return;
        }
        let shared = self.audio.shared();
        if DeckId::ALL.iter().any(|&deck| shared.deck(deck).is_playing()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.quit_asked = true;
        }
    }

    /// The question put before closing while a deck plays.
    fn quit_question(&mut self, ctx: &egui::Context) {
        if !self.quit_asked {
            return;
        }
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::new("quit-question")).show(ctx, |ui| {
            ui.set_width(300.0);
            ui.label(RichText::new("A deck is playing.").strong());
            ui.label("Quitting stops the music.");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Keep playing").clicked() {
                    answer = Some(false);
                }
                if ui.button("Quit").clicked() {
                    answer = Some(true);
                }
            });
        });
        // A click beside it, or Escape, is "keep playing".
        if modal.should_close() {
            answer.get_or_insert(false);
        }
        match answer {
            Some(true) => {
                self.quit_agreed = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Some(false) => self.quit_asked = false,
            None => {}
        }
    }

    fn stop_audition(&mut self) {
        self.audio.send(Command::StopAudition);
        self.audition = None;
        // One that is still being decoded is not to start when it is ready.
        self.audition_loading = None;
    }

    /// Forget the preview once it has played to its end.
    fn retire_finished_audition(&mut self) {
        let state = self.audio.shared().audition();
        if self.audition.as_ref().is_some_and(|a| state.loads() > a.loads_before && !state.is_playing())
        {
            self.audition = None;
        }
    }

    /// Files dropped on the window go to the deck under the pointer, else to
    /// the first empty deck, else to deck A.
    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let (paths, pointer) = ctx.input(|i| {
            let paths: Vec<PathBuf> =
                i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect();
            (paths, i.pointer.latest_pos())
        });
        for path in paths {
            let under_pointer =
                pointer.and_then(|p| self.decks.iter().find(|d| d.rect.contains(p)).map(|d| d.id));
            let first_empty =
                self.decks.iter().find(|d| d.track.is_none() && d.loading.is_none()).map(|d| d.id);
            let deck = under_pointer.or(first_empty).unwrap_or(DeckId::A);
            self.load_to_deck(deck, path, ctx);
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Output");
            let current = self.audio.device.clone().unwrap_or_else(|| "(none)".into());
            let follows = self.audio.follows_default();
            let shown = if follows { format!("System default: {current}") } else { current.clone() };
            // `Some(None)`: the system's default was chosen.
            let mut chosen: Option<Option<String>> = None;
            egui::ComboBox::from_id_salt("output-device").selected_text(shown).width(220.0).show_ui(
                ui,
                |ui| {
                    if ui
                        .selectable_label(follows, "System default")
                        .on_hover_text(
                            "Whatever the system's sound output is, also when that changes. \
                             For playing out, choose the interface by name instead: then the \
                             app waits for it if it is unplugged.",
                        )
                        .clicked()
                    {
                        chosen = Some(None);
                    }
                    for output in &self.audio.outputs {
                        let is_current = !follows && output.name == current;
                        // A device in use cannot be asked how many outputs
                        // it has; of the one in use here it is known.
                        let playing = self.audio.stream().filter(|_| is_current).map(|s| s.channels);
                        let label = match output.channels.or(playing) {
                            Some(channels) => format!("{} ({channels} outputs)", output.name),
                            None => format!("{} (in use)", output.name),
                        };
                        if ui.selectable_label(is_current, label).clicked() {
                            chosen = Some(Some(output.name.clone()));
                        }
                    }
                },
            );
            if let Some(device) = chosen {
                self.audio.start(device.as_deref());
                self.chosen_device = device;
            }
            if ui.button("Rescan").on_hover_text("Look for audio devices again").clicked() {
                self.audio.refresh_outputs();
            }

            ui.separator();
            if ui.add(egui::Button::new("Settings…").selected(self.settings_window.open)).clicked() {
                self.settings_window.open = !self.settings_window.open;
            }
            if ui
                .add(egui::Button::new("MIDI…").selected(self.midi_window_open))
                .on_hover_text("The controller and its mapping, and the clock for a sampler")
                .clicked()
            {
                self.midi_window_open = !self.midi_window_open;
            }
            self.midi.lamp(ui);
            if let Some(state) = self.clock.state_text() {
                ui.weak(state);
            }
            ui.separator();
            self.status(ui);
        });
    }

    /// Keep what is worth keeping for the next start: the output device,
    /// the routing and where the mixer's set-once controls are.
    fn remember(&mut self, ctx: &egui::Context) {
        // Not while a slider is being dragged, and not many times a second.
        if ctx.input(|i| i.pointer.any_down()) || self.remembered_at.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.remember_now();
    }

    fn remember_now(&mut self) {
        self.remembered_at = Instant::now();
        let device = self.chosen_device.clone();
        let routing = routing_name(self.audio.routing);
        let curve = if self.curve == Curve::Cut { "cut" } else { "blend" };
        let (headroom_db, cue_mix) = (self.headroom_db, self.cue_mix);
        self.browser.update_settings(|settings| {
            settings.output_device = device;
            settings.routing = routing.into();
            settings.crossfader_curve = curve.into();
            settings.headroom_db = headroom_db;
            settings.cue_mix = cue_mix;
        });
    }

    /// The settings window, and what was asked for in it.
    fn settings(&mut self, ctx: &egui::Context) {
        let folder = self.browser.music_folder();
        let facts = Facts {
            settings: self.browser.settings(),
            music_folder: folder.as_deref(),
            paths: self.browser.paths(),
            routing: self.audio.routing,
            cue_outputs: self.audio.stream().map(|_| self.audio.has_cue_outputs()),
            buffer_frames: self.audio.buffer_frames(),
            sample_rate: self.audio.stream().map(|s| s.sample_rate),
            running_quality: &self.running_quality,
            keys: &self.keys_listing,
            keys_error: self.keys_problem.as_deref(),
        };
        for change in self.settings_window.show(ctx, &facts) {
            match change {
                Change::ChooseMusicFolder => self.dialogs.ask(Asked::MusicFolder),
                Change::KeyLock(on) => {
                    self.browser.update_settings(|s| s.key_lock = on);
                }
                Change::KeyLockQuality(quality) => {
                    self.browser.update_settings(|s| s.key_lock_quality = quality.into());
                }
                Change::Routing(routing) => self.audio.set_routing(routing),
                Change::BufferFrames(frames) => {
                    self.audio.set_buffer_frames(frames);
                    self.browser.update_settings(|s| s.buffer_frames = frames);
                }
                Change::ShowFolder(folder) => show_folder(&folder),
            }
        }
    }

    fn status(&mut self, ui: &mut egui::Ui) {
        let warning = ui.visuals().warn_fg_color;
        let error = ui.visuals().error_fg_color;
        if let Some(message) = &self.audio.error {
            let waiting = self.audio.is_waiting() && !self.audio.follows_default();
            match (&self.audio.device, waiting) {
                (Some(device), true) => ui
                    .colored_label(error, format!("No sound: waiting for \"{device}\""))
                    .on_hover_text(format!(
                        "{message}. The decks carry on from where they are as soon as it is \
                         back. To play on another device, choose it under Output."
                    )),
                _ => ui
                    .add(egui::Label::new(RichText::new(format!("No sound: {message}")).color(error)).truncate())
                    .on_hover_text(message),
            };
            return;
        }
        let Some(stream) = self.audio.stream() else {
            ui.colored_label(error, "No sound: no output device");
            return;
        };

        if self.load_sampled_at.elapsed() > Duration::from_secs(1) {
            self.load = stream.stats.take_peak_load();
            self.load_sampled_at = Instant::now();
        }
        let buffer = stream.stats.max_callback_frames();
        ui.label(format!(
            "{} Hz · {} frames ({:.1} ms) · delay {:.0} ms · load {:.0} %",
            stream.sample_rate,
            buffer,
            buffer as f32 * 1000.0 / stream.sample_rate as f32,
            stream.stats.output_delay_s(stream.sample_rate) * 1000.0,
            self.load * 100.0
        ));
        let problems = stream.stats.errors() + stream.stats.skipped();
        if problems > 0 {
            ui.colored_label(warning, format!("{problems} dropouts"));
        }
        if self.audio.routing != Routing::Stereo && !self.audio.has_cue_outputs() {
            ui.colored_label(warning, "this device has no outputs 3/4");
        }
        let waiting = self.analyser.pending();
        if waiting > 0 {
            let paused = self.analyser.is_paused();
            if !paused {
                ui.spinner();
            }
            let tracks = if waiting == 1 { "track" } else { "tracks" };
            ui.label(format!("{} {waiting} {tracks}", if paused { "analysis paused:" } else { "analysing" }));
            let button = egui::Button::new(if paused { "Go on" } else { "Pause" }).small();
            if ui
                .add(button)
                .on_hover_text(
                    "Analysis runs behind everything else, but it does take processing power. \
                     Pause it during a set if the sound is at risk; the track being analysed \
                     is finished first.",
                )
                .clicked()
            {
                self.analyser.set_paused(!paused);
            }
        }
    }

    fn deck(&mut self, ui: &mut egui::Ui, index: usize) {
        let id = self.decks[index].id;
        let colour = self.decks[index].colour();
        let position_s = self.heard_position_s(id);
        let state = self.audio.shared().deck(id);
        let (playing, peak, speed, held, key_lock) = (
            state.is_playing(),
            state.peak(),
            state.speed(),
            state.sync_hold(),
            state.key_lock(),
        );
        let mut edit: Option<GridEdit> = None;

        // The pitch control shows the engine's speed, which sync may have
        // set, unless the user is moving the control at this moment.
        {
            let deck = &mut self.decks[index];
            if !deck.pitch_held {
                deck.pitch_percent = ((speed - 1.0) * 100.0) as f32;
            }
            while deck.pitch_percent.abs() > deck.pitch_range + 0.005
                && deck.pitch_range < PITCH_RANGES[PITCH_RANGES.len() - 1]
            {
                deck.pitch_range = next_pitch_range(deck.pitch_range);
            }
        }
        let can_sync = self.can_sync();

        let frame = crate::theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            // What is switched on lights up in this deck's colour.
            crate::theme::light_up_in(ui, colour);

            // Title line.
            ui.horizontal(|ui| {
                ui.label(RichText::new(id.letter()).size(26.0).strong().color(colour));
                let deck = &self.decks[index];
                let duration = deck.track.as_ref().map_or(0.0, |t| t.duration_s);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.monospace(format!("{} / {}", clock(position_s), clock(duration)));
                    if let Some(text) = tempo_and_key(deck, position_s, speed, key_lock) {
                        ui.label(RichText::new(text).strong());
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        if deck.refused_at.is_some_and(|at| at.elapsed() < REFUSAL_SHOWN) {
                            ui.colored_label(
                                ui.visuals().warn_fg_color,
                                "Playing: stop the deck to load another track",
                            );
                        } else if let Some(name) = &deck.loading {
                            ui.spinner();
                            ui.label(format!("Loading {name}…"));
                        } else if let Some(message) = deck.error.as_ref().filter(|_| {
                            // In full for a while, or for as long as there
                            // is no track to name instead.
                            deck.track.is_none() || deck.error_at.is_none_or(|at| at.elapsed() < ERROR_SHOWN)
                        }) {
                            ui.colored_label(ui.visuals().error_fg_color, message);
                        } else if deck.track.is_some() {
                            // An error that has had its time stays as a
                            // mark; what it said is under the pointer.
                            if let Some(message) = &deck.error {
                                ui.colored_label(ui.visuals().error_fg_color, "!").on_hover_text(message);
                            }
                            ui.add(egui::Label::new(RichText::new(&deck.title).strong()).truncate());
                        } else {
                            ui.weak("Empty. Press Load, or drop a file here.");
                        }
                    });
                });
            });

            // Overview waveform; click or drag to move the playhead.
            let deck = &self.decks[index];
            let duration = deck.track.as_ref().map_or(0.0, |t| t.duration_s);
            let progress = if duration > 0.0 { (position_s / duration) as f32 } else { 0.0 };
            let peaks = deck.track.as_ref().map(|t| &t.peaks);
            if let Some(target) = waveform::overview(ui, peaks, progress, WAVEFORM_HEIGHT, colour) {
                let seconds = target as f64 * duration;
                self.audio.send(Command::Seek { deck: id, seconds });
            }

            // The stretch around the playhead, with the beat grid.
            let track = self.decks[index].track.as_ref();
            let grid = track
                .and_then(|t| t.sidecar.as_ref())
                .and_then(|s| Some((&s.tempo.as_ref()?.map, s.grid.as_ref()?)));
            let detail = track.map(|t| &t.detail);
            // While the mouse has the record, the view shows where the hand
            // is, at once; the sound follows a moment later.
            let by_scroll = self.gesture.scratching().filter(|(deck, _)| *deck == index);
            let shown_s = match (self.decks[index].scratch, by_scroll) {
                (Some(mouse), _) => mouse.target_s,
                (None, Some((_, target_s))) => target_s,
                (None, None) => position_s,
            };
            let zoomed = waveform::zoomed(ui, detail, duration, shown_s, ZOOM_HEIGHT, colour, grid);
            self.decks[index].zoom_rect = zoomed.response.rect;
            self.decks[index].zoom_layer = Some(zoomed.response.layer_id);
            if self.decks[index].track.is_some() {
                self.mouse_scratch(ui, index, &zoomed, position_s, duration);
            }

            // Transport and sync.
            ui.horizontal(|ui| {
                let has_track = self.decks[index].track.is_some();
                let play = egui::Button::new(if playing { "⏸ Pause" } else { "▶ Play" })
                    .min_size(vec2(84.0, 28.0));
                // The buttons do what the same buttons on a controller and
                // the keyboard's shortcuts do, by the same code.
                let ctx = ui.ctx().clone();
                let press = |app: &mut App, control| app.press(Target::Deck(id, control), &ctx);
                if ui.add_enabled(has_track, play).clicked() {
                    press(self, DeckControl::Play);
                }

                let cue =
                    egui::Button::new("🎧 CUE").selected(self.decks[index].cue).min_size(vec2(70.0, 28.0));
                if ui.add(cue).on_hover_text("Send this deck to the headphones").clicked() {
                    press(self, DeckControl::Cue);
                }

                let load = egui::Button::new("Load…").min_size(vec2(60.0, 28.0));
                if ui
                    .add_enabled(!playing, load)
                    .on_disabled_hover_text("Stop the deck to load another track")
                    .clicked()
                {
                    self.dialogs.ask(Asked::TrackFor(id));
                }

                let other = if index == 0 { "B" } else { "A" };
                let sync = egui::Button::new("SYNC").min_size(vec2(52.0, 28.0));
                if ui
                    .add_enabled(can_sync, sync)
                    .on_hover_text(format!(
                        "Match this deck to deck {other}, once: the same tempo, and beats and \
                         bars falling together"
                    ))
                    .clicked()
                {
                    press(self, DeckControl::Sync);
                }
                let hold = egui::Button::new("Hold").selected(held).min_size(vec2(44.0, 28.0));
                if ui
                    .add_enabled(can_sync || held, hold)
                    .on_hover_text(format!(
                        "Keep this deck matched to deck {other}: its tempo follows, and it \
                         starts in step when Play is pressed. Moving the pitch control ends it."
                    ))
                    .clicked()
                {
                    press(self, DeckControl::Hold);
                }
                let key = egui::Button::new("KEY").selected(key_lock).min_size(vec2(44.0, 28.0));
                if ui
                    .add(key)
                    .on_hover_text(
                        "Key-lock: with it on, the pitch control changes the tempo and leaves \
                         the pitch of the music alone. With it off they move together, as on \
                         a turntable.",
                    )
                    .clicked()
                {
                    press(self, DeckControl::KeyLock);
                }
            });

            // Pitch: a row of its own, so the control is long enough to set
            // a tempo finely.
            ui.horizontal(|ui| {
                ui.label("Pitch");
                let deck = &mut self.decks[index];
                ui.spacing_mut().slider_width = (ui.available_width() - 150.0).max(60.0);
                let response = ui.add(pitch_slider(&mut deck.pitch_percent, deck.pitch_range));
                deck.pitch_held = response.dragged() || response.has_focus();
                let mut changed = reset_on_double_click(response, &mut deck.pitch_percent, 0.0);
                if ui.small_button("0").on_hover_text("Back to original speed").clicked() {
                    deck.pitch_percent = 0.0;
                    changed = true;
                }
                if ui
                    .small_button(format!("±{:.0}", deck.pitch_range))
                    .on_hover_text("How far the pitch control reaches, in percent; click for the next range")
                    .clicked()
                {
                    deck.pitch_range = next_pitch_range(deck.pitch_range);
                    if deck.pitch_percent.abs() > deck.pitch_range {
                        deck.pitch_percent = deck.pitch_percent.clamp(-deck.pitch_range, deck.pitch_range);
                        changed = true;
                    }
                }
                if changed {
                    let speed = speed_from_percent(deck.pitch_percent);
                    self.audio.send(Command::SetSpeed { deck: id, speed });
                }
            });

            // EQ: three equal columns, one per band.
            ui.columns(3, |columns| {
                for ((band, name), ui) in
                    Band::ALL.into_iter().zip(["Low", "Mid", "High"]).zip(columns.iter_mut())
                {
                    ui.horizontal(|ui| {
                        let deck = &mut self.decks[index];
                        let b = band as usize;
                        ui.label(name);
                        // Leave room for the Kill button after the slider.
                        ui.spacing_mut().slider_width = (ui.available_width() - 56.0).max(30.0);
                        let slider =
                            egui::Slider::new(&mut deck.eq[b], 0.0..=1.0).show_value(false);
                        let response = ui.add(slider).on_hover_text(format!(
                            "{name}: left end kills the band, centre is flat, right end is \
                             +6 dB. Double-click for flat."
                        ));
                        let mut changed = reset_on_double_click(response, &mut deck.eq[b], 0.5);
                        let kill = egui::Button::new("Kill").selected(deck.kill[b]).small();
                        if ui.add(kill).clicked() {
                            deck.kill[b] = !deck.kill[b];
                            changed = true;
                        }
                        if changed {
                            let gain = if deck.kill[b] { 0.0 } else { eq_gain(deck.eq[b]) };
                            self.audio.send(Command::SetEq { deck: id, band, gain });
                        }
                    });
                }
            });

            // Level and meter.
            ui.horizontal(|ui| {
                let deck = &mut self.decks[index];
                ui.label("Level");
                ui.spacing_mut().slider_width = (ui.available_width() * 0.5).max(80.0);
                // Filled up to the handle, in the deck's colour.
                let slider =
                    egui::Slider::new(&mut deck.level, 0.0..=1.0).show_value(false).trailing_fill(true);
                if reset_on_double_click(ui.add(slider), &mut deck.level, 1.0) {
                    let gain = level_gain(deck.level);
                    self.audio.send(Command::SetLevel { deck: id, gain });
                }
                meter(ui, peak, vec2(ui.available_width().max(40.0), 12.0));
            });

            // Beat grid and key corrections.
            ui.horizontal(|ui| {
                let deck = &self.decks[index];
                let sidecar = deck.track.as_ref().and_then(|t| t.sidecar.as_ref());
                let has_track = deck.track.is_some();
                let has_grid = sidecar.is_some_and(|s| s.tempo.is_some() && s.grid.is_some());
                let step = if ui.input(|i| i.modifiers.shift) { GRID_FINE_STEP_S } else { GRID_STEP_S };

                ui.label("Grid");
                let tools = [
                    ("ONE", "Make the beat nearest the playhead the first of its bar", GridEdit::One),
                    ("◀", "Move the grid 5 ms earlier (1 ms with Shift held)", GridEdit::Shift(-step)),
                    ("▶", "Move the grid 5 ms later (1 ms with Shift held)", GridEdit::Shift(step)),
                    ("½", "Move the grid by half a beat, if it sits on the off-beats", GridEdit::HalfBeat),
                    ("×2", "Twice the tempo: a beat added between each two", GridEdit::Double),
                    ("÷2", "Half the tempo: every second beat dropped", GridEdit::Halve),
                ];
                for (label, hint, action) in tools {
                    let button = egui::Button::new(label).small();
                    let response = ui.add_enabled(has_grid, button).on_hover_text(hint);
                    // ONE is timed to the music: it acts the moment the
                    // mouse button goes down, not when it comes back up.
                    let fired = match action {
                        GridEdit::One => pressed(&response),
                        _ => response.clicked(),
                    };
                    if fired {
                        edit = Some(action);
                    }
                }
                let tap = egui::Button::new("Tap").small();
                let response = ui.add_enabled(has_track, tap).on_hover_text(
                    "Tap along with the beat, four times or more, to set a steady tempo by \
                     hand. The last tap becomes the ONE.",
                );
                if pressed(&response) {
                    edit = Some(GridEdit::Tap);
                }

                let mut per_bar = sidecar.and_then(|s| s.grid.as_ref()).map_or(4, |g| g.beats_per_bar);
                let before = per_bar;
                let field = egui::DragValue::new(&mut per_bar).range(1..=12).suffix(" / bar");
                ui.add_enabled(has_grid, field).on_hover_text("Beats per bar");
                if per_bar != before {
                    edit = Some(GridEdit::BeatsPerBar(per_bar));
                }

                ui.separator();
                ui.label("Key");
                let current = sidecar.and_then(|s| s.key.as_ref()).and_then(|k| k.key());
                let label = |key: Key| format!("{}  {}", key.camelot(), key.name());
                let shown = current.map_or_else(|| "–".to_string(), label);
                ui.add_enabled_ui(has_track, |ui| {
                    egui::ComboBox::from_id_salt(("key", index)).selected_text(shown).width(110.0).show_ui(
                        ui,
                        |ui| {
                            for key in Key::all() {
                                if ui.selectable_label(current == Some(key), label(key)).clicked() {
                                    edit = Some(GridEdit::Key(key));
                                }
                            }
                        },
                    );
                });
            });
        });
        self.decks[index].rect = frame.response.rect;
        if let Some(edit) = edit {
            self.apply_edit(index, edit, position_s, playing);
        }

        // A library track or playlist entry dragged onto the deck is loaded.
        if let Some(item) = frame.response.dnd_release_payload::<DragItem>()
            && let Some(path) = self.browser.path_of(&item)
            && self.load_to_deck(id, path, ui.ctx())
        {
            self.browser.mark_loaded(id, &item);
        }
    }

    fn mixer(&mut self, ui: &mut egui::Ui) {
        crate::theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            // The crossfader in the middle of the strip, under the gap
            // between the decks; its curve to the left, headroom to the right.
            let row = ui.available_rect_before_wrap();
            let height = ui.spacing().interact_size.y + 4.0;
            let row = Rect::from_min_size(row.min, vec2(row.width(), height));
            let fader_width = (row.width() * 0.46).clamp(200.0, 640.0);
            // The slider itself is centred; its letters sit beside it.
            let fader = Rect::from_center_size(row.center(), vec2(fader_width, height));
            let left = Rect::from_min_max(row.min, pos2(fader.left() - 30.0, row.bottom()));
            let right = Rect::from_min_max(pos2(row.right() - 236.0, row.top()), row.max);
            let part = |rect: Rect, layout: Layout| egui::UiBuilder::new().max_rect(rect).layout(layout);

            ui.scope_builder(part(left, Layout::left_to_right(Align::Center)), |ui| {
                let mut curve = self.curve;
                ui.selectable_value(&mut curve, Curve::Blend, "Blend")
                    .on_hover_text("Smooth crossfade");
                ui.selectable_value(&mut curve, Curve::Cut, "Cut")
                    .on_hover_text("Both decks at full level except at the ends, for cutting");
                if curve != self.curve {
                    self.curve = curve;
                    self.audio.send(Command::SetCurve(curve));
                }
            });
            ui.scope(|ui| {
                ui.spacing_mut().slider_width = fader_width;
                let slider = egui::Slider::new(&mut self.crossfader, 0.0..=1.0).show_value(false);
                let response = ui.put(fader, slider).on_hover_text("Crossfader. Double-click for centre.");
                if reset_on_double_click(response, &mut self.crossfader, 0.5) {
                    self.audio.send(Command::SetCrossfader(self.crossfader));
                }
                let font = egui::TextStyle::Body.resolve(ui.style());
                for (letter, at, anchor, colour) in [
                    ("A", fader.left_center() - vec2(10.0, 0.0), egui::Align2::RIGHT_CENTER, DECK_COLOURS[0]),
                    ("B", fader.right_center() + vec2(10.0, 0.0), egui::Align2::LEFT_CENTER, DECK_COLOURS[1]),
                ] {
                    ui.painter().text(at, anchor, letter, font.clone(), colour);
                }
            });
            ui.scope_builder(part(right, Layout::left_to_right(Align::Center)), |ui| {
                ui.label("Headroom");
                ui.spacing_mut().slider_width = 90.0;
                let slider =
                    egui::Slider::new(&mut self.headroom_db, -12.0..=0.0).fixed_decimals(1).suffix(" dB");
                let response = ui.add(slider).on_hover_text(
                    "Turns the master down to leave room for two decks at once. \
                     Lower it if CLIP lights up.",
                );
                if reset_on_double_click(response, &mut self.headroom_db, 0.0) {
                    let gain = 10f32.powf(self.headroom_db / 20.0);
                    self.audio.send(Command::SetHeadroom(gain));
                }
            });
            ui.advance_cursor_after_rect(row);

            ui.horizontal(|ui| {
                ui.label("Headphones");
                ui.label("cue");
                ui.spacing_mut().slider_width = 140.0;
                let slider = egui::Slider::new(&mut self.cue_mix, 0.0..=1.0).show_value(false);
                let response = ui.add(slider).on_hover_text(
                    "What the headphones carry: the cued decks at the left end, \
                     the master mix at the right end.",
                );
                if reset_on_double_click(response, &mut self.cue_mix, 0.0) {
                    self.audio.send(Command::SetCueMix(self.cue_mix));
                }
                ui.label("master");
                meter(ui, self.audio.shared().cue_peak(), vec2(90.0, 12.0));

                ui.separator();
                ui.label("Master");
                let [left, right] = self.audio.shared().master_peak();
                let lit = self.clipped_at.is_some_and(|t| t.elapsed() < CLIP_HOLD);
                let lamp = if lit { ui.visuals().error_fg_color } else { ui.visuals().weak_text_color() };
                let width = (ui.available_width() - 60.0).max(60.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    meter(ui, left, vec2(width, 7.0));
                    meter(ui, right, vec2(width, 7.0));
                });
                ui.label(RichText::new("CLIP").strong().color(lamp));
            });

        });
    }

    /// The MIDI window: the controller on one page, the clock on the other.
    fn midi_window(&mut self, ctx: &egui::Context) {
        let mut open = self.midi_window_open;
        egui::Window::new("MIDI")
            .open(&mut open)
            .default_width(440.0)
            .default_pos([370.0, 150.0])
            .default_height(460.0)
            .resizable(false)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.midi_page, MidiPage::Controller, "Controller");
                    ui.selectable_value(&mut self.midi_page, MidiPage::Clock, "Clock");
                });
                ui.separator();
                match self.midi_page {
                    MidiPage::Controller => self.midi.contents(ui),
                    MidiPage::Clock => self.clock.contents(ui),
                }
            });
        self.midi_window_open = open;
        // The mapping list waits for a control only while it is in view.
        if !open || self.midi_page != MidiPage::Controller {
            self.midi.stop_learning();
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(load) = self.loads_rx.try_recv() {
            self.finish_load(load);
        }
        if let Some((asked, chosen)) = self.dialogs.poll(ctx) {
            match asked {
                Asked::TrackFor(deck) => {
                    self.load_to_deck(deck, chosen, ctx);
                }
                _ => self.browser.answer(asked, chosen, ctx),
            }
        }
        self.closing(ctx);
        #[cfg(feature = "screenshot")]
        crate::shot::step(ctx);
        self.keyboard(ctx);
        self.trackpad(ctx);
        self.midi(ctx);
        self.clock.poll();
        self.handle_dropped_files(ctx);
        self.browser.poll();
        if self.analyser.poll() {
            self.browser.mark_facts_changed();
        }
        // Tempo and key of library tracks that were analysed before.
        if self.browser.take_library_changed() {
            self.analyser.learn_existing(self.browser.library_paths());
        }
        // Every playlist entry gets its tempo and key measured, once.
        for playlist in &self.browser.playlists {
            for path in playlist.list.entries() {
                self.analyser.want(path);
            }
        }
        self.remember(ctx);
        self.auto_load(ctx);
        self.maintain_preloads(ctx);
        self.retire_finished_audition();
        self.audio.pump();
        if self.audio.shared().take_clipped() {
            self.clipped_at = Some(Instant::now());
        }

        // Keep playheads and meters moving. Asked for here and not where
        // the window is drawn: all of the above (a lost audio device, the
        // next track of a playlist, the settings) has to go on while the
        // window is hidden or minimised, when nothing is drawn.
        let shared = self.audio.shared();
        let moving = DeckId::ALL.iter().any(|&d| shared.deck(d).is_playing())
            || shared.audition().is_playing()
            || self.browser.is_scanning();
        let interval = if moving { 16 } else { 100 };
        ctx.request_repaint_after(Duration::from_millis(interval));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::Panel::top("top-bar").show(ui, |ui| {
            ui.add_space(4.0);
            self.top_bar(ui);
            ui.add_space(4.0);
        });
        egui::CentralPanel::default().show(ui, |ui| {
            ui.columns(2, |columns| {
                self.deck(&mut columns[0], 0);
                self.deck(&mut columns[1], 1);
            });
            ui.add_space(6.0);
            self.mixer(ui);
            ui.add_space(6.0);

            let analyser = &self.analyser;
            let facts = |path: &Path| match analyser.status(path) {
                Status::Pending => TrackFacts::Analysing,
                Status::Done(summary) => {
                    TrackFacts::Known { bpm: summary.bpm, key: summary.key.clone() }
                }
                Status::Unknown | Status::Failed => TrackFacts::Unknown,
            };
            let view = View {
                audition: self.audition.as_ref().map(|a| AuditionView {
                    path: &a.path,
                    name: &a.name,
                    duration_s: a.duration_s,
                    position_s: self.audio.shared().audition().position_s(),
                }),
                audition_loading: self.audition_loading.as_deref(),
                cue_available: self.audio.routing == Routing::MasterCue
                    && self.audio.has_cue_outputs(),
                deck_playing: DeckId::ALL.map(|d| self.audio.shared().deck(d).is_playing()),
                deck_colours: DECK_COLOURS,
                facts: &facts,
                reference: self.reference(),
            };
            let requests = self.browser.ui(ui, &view);
            for request in requests {
                self.handle(request, ui.ctx());
            }
        });

        self.midi_window(ui.ctx());
        self.settings(ui.ctx());
        self.quit_question(ui.ctx());
    }
}

impl Drop for App {
    fn drop(&mut self) {
        // Whatever was changed in the last second is kept too, and a
        // sampler that was started is stopped.
        self.remember_now();
        self.midi.save_now();
        self.clock.shut_down();
        // Then leave at once. On macOS the window system now and then
        // raises an error while the window is being taken down after this
        // point, which ends the app as a crash (seen three times, with both
        // renderers). Nothing of ours is left to do, so do not go there.
        if !std::thread::panicking() {
            std::process::exit(0);
        }
    }
}

/// The pages of the MIDI window.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MidiPage {
    Controller,
    Clock,
}

/// Whether a window is to be open from the start, for a picture of it
/// (`DJANE_SHOT=<name>,…` in a build made for pictures).
fn shown_for_a_picture(name: &str) -> bool {
    cfg!(feature = "screenshot") && std::env::var("DJANE_SHOT").is_ok_and(|show| show.contains(name))
}

/// The name a routing goes by in the settings file.
fn routing_name(routing: Routing) -> &'static str {
    match routing {
        Routing::MasterCue => "master+cue",
        Routing::TwoChannels => "decks",
        Routing::Stereo => "stereo",
    }
}

fn routing_from_name(name: &str) -> Routing {
    match name.trim().to_lowercase().as_str() {
        "decks" => Routing::TwoChannels,
        "stereo" => Routing::Stereo,
        _ => Routing::MasterCue,
    }
}

/// Show a folder in the system's file manager.
fn show_folder(folder: &Path) {
    let _ = std::fs::create_dir_all(folder);
    let program = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let _ = std::process::Command::new(program).arg(folder).spawn();
}

/// Tempo and key of a deck's track for its title line, as they sound at the
/// current speed: "126.00 ▶ 128.52 BPM   8A".
fn tempo_and_key(deck: &DeckUi, position_s: f64, speed: f64, key_lock: bool) -> Option<String> {
    let sidecar = deck.track.as_ref()?.sidecar.as_ref()?;
    let mut parts = Vec::new();
    if let Some(tempo) = &sidecar.tempo {
        let bpm = tempo.map.bpm_at(position_s);
        if (speed - 1.0).abs() > 1e-4 {
            parts.push(format!("{bpm:.2} ▶ {:.2} BPM", bpm * speed));
        } else {
            parts.push(format!("{bpm:.2} BPM"));
        }
    }
    if let Some(key) = sidecar.key.as_ref().and_then(|k| k.key()) {
        // With key-lock the key stays where it is, whatever the speed.
        let semitones = if key_lock { 0 } else { semitones_of(speed) };
        if semitones != 0 {
            parts.push(format!("{} ▶ {}", key.camelot(), key.transposed(semitones).camelot()));
        } else {
            parts.push(key.camelot());
        }
    }
    (!parts.is_empty()).then(|| parts.join("   "))
}

/// How many semitones a track sounds higher (or lower, if negative) at
/// this speed. Without key-lock, speed moves the pitch: about 6 % per
/// semitone.
fn semitones_of(speed: f64) -> i32 {
    if speed > 0.0 { (12.0 * speed.log2()).round() as i32 } else { 0 }
}

/// The next wider pitch range, and after the widest the narrowest again.
fn next_pitch_range(range: f32) -> f32 {
    let at = PITCH_RANGES.iter().position(|&r| r >= range).unwrap_or(0);
    PITCH_RANGES[(at + 1) % PITCH_RANGES.len()]
}

/// Whether the mouse button went down on this control in this frame. For
/// controls that are timed to the music; `clicked()` only reports once the
/// button has come back up, which can be a tenth of a second later.
fn pressed(response: &egui::Response) -> bool {
    response.is_pointer_button_down_on() && response.ctx.input(|i| i.pointer.primary_pressed())
}

/// A sidecar's beat grid in the form the engine uses for sync.
fn engine_grid(sidecar: &Sidecar) -> Option<Arc<BeatGrid>> {
    let (tempo, bars) = (sidecar.tempo.as_ref()?, sidecar.grid.as_ref()?);
    let segments = tempo
        .map
        .segments
        .iter()
        .map(|s| GridSegment { start_s: s.start_s, period_s: 60.0 / s.bpm, beats: s.beats })
        .collect();
    let one = tempo.map.beat_number(bars.one_s)?;
    BeatGrid::new(segments, bars.beats_per_bar, one).map(Arc::new)
}

/// Record a tap of the tempo button and, from four taps on, work out the
/// tempo. Returns the tempo in BPM and the position of the last tap.
///
/// While the deck plays, the taps are measured in track time, so the pitch
/// control does not come into it; with the deck stopped, by the clock.
fn tapped_tempo(
    taps: &mut Vec<(Instant, f64)>,
    now: Instant,
    position_s: f64,
    playing: bool,
) -> Option<(f64, f64)> {
    if taps.last().is_some_and(|(at, _)| now.duration_since(*at) > TAP_TIMEOUT) {
        taps.clear();
    }
    taps.push((now, position_s));
    if taps.len() < 4 {
        return None;
    }
    let (first, last) = (taps[0], taps[taps.len() - 1]);
    let beats = (taps.len() - 1) as f64;
    let span_s =
        if playing { last.1 - first.1 } else { last.0.duration_since(first.0).as_secs_f64() };
    (span_s > 0.0).then(|| (60.0 * beats / span_s, last.1))
}

/// Put a control back to `default` when it is double-clicked. Returns whether
/// the control's value changed this frame, by dragging or by the reset.
/// The pitch control: `percent` within ±`range`.
///
/// It shows two decimals, and rounds what the user sets to them. A value
/// it is merely given to show is left as it is ("clamping" on edits only):
/// that is the speed the engine has set for sync, such as −2.34375 %, and
/// were the control to round it, it would report that as a change by the
/// user. Which would be sent to the engine as a new speed, slightly off
/// the matched one, and end a sync hold in the frame it began.
fn pitch_slider(percent: &mut f32, range: f32) -> egui::Slider<'_> {
    egui::Slider::new(percent, -range..=range)
        .fixed_decimals(2)
        .clamping(egui::SliderClamping::Edits)
        .suffix(" %")
}

fn reset_on_double_click(response: egui::Response, value: &mut f32, default: f32) -> bool {
    if response.double_clicked() {
        *value = default;
        return true;
    }
    response.changed()
}

/// A horizontal level meter. `peak` is linear, 1.0 being full scale.
fn meter(ui: &mut egui::Ui, peak: f32, size: egui::Vec2) {
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 2.0, ui.visuals().extreme_bg_color);

    let db = 20.0 * peak.max(1e-6).log10();
    let fraction = ((db - METER_FLOOR_DB) / -METER_FLOOR_DB).clamp(0.0, 1.0);
    if fraction <= 0.0 {
        return;
    }
    let colour = if db >= 0.0 {
        Color32::from_rgb(235, 70, 60)
    } else if db >= -6.0 {
        Color32::from_rgb(240, 200, 70)
    } else {
        Color32::from_rgb(80, 200, 120)
    };
    let filled =
        Rect::from_min_max(rect.min, pos2(rect.left() + rect.width() * fraction, rect.bottom()));
    painter.rect_filled(filled, 2.0, colour);
}

/// Seconds as `m:ss.t`.
pub(crate) fn clock(seconds: f64) -> String {
    let tenths = (seconds.max(0.0) * 10.0) as u64;
    format!("{}:{:02}.{}", tenths / 600, tenths / 10 % 60, tenths % 10)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{clock, engine_grid, next_pitch_range, pressed, semitones_of, tapped_tempo};

    #[test]
    fn the_engine_gets_the_same_grid_the_sidecar_holds() {
        use djane_analysis::grid::{BarGrid, TempoMap, TempoSegment};
        use djane_analysis::sidecar::{Sidecar, Source, TempoInfo};

        let map = TempoMap {
            segments: vec![
                TempoSegment { start_s: 0.3, bpm: 120.0, beats: 40 },
                TempoSegment { start_s: 20.3, bpm: 0.0001, beats: 0 }, // an empty stretch
                TempoSegment { start_s: 20.4, bpm: 132.0, beats: 500 },
            ],
        };
        let mut sidecar = Sidecar::new(Source { size: 1, mtime_s: 1, duration_s: 240.0 });
        sidecar.grid = Some(BarGrid { beats_per_bar: 3, one_s: 1.3, edited_by_user: false });
        sidecar.tempo = Some(TempoInfo { bpm: 132.0, map: map.clone() });

        let grid = engine_grid(&sidecar).unwrap();
        assert_eq!(grid.beats_per_bar, 3);
        assert_eq!(grid.one_beat, 2);
        for time in [-1.0, 0.3, 7.77, 20.2, 20.4, 100.0] {
            let (ours, theirs) = (map.beat_position(time).unwrap(), grid.beat_position(time));
            assert!((ours - theirs).abs() < 1e-9, "at {time}: {ours} vs {theirs}");
        }
        assert_eq!(grid.bar_position(1.3), 0.0);

        // No grid in the sidecar, none for the engine.
        let bare = Sidecar::new(Source { size: 1, mtime_s: 1, duration_s: 10.0 });
        assert!(engine_grid(&bare).is_none());
    }

    #[test]
    fn synced_decks_sound_in_step() {
        // The whole chain: analyse two drum tracks at different tempi, hand
        // their grids to the engine, sync one deck to the other, and check
        // in the audio that comes out that the drum hits fall together.
        use std::sync::Arc;

        use djane_analysis::analyse::fill_in;
        use djane_analysis::lattice::onsets;
        use djane_analysis::onset::onset_envelope;
        use djane_analysis::sidecar::{Sidecar, Source};
        use djane_analysis::testsignal::drum_pattern;
        use djane_engine::{Command, DeckId, Engine, Routing, Track};

        const RATE: u32 = 44_100;
        let analysed = |bpm: f64, first_one_s: f64| {
            let samples = drum_pattern(bpm, first_one_s, 40.0, RATE).samples();
            let mut sidecar = Sidecar::new(Source { size: 1, mtime_s: 1, duration_s: 40.0 });
            fill_in(&mut sidecar, &samples, RATE);
            let grid = engine_grid(&sidecar).expect("no grid found");
            (Arc::new(Track { sample_rate: RATE, samples }), grid)
        };
        let (track_a, grid_a) = analysed(125.0, 2.0 * 60.0 / 125.0);
        let (track_b, grid_b) = analysed(128.0, 0.3);

        // Each deck on its own output pair, so they can be told apart.
        let (mut engine, mut ctl) = Engine::new(RATE);
        ctl.send(Command::SetRouting(Routing::TwoChannels));
        ctl.send(Command::SetCurve(djane_engine::Curve::Cut));
        for (deck, track, grid) in [(DeckId::A, track_a, &grid_a), (DeckId::B, track_b, &grid_b)] {
            ctl.send(Command::Load { deck, track });
            ctl.send(Command::SetGrid { deck, grid: Some(grid.clone()) });
        }
        let mut out: Vec<f32> = Vec::new();
        let mut render = |engine: &mut Engine, seconds: f64| {
            let mut block = vec![0.0f32; (seconds * RATE as f64) as usize * 4];
            for chunk in block.chunks_mut(256 * 4) {
                engine.process(chunk, 4);
            }
            out.extend_from_slice(&block);
        };
        ctl.send(Command::SetPlaying { deck: DeckId::A, playing: true });
        render(&mut engine, 2.0);
        ctl.send(Command::SetPlaying { deck: DeckId::B, playing: true });
        render(&mut engine, 1.3);
        ctl.send(Command::Sync { deck: DeckId::B });
        render(&mut engine, 20.0);

        // By the grids, the bars are together.
        let shared = ctl.shared();
        let bar_a = grid_a.bar_position(shared.deck(DeckId::A).position_s());
        let bar_b = grid_b.bar_position(shared.deck(DeckId::B).position_s());
        let apart = (bar_a - bar_b).rem_euclid(4.0).min((bar_b - bar_a).rem_euclid(4.0));
        assert!(apart < 0.02, "bars apart by {apart} beats");

        // By the audio: the strong hits of deck A, from five seconds on,
        // each have a hit of deck B within a few milliseconds.
        // (All of deck B's hits are candidates, weak ones too: the same hit
        // need not come out equally strong on both decks.)
        let hits = |channel: usize, at_least: f64| -> Vec<f64> {
            let deck: Vec<f32> = out.chunks_exact(4).flat_map(|f| [f[channel], f[channel]]).collect();
            let env = onset_envelope(&deck, RATE);
            let curve = env.beat_curve();
            onsets(&curve, &env)
                .into_iter()
                .filter(|o| o.weight > at_least && o.time_s > 5.0)
                .map(|o| o.time_s)
                .collect()
        };
        let (a, b) = (hits(0, 2.0), hits(2, 0.0));
        assert!(a.len() > 20 && b.len() > 20, "{} and {} hits", a.len(), b.len());
        let mut gaps: Vec<f64> = a
            .iter()
            .map(|t| b.iter().map(|u| (u - t).abs()).fold(f64::INFINITY, f64::min))
            .collect();
        gaps.sort_by(f64::total_cmp);
        let median = gaps[gaps.len() / 2];
        let most = gaps[gaps.len() * 9 / 10];
        assert!(median < 0.004, "typical gap between the decks' hits: {:.1} ms", median * 1000.0);
        assert!(most < 0.010, "nine in ten hits within {:.1} ms", most * 1000.0);
    }

    #[test]
    fn a_drag_on_the_waveform_is_seen_from_press_to_release() {
        // What mouse scratching relies on: the press is noticed in the
        // frame it happens, the pointer is followed while the button is
        // down (also outside the waveform), and the release is noticed.
        use eframe::egui::{self, Event, PointerButton, RawInput, Sense, pos2, vec2};

        let ctx = egui::Context::default();
        let frame = |events: Vec<Event>| {
            let input = RawInput {
                screen_rect: Some(egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 300.0))),
                events,
                ..Default::default()
            };
            let mut seen = (false, false, None);
            let _ = ctx.run_ui(input, |ui| {
                let (_, response) = ui.allocate_exact_size(vec2(400.0, 60.0), Sense::click_and_drag());
                seen = (
                    pressed(&response),
                    response.is_pointer_button_down_on(),
                    response.interact_pointer_pos().map(|p| p.x),
                );
            });
            seen
        };
        let button = |down: bool, x: f32| Event::PointerButton {
            pos: pos2(x, 30.0),
            button: PointerButton::Primary,
            pressed: down,
            modifiers: Default::default(),
        };
        let moved = |x: f32, y: f32| Event::PointerMoved(pos2(x, y));

        frame(vec![]);
        frame(vec![moved(200.0, 30.0)]);
        assert_eq!(frame(vec![button(true, 200.0)]), (true, true, Some(200.0)));
        assert_eq!(frame(vec![moved(260.0, 30.0)]), (false, true, Some(260.0)));
        // Off the waveform, even off its row: still held.
        assert_eq!(frame(vec![moved(520.0, 200.0)]), (false, true, Some(520.0)));
        assert_eq!(frame(vec![]), (false, true, Some(520.0)), "held still");
        frame(vec![button(false, 520.0)]);
        assert_eq!(frame(vec![]), (false, false, None), "let go");
    }

    #[test]
    fn pitch_ranges_cycle_and_speed_gives_semitones() {
        assert_eq!(next_pitch_range(8.0), 16.0);
        assert_eq!(next_pitch_range(16.0), 50.0);
        assert_eq!(next_pitch_range(50.0), 8.0);
        assert_eq!(semitones_of(1.0), 0);
        assert_eq!(semitones_of(1.03), 1); // nearer one semitone than none
        assert_eq!(semitones_of(1.06), 1);
        assert_eq!(semitones_of(0.94), -1);
        assert_eq!(semitones_of(2.0), 12);
        assert_eq!(semitones_of(0.0), 0);
    }

    #[test]
    fn the_pitch_control_reports_what_the_user_does_and_nothing_else() {
        use eframe::egui::{self, Event, PointerButton, RawInput, pos2, vec2};

        let ctx = egui::Context::default();
        let frame = |percent: &mut f32, events: Vec<Event>| {
            let input = RawInput {
                screen_rect: Some(egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 200.0))),
                events,
                ..Default::default()
            };
            let mut seen = (egui::Rect::NOTHING, false);
            let _ = ctx.run_ui(input, |ui| {
                ui.spacing_mut().slider_width = 400.0;
                let response = ui.add(super::pitch_slider(percent, 8.0));
                seen = (response.rect, response.changed());
            });
            seen
        };

        // A speed the engine has set for sync: 125 against 128 BPM. The
        // control shows it and leaves it alone. (Rounded to the two
        // decimals shown and reported as changed, it went back to the
        // engine as a new speed and ended the sync hold.)
        let matched = ((125.0 / 128.0 - 1.0) * 100.0) as f32;
        let mut percent = matched;
        for _ in 0..4 {
            let (_, changed) = frame(&mut percent, vec![]);
            assert!(!changed);
            assert_eq!(percent, matched);
        }

        // Dragged by the user, it is a change, to two decimals.
        let (rect, _) = frame(&mut percent, vec![]);
        let from = rect.left_center() + vec2(150.0, 0.0);
        let button = |pressed: bool, pos| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        frame(&mut percent, vec![Event::PointerMoved(from)]);
        frame(&mut percent, vec![button(true, from)]);
        let mut changed = false;
        for step in 1..=4 {
            let at = from + vec2(13.0 * step as f32, 0.0);
            changed |= frame(&mut percent, vec![Event::PointerMoved(at)]).1;
        }
        frame(&mut percent, vec![button(false, from + vec2(52.0, 0.0))]);
        assert!(changed);
        assert_ne!(percent, matched);
        assert!(((percent * 100.0).round() / 100.0 - percent).abs() < 1e-5, "{percent}");
    }

    #[test]
    fn timed_buttons_act_when_the_mouse_button_goes_down() {
        use eframe::egui::{self, Event, PointerButton, RawInput, pos2, vec2};

        let ctx = egui::Context::default();
        // One frame with a single button: where the button is, whether it
        // counts as pressed, and whether it counts as clicked.
        let frame = |events: Vec<Event>| {
            let input = RawInput {
                screen_rect: Some(egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 200.0))),
                events,
                ..Default::default()
            };
            let mut seen = (pos2(0.0, 0.0), false, false);
            let _ = ctx.run_ui(input, |ui| {
                let response = ui.button("ONE");
                seen = (response.rect.center(), pressed(&response), response.clicked());
            });
            seen
        };
        let button = |pressed: bool, pos| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };

        let (at, ..) = frame(vec![]); // lays the button out
        let steps = [
            frame(vec![Event::PointerMoved(at)]),
            frame(vec![button(true, at)]), // the mouse button goes down
            frame(vec![]),                 // … is held …
            frame(vec![button(false, at)]), // … and comes back up
        ];
        let on_press: Vec<bool> = steps.iter().map(|s| s.1).collect();
        let on_click: Vec<bool> = steps.iter().map(|s| s.2).collect();
        assert_eq!(on_press, [false, true, false, false]);
        assert_eq!(on_click, [false, false, false, true]);
    }

    #[test]
    fn four_taps_give_a_tempo() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut taps = Vec::new();
        // Tapping every 500 ms while the track moves 0.52 s per tap (it is
        // pitched up 4 %): the track's own tempo is 60 / 0.52.
        assert_eq!(tapped_tempo(&mut taps, at(0), 10.00, true), None);
        assert_eq!(tapped_tempo(&mut taps, at(500), 10.52, true), None);
        assert_eq!(tapped_tempo(&mut taps, at(1000), 11.04, true), None);
        let (bpm, one) = tapped_tempo(&mut taps, at(1500), 11.56, true).unwrap();
        assert!((bpm - 60.0 / 0.52).abs() < 1e-6, "{bpm}");
        assert_eq!(one, 11.56);
        // A fifth tap refines it.
        let (bpm, _) = tapped_tempo(&mut taps, at(2000), 12.08, true).unwrap();
        assert!((bpm - 60.0 / 0.52).abs() < 1e-6);

        // After a pause, counting starts again.
        assert_eq!(tapped_tempo(&mut taps, at(9000), 20.0, true), None);
        assert_eq!(taps.len(), 1);
    }

    #[test]
    fn taps_on_a_stopped_deck_go_by_the_clock() {
        let start = Instant::now();
        let mut taps = Vec::new();
        let mut result = None;
        for n in 0..4 {
            result = tapped_tempo(&mut taps, start + Duration::from_millis(n * 600), 3.0, false);
        }
        let (bpm, one) = result.unwrap();
        assert!((bpm - 100.0).abs() < 1e-6, "{bpm}");
        assert_eq!(one, 3.0);
    }

    #[test]
    fn the_font_has_every_special_character_the_window_uses() {
        use eframe::egui::{Color32, Context, FontId, RawInput};

        // A character the font lacks is drawn as a stand-in box. Find out
        // what that box looks like from a character no font has, then make
        // sure none of ours comes out as it.
        let ctx = Context::default();
        let _ = ctx.run_ui(RawInput::default(), |_| {});
        let drawn = |c: char| {
            ctx.fonts_mut(|fonts| {
                let galley = fonts.layout_no_wrap(c.to_string(), FontId::proportional(14.0), Color32::WHITE);
                let glyph = &galley.rows[0].row.glyphs[0];
                (glyph.uv_rect.min, glyph.uv_rect.max)
            })
        };
        let stand_in = drawn('\u{E123}');
        assert_ne!(drawn('A'), stand_in, "the check itself is broken");

        let mut needed: String = "▶⏸🎧◀½×÷–…·⌘".into();
        for key in djane_analysis::key::Key::all() {
            needed.push_str(&key.name());
        }
        let missing: String =
            needed.chars().filter(|&c| c != ' ' && drawn(c) == stand_in).collect();
        assert!(missing.is_empty(), "the font has no glyph for: {missing}");
    }

    #[test]
    fn clock_format() {
        assert_eq!(clock(0.0), "0:00.0");
        assert_eq!(clock(59.96), "0:59.9");
        assert_eq!(clock(61.5), "1:01.5");
        assert_eq!(clock(600.0), "10:00.0");
        assert_eq!(clock(-3.0), "0:00.0");
    }
}
