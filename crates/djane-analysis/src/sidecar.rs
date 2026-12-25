//! The sidecar file: a track's analysis results, kept next to the track so
//! that analysis runs once.
//!
//! `Song.mp3` has its sidecar in `.Song.mp3.djane.json` in the same folder.
//! Where that folder cannot be written to, the sidecar goes to a fallback
//! folder instead, under a name made from the track's path.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result, bail};
use djane_files::Sync;
use serde::{Deserialize, Serialize};

use crate::grid::{BarGrid, TempoMap};
use crate::key::{Key, KeyInfo};

pub const VERSION: u32 = 1;
/// The tempi a grid may have, in BPM: what the user's corrections are
/// kept within.
const TEMPO_RANGE: std::ops::RangeInclusive<f64> = 20.0..=400.0;

/// What the track file looked like when it was analysed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Source {
    pub size: u64,
    /// Modification time, in seconds since 1970.
    pub mtime_s: i64,
    pub duration_s: f64,
}

impl Source {
    /// The file's current size and modification time.
    pub fn of(track: &Path, duration_s: f64) -> Result<Source> {
        let info = std::fs::metadata(track)
            .with_context(|| format!("cannot read {}", track.display()))?;
        let mtime_s = info
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs() as i64);
        Ok(Source { size: info.len(), mtime_s, duration_s })
    }

    fn same_file_as(&self, other: &Source) -> bool {
        self.size == other.size && self.mtime_s == other.mtime_s
    }
}

