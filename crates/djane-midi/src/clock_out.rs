//! The MIDI clock running: a thread that sends each tick at its time to
//! the chosen MIDI outputs, and the settings it is run with.

use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context, Result};
use djane_engine::{BeatFeed, DeckId, Shared, now_ns};
use midir::{MidiOutput, MidiOutputConnection};
use serde::{Deserialize, Serialize};

use crate::clock::{Clock, MasterChoice, Message, Transport};

const CLIENT_NAME: &str = "djane clock";
/// The clock looks at the decks at least this often, also between ticks.
const STEER_EVERY_NS: u64 = 5_000_000;
/// The thread sleeps until this long before a tick and waits out the rest
/// awake, because a sleep ends late by a varying fraction of a millisecond.
const AWAKE_BEFORE_NS: u64 = 1_000_000;
/// Between ticks the thread never sleeps closer to the next tick than this.
const SLEEP_SHORT_OF_TICK_NS: u64 = 2_000_000;
/// A tick this late is not sent any more: the thread was held up (the
/// computer slept, say), and a burst of old ticks would help nobody.
const GIVE_UP_AFTER_NS: u64 = 250_000_000;

/// The clock's settings as kept in `clock.toml`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClockSettings {
    /// Names of the MIDI outputs the clock is sent to.
    pub ports: Vec<String>,
    /// How much later than the beat is heard its tick goes out, in
    /// milliseconds; negative for earlier.
    pub offset_ms: f64,
    /// `"auto"`, `"a"` or `"b"`.
    pub master: String,
}

impl Default for ClockSettings {
    fn default() -> Self {
        ClockSettings { ports: Vec::new(), offset_ms: 0.0, master: "auto".into() }
    }
}

impl ClockSettings {
    /// A missing file gives the defaults: no outputs, so no clock.
    pub fn load(file: &Path) -> Result<ClockSettings> {
        match std::fs::read_to_string(file) {
            Ok(text) => toml::from_str(&text)
                .with_context(|| format!("the clock settings file {} is not valid", file.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ClockSettings::default()),
            Err(e) => Err(e).with_context(|| format!("cannot read {}", file.display())),
        }
    }

    pub fn save(&self, file: &Path) -> Result<()> {
        let text = toml::to_string_pretty(self).context("cannot encode the clock settings")?;
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("cannot create folder {}", dir.display()))?;
        }
        std::fs::write(file, text).with_context(|| format!("cannot write {}", file.display()))
    }

    pub fn master_choice(&self) -> MasterChoice {
        match self.master.trim().to_lowercase().as_str() {
            "a" => MasterChoice::Deck(DeckId::A),
            "b" => MasterChoice::Deck(DeckId::B),
            _ => MasterChoice::Auto,
        }
    }

    pub fn set_master_choice(&mut self, choice: MasterChoice) {
        self.master = match choice {
            MasterChoice::Auto => "auto",
            MasterChoice::Deck(DeckId::A) => "a",
            MasterChoice::Deck(DeckId::B) => "b",
        }
        .into();
    }
}

/// What the clock is doing, for display.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClockStatus {
    /// Beats per minute; `None` until a deck has given a tempo.
    pub bpm: Option<f64>,
    /// The deck being followed right now.
    pub master: Option<DeckId>,
    pub transport: Transport,
}

/// What the thread is told.
#[derive(Default)]
struct Control {
    master: MasterChoice,
    offset_ns: i64,
    start: bool,
    stop: bool,
    quit: bool,
}

/// What the thread tells.
#[derive(Default)]
struct Cells {
    bpm: AtomicU64,
    /// 0: none, 1: deck A, 2: deck B.
    master: AtomicU32,
    /// 0: stopped, 1: armed, 2: running.
    transport: AtomicU32,
    ticks: AtomicU64,
    /// The latest a tick has gone out since this was last asked for, in
    /// microseconds.
    worst_late_us: AtomicU32,
}

struct Output {
    name: String,
    connection: MidiOutputConnection,
    failed: bool,
}

