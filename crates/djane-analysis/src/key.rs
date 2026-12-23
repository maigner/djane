//! Key detection: which of the 24 major and minor keys a track is in.
//!
//! The track's spectrum is reduced to how much energy falls on each of the
//! twelve pitch classes, and that profile is compared with what each key
//! typically looks like.

use serde::{Deserialize, Serialize};

use crate::spectrum::{Spectrogram, to_mono};

/// A musical key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    /// Pitch class of the tonic: 0 is C, 1 is C sharp / D flat, … 11 is B.
    pub tonic: u8,
    pub minor: bool,
}

const MAJOR_NAMES: [&str; 12] = ["C", "Db", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B"];
const MINOR_NAMES: [&str; 12] = ["C", "C#", "D", "Eb", "E", "F", "F#", "G", "G#", "A", "Bb", "B"];

impl Key {
    /// All 24 keys in the order of the Camelot wheel: 1A, 1B, 2A, … 12B.
    pub fn all() -> Vec<Key> {
        let mut keys: Vec<Key> = (0..12)
            .flat_map(|tonic| [Key { tonic, minor: true }, Key { tonic, minor: false }])
            .collect();
        keys.sort_by_key(|k| (k.camelot_number(), !k.minor));
        keys
    }

    /// For example "A minor", "Eb major" or "F# minor". Flats and sharps
    /// are written with plain letters, which every font has.
    pub fn name(&self) -> String {
        let t = self.tonic as usize % 12;
        if self.minor { format!("{} minor", MINOR_NAMES[t]) } else { format!("{} major", MAJOR_NAMES[t]) }
    }

    /// The number on the Camelot wheel, 1 to 12. Keys a fifth apart are
    /// neighbours; a minor key shares its number with its relative major.
    pub fn camelot_number(&self) -> u8 {
        // Count fifths upward from C (major) or from A (minor): C and A
        // minor are 8.
        let from = if self.minor { 9 } else { 0 };
        let semitones = (self.tonic as i32 - from).rem_euclid(12);
        let fifths = (semitones * 7).rem_euclid(12);
        ((7 + fifths) % 12 + 1) as u8
    }

    /// The Camelot code: "8A" for A minor, "8B" for C major.
    pub fn camelot(&self) -> String {
        format!("{}{}", self.camelot_number(), if self.minor { 'A' } else { 'B' })
    }

    /// The key for a Camelot code such as "8A" (upper or lower case).
    pub fn from_camelot(code: &str) -> Option<Key> {
        let code = code.trim().to_uppercase();
        Key::all().into_iter().find(|k| k.camelot() == code)
    }

    /// The key `semitones` higher (lower if negative): what a track sounds
    /// in when it is sped up or slowed down without key-lock.
    pub fn transposed(&self, semitones: i32) -> Key {
        Key { tonic: (self.tonic as i32 + semitones).rem_euclid(12) as u8, minor: self.minor }
    }

    /// Whether two keys mix well by the usual rule of thumb: the same key,
    /// the relative major or minor, or one step either way on the wheel.
    pub fn is_compatible_with(&self, other: &Key) -> bool {
        let (a, b) = (self.camelot_number() as i32, other.camelot_number() as i32);
        let steps = (a - b).rem_euclid(12).min((b - a).rem_euclid(12));
        if self.minor == other.minor { steps <= 1 } else { steps == 0 }
    }
}

/// A detected key as stored in the sidecar file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KeyInfo {
    /// For reading by people, for example "A minor".
    pub name: String,
    /// The Camelot code, for example "8A". This is what is read back.
    pub camelot: String,
    /// 0..1: how clearly this key stood out from the next best.
    pub confidence: f32,
    /// Set once the user has corrected the key; analysis then leaves it alone.
    #[serde(default)]
    pub edited_by_user: bool,
}

impl KeyInfo {
    pub fn new(key: Key, confidence: f32, edited_by_user: bool) -> KeyInfo {
        KeyInfo { name: key.name(), camelot: key.camelot(), confidence, edited_by_user }
    }

    pub fn key(&self) -> Option<Key> {
        Key::from_camelot(&self.camelot)
    }
}

/// How strongly each scale degree is typically heard in a major and in a
/// minor key, starting from the tonic (Krumhansl and Kessler's profiles).
const MAJOR_PROFILE: [f64; 12] =
    [6.35, 2.23, 3.48, 2.33, 4.38, 4.09, 2.52, 5.19, 2.39, 3.66, 2.29, 2.88];
