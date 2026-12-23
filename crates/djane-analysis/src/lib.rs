//! Offline work on audio files: decoding, beat, tempo and key analysis, and
//! the sidecar files that keep the results.

pub mod analyse;
pub mod beats;
pub mod decode;
pub mod grid;
pub mod key;
pub mod lattice;
pub mod onset;
pub mod sidecar;
pub mod spectrum;
pub mod tempo;
pub mod testsignal;