pub struct ClockOut {
    control: Arc<Mutex<Control>>,
    cells: Arc<Cells>,
    outputs: Arc<Mutex<Vec<Output>>>,
    wanted: Vec<String>,
    available: Vec<String>,
    lister: Option<MidiOutput>,
    thread: Option<JoinHandle<()>>,
    /// Why the clock cannot be sent somewhere, if it cannot.
    pub error: Option<String>,
}

impl ClockOut {
    /// Start the clock's thread. It follows the decks at once, but sends
    /// nowhere until outputs are chosen with [`ClockOut::set_ports`].
    pub fn start(engine: Arc<Shared>) -> ClockOut {
        let control = Arc::new(Mutex::new(Control::default()));
        let cells = Arc::new(Cells::default());
        let outputs = Arc::new(Mutex::new(Vec::new()));
        let thread = {
            let (control, cells, outputs) = (control.clone(), cells.clone(), outputs.clone());
            std::thread::Builder::new()
                .name("midi clock".into())
                .spawn(move || run(&engine, &control, &cells, &outputs))
                .ok()
        };
        let error = thread.is_none().then(|| "the clock's thread could not be started".to_string());
        ClockOut {
            control,
            cells,
            outputs,
            wanted: Vec::new(),
            available: Vec::new(),
            lister: None,
            thread,
            error,
        }
    }

    fn control(&self, change: impl FnOnce(&mut Control)) {
        if let Ok(mut control) = self.control.lock() {
            change(&mut control);
        }
    }

    pub fn set_master(&self, master: MasterChoice) {
        self.control(|c| c.master = master);
    }

    pub fn set_offset_ms(&self, offset_ms: f64) {
        self.control(|c| c.offset_ns = (offset_ms * 1e6) as i64);
    }

    /// Start the sampler on the master's next ONE (stopping it first if it
    /// runs).
    pub fn start_on_one(&self) {
        self.control(|c| c.start = true);
    }

    pub fn stop(&self) {
        self.control(|c| c.stop = true);
    }

    pub fn status(&self) -> ClockStatus {
        let bpm = f64::from_bits(self.cells.bpm.load(Ordering::Relaxed));
        ClockStatus {
            bpm: (bpm > 0.0).then_some(bpm),
            master: match self.cells.master.load(Ordering::Relaxed) {
                1 => Some(DeckId::A),
                2 => Some(DeckId::B),
                _ => None,
            },
            transport: match self.cells.transport.load(Ordering::Relaxed) {
                1 => Transport::Armed,
                2 => Transport::Running,
                _ => Transport::Stopped,
            },
        }
    }

    /// How many ticks have been sent (or would have been, with no output).
    pub fn ticks(&self) -> u64 {
        self.cells.ticks.load(Ordering::Relaxed)
    }

    /// The latest a tick has gone out since the last call, in seconds.
    pub fn take_worst_lateness_s(&self) -> f64 {
        self.cells.worst_late_us.swap(0, Ordering::Relaxed) as f64 / 1e6
    }

    /// Choose the outputs the clock goes to, by name. They are opened at
    /// the next [`ClockOut::refresh_ports`], and whenever they turn up.
    pub fn set_ports(&mut self, names: Vec<String>) {
        self.wanted = names;
    }

    pub fn wanted_ports(&self) -> &[String] {
        &self.wanted
    }

    /// Names of the MIDI outputs there are, as of the last refresh.
    pub fn available_ports(&self) -> &[String] {
        &self.available
    }

    /// Names of the outputs the clock is going to right now.
    pub fn open_ports(&self) -> Vec<String> {
        self.outputs.lock().map(|o| o.iter().map(|o| o.name.clone()).collect()).unwrap_or_default()
    }

