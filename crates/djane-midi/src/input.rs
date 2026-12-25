//! MIDI input: listening on every input port there is, also ones plugged in
//! later, and passing what arrives through the [`Router`].

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use djane_engine::{Command, CommandSender, Shared};
use midir::{Ignore, MidiInput, MidiInputConnection};

use crate::map::Mapping;
use crate::message::parse;
use crate::pad::PadSetup;
use crate::port::port_name;
use crate::router::{Event, Router, Setup};

const CLIENT_NAME: &str = "djane";
/// Ports of our own (the clock's output) are not listened to.
const OWN_PORT_PREFIX: &str = "djane";
/// The port each input is listened to with. On Linux the system lists it
/// among the outputs; the clock leaves it out of what it offers.
pub(crate) const LISTENING_PORT: &str = "djane-in";
/// How often a let-go the engine has not taken is offered to it again.
const RETRY_EVERY: Duration = Duration::from_millis(20);

/// A message as it comes off a port: when, and its first three bytes. A
/// length of zero is not a message but the note that the port has gone.
struct Raw {
    /// Which port: its number among the ports opened in this run.
    port: u32,
    stamp_us: u64,
    bytes: [u8; 3],
    len: usize,
}

struct Port {
    name: String,
    number: u32,
    /// Dropping this stops listening.
    _connection: MidiInputConnection<()>,
}

pub struct MidiIn {
    setup: Arc<Mutex<Setup>>,
    raw: Sender<Raw>,
    events: Receiver<Event>,
    /// How many messages have come in, of any kind the app reads.
    received: Arc<AtomicU64>,
    /// How many commands the engine did not take because its queue was
    /// full: nobody was running it.
    dropped: Arc<AtomicU64>,
    ports: Vec<Port>,
    ports_opened: u32,
    /// Kept for looking up which ports exist.
    lister: Option<MidiInput>,
    /// Why MIDI is not working, if it is not.
    pub error: Option<String>,
}

