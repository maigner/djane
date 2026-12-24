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
    /// To go on a deck now.
    Deck(DeckId),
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
        let result = load(&path, store.as_ref());
        // The receiver is gone only when the app is shutting down.
        let _ = results.send(LoadResult { purpose, path, result });
        wake();
    });
}