    /// Look which MIDI outputs exist; open the chosen ones that are there,
    /// close the ones that have gone or are no longer chosen. Call every
    /// second or so. Returns whether anything changed.
    pub fn refresh_ports(&mut self) -> bool {
        if self.lister.is_none() {
            match MidiOutput::new(CLIENT_NAME) {
                Ok(lister) => self.lister = Some(lister),
                Err(e) => {
                    self.error = Some(format!("cannot open the MIDI system: {e}"));
                    return false;
                }
            }
        }
        let Some(lister) = &self.lister else {
            return false;
        };
        let present: Vec<String> =
            lister.ports().iter().filter_map(|p| lister.port_name(p).ok()).collect();
        let mut changed = present != self.available;
        self.available = present;
        self.error = None;

        // Close what should not be open. Closing happens after the lock is
        // let go, so the clock's thread never waits for it.
        let closed: Vec<Output> = match self.outputs.lock() {
            Ok(mut outputs) => {
                let (keep, close) = std::mem::take(&mut *outputs).into_iter().partition(|o: &Output| {
                    !o.failed && self.wanted.contains(&o.name) && self.available.contains(&o.name)
                });
                *outputs = keep;
                close
            }
            Err(_) => Vec::new(),
        };
        changed |= !closed.is_empty();
        drop(closed);

        let open = self.open_ports();
        for name in self.wanted.clone() {
            if open.contains(&name) || !self.available.contains(&name) {
                continue;
            }
            match connect(&name) {
                Ok(connection) => {
                    if let Ok(mut outputs) = self.outputs.lock() {
                        outputs.push(Output { name, connection, failed: false });
                        changed = true;
                    }
                }
                Err(e) => self.error = Some(format!("cannot send to \"{name}\": {e}")),
            }
        }
        changed
    }
}

