//! Background analysis: tempo, beat grid and key for tracks that do not
//! have a sidecar yet, worked through one at a time on a low-priority thread
//! so that playback is never disturbed.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use djane_analysis::analyse::analyse;
use djane_analysis::sidecar::{Sidecar, Store};

/// How often paused analysis looks whether it may go on.
const PAUSE_CHECK: Duration = Duration::from_millis(200);

/// What the lists show about a track.
#[derive(Clone, Debug, PartialEq)]
pub struct Summary {
    pub bpm: Option<f64>,
    /// Camelot code, such as "8A".
    pub key: Option<String>,
}

impl Summary {
    fn of(sidecar: &Sidecar) -> Summary {
        Summary {
            bpm: sidecar.tempo.as_ref().map(|t| t.bpm),
            key: sidecar.key.as_ref().map(|k| k.camelot.clone()),
        }
    }
}

pub enum Status<'a> {
    /// Not asked about yet.
    Unknown,
    /// Waiting for, or in, analysis.
    Pending,
    Done(&'a Summary),
    /// The file is missing or could not be decoded.
    Failed,
}

enum State {
    Pending,
    Done(Summary),
    Failed,
}

pub struct Analyser {
    store: Store,
    /// Tracks to look at: a thread reads what is on disk about each, and
    /// passes on to analysis the ones that need it.
    asked: Sender<PathBuf>,
    results: Receiver<(PathBuf, Result<Sidecar, String>)>,
    /// Summaries of sidecars found on disk by [`Analyser::learn_existing`].
    found: Receiver<(PathBuf, Summary)>,
    found_tx: Sender<(PathBuf, Summary)>,
    wake: Arc<dyn Fn() + Send + Sync>,
    states: HashMap<PathBuf, State>,
    /// Whether analysis is held back: tracks waiting for it stay waiting.
    paused: Arc<AtomicBool>,
}

impl Analyser {
    /// `wake` is called from the worker thread whenever a result is ready.
    pub fn new(store: Store, wake: impl Fn() + Send + Sync + 'static) -> Analyser {
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
        let (asked, asked_queue) = channel::<PathBuf>();
        let (jobs, job_queue) = channel::<PathBuf>();
        let (result_tx, results) = channel();
        let (found_tx, found) = channel();

        // Looking at what is on disk about a track: its sidecar, whether
        // the file is there. Quick, but not quick enough for a frame of
        // the window when it is hundreds of tracks at once, or a disk that
        // takes its time. Tracks that are already analysed are known from
        // here at once, without waiting behind ones that are not.
        let (reader_store, reader_results, reader_wake) = (store.clone(), result_tx.clone(), wake.clone());
        std::thread::spawn(move || {
            lower_priority();
            for path in asked_queue {
                let known = match reader_store.read(&path) {
                    Some(sidecar) if sidecar.is_complete() => Some(Ok(sidecar)),
                    _ if !path.exists() => Some(Err("the file is not there".to_string())),
                    _ => None,
                };
                let passed_on = match known {
                    Some(result) => reader_results.send((path, result)).is_ok(),
                    None => jobs.send(path).is_ok(),
                };
                if !passed_on {
                    break; // the app is closing
                }
                reader_wake();
            }
        });

        let worker_store = store.clone();
        let worker_wake = wake.clone();
        let paused = Arc::new(AtomicBool::new(false));
        let worker_paused = paused.clone();
        std::thread::spawn(move || {
            lower_priority();
            for path in job_queue {
                while worker_paused.load(Ordering::Relaxed) {
                    std::thread::sleep(PAUSE_CHECK);
                }
                // A file that analysis gives up on altogether is a file
                // that could not be analysed, not the end of all analysis:
                // every later track would say "analysing…" for good.
                let attempt = std::panic::AssertUnwindSafe(|| analyse(&worker_store, &path, false));
                let result = match std::panic::catch_unwind(attempt) {
                    Ok(Ok(analysis)) => {
                        if let Some(error) = analysis.not_kept {
                            eprintln!("sidecar: {error:#}");
                        }
                        Ok(analysis.sidecar)
                    }
                    Ok(Err(e)) => Err(format!("{e:#}")),
                    Err(_) => Err("the file could not be analysed".to_string()),
                };
                if result_tx.send((path, result)).is_err() {
                    break; // the app is closing
                }
                worker_wake();
            }
        });
        Analyser { store, asked, results, found, found_tx, wake, states: HashMap::new(), paused }
    }

