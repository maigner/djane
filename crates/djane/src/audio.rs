//! The app's hold on the audio side: the engine, its controller, and the
//! output stream the engine currently runs on.

use std::sync::{Arc, Mutex};

use djane_audio::cpal::{self, Host};
use djane_audio::{EngineStream, OutputInfo};
use djane_engine::{
    Command, CommandSender, Controller, Engine, KeyLockQuality, Routing, Shared,
};

/// Buffer size asked of the device, in frames.
const BUFFER_FRAMES: u32 = 256;

pub struct Audio {
    host: Host,
    engine: Arc<Mutex<Engine>>,
    ctl: Controller,
    stream: Option<EngineStream>,
    pub outputs: Vec<OutputInfo>,
    /// Name of the device in use, or the one last tried.
    pub device: Option<String>,
    pub routing: Routing,
    /// Why there is no sound, when there is none.
    pub error: Option<String>,
}

impl Audio {
    pub fn new(key_lock_quality: KeyLockQuality) -> Self {
        let (mut engine, ctl) = Engine::new(48_000);
        engine.set_key_lock_quality(key_lock_quality);
        let host = cpal::default_host();
        let mut audio = Audio {
            host,
            engine: Arc::new(Mutex::new(engine)),
            ctl,
            stream: None,
            outputs: Vec::new(),
            device: None,
            routing: Routing::MasterCue,
            error: None,
        };
        audio.refresh_outputs();
        audio
    }

    pub fn refresh_outputs(&mut self) {
        match djane_audio::list_outputs(&self.host) {
            Ok(outputs) => self.outputs = outputs,
            Err(e) => self.error = Some(format!("{e:#}")),
        }
    }

    /// Start (or move) the engine on the named device; `None` means the
    /// system's default output.
    pub fn start(&mut self, device_name: Option<&str>) {
        // Stop the old stream first, so two streams never share the engine.
        self.stream = None;
        self.error = None;

        let result = djane_audio::find_output(&self.host, device_name).and_then(|device| {
            self.device = Some(djane_audio::device_name(&device));
            let config = djane_audio::pick_config(&device, 1, None)?;
            djane_audio::start_engine(&device, &config, Some(BUFFER_FRAMES), self.engine.clone())
        });
        match result {
            Ok(stream) => self.stream = Some(stream),
            Err(e) => {
                if self.device.is_none() {
                    self.device = device_name.map(str::to_string);
                }
                self.error = Some(format!("{e:#}"));
            }
        }
    }

    pub fn stream(&self) -> Option<&EngineStream> {
        self.stream.as_ref()
    }

    pub fn shared(&self) -> &Arc<Shared> {
        self.ctl.shared()
    }

    /// The engine's second way in for commands, for the MIDI thread. There
    /// is one; this gives it out once.
    pub fn take_second_sender(&mut self) -> Option<CommandSender> {
        self.ctl.take_second_sender()
    }

    pub fn send(&mut self, command: Command) {
        // The queue only fills up if nothing has run the engine for a long
        // time; `pump` prevents that.
        self.ctl.send(command);
    }

    pub fn set_routing(&mut self, routing: Routing) {
        self.routing = routing;
        self.send(Command::SetRouting(routing));
    }

    /// Whether the device in use has outputs 3/4 for the cue bus.
    pub fn has_cue_outputs(&self) -> bool {
        self.stream.as_ref().is_some_and(|s| s.channels >= 4)
    }

    /// Housekeeping, once per UI frame.
    pub fn pump(&mut self) {
        self.ctl.free_retired_tracks();
        // Without a stream nobody runs the engine, so apply commands here to
        // keep loads and seeks working.
        if self.stream.is_none()
            && let Ok(mut engine) = self.engine.try_lock()
        {
            engine.idle();
        }
    }
}