/// Which analyses have been run, and how sure they were. An analysis that
/// ran and found nothing (a track without a beat, say) is recorded here too,
/// so that it is not tried again on every start.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Analysed {
    /// Name of the rhythm analysis that ran, such as "djane-beat/1".
    pub rhythm: Option<String>,
    /// Name of the key analysis that ran.
    pub key: Option<String>,
    /// 0..1: the share of the music's beats that sit on the grid.
    pub confidence: f32,
    /// 0..1: how clearly the guessed ONE stood out.
    pub one_confidence: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TempoInfo {
    /// The track's tempo as one number: that of its longest steady stretch.
    pub bpm: f64,
    #[serde(flatten)]
    pub map: TempoMap,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sidecar {
    pub version: u32,
    pub source: Source,
    #[serde(default)]
    pub analysis: Analysed,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tempo: Option<TempoInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grid: Option<BarGrid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<KeyInfo>,
    /// Level change, in dB, that brings the track to the common loudness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_db: Option<f32>,
    /// Sections this version of djane does not know: kept as they are and
    /// written back, so that an older djane does not strip from a sidecar
    /// what a later one has added to it.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl Sidecar {
    pub fn new(source: Source) -> Sidecar {
        Sidecar {
            version: VERSION,
            source,
            analysis: Analysed::default(),
            tempo: None,
            grid: None,
            key: None,
            gain_db: None,
            extra: BTreeMap::new(),
        }
    }

    pub fn needs_rhythm(&self) -> bool {
        self.analysis.rhythm.is_none() && !self.grid_is_edited()
    }

    pub fn needs_key(&self) -> bool {
        self.analysis.key.is_none() && !self.key_is_edited()
    }

    pub fn needs_gain(&self) -> bool {
        self.gain_db.is_none()
    }

    /// Whether every analysis has been run.
    pub fn is_complete(&self) -> bool {
        !self.needs_rhythm() && !self.needs_key() && !self.needs_gain()
    }

    pub fn grid_is_edited(&self) -> bool {
        self.grid.as_ref().is_some_and(|g| g.edited_by_user)
    }

    pub fn key_is_edited(&self) -> bool {
        self.key.as_ref().is_some_and(|k| k.edited_by_user)
    }

    /// Drop what analysis produced and the user has not corrected: for when
    /// the track file has changed, or analysis is to be run afresh.
    pub fn clear_unedited(&mut self) {
        if !self.grid_is_edited() {
            self.tempo = None;
            self.grid = None;
            self.analysis.rhythm = None;
            self.analysis.confidence = 0.0;
            self.analysis.one_confidence = 0.0;
        }
        if !self.key_is_edited() {
            self.key = None;
            self.analysis.key = None;
        }
        self.gain_db = None;
    }

    // --- Corrections by the user. Each marks what it touches as edited, so
    // --- that analysis leaves it alone from then on.

    fn mark_grid_edited(&mut self) {
        if let Some(tempo) = &mut self.tempo {
            tempo.bpm = tempo.map.bpm();
        }
        if let (Some(tempo), Some(grid)) = (&self.tempo, &mut self.grid) {
            // The ONE stays on a beat whatever happened to the beats. If
            // its beat is no longer part of the grid (moved to before the
            // start of the track, say), a ONE whole bars from it stands in:
            // the bars stay where they are in the music.
            if let Some(beat) = tempo.map.one_within(grid.one_s, grid.beats_per_bar)
                && let Some(time) = tempo.map.beat_time(beat)
            {
                grid.one_s = time;
            }
            grid.edited_by_user = true;
        }
    }

    /// Make the beat nearest to `time_s` the ONE of its bar. Returns `false`
    /// if the track has no beat grid.
    pub fn set_one(&mut self, time_s: f64) -> bool {
        let (Some(tempo), Some(grid)) = (&self.tempo, &mut self.grid) else {
            return false;
        };
        let Some(beat) = tempo.map.nearest_beat(time_s) else {
            return false;
        };
        grid.one_s = tempo.map.beat_time(beat).unwrap_or(time_s);
        self.mark_grid_edited();
        true
    }

    /// Move the whole grid later (or earlier, if negative) by `seconds`.
    pub fn shift_grid(&mut self, seconds: f64) -> bool {
        let (Some(tempo), Some(grid)) = (&mut self.tempo, &mut self.grid) else {
            return false;
        };
        tempo.map.shift(seconds);
        grid.one_s += seconds;
        // Keep the grid covering the track from its start.
        let duration = self.source.duration_s;
        if let [only] = tempo.map.segments.as_mut_slice() {
            *only = crate::grid::segment_between(only.bpm, only.start_s, 0.0, duration);
        }
        self.mark_grid_edited();
        true
    }

    /// Move the grid by half a beat: for when it sits on the off-beats.
    pub fn shift_grid_half_a_beat(&mut self) -> bool {
        let Some(period) = self.tempo.as_ref().map(|t| 60.0 / t.map.bpm()).filter(|p| p.is_finite())
        else {
            return false;
        };
        self.shift_grid(period / 2.0)
    }

    /// Twice the tempo: a beat added between each two.
    pub fn double_tempo(&mut self) -> bool {
        let Some(tempo) = &mut self.tempo else {
            return false;
        };
        if !TEMPO_RANGE.contains(&(tempo.map.bpm() * 2.0)) {
            return false;
        }
        tempo.map.double();
        self.mark_grid_edited();
        true
    }

    /// Half the tempo: every second beat dropped. The ONE is kept as a beat.
    pub fn halve_tempo(&mut self) -> bool {
        let (Some(tempo), Some(grid)) = (&mut self.tempo, &self.grid) else {
            return false;
        };
        if !TEMPO_RANGE.contains(&(tempo.map.bpm() / 2.0)) {
            return false;
        }
        // If the ONE is one of the beats that would go, drop the others.
        let one = tempo.map.nearest_beat(grid.one_s).unwrap_or(0);
        if one % 2 == 1 {
            let period = 60.0 / tempo.map.bpm();
            tempo.map.shift(period);
        }
        tempo.map.halve();
        let duration = self.source.duration_s;
        if let [only] = tempo.map.segments.as_mut_slice() {
            *only = crate::grid::segment_between(only.bpm, only.start_s, 0.0, duration);
        }
        self.mark_grid_edited();
        true
    }

    /// Replace the grid by a steady one at `bpm` with a beat, the ONE, at
    /// `one_s`: for tapped tempi, and for tracks analysis found no beat in.
    pub fn set_steady_tempo(&mut self, bpm: f64, one_s: f64) -> bool {
        if !TEMPO_RANGE.contains(&bpm) {
            return false;
        }
        let map = TempoMap::steady(bpm, one_s, self.source.duration_s);
        let beats_per_bar = self.grid.as_ref().map_or(4, |g| g.beats_per_bar);
        self.tempo = Some(TempoInfo { bpm, map });
        self.grid = Some(BarGrid { beats_per_bar, one_s, edited_by_user: true });
        self.mark_grid_edited();
        true
    }

    pub fn set_beats_per_bar(&mut self, beats: u32) -> bool {
        let Some(grid) = &mut self.grid else {
            return false;
        };
        grid.beats_per_bar = beats.clamp(1, 16);
        grid.edited_by_user = true;
        true
    }

    pub fn set_key(&mut self, key: Key) {
        self.key = Some(KeyInfo::new(key, 1.0, true));
    }
}

/// Where sidecars are read from and written to.
#[derive(Clone, Debug, Default)]
pub struct Store {
    /// Folder for the sidecars of tracks whose own folder is read-only.
    pub fallback_dir: Option<PathBuf>,
}

impl Store {
    /// The sidecar's place next to its track.
    pub fn beside(track: &Path) -> PathBuf {
        let name = track.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
        track.with_file_name(format!(".{name}.djane.json"))
    }

    fn in_fallback(&self, track: &Path) -> Option<PathBuf> {
        // FNV-1a over the path: a stable name that does not depend on the
        // Rust version, unlike the standard library's hasher.
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for byte in track.to_string_lossy().bytes() {
            hash = (hash ^ byte as u64).wrapping_mul(0x0000_0100_0000_01b3);
        }
        Some(self.fallback_dir.as_ref()?.join(format!("{hash:016x}.djane.json")))
    }

    /// Read a track's sidecar, if it has one that can be understood.
    ///
    /// If the track file has changed since (another size or modification
    /// time), the results that came from analysis are dropped from what is
    /// returned, while the user's own corrections are kept: retagging a file
    /// changes its size without changing its music.
    pub fn read(&self, track: &Path) -> Option<Sidecar> {
        // A track can have a sidecar in both places: one written next to
        // it while its folder could be written to, and a later one in the
        // fallback folder. The one written last counts. Of two with the
        // same time, that is the one in the fallback folder: writing next
        // to the track removes it, so it is there only if written after.
        // (The same time is common on Linux, where two files written
        // within a few milliseconds get the same one.)
        let candidates = [Some(Store::beside(track)), self.in_fallback(track)];
        let (_, mut sidecar) = candidates
            .into_iter()
            .flatten()
            .filter_map(|file| {
                let text = std::fs::read_to_string(&file).ok()?;
                let sidecar: Sidecar = serde_json::from_str(&text).ok()?;
                let written = std::fs::metadata(&file).and_then(|info| info.modified()).ok();
                Some((written, sidecar))
            })
            .max_by_key(|(written, _)| *written)?;
        if sidecar.version != VERSION {
            return None;
        }
        if let Ok(now) = Source::of(track, sidecar.source.duration_s)
            && !now.same_file_as(&sidecar.source)
        {
            sidecar.clear_unedited();
            sidecar.source = now;
        }
        Some(sidecar)
    }

    /// Write a track's sidecar: next to the track if possible, else in the
    /// fallback folder. Returns where it went.
    pub fn write(&self, track: &Path, sidecar: &Sidecar) -> Result<PathBuf> {
        let text = serde_json::to_string_pretty(sidecar).context("cannot encode the sidecar")?;
        let beside = Store::beside(track);
        let fallback = self.in_fallback(track);
        // What a later version of djane has written, this one cannot read,
        // and so must not replace: it may hold the user's corrections.
        for file in [Some(&beside), fallback.as_ref()].into_iter().flatten() {
            if is_from_a_later_version(file) {
                bail!(
                    "{} was written by a later version of djane and is left as it is",
                    file.display()
                );
            }
        }

        // By way of a temporary file, so that a crash never leaves a
        // half-written sidecar behind. Not waiting for the disk: sidecars
        // are written while the music plays, also on a press timed to it.
        // The track's folder is not made if it is gone, with its disk.
        let first = match djane_files::write_atomically(&beside, text.as_bytes(), Sync::No) {
            Ok(()) => {
                // One sidecar per track: an older one elsewhere would only
                // be in the way.
                if let Some(fallback) = &fallback {
                    let _ = std::fs::remove_file(fallback);
                }
                return Ok(beside);
            }
            Err(e) => e,
        };
        let Some(fallback) = fallback else {
            return Err(first).with_context(|| format!("cannot write {}", beside.display()));
        };
        djane_files::create_folder_of(&fallback)
            .and_then(|()| djane_files::write_atomically(&fallback, text.as_bytes(), Sync::No))
            .with_context(|| format!("cannot write {}", fallback.display()))?;
        Ok(fallback)
    }
}

/// Whether `file` is a sidecar of a format later than this version's.
fn is_from_a_later_version(file: &Path) -> bool {
    #[derive(Deserialize)]
    struct Head {
        version: u32,
    }
    std::fs::read_to_string(file)
        .ok()
        .and_then(|text| serde_json::from_str::<Head>(&text).ok())
        .is_some_and(|head| head.version > VERSION)
}
