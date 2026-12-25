//! Audio devices: finding an output, choosing its format, and running the
//! engine on it.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{
    BufferSize, Device, ErrorKind, FromSample, Host, I24, SampleFormat, SizedSample,
    StreamConfig, SupportedStreamConfig,
};
use djane_engine::Engine;

pub use cpal;

/// Frames converted per step when the device does not take `f32` directly.
const SCRATCH_FRAMES: usize = 4096;

pub fn device_name(device: &Device) -> String {
    device.description().map(|d| d.name().to_string()).unwrap_or_else(|_| "(unnamed)".into())
}

/// An output device as shown in a device list.
#[derive(Clone, Debug, PartialEq)]
pub struct OutputInfo {
    pub name: String,
    /// How many outputs it has, and its rate. `None` on Linux while a
    /// program plays on it (this one, too): it cannot be asked then.
    pub channels: Option<u16>,
    pub sample_rate: Option<u32>,
    pub is_default: bool,
}

/// The output devices there are to choose from.
///
/// On Linux the system lists every way of reaching a sound card as a
/// device of its own (the card itself, the card through a converter, as
/// front, surround, digital and mixed output, by name and by number), all
/// under the card's name: some ninety on a desktop machine, seven of them
/// called "M4, USB Audio". Kept are the cards' outputs themselves, each
/// once. They are the ones with all the card's channels and nothing in
/// between. Sockets for a screen with no screen plugged in are left out
/// as well. The system's default output is not among them there: it is
/// not a card, and is had by asking for no device at all.
pub fn output_devices(host: &Host) -> Result<Vec<Device>> {
    let devices = host.output_devices().context("cannot list output devices")?;
    #[cfg(target_os = "linux")]
    if host.id() == cpal::HostId::Alsa {
        let mut names = Vec::new();
        return Ok(devices
            .filter(|device| device.id().is_ok_and(|id| is_a_card_itself(id.id())))
            .filter(|device| {
                // A card comes by name and by number: once is enough.
                let name = device_name(device);
                let new = !names.contains(&name) && !is_an_empty_screen_socket(&name);
                names.push(name);
                new
            })
            .collect());
    }
    Ok(devices.collect())
}

/// Whether the ALSA device with this id is a sound card's output itself
/// ("hw:CARD=M4,DEV=0"), and not one of the other ways of reaching it.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn is_a_card_itself(pcm_id: &str) -> bool {
    pcm_id.starts_with("hw:")
}

/// Whether a device of this name is an HDMI or DisplayPort socket with no
/// screen plugged in. With one, it goes by the screen's name ("HDA ATI
/// HDMI, DELL P2415Q"); without, by its number ("HDA ATI HDMI, HDMI 2").
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn is_an_empty_screen_socket(name: &str) -> bool {
    let socket = name.rsplit(", ").next().unwrap_or(name);
    socket
        .strip_prefix("HDMI ")
        .is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
}

/// The output devices to choose from: the system default first, then the
/// ones with outputs for master and cue.
pub fn list_outputs(host: &Host) -> Result<Vec<OutputInfo>> {
    let default_id = host.default_output_device().and_then(|d| d.id().ok());
    let mut outputs: Vec<OutputInfo> = output_devices(host)?
        .into_iter()
        .filter_map(|device| {
            let config = device.default_output_config().ok();
            // Elsewhere, a device that cannot say its format is no use.
            if config.is_none() && !cfg!(target_os = "linux") {
                return None;
            }
            Some(OutputInfo {
                name: device_name(&device),
                channels: config.as_ref().map(|c| c.channels()),
                sample_rate: config.as_ref().map(|c| c.sample_rate()),
                is_default: default_id.is_some() && device.id().ok() == default_id,
            })
        })
        .collect();
    outputs.sort_by_key(|o| (!o.is_default, o.channels.is_some_and(|c| c < 4)));
    Ok(outputs)
}

