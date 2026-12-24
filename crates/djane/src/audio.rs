//! The app's hold on the audio side: the engine, its controller, and the
//! output stream the engine currently runs on.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use djane_audio::cpal::{self, Host};
use djane_audio::{EngineStream, OutputInfo};
use djane_engine::{
    Command, CommandSender, Controller, Engine, KeyLockQuality, Routing, Shared,
};

/// A stream that has not asked for audio for this long is taken to be
/// dead, even if the system has not said so.
const STALLED_AFTER: Duration = Duration::from_millis(1500);
/// While there is no stream, the device is looked for this often.
const LOOK_AGAIN_EVERY: Duration = Duration::from_secs(1);

/// Notices a stream that has stopped asking for audio.
pub struct Watchdog {
    callbacks: u64,
    moved_at: Instant,
}

impl Watchdog {
    pub fn new(now: Instant) -> Watchdog {
        Watchdog { callbacks: 0, moved_at: now }
    }

    /// Start afresh, for a new stream.
    pub fn reset(&mut self, now: Instant) {
        *self = Watchdog::new(now);
    }

    /// Tell it how many buffers the stream has asked for so far. Returns
    /// whether the count has stood still for too long.
    pub fn stalled(&mut self, callbacks: u64, now: Instant) -> bool {
        if callbacks != self.callbacks {
            self.callbacks = callbacks;
            self.moved_at = now;
        }
        now.saturating_duration_since(self.moved_at) > STALLED_AFTER
    }
}

pub struct Audio {
    host: Host,
    engine: Arc<Mutex<Engine>>,
    ctl: Controller,
    stream: Option<EngineStream>,
    pub outputs: Vec<OutputInfo>,
    /// Name of the device in use, or of the one being waited for.
    pub device: Option<String>,
    /// The device asked for: its name, or `None` for whatever the system's
    /// default output is.
    wanted: Option<String>,
    /// Whether a device has been asked for at all yet.
    started: bool,
    buffer_frames: u32,
    pub routing: Routing,
    /// Why there is no sound, when there is none.
    pub error: Option<String>,
    watchdog: Watchdog,
    looked_at: Instant,
}

impl Audio {
    pub fn new(key_lock_quality: KeyLockQuality, buffer_frames: u32) -> Self {
        let (mut engine, ctl) = Engine::new(48_000);
        engine.set_key_lock_quality(key_lock_quality);
        let host = cpal::default_host();
        let now = Instant::now();
        let mut audio = Audio {
            host,
            engine: Arc::new(Mutex::new(engine)),
            ctl,
            stream: None,
            outputs: Vec::new(),
            device: None,
            wanted: None,
            started: false,
            buffer_frames,
            routing: Routing::MasterCue,
            error: None,
            watchdog: Watchdog::new(now),
            looked_at: now,
        };
        audio.refresh_outputs();
        audio
    }

    pub fn refresh_outputs(&mut self) {
        match djane_audio::list_outputs(&self.host) {
            Ok(outputs) => self.outputs = outputs,
            // "No sound" is for when there is none: with a stream running,
            // a list that could not be made is not that.
            Err(e) if self.stream.is_none() => self.error = Some(format!("{e:#}")),
            Err(e) => eprintln!("audio: {e:#}"),
        }
    }

    /// Start (or move) the engine on the named device; `None` means the
    /// system's default output, whichever that is at any time. If the
    /// device is not there, or goes away later, it is waited for.
    pub fn start(&mut self, device_name: Option<&str>) {
        self.wanted = device_name.map(str::to_string);
        self.started = true;
        self.open();
    }

    /// Whether the system's default output is used, and not a device
    /// chosen by name.
    pub fn follows_default(&self) -> bool {
        self.wanted.is_none()
    }

    pub fn buffer_frames(&self) -> u32 {
        self.buffer_frames
    }

    /// Change the buffer size. The stream is opened afresh, which
    /// interrupts the sound for a moment.
    pub fn set_buffer_frames(&mut self, frames: u32) {
        if frames != self.buffer_frames {
            self.buffer_frames = frames;
            if self.started {
                self.open();
            }
        }
    }