impl ClockOut {
    /// Stop the clock for good: its thread sends Stop if the sampler was
    /// started, and ends. Dropping the clock does the same.
    pub fn shut_down(&mut self) {
        self.control(|c| c.quit = true);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for ClockOut {
    fn drop(&mut self) {
        self.shut_down();
    }
}

fn connect(name: &str) -> Result<MidiOutputConnection, String> {
    let output = MidiOutput::new(CLIENT_NAME).map_err(|e| e.to_string())?;
    let port = output
        .ports()
        .into_iter()
        .find(|p| output.port_name(p).ok().as_deref() == Some(name))
        .ok_or("the port has gone")?;
    output.connect(&port, "djane-clock").map_err(|e| e.to_string())
}

fn send(outputs: &Mutex<Vec<Output>>, message: Message) {
    // Held by the other side only to add or take away an output.
    if let Ok(mut outputs) = outputs.lock() {
        for output in outputs.iter_mut().filter(|o| !o.failed) {
            output.failed = output.connection.send(&[message.byte()]).is_err();
        }
    }
}

/// Wait until `due_ns` on the clock of [`now_ns`]: asleep for most of it,
/// awake for the last stretch.
fn wait_until(due_ns: u64) {
    let now = now_ns();
    if due_ns > now + AWAKE_BEFORE_NS {
        std::thread::sleep(Duration::from_nanos(due_ns - now - AWAKE_BEFORE_NS));
    }
    while now_ns() < due_ns {
        std::hint::spin_loop();
    }
}

/// Ask the system to run this thread on time, ahead of ordinary work: it
/// has to wake within a fraction of a millisecond, also when every
/// processor is busy.
fn raise_priority() {
    #[cfg(target_os = "macos")]
    // SAFETY: both calls change the scheduling of the calling thread only,
    // and are given structures of the size they expect.
    // (The libc crate marks the time-base call as moved to another crate;
    // it is the system's own function either way.)
    #[allow(deprecated)]
    unsafe {
        // The class audio threads run in: the thread says how much work it
        // does how often, and is then run when it asks to be.
        let mut timebase = libc::mach_timebase_info { numer: 0, denom: 0 };
        libc::mach_timebase_info(&mut timebase);
        let ticks = |ns: u64| (ns * timebase.denom.max(1) as u64 / timebase.numer.max(1) as u64) as u32;
        let mut policy = libc::thread_time_constraint_policy_data_t {
            period: ticks(STEER_EVERY_NS),
            computation: ticks(AWAKE_BEFORE_NS + 200_000),
            constraint: ticks(AWAKE_BEFORE_NS + 500_000),
            preemptible: 1,
        };
        let set = libc::thread_policy_set(
            libc::pthread_mach_thread_np(libc::pthread_self()),
            libc::THREAD_TIME_CONSTRAINT_POLICY as libc::thread_policy_flavor_t,
            (&raw mut policy).cast(),
            libc::THREAD_TIME_CONSTRAINT_POLICY_COUNT,
        );
        if set != 0 {
            // Second best: ahead of ordinary work, at least.
            libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0);
        }
    }
}

fn run(engine: &Shared, control: &Mutex<Control>, cells: &Cells, outputs: &Mutex<Vec<Output>>) {
    raise_priority();
    let feed: &BeatFeed = engine.beats();
    let mut clock = Clock::default();
    loop {
        // Never wait for the other side: if it is in there just now, the
        // settings as they were do for another few milliseconds.
        if let Ok(mut control) = control.try_lock() {
            if control.quit {
                if clock.transport() == Transport::Running {
                    send(outputs, Message::Stop);
                }
                return;
            }
            clock.master_choice = control.master;
            clock.offset_ns = control.offset_ns;
            if std::mem::take(&mut control.stop) {
                clock.stop().into_iter().for_each(|m| send(outputs, m));
            }
            if std::mem::take(&mut control.start) {
                clock.start().into_iter().for_each(|m| send(outputs, m));
            }
        }

        let now = now_ns();
        clock.steer(&feed.read(), now);
        cells.bpm.store(clock.bpm().unwrap_or(0.0).to_bits(), Ordering::Relaxed);
        let master = match clock.master() {
            None => 0,
            Some(DeckId::A) => 1,
            Some(DeckId::B) => 2,
        };
        cells.master.store(master, Ordering::Relaxed);
        cells.transport.store(clock.transport() as u32, Ordering::Relaxed);

        match clock.next_due_ns() {
            Some(due) if due <= now + STEER_EVERY_NS => {
                wait_until(due);
                let late_ns = now_ns().saturating_sub(due);
                if late_ns > GIVE_UP_AFTER_NS {
                    clock.skip_to(now_ns());
                    continue;
                }
                for message in clock.tick().into_iter().flatten() {
                    send(outputs, message);
                }
                cells.ticks.fetch_add(1, Ordering::Relaxed);
                cells.worst_late_us.fetch_max((late_ns / 1000) as u32, Ordering::Relaxed);
            }
            // Look at the decks again in a while, but be back well before
            // the next tick: a sleep may end late.
            Some(due) => {
                let nap = (due - now).saturating_sub(SLEEP_SHORT_OF_TICK_NS).clamp(200_000, STEER_EVERY_NS);
                std::thread::sleep(Duration::from_nanos(nap));
            }
            None => std::thread::sleep(Duration::from_nanos(STEER_EVERY_NS)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_file_round_trips() {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp/tests/clock-settings");
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("clock.toml");

        // No file: no outputs, so no clock goes anywhere.
        let default = ClockSettings::load(&file).unwrap();
        assert_eq!(default, ClockSettings::default());
        assert!(default.ports.is_empty());
        assert_eq!(default.master_choice(), MasterChoice::Auto);

        let mut settings = ClockSettings { ports: vec!["M4".into()], offset_ms: -7.5, ..Default::default() };
        settings.set_master_choice(MasterChoice::Deck(DeckId::B));
        settings.save(&file).unwrap();
        let loaded = ClockSettings::load(&file).unwrap();
        assert_eq!(loaded, settings);
        assert_eq!(loaded.master_choice(), MasterChoice::Deck(DeckId::B));

        // A file with only some of the settings, and a broken one.
        std::fs::write(&file, "offset_ms = 12.0\n").unwrap();
        let partial = ClockSettings::load(&file).unwrap();
        assert_eq!(partial.offset_ms, 12.0);
        assert!(partial.ports.is_empty());
        std::fs::write(&file, "ports = 3").unwrap();
        assert!(ClockSettings::load(&file).is_err());
    }
}