/// Whether a device called `name` is one that `query` asks for: its name
/// contains the query, whatever the case of the letters.
pub fn name_matches(name: &str, query: &str) -> bool {
    name.to_lowercase().contains(&query.to_lowercase())
}

/// The default output device, or the single output device whose name
/// contains `query` (case-insensitive). An exact name always wins.
///
/// The devices there are to choose from are looked at first, and only
/// then the others the system knows (on Linux: the sound servers, the
/// device that discards everything).
pub fn find_output(host: &Host, query: Option<&str>) -> Result<Device> {
    let Some(query) = query else {
        return host.default_output_device().context("no default output device");
    };
    if let Some(device) = the_one_called(output_devices(host)?, query)? {
        return Ok(device);
    }
    let all = host.output_devices().context("cannot list output devices")?.collect();
    the_one_called(all, query)?.with_context(|| format!("no output device matches \"{query}\""))
}

/// The one of `devices` that `query` asks for, if any.
fn the_one_called(devices: Vec<Device>, query: &str) -> Result<Option<Device>> {
    let needle = query.to_lowercase();
    let mut matches: Vec<Device> =
        devices.into_iter().filter(|d| name_matches(&device_name(d), query)).collect();
    if let Some(exact) = matches.iter().position(|d| device_name(d).to_lowercase() == needle) {
        return Ok(Some(matches.remove(exact)));
    }
    match matches.len() {
        0 => Ok(None),
        1 => Ok(Some(matches.remove(0))),
        _ => {
            let names: Vec<String> = matches.iter().map(device_name).collect();
            bail!("\"{query}\" matches several devices: {}", names.join(", "))
        }
    }
}

/// Choose a stream format with at least `min_channels` channels.
///
/// The device's current format is used when it fits. Otherwise the supported
/// formats are searched, preferring `f32` and the fewest channels that fit.
/// Asking for a `rate` the device is not currently set to makes the system
/// switch the device to that rate.
pub fn pick_config(
    device: &Device,
    min_channels: usize,
    rate: Option<u32>,
) -> Result<SupportedStreamConfig> {
    let name = device_name(device);
    let default = device
        .default_output_config()
        .with_context(|| format!("\"{name}\" has no usable output format"))?;
    let rate = rate.unwrap_or(default.sample_rate());

    if default.channels() as usize >= min_channels && default.sample_rate() == rate {
        return Ok(default);
    }

    let mut candidates: Vec<_> = device
        .supported_output_configs()
        .with_context(|| format!("cannot query formats of \"{name}\""))?
        .filter(|c| c.channels() as usize >= min_channels && c.contains_rate(rate))
        .collect();
    candidates.sort_by_key(|c| (c.sample_format() != SampleFormat::F32, c.channels()));

    match candidates.into_iter().next() {
        Some(range) => Ok(range.with_sample_rate(rate)),
        None => bail!(
            "\"{name}\" has no output format with {min_channels}+ channels at {rate} Hz \
             (its current format: {} channels at {} Hz)",
            default.channels(),
            default.sample_rate()
        ),
    }
}

/// Counters kept by a running stream.
#[derive(Default)]
pub struct StreamStats {
    errors: AtomicU32,
    max_frames: AtomicU32,
    callbacks: AtomicU64,
    /// Highest share of a buffer's time spent computing it, in thousandths.
    peak_load: AtomicU32,
    /// Buffers that had to be silence because the engine was not available.
    skipped: AtomicU32,
    /// Time from a buffer being computed to its start being heard, as the
    /// audio system reports it, in microseconds.
    output_delay_us: AtomicU32,
    /// The device has gone, or the system has moved the stream to another
    /// device: this stream is of no more use.
    device_gone: AtomicBool,
}

impl StreamStats {
    /// Problems reported by the audio system (dropouts, device changes).
    pub fn errors(&self) -> u32 {
        self.errors.load(Ordering::Relaxed)
    }

    /// Largest buffer the system has asked for, in frames.
    pub fn max_callback_frames(&self) -> u32 {
        self.max_frames.load(Ordering::Relaxed)
    }