    fn open(&mut self) {
        // Stop the old stream first, so two streams never share the engine.
        self.stream = None;
        self.error = None;
        let now = Instant::now();
        self.looked_at = now;
        self.watchdog.reset(now);

        let wanted = self.wanted.clone();
        let result = djane_audio::find_output(&self.host, wanted.as_deref()).and_then(|device| {
            self.device = Some(djane_audio::device_name(&device));
            let config = djane_audio::pick_config(&device, 1, None)?;
            djane_audio::start_engine(&device, &config, Some(self.buffer_frames), self.engine.clone())
        });
        match result {
            Ok(stream) => self.stream = Some(stream),
            Err(e) => {
                if wanted.is_some() {
                    self.device = wanted;
                }
                self.error = Some(format!("{e:#}"));
            }
        }
    }

    pub fn stream(&self) -> Option<&EngineStream> {
        self.stream.as_ref()
    }

    /// Whether the app is waiting for its device to turn up (again).
    pub fn is_waiting(&self) -> bool {
        self.started && self.stream.is_none()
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

    /// Drop a stream whose device has gone, and open one again when the
    /// device is back.
    fn look_after_the_stream(&mut self, now: Instant) {
        if let Some(stream) = &self.stream {
            let gone = stream.stats.device_gone();
            if gone || self.watchdog.stalled(stream.stats.callbacks(), now) {
                let name = self.device.clone().unwrap_or_else(|| "the output device".into());
                self.stream = None;
                eprintln!("audio: \"{name}\" has gone");
                self.error = Some(format!("\"{name}\" has gone"));
                // Look for it straight away: the system may just have
                // moved the sound to another default device.
                self.looked_at = now.checked_sub(LOOK_AGAIN_EVERY).unwrap_or(now);
            }
        }
        if self.is_waiting() && now.saturating_duration_since(self.looked_at) >= LOOK_AGAIN_EVERY {
            self.looked_at = now;
            self.refresh_outputs();
            // By the same rule as when it is opened: a device asked for
            // by part of its name ("motu") is back when one with that in
            // its name is.
            let there = match &self.wanted {
                Some(wanted) => wanted_is_among(wanted, self.outputs.iter().map(|o| o.name.as_str())),
                None => true,
            };
            if there {
                let why = self.error.take();
                self.open();
                if self.stream.is_some() {
                    eprintln!("audio: running on \"{}\"", self.device.as_deref().unwrap_or("?"));
                }
                // Still no luck: keep saying what happened first.
                if self.stream.is_none() && why.is_some() && self.wanted.is_some() {
                    self.error = why;
                }
            }
        }
    }

    /// Housekeeping, once per UI frame.
    pub fn pump(&mut self) {
        self.ctl.free_retired_tracks();
        self.look_after_the_stream(Instant::now());
        // Without a stream nobody runs the engine, so apply commands here to
        // keep loads and seeks working.
        if self.stream.is_none()
            && let Ok(mut engine) = self.engine.try_lock()
        {
            engine.idle();
        }
    }
}

/// Whether the device asked for as `wanted` is one of those with `names`.
fn wanted_is_among<'a>(wanted: &str, mut names: impl Iterator<Item = &'a str>) -> bool {
    names.any(|name| djane_audio::name_matches(name, wanted))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_asked_for_by_part_of_its_name_is_found_again() {
        let there = ["MacBook Pro Speakers", "M4"];
        assert!(wanted_is_among("M4", there.into_iter()));
        assert!(wanted_is_among("m4", there.into_iter()));
        assert!(wanted_is_among("macbook", there.into_iter()));
        assert!(!wanted_is_among("KP3", there.into_iter()));
        assert!(!wanted_is_among("M4", std::iter::empty()));
    }

    #[test]
    fn a_stream_that_stops_asking_for_audio_is_noticed() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut dog = Watchdog::new(at(0));

        // A stream that has only just been opened gets its time.
        assert!(!dog.stalled(0, at(100)));
        assert!(!dog.stalled(0, at(1400)));
        // Buffers are being asked for: fine, however long it goes on.
        for (i, ms) in (1500..60_000).step_by(100).enumerate() {
            assert!(!dog.stalled(i as u64 + 1, at(ms)));
        }
        // The count stands still.
        let last = 585;
        assert!(!dog.stalled(last, at(60_000)));
        assert!(!dog.stalled(last, at(61_300)));
        assert!(dog.stalled(last, at(61_500)));
        assert!(dog.stalled(last, at(70_000)));
        // It moves again (the computer had slept): fine again.
        assert!(!dog.stalled(last + 1, at(70_010)));

        // A new stream starts afresh.
        dog.reset(at(80_000));
        assert!(!dog.stalled(0, at(81_000)));
        assert!(dog.stalled(0, at(81_600)), "a stream that never asks for anything");
    }
}
