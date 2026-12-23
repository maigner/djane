//! Decode a whole audio file into memory as interleaved stereo `f32`.
//!
//! Playback and analysis both go through this function, so a position in
//! seconds means the same sample in both. Encoder delay and padding are
//! trimmed (gapless decoding), so time zero is the first real sample.

use std::fs::File;
use std::path::Path;

use anyhow::{Context, Result, bail};
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

/// A fully decoded track.
pub struct DecodedTrack {
    /// Sample rate of the file in Hz.
    pub sample_rate: u32,
    /// Interleaved stereo samples: L R L R …
    pub samples: Vec<f32>,
    /// Packets the decoder rejected and skipped (damaged frames).
    pub skipped_packets: u32,
}

impl DecodedTrack {
    /// Number of stereo frames.
    pub fn frames(&self) -> usize {
        self.samples.len() / 2
    }

    pub fn duration_s(&self) -> f64 {
        self.frames() as f64 / self.sample_rate as f64
    }
}

/// Decode `path` completely. Mono files are duplicated to both channels;
/// files with more than two channels keep the first two.
pub fn decode_file(path: &Path) -> Result<DecodedTrack> {
    let file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());

    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }

    let mut format = symphonia::default::get_probe()
        .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
        .with_context(|| format!("{} is not a supported audio file", path.display()))?;

    let track = format
        .default_track(TrackType::Audio)
        .with_context(|| format!("{} contains no audio track", path.display()))?;
    let track_id = track.id;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .context("audio track has no codec parameters")?;

    let options = AudioDecoderOptions::default().gapless(true);
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &options)
        .context("no decoder for this audio format")?;

    let mut out = DecodedTrack { sample_rate: 0, samples: Vec::new(), skipped_packets: 0 };
    let mut scratch: Vec<f32> = Vec::new();

    loop {
        let packet = match format.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            // A file cut off mid-frame: keep what was decoded so far.
            Err(SymphoniaError::IoError(e))
                if e.kind() == std::io::ErrorKind::UnexpectedEof && !out.samples.is_empty() =>
            {
                break;
            }
            Err(e) => return Err(e).context("error while reading the file"),
        };
        if packet.track_id != track_id {
            continue;
        }

        let buf = match decoder.decode(&packet) {
            Ok(buf) => buf,
            Err(SymphoniaError::DecodeError(_)) => {
                out.skipped_packets += 1;
                continue;
            }
            Err(e) => return Err(e).context("error while decoding"),
        };
        if buf.is_empty() {
            continue;
        }

        let rate = buf.spec().rate();
        let channels = buf.spec().channels().count();
        if out.sample_rate == 0 {
            out.sample_rate = rate;
        } else if out.sample_rate != rate {
            bail!("sample rate changes mid-file ({} Hz to {rate} Hz)", out.sample_rate);
        }

        scratch.resize(buf.samples_interleaved(), 0.0);
        buf.copy_to_slice_interleaved(&mut scratch[..]);

        match channels {
            0 => bail!("audio track reports zero channels"),
            1 => out.samples.extend(scratch.iter().flat_map(|&s| [s, s])),
            2 => out.samples.extend_from_slice(&scratch),
            n => out.samples.extend(scratch.chunks_exact(n).flat_map(|f| [f[0], f[1]])),
        }
    }

    if out.samples.is_empty() {
        bail!("{} contains no decodable audio", path.display());
    }
    Ok(out)
}