    pub fn callbacks(&self) -> u64 {
        self.callbacks.load(Ordering::Relaxed)
    }

    pub fn skipped(&self) -> u32 {
        self.skipped.load(Ordering::Relaxed)
    }

    /// Whether the audio system has said that the device has gone (it was
    /// unplugged), or that the stream now runs on another device than it
    /// was opened for. Either way the stream should be dropped and a new
    /// one opened.
    pub fn device_gone(&self) -> bool {
        self.device_gone.load(Ordering::Relaxed)
    }

    /// How long after the engine has computed a stretch of audio its end
    /// is heard, in seconds: the system's output delay plus the length of
    /// one buffer. The engine's reported positions run ahead of the ears by
    /// about this much.
    pub fn output_delay_s(&self, sample_rate: u32) -> f64 {
        let system = self.output_delay_us.load(Ordering::Relaxed) as f64 / 1e6;
        system + self.max_callback_frames() as f64 / sample_rate.max(1) as f64
    }

    /// The highest load since the last call: time spent computing a buffer
    /// as a fraction of the time that buffer lasts. Above 1.0 means a dropout.
    pub fn take_peak_load(&self) -> f32 {
        self.peak_load.swap(0, Ordering::Relaxed) as f32 / 1000.0
    }
}

/// A running output stream with the engine on it. Dropping it stops audio.
pub struct EngineStream {
    _stream: cpal::Stream,
    pub device_name: String,
    pub channels: u16,
    pub sample_rate: u32,
    /// The buffer size asked for, if one was accepted.
    pub buffer_frames: Option<u32>,
    pub stats: Arc<StreamStats>,
}

/// Run `engine` on `device`.
///
/// The engine sits behind a mutex so that it outlives the stream and can be
/// moved to another device. The audio callback only ever *tries* the lock: it
/// never waits. As long as nothing else holds the lock while a stream runs,
/// the try always succeeds.
pub fn start_engine(
    device: &Device,
    config: &SupportedStreamConfig,
    buffer_frames: Option<u32>,
    engine: Arc<Mutex<Engine>>,
) -> Result<EngineStream> {
    let name = device_name(device);
    engine
        .lock()
        .map_err(|_| anyhow!("the engine is unusable after an earlier crash"))?
        .set_sample_rate(config.sample_rate());

    let stats = Arc::new(StreamStats::default());
    let open = |buffer: Option<u32>| -> Result<cpal::Stream> {
        let mut stream_config: StreamConfig = config.config();
        if let Some(frames) = buffer {
            stream_config.buffer_size = BufferSize::Fixed(frames);
        }
        let (e, s) = (engine.clone(), stats.clone());
        match config.sample_format() {
            SampleFormat::F32 => build::<f32>(device, stream_config, e, s),
            SampleFormat::F64 => build::<f64>(device, stream_config, e, s),
            SampleFormat::I16 => build::<i16>(device, stream_config, e, s),
            SampleFormat::I24 => build::<I24>(device, stream_config, e, s),
            SampleFormat::I32 => build::<i32>(device, stream_config, e, s),
            SampleFormat::U16 => build::<u16>(device, stream_config, e, s),
            other => Err(anyhow!("unsupported sample format {other}")),
        }
    };

    // If the device refuses the requested buffer size, take its own.
    let (stream, accepted) = match open(buffer_frames) {
        Ok(stream) => (stream, buffer_frames),
        Err(first) if buffer_frames.is_some() => match open(None) {
            Ok(stream) => (stream, None),
            Err(_) => return Err(first).with_context(|| format!("cannot open \"{name}\"")),
        },
        Err(e) => return Err(e).with_context(|| format!("cannot open \"{name}\"")),
    };
    stream.play().with_context(|| format!("cannot start \"{name}\""))?;

    Ok(EngineStream {
        _stream: stream,
        device_name: name,
        channels: config.channels(),
        sample_rate: config.sample_rate(),
        buffer_frames: accepted,
        stats,
    })
}