impl MidiIn {
    /// Start listening. `sender` takes the commands that go straight to the
    /// engine; `engine` tells where the decks are. No port is opened yet:
    /// call [`MidiIn::refresh_ports`], and call it again every second or so
    /// to pick up controllers that are plugged in later. `wake` is called
    /// when there is something for [`MidiIn::take_events`].
    pub fn start(
        mut sender: CommandSender,
        engine: Arc<Shared>,
        mapping: Mapping,
        wake: impl Fn() + Send + 'static,
    ) -> MidiIn {
        let setup = Arc::new(Mutex::new(Setup { mapping, ..Default::default() }));
        let (raw_tx, raw_rx) = channel::<Raw>();
        let (event_tx, event_rx) = channel();

        // One thread takes the messages of all ports in turn, so that there
        // is one sender of commands to the engine.
        let worker_setup = setup.clone();
        let received = Arc::new(AtomicU64::new(0));
        let worker_received = received.clone();
        let dropped = Arc::new(AtomicU64::new(0));
        let worker_dropped = dropped.clone();
        std::thread::spawn(move || {
            let mut router = Router::default();
            // The port whose pad holds a record, and letting-go commands
            // the engine has not taken yet (its queue was full): those are
            // tried again until it does, or a record would stay held.
            let mut holding_port = None;
            let mut owed: Vec<Command> = Vec::new();
            loop {
                let raw = if owed.is_empty() {
                    match raw_rx.recv() {
                        Ok(raw) => Some(raw),
                        Err(_) => return, // the app is closing
                    }
                } else {
                    match raw_rx.recv_timeout(RETRY_EVERY) {
                        Ok(raw) => Some(raw),
                        Err(RecvTimeoutError::Timeout) => None,
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                };
                owed.retain(|command| match command {
                    Command::ScratchEnd { deck } => !sender.send(Command::ScratchEnd { deck: *deck }),
                    _ => false,
                });
                let Some(raw) = raw else {
                    continue;
                };
                let output = if raw.len == 0 {
                    // Only the port the finger is on takes the record with
                    // it when it goes; others come and go as they like.
                    if holding_port != Some(raw.port) {
                        continue;
                    }
                    router.release()
                } else {
                    let Some(message) = parse(&raw.bytes[..raw.len]) else {
                        continue;
                    };
                    worker_received.fetch_add(1, Ordering::Relaxed);
                    let Ok(setup) = worker_setup.lock() else {
                        break;
                    };
                    router.handle(raw.stamp_us as f64 / 1e6, message, &setup, engine.as_ref())
                };
                for command in output.commands {
                    let end = match &command {
                        Command::ScratchEnd { deck } => Some(*deck),
                        _ => None,
                    };
                    // An end that is owed goes before a new one, in order.
                    let waits = end.is_some() && !owed.is_empty();
                    if waits || !sender.send(command) {
                        worker_dropped.fetch_add(1, Ordering::Relaxed);
                        if let Some(deck) = end {
                            owed.push(Command::ScratchEnd { deck });
                        }
                    }
                }
                holding_port = router.holds_a_record().then_some(raw.port);
                let woke = !output.events.is_empty();
                for event in output.events {
                    if event_tx.send(event).is_err() {
                        return; // the app is closing
                    }
                }
                if woke {
                    wake();
                }
            }
        });

        MidiIn {
            setup,
            raw: raw_tx,
            events: event_rx,
            received,
            dropped,
            ports: Vec::new(),
            ports_opened: 0,
            lister: None,
            error: None,
        }
    }

    /// Look which input ports exist: start listening on new ones, stop on
    /// ones that have gone. Returns whether anything changed.
    pub fn refresh_ports(&mut self) -> bool {
        if self.lister.is_none() {
            match MidiInput::new(CLIENT_NAME) {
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
        let present: Vec<String> = lister
            .ports()
            .iter()
            .filter_map(|p| lister.port_name(p).ok())
            .map(|name| port_name(&name))
            .filter(|name| !name.starts_with(OWN_PORT_PREFIX))
            .collect();

        let (kept, gone): (Vec<Port>, Vec<Port>) =
            std::mem::take(&mut self.ports).into_iter().partition(|port| present.contains(&port.name));
        self.ports = kept;
        let mut changed = !gone.is_empty();
        for port in gone {
            // A controller pulled out with a finger on its pad must not
            // leave a record held for ever.
            let _ = self.raw.send(Raw { port: port.number, stamp_us: 0, bytes: [0; 3], len: 0 });
        }

        self.error = None;
        for name in present {
            if self.ports.iter().any(|p| p.name == name) {
                continue;
            }
            let number = self.ports_opened;
            match self.listen(&name, number) {
                Ok(connection) => {
                    self.ports_opened += 1;
                    self.ports.push(Port { name, number, _connection: connection });
                    changed = true;
                }
                Err(e) => self.error = Some(format!("cannot listen to \"{name}\": {e}")),
            }
        }
        changed
    }

    fn listen(&self, name: &str, number: u32) -> Result<MidiInputConnection<()>, String> {
        // The library hands the client over to each connection, so every
        // port gets a client of its own.
        let mut input = MidiInput::new(CLIENT_NAME).map_err(|e| e.to_string())?;
        // Clock and active-sensing bytes arrive many times a second and
        // mean nothing here.
        input.ignore(Ignore::All);
        let port = input
            .ports()
            .into_iter()
            .find(|p| input.port_name(p).is_ok_and(|n| port_name(&n) == name))
            .ok_or("the port has gone")?;
        let raw = self.raw.clone();
        input
            .connect(
                &port,
                LISTENING_PORT,
                move |stamp_us, bytes, _| {
                    let len = bytes.len().min(3);
                    let mut message = Raw { port: number, stamp_us, bytes: [0; 3], len };
                    message.bytes[..message.len].copy_from_slice(&bytes[..message.len]);
                    // The worker only stops when the app closes.
                    let _ = raw.send(message);
                },
                (),
            )
            .map_err(|e| e.to_string())
    }

    /// Names of the ports being listened to.
    pub fn port_names(&self) -> Vec<String> {
        self.ports.iter().map(|p| p.name.clone()).collect()
    }

    /// How many messages have come in so far, mapped or not: to show that
    /// a controller is alive.
    pub fn received(&self) -> u64 {
        self.received.load(Ordering::Relaxed)
    }

    /// How many commands could not be handed to the engine so far because
    /// nothing was running it (no sound for a while). Other than a let-go,
    /// which is tried again, those are lost.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// What has come in for the window since the last call.
    pub fn take_events(&mut self) -> Vec<Event> {
        self.events.try_iter().collect()
    }

    pub fn mapping(&self) -> Mapping {
        self.setup.lock().map(|s| s.mapping.clone()).unwrap_or_default()
    }

    pub fn set_mapping(&self, mapping: Mapping) {
        if let Ok(mut setup) = self.setup.lock() {
            setup.mapping = mapping;
        }
    }

    pub fn set_pad(&self, pad: PadSetup) {
        if let Ok(mut setup) = self.setup.lock()
            && setup.pad != pad
        {
            setup.pad = pad;
        }
    }

    /// While learning, controls report themselves and do nothing.
    pub fn set_learning(&self, learning: bool) {
        if let Ok(mut setup) = self.setup.lock() {
            setup.learning = learning;
        }
    }
}