const MINOR_PROFILE: [f64; 12] =
    [6.33, 2.68, 3.52, 5.38, 2.60, 3.53, 2.54, 4.75, 3.98, 2.69, 3.34, 3.17];

/// The band in which notes are looked for.
const LOWEST_HZ: f64 = 65.0;
const HIGHEST_HZ: f64 = 2000.0;
/// A spectral peak counts if it reaches this fraction of its frame's
/// strongest peak.
const PEAK_FLOOR: f32 = 0.05;
/// Frames quieter than this (about −66 dB) are skipped.
const SILENCE: f32 = 0.0005;

/// Energy per pitch class (index 0 is C), and how far the track's tuning is
/// from A = 440 Hz, in cents.
pub struct Chroma {
    pub classes: [f64; 12],
    pub tuning_cents: f64,
}

/// Measure the pitch-class content of interleaved stereo `samples`.
pub fn chroma(samples: &[f32], sample_rate: u32) -> Chroma {
    let mono = to_mono(samples);
    // Long windows, about a third of a second: neighbouring notes in the
    // bass must be told apart.
    let window = 16_384 * ((sample_rate as f64 / 48_000.0).ceil() as usize).next_power_of_two();
    let spec = Spectrogram::new(&mono, sample_rate, window, window / 2, HIGHEST_HZ);
    let bin_hz = spec.bin_hz();
    let first = ((LOWEST_HZ / bin_hz).ceil() as usize).max(1);

    // Every spectral peak: its distance from A 440 in cents, and its weight.
    let mut peaks: Vec<(f64, f64)> = Vec::new();
    for frame in 0..spec.frames() {
        let mags = spec.frame(frame);
        if mags.len() < first + 2 {
            break;
        }
        let loudest = mags[first..].iter().cloned().fold(0.0, f32::max);
        if loudest < SILENCE {
            continue;
        }
        for bin in first..mags.len() - 1 {
            let (a, b, c) = (mags[bin - 1], mags[bin], mags[bin + 1]);
            if b < loudest * PEAK_FLOOR || b <= a || b < c {
                continue;
            }
            // The true peak lies between bins: fit a parabola through the
            // three points, in decibels.
            let (la, lb, lc) = (a.max(1e-9).ln(), b.ln(), c.max(1e-9).ln());
            let curve = la - 2.0 * lb + lc;
            let shift = if curve < 0.0 { (0.5 * (la - lc) / curve).clamp(-0.5, 0.5) } else { 0.0 };
            let hz = (bin as f64 + shift as f64) * bin_hz;
            peaks.push((1200.0 * (hz / 440.0).log2(), b as f64));
        }
    }

    // Tuning: where, between two semitones, the peaks cluster.
    let (mut x, mut y) = (0.0f64, 0.0f64);
    for &(cents, weight) in &peaks {
        let angle = std::f64::consts::TAU * cents / 100.0;
        x += weight * angle.cos();
        y += weight * angle.sin();
    }
    let tuning_cents = if x == 0.0 && y == 0.0 { 0.0 } else { y.atan2(x) / std::f64::consts::TAU * 100.0 };

    let mut classes = [0.0f64; 12];
    for &(cents, weight) in &peaks {
        let semitones_from_a = ((cents - tuning_cents) / 100.0).round() as i64;
        classes[(semitones_from_a + 9).rem_euclid(12) as usize] += weight;
    }
    Chroma { classes, tuning_cents }
}

fn correlation(a: &[f64; 12], b: &[f64; 12]) -> f64 {
    let mean = |v: &[f64; 12]| v.iter().sum::<f64>() / 12.0;
    let (ma, mb) = (mean(a), mean(b));
    let (mut ab, mut aa, mut bb) = (0.0, 0.0, 0.0);
    for i in 0..12 {
        let (da, db) = (a[i] - ma, b[i] - mb);
        ab += da * db;
        aa += da * da;
        bb += db * db;
    }
    if aa <= 0.0 || bb <= 0.0 { 0.0 } else { ab / (aa * bb).sqrt() }
}