fn build<T>(
    device: &Device,
    config: StreamConfig,
    engine: Arc<Mutex<Engine>>,
    stats: Arc<StreamStats>,
) -> Result<cpal::Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels as usize;
    let sample_rate = config.sample_rate as f64;
    // Allocated here, before the stream starts; the callback only reuses it.
    let mut scratch = vec![0.0f32; SCRATCH_FRAMES * channels];
    let for_errors = stats.clone();

    let stream = device.build_output_stream(
        config,
        move |out: &mut [T], info: &cpal::OutputCallbackInfo| {
            let started = Instant::now();
            let frames = out.len() / channels;
            let timestamp = info.timestamp();
            let delay = timestamp.playback.saturating_duration_since(timestamp.callback);
            stats.output_delay_us.store(delay.as_micros().min(u32::MAX as u128) as u32, Ordering::Relaxed);

            match engine.try_lock() {
                Ok(mut engine) => {
                    // When this buffer's first frame will be heard, for
                    // whatever keeps time with the decks (the MIDI clock).
                    let heard = djane_engine::now_ns() + delay.as_nanos() as u64;
                    engine.set_heard_time(Some(heard));
                    for chunk in out.chunks_mut(scratch.len()) {
                        let buf = &mut scratch[..chunk.len()];
                        engine.process(buf, channels);
                        for (dst, &src) in chunk.iter_mut().zip(buf.iter()) {
                            *dst = T::from_sample(src);
                        }
                    }
                }
                Err(_) => {
                    out.fill(T::EQUILIBRIUM);
                    stats.skipped.fetch_add(1, Ordering::Relaxed);
                }
            }

            let budget_s = frames as f64 / sample_rate;
            let load = (started.elapsed().as_secs_f64() / budget_s * 1000.0) as u32;
            stats.peak_load.fetch_max(load, Ordering::Relaxed);
            stats.max_frames.fetch_max(frames as u32, Ordering::Relaxed);
            stats.callbacks.fetch_add(1, Ordering::Relaxed);
        },
        move |err| {
            if matches!(err.kind(), ErrorKind::DeviceNotAvailable | ErrorKind::DeviceChanged) {
                for_errors.device_gone.store(true, Ordering::Relaxed);
            } else if !matches!(err.kind(), ErrorKind::RealtimeDenied) {
                // (Real-time priority that was asked for and not given is
                // worth the line below, but it is not a dropout.)
                for_errors.errors.fetch_add(1, Ordering::Relaxed);
            }
            eprintln!("audio stream: {err}");
        },
        None,
    )?;
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::{is_a_card_itself, is_an_empty_screen_socket};

    #[test]
    fn of_the_ways_to_a_sound_card_only_the_card_itself_is_offered() {
        assert!(is_a_card_itself("hw:CARD=M4,DEV=0"));
        assert!(is_a_card_itself("hw:CARD=5,DEV=0"));
        for other in [
            "plughw:CARD=M4,DEV=0",
            "sysdefault:CARD=M4",
            "front:CARD=M4,DEV=0",
            "surround40:CARD=M4,DEV=0",
            "iec958:CARD=M4,DEV=0",
            "dmix:CARD=M4,DEV=0",
            "default",
            "pipewire",
            "pulse",
            "null",
        ] {
            assert!(!is_a_card_itself(other), "{other}");
        }
    }

    #[test]
    fn a_screen_socket_counts_only_with_a_screen() {
        assert!(is_an_empty_screen_socket("HDA ATI HDMI, HDMI 0"));
        assert!(is_an_empty_screen_socket("HD-Audio Generic, HDMI 12"));
        assert!(!is_an_empty_screen_socket("HDA ATI HDMI, DELL P2415Q"));
        assert!(!is_an_empty_screen_socket("M4, USB Audio"));
        assert!(!is_an_empty_screen_socket("USB Audio, USB Audio #1"));
        assert!(!is_an_empty_screen_socket("HDA ATI HDMI"));
        assert!(!is_an_empty_screen_socket("HDMI Mixer, HDMI Out"));
    }
}