    /// Read the sidecars these tracks already have, in the background, so
    /// that their tempo and key can be shown and searched. Nothing is
    /// analysed and nothing is written.
    pub fn learn_existing(&self, paths: Vec<PathBuf>) {
        let (store, found, wake) = (self.store.clone(), self.found_tx.clone(), self.wake.clone());
        std::thread::spawn(move || {
            lower_priority();
            for path in paths {
                if let Some(sidecar) = store.read(&path).filter(Sidecar::is_complete)
                    && found.send((path, Summary::of(&sidecar))).is_err()
                {
                    return; // the app is closing
                }
            }
            wake();
        });
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Hold analysis back, or let it go on. The track being analysed at
    /// the moment is finished; reading what is already known goes on.
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    /// Make sure this track's tempo and key are known or on their way.
    /// Nothing is read here: this is called for every playlist entry in
    /// every frame, and for a whole library at once.
    pub fn want(&mut self, path: &Path) {
        if self.states.contains_key(path) {
            return;
        }
        // The threads only stop when the app closes.
        let _ = self.asked.send(path.to_path_buf());
        self.states.insert(path.to_path_buf(), State::Pending);
    }

    /// Take in finished analyses. Call once per frame. Returns whether
    /// anything new has become known.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok((path, result)) = self.results.try_recv() {
            let state = match result {
                Ok(sidecar) => State::Done(Summary::of(&sidecar)),
                Err(_) => State::Failed,
            };
            self.states.insert(path, state);
            changed = true;
        }
        while let Ok((path, summary)) = self.found.try_recv() {
            // What is already known is at least as fresh.
            if let std::collections::hash_map::Entry::Vacant(slot) = self.states.entry(path) {
                slot.insert(State::Done(summary));
                changed = true;
            }
        }
        changed
    }

    /// Record a sidecar that came from elsewhere: a deck load, or an edit.
    pub fn note(&mut self, path: &Path, sidecar: &Sidecar) {
        self.states.insert(path.to_path_buf(), State::Done(Summary::of(sidecar)));
    }

    pub fn status(&self, path: &Path) -> Status<'_> {
        match self.states.get(path) {
            None => Status::Unknown,
            Some(State::Pending) => Status::Pending,
            Some(State::Done(summary)) => Status::Done(summary),
            Some(State::Failed) => Status::Failed,
        }
    }

    pub fn pending(&self) -> usize {
        self.states.values().filter(|s| matches!(s, State::Pending)).count()
    }
}

/// Ask the system to run this thread behind interactive work.
fn lower_priority() {
    #[cfg(target_os = "macos")]
    // SAFETY: sets the scheduling class of the calling thread only; both
    // arguments are valid constants for this call.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
    }
    #[cfg(target_os = "linux")]
    // SAFETY: with `who` 0 this changes the nice value of the calling
    // thread only; it has no memory-safety implications.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 10);
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn wait_until(analyser: &mut Analyser, done: impl Fn(&Analyser) -> bool) {
        let started = Instant::now();
        while !done(analyser) {
            assert!(started.elapsed() < Duration::from_secs(60), "analysis did not finish");
            std::thread::sleep(Duration::from_millis(10));
            analyser.poll();
        }
    }

    #[test]
    fn tracks_are_analysed_in_the_background_and_then_known_at_once() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp/tests/analyser");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let track = dir.join("drums.mp3");
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../djane-analysis/tests/fixtures/drums-125-a-minor.mp3");
        std::fs::copy(fixture, &track).unwrap();

        let mut analyser = Analyser::new(Store::default(), || {});
        assert!(matches!(analyser.status(&track), Status::Unknown));
        analyser.want(&track);
        assert!(matches!(analyser.status(&track), Status::Pending));
        assert_eq!(analyser.pending(), 1);

        wait_until(&mut analyser, |a| a.pending() == 0);
        let Status::Done(summary) = analyser.status(&track) else {
            panic!("not analysed");
        };
        assert!((summary.bpm.unwrap() - 125.0).abs() < 0.05);
        assert_eq!(summary.key.as_deref(), Some("8A"));
        assert!(Store::beside(&track).exists(), "the sidecar was written next to the track");

        // A new start reads the sidecar instead of analysing again.
        let mut fresh = Analyser::new(Store::default(), || {});
        fresh.want(&track);
        wait_until(&mut fresh, |a| a.pending() == 0);
        assert!(matches!(fresh.status(&track), Status::Done(_)));

        // Existing sidecars can also be picked up in bulk, without asking
        // for analysis: tracks that have none stay unknown.
        let mut bulk = Analyser::new(Store::default(), || {});
        let unanalysed = dir.join("other.mp3");
        std::fs::copy(&track, &unanalysed).unwrap();
        bulk.learn_existing(vec![track.clone(), unanalysed.clone()]);
        wait_until(&mut bulk, |a| matches!(a.status(&track), Status::Done(_)));
        assert!(matches!(bulk.status(&unanalysed), Status::Unknown));
        assert!(!Store::beside(&unanalysed).exists());

        // A missing file is marked as such, and so is one that is no music;
        // tracks asked about after them are still looked at.
        let missing = dir.join("gone.mp3");
        let broken = dir.join("broken.mp3");
        std::fs::write(&broken, b"this is not an MP3 file").unwrap();
        fresh.want(&missing);
        fresh.want(&broken);
        fresh.want(&unanalysed);
        wait_until(&mut fresh, |a| a.pending() == 0);
        assert!(matches!(fresh.status(&missing), Status::Failed));
        assert!(matches!(fresh.status(&broken), Status::Failed));
        assert!(matches!(fresh.status(&unanalysed), Status::Done(_)));

        // Paused, analysis waits; what is known already is still read.
        let mut held = Analyser::new(Store::default(), || {});
        held.set_paused(true);
        let another = dir.join("another.mp3");
        std::fs::copy(&track, &another).unwrap();
        held.want(&another);
        held.want(&track);
        wait_until(&mut held, |a| matches!(a.status(&track), Status::Done(_)));
        std::thread::sleep(Duration::from_millis(300));
        held.poll();
        assert!(matches!(held.status(&another), Status::Pending));
        held.set_paused(false);
        wait_until(&mut held, |a| a.pending() == 0);
        assert!(matches!(held.status(&another), Status::Done(_)));
    }
}