/// The key whose typical profile matches `chroma` best, with a confidence
/// 0..1. `None` when there are no notes to go by.
pub fn key_from_chroma(chroma: &Chroma) -> Option<(Key, f32)> {
    if chroma.classes.iter().all(|&c| c <= 0.0) {
        return None;
    }
    let mut scores: Vec<(Key, f64)> = Vec::with_capacity(24);
    for tonic in 0..12u8 {
        for (minor, profile) in [(false, &MAJOR_PROFILE), (true, &MINOR_PROFILE)] {
            // The profile starts at the tonic: turn it to start at C.
            let mut turned = [0.0; 12];
            for degree in 0..12 {
                turned[(tonic as usize + degree) % 12] = profile[degree];
            }
            scores.push((Key { tonic, minor }, correlation(&chroma.classes, &turned)));
        }
    }
    scores.sort_by(|a, b| b.1.total_cmp(&a.1));
    let (best, runner_up) = (scores[0], scores[1]);
    // A lead of 0.2 in correlation over the next key counts as certain.
    let confidence = ((best.1 - runner_up.1) / 0.2).clamp(0.0, 1.0) as f32;
    Some((best.0, confidence))
}

/// Detect the key of interleaved stereo `samples`.
pub fn detect_key(samples: &[f32], sample_rate: u32) -> Option<KeyInfo> {
    let (key, confidence) = key_from_chroma(&chroma(samples, sample_rate))?;
    Some(KeyInfo::new(key, confidence, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(tonic: u8, minor: bool) -> Key {
        Key { tonic, minor }
    }

    #[test]
    fn camelot_codes() {
        // The wheel, as printed on every DJ key chart.
        let expected = [
            ("G# minor", "1A"), ("B major", "1B"), ("Eb minor", "2A"), ("F# major", "2B"),
            ("Bb minor", "3A"), ("Db major", "3B"), ("F minor", "4A"), ("Ab major", "4B"),
            ("C minor", "5A"), ("Eb major", "5B"), ("G minor", "6A"), ("Bb major", "6B"),
            ("D minor", "7A"), ("F major", "7B"), ("A minor", "8A"), ("C major", "8B"),
            ("E minor", "9A"), ("G major", "9B"), ("B minor", "10A"), ("D major", "10B"),
            ("F# minor", "11A"), ("A major", "11B"), ("C# minor", "12A"), ("E major", "12B"),
        ];
        let all = Key::all();
        assert_eq!(all.len(), 24);
        for (k, (name, code)) in all.iter().zip(expected) {
            assert_eq!((k.name().as_str(), k.camelot().as_str()), (name, code));
            assert_eq!(Key::from_camelot(code), Some(*k));
        }
        assert_eq!(Key::from_camelot(" 8a "), Some(key(9, true)));
        assert_eq!(Key::from_camelot("13A"), None);
        assert_eq!(Key::from_camelot(""), None);
    }

    #[test]
    fn compatibility_follows_the_wheel() {
        let a_minor = key(9, true); // 8A
        assert!(a_minor.is_compatible_with(&a_minor));
        assert!(a_minor.is_compatible_with(&key(0, false)), "relative major, 8B");
        assert!(a_minor.is_compatible_with(&key(4, true)), "E minor, 9A");
        assert!(a_minor.is_compatible_with(&key(2, true)), "D minor, 7A");
        assert!(!a_minor.is_compatible_with(&key(11, true)), "B minor, 10A");
        assert!(!a_minor.is_compatible_with(&key(7, false)), "G major, 9B");
        // The wheel wraps round: 12 and 1 are neighbours.
        assert!(key(1, true).is_compatible_with(&key(8, true)), "12A and 1A");
    }

    #[test]
    fn transposing_moves_the_tonic() {
        assert_eq!(key(9, true).transposed(1), key(10, true));
        assert_eq!(key(0, false).transposed(-1), key(11, false));
        assert_eq!(key(5, true).transposed(12), key(5, true));
    }

    #[test]
    fn a_profile_matches_its_own_key_best() {
        for tonic in 0..12u8 {
            for minor in [false, true] {
                let profile = if minor { MINOR_PROFILE } else { MAJOR_PROFILE };
                let mut classes = [0.0; 12];
                for degree in 0..12 {
                    classes[(tonic as usize + degree) % 12] = profile[degree];
                }
                let (found, _) = key_from_chroma(&Chroma { classes, tuning_cents: 0.0 }).unwrap();
                assert_eq!(found, key(tonic, minor));
            }
        }
        assert!(key_from_chroma(&Chroma { classes: [0.0; 12], tuning_cents: 0.0 }).is_none());
    }
}
