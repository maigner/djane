//! Running the analyses a track still needs, and keeping the results in its
//! sidecar.

use std::path::Path;

use anyhow::Result;

use crate::beats::analyse_rhythm;
use crate::decode::decode_file;
use crate::key::detect_key;
use crate::sidecar::{Sidecar, Source, Store, TempoInfo};

pub const RHYTHM_ALGORITHM: &str = "djane-beat/1";
pub const KEY_ALGORITHM: &str = "djane-key/1";

/// The loudness tracks are brought to, as an RMS level in dB below full scale.
const TARGET_LOUDNESS_DB: f32 = -12.0;
/// How far the automatic gain may turn a track up or down.
const GAIN_RANGE_DB: (f32, f32) = (-12.0, 6.0);

/// Run whichever analyses `sidecar` lacks on the decoded track. Returns
/// whether anything was added.
pub fn fill_in(sidecar: &mut Sidecar, samples: &[f32], sample_rate: u32) -> bool {
    let mut changed = false;
    if sidecar.needs_rhythm() {
        match analyse_rhythm(samples, sample_rate) {
            Some(rhythm) => {
                sidecar.tempo = Some(TempoInfo { bpm: rhythm.tempo.bpm(), map: rhythm.tempo });
                sidecar.grid = Some(rhythm.bars);
                sidecar.analysis.confidence = rhythm.confidence;
                sidecar.analysis.one_confidence = rhythm.one_confidence;
            }
            None => {
                sidecar.tempo = None;
                sidecar.grid = None;
            }
        }
        sidecar.analysis.rhythm = Some(RHYTHM_ALGORITHM.into());
        changed = true;
    }
    if sidecar.needs_key() {
        sidecar.key = detect_key(samples, sample_rate);
        sidecar.analysis.key = Some(KEY_ALGORITHM.into());
        changed = true;
    }
    if sidecar.needs_gain() {
        sidecar.gain_db = Some(gain_db(samples));
        changed = true;
    }
    changed
}

/// A track's sidecar as it stands after analysis.
pub struct Analysis {
    pub sidecar: Sidecar,
    /// Why the sidecar could not be written, if it could not. The results
    /// are good all the same; they are only not kept for the next time.
    pub not_kept: Option<anyhow::Error>,
}

impl Analysis {
    fn kept(sidecar: Sidecar) -> Analysis {
        Analysis { sidecar, not_kept: None }
    }

    fn written(store: &Store, track: &Path, sidecar: Sidecar) -> Analysis {
        let not_kept = store.write(track, &sidecar).err();
        Analysis { sidecar, not_kept }
    }
}

/// The sidecar for a decoded track: what is on disk, completed by analysis
/// where needed, and written back if anything was added.
pub fn sidecar_for(
    store: &Store,
    track: &Path,
    samples: &[f32],
    sample_rate: u32,
) -> Result<Analysis> {
    let duration_s = (samples.len() / 2) as f64 / sample_rate as f64;
    let mut sidecar = match store.read(track) {
        Some(sidecar) => sidecar,
        None => Sidecar::new(Source::of(track, duration_s)?),
    };
    sidecar.source.duration_s = duration_s;
    if fill_in(&mut sidecar, samples, sample_rate) {
        return Ok(Analysis::written(store, track, sidecar));
    }
    Ok(Analysis::kept(sidecar))
}

/// Make sure a track file has a complete sidecar, decoding and analysing it
/// only if something is missing. With `afresh`, results from earlier
/// analysis are thrown away first; the user's corrections stay. It is an
/// error if the sidecar cannot be written; [`analyse`] hands the results
/// over in that case, too.
pub fn analyse_file(store: &Store, track: &Path, afresh: bool) -> Result<Sidecar> {
    let analysis = analyse(store, track, afresh)?;
    match analysis.not_kept {
        Some(error) => Err(error),
        None => Ok(analysis.sidecar),
    }
}

/// As [`analyse_file`], but a sidecar that cannot be written does not cost
/// the results: they are returned along with what went wrong.
pub fn analyse(store: &Store, track: &Path, afresh: bool) -> Result<Analysis> {
    let existing = store.read(track).map(|mut sidecar| {
        if afresh {
            sidecar.clear_unedited();
        }
        sidecar
    });
    if let Some(sidecar) = existing.as_ref().filter(|s| s.is_complete()) {
        return Ok(Analysis::kept(sidecar.clone()));
    }

    let decoded = decode_file(track)?;
    let duration_s = decoded.duration_s();
    let mut sidecar = match existing {
        Some(sidecar) => sidecar,
        None => Sidecar::new(Source::of(track, duration_s)?),
    };
    sidecar.source.duration_s = duration_s;
    fill_in(&mut sidecar, &decoded.samples, decoded.sample_rate);

    // Analysis takes a second or two. If a complete sidecar has appeared in
    // the meantime (the track was loaded on a deck, perhaps already
    // corrected by hand), that one stands.
    if !afresh
        && let Some(newer) = store.read(track)
        && newer.is_complete()
    {
        return Ok(Analysis::kept(newer));
    }
    Ok(Analysis::written(store, track, sidecar))
}

/// The level change that brings a track to the common loudness.
///
/// Loudness here is the RMS level of the louder parts of the track: the
/// track is cut into 0.4-second blocks, and blocks more than 10 dB below the
/// average (intros, breaks, silence) are left out.
pub fn gain_db(samples: &[f32]) -> f32 {
    // 0.4 s at 44.1 kHz stereo; the exact length does not matter.
    const BLOCK: usize = 2 * 17_640;
    let powers: Vec<f64> = samples
        .chunks(BLOCK)
        .map(|block| block.iter().map(|&s| (s as f64).powi(2)).sum::<f64>() / block.len() as f64)
        .collect();
    let mean = |values: &[f64]| values.iter().sum::<f64>() / values.len().max(1) as f64;
    let overall = mean(&powers);
    if overall <= 0.0 {
        return 0.0;
    }
    let loud: Vec<f64> = powers.iter().copied().filter(|&p| p >= overall * 0.1).collect();
    let loudness_db = 10.0 * mean(&loud).log10() as f32;
    (TARGET_LOUDNESS_DB - loudness_db).clamp(GAIN_RANGE_DB.0, GAIN_RANGE_DB.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gain_brings_a_steady_tone_to_the_target() {
        // A full-scale sine has an RMS of −3 dB: it needs −9 dB.
        let loud: Vec<f32> = (0..200_000).map(|i| (i as f32 * 0.05).sin()).collect();
        assert!((gain_db(&loud) - -8.99).abs() < 0.05, "{}", gain_db(&loud));
        // At a tenth of that level (−23 dB RMS) the +11 dB needed is capped.
        let quiet: Vec<f32> = loud.iter().map(|s| s * 0.1).collect();
        assert_eq!(gain_db(&quiet), 6.0);
        assert_eq!(gain_db(&[0.0; 1000]), 0.0);
        assert_eq!(gain_db(&[]), 0.0);
    }

    #[test]
    fn silence_in_a_track_does_not_count_towards_its_loudness() {
        let tone: Vec<f32> = (0..400_000).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
        let mut with_break = tone.clone();
        with_break.extend(std::iter::repeat_n(0.0, 400_000));
        // Not exactly equal: the block in which the tone stops is half full.
        let difference = (gain_db(&tone) - gain_db(&with_break)).abs();
        assert!(difference < 0.5, "{difference} dB");
        // Counted in, the silence would have made it 3 dB.
    }
}
