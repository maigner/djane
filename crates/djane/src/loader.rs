//! Loading a track: decode the file and prepare its waveform overview, off
//! the UI thread.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Sender;

use djane_analysis::analyse::sidecar_for;
use djane_analysis::sidecar::{Sidecar, Store};
use djane_engine::{DeckId, Track};

use crate::waveform::Peaks;

/// Number of columns in a waveform overview.
const OVERVIEW_BUCKETS: usize = 2000;
/// Resolution of the waveform for the zoomed view, in columns per second.
const DETAIL_PER_SECOND: f64 = 150.0;

pub struct Loaded {
    pub track: Arc<Track>,
    /// The whole track at a glance.
    pub peaks: Peaks,
    /// The track in fine detail, for the zoomed view.
    pub detail: Peaks,
    /// The track's name for display, from its tags or its file name.
    pub name: String,
    /// Tempo, beat grid and key. `None` for previews, and if the sidecar
    /// could not be read or written.
    pub sidecar: Option<Sidecar>,
}

/// What a decoded track is wanted for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Purpose {
    /// To go on a deck now. `ticket` says which request for that deck this
    /// is: by the time the track is decoded, another may have been made.
    Deck { deck: DeckId, ticket: u64 },
    /// To be ready when a deck's playlist reaches it.
    Preload(DeckId),
    /// To be previewed on the headphones.
    Audition,
}

pub struct LoadResult {
    pub purpose: Purpose,
    pub path: PathBuf,
    pub result: Result<Loaded, String>,
}

/// Which request to put a track on a deck is the one that counts: the
/// last. Tracks take seconds to decode, and one asked for earlier may come
/// out of decoding later; it must not then replace what was asked for after
/// it, least of all on a deck that is playing by then.
#[derive(Default)]
pub struct Tickets {
    latest: [u64; 2],
}

impl Tickets {
    /// A track is being decoded for `deck`: its ticket. Earlier tickets
    /// for the deck no longer count.
    pub fn issue(&mut self, deck: DeckId) -> u64 {
        self.latest[deck.index()] += 1;
        self.latest[deck.index()]
    }

    /// Something else has been put on `deck` (a track that was ready):
    /// what is still being decoded for it no longer counts.
    pub fn cancel(&mut self, deck: DeckId) {
        self.latest[deck.index()] += 1;
    }

    pub fn is_current(&self, deck: DeckId, ticket: u64) -> bool {
        self.latest[deck.index()] == ticket
    }
}

/// Decode `path` now, on the calling thread. With a `store`, the track's
/// sidecar is read too, and analysis is run if it is missing or incomplete.
pub fn load(path: &Path, store: Option<&Store>) -> Result<Loaded, String> {
    let decoded = djane_analysis::decode::decode_file(path).map_err(|e| format!("{e:#}"))?;
    let track = Track { sample_rate: decoded.sample_rate, samples: decoded.samples };
    let peaks = Peaks::compute(&track, OVERVIEW_BUCKETS);
    let detail = Peaks::compute(&track, (track.duration_s() * DETAIL_PER_SECOND) as usize);
    let name = djane_library::meta::read_meta(path).display_name();
    let sidecar = store
        .and_then(|store| sidecar_for(store, path, &track.samples, track.sample_rate).ok())
        .map(|analysis| {
            // The grid and key are used all the same; they are only not
            // there the next time without analysing again.
            if let Some(error) = analysis.not_kept {
                eprintln!("sidecar: {error:#}");
            }
            analysis.sidecar
        });
    Ok(Loaded { track: Arc::new(track), peaks, detail, name, sidecar })
}

/// Decode `path` on a new thread and deliver the outcome through `results`.
/// `wake` is called once the result is on its way, to prompt a redraw.
pub fn load_in_background(
    purpose: Purpose,
    path: PathBuf,
    store: Option<Store>,
    results: Sender<LoadResult>,
    wake: impl FnOnce() + Send + 'static,
) {
    std::thread::spawn(move || {
        // A file the decoder or the analysis gives up on altogether (they
        // should not, but files are what they are) is a file that could
        // not be loaded, and is reported as one: without a result the deck
        // would say "Loading…" for the rest of the evening.
        let attempt = std::panic::AssertUnwindSafe(|| load(&path, store.as_ref()));
        let result = std::panic::catch_unwind(attempt)
            .unwrap_or_else(|_| Err("the file could not be read".to_string()));
        // The receiver is gone only when the app is shutting down.
        let _ = results.send(LoadResult { purpose, path, result });
        wake();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_last_request_for_a_deck_counts() {
        let (a, b) = (DeckId::A, DeckId::B);
        let mut tickets = Tickets::default();
        let first = tickets.issue(a);
        assert!(tickets.is_current(a, first));
        // Asked again before the first has been decoded.
        let second = tickets.issue(a);
        assert!(!tickets.is_current(a, first) && tickets.is_current(a, second));
        // The other deck's requests are its own.
        let other = tickets.issue(b);
        assert!(tickets.is_current(a, second) && tickets.is_current(b, other));
        // A track that was ready is put on the deck meanwhile.
        tickets.cancel(a);
        assert!(!tickets.is_current(a, second));
        assert!(tickets.is_current(b, other));
    }

    #[test]
    fn a_file_that_cannot_be_loaded_is_reported_not_waited_for() {
        let (tx, rx) = std::sync::mpsc::channel();
        let purpose = Purpose::Deck { deck: DeckId::A, ticket: 7 };
        load_in_background(purpose, "/no/such/file.mp3".into(), None, tx, || {});
        let result = rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        assert_eq!(result.purpose, purpose);
        assert!(result.result.is_err());
    }
}
