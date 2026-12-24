//! Raw audio output for the hardware checks: open a device with all its
//! channels and run a [`Source`] on it, without the engine in between.
//!
//! The audio callback does not allocate, lock, or do I/O.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use cpal::traits::{DeviceTrait, StreamTrait};
use cpal::{
    ErrorKind,
    BufferSize, Device, FromSample, I24, SampleFormat, SizedSample, StreamConfig,
    SupportedStreamConfig,
};
use djane_audio::device_name;

/// Produces audio one output frame at a time, on the audio thread.
pub trait Source: Send + 'static {
    /// Fill one frame. `frame` has one slot per device channel and arrives
    /// zeroed. Return `false` once there is nothing more to play.
    fn render(&mut self, frame: &mut [f32]) -> bool;
}

/// What happened while a stream ran.
pub struct StreamReport {
    /// Largest buffer the system asked for in one callback, in frames.
    pub max_callback_frames: u32,
    /// Problems reported by the audio system (dropouts, device changes).
    pub stream_errors: u32,
}

/// Run `source` on `device` until it finishes. `on_tick` is called about 50
/// times a second from the calling thread, for progress output.
pub fn run(
    device: &Device,
    config: &SupportedStreamConfig,
    buffer_frames: Option<u32>,
    source: impl Source,
    mut on_tick: impl FnMut(),
) -> Result<StreamReport> {
    let mut stream_config: StreamConfig = config.config();
    if let Some(frames) = buffer_frames {
        stream_config.buffer_size = BufferSize::Fixed(frames);
    }

    let shared = Arc::new(Shared::default());
    let stream = match config.sample_format() {
        SampleFormat::F32 => build::<f32>(device, stream_config, source, shared.clone()),
        SampleFormat::F64 => build::<f64>(device, stream_config, source, shared.clone()),
        SampleFormat::I16 => build::<i16>(device, stream_config, source, shared.clone()),
        SampleFormat::I24 => build::<I24>(device, stream_config, source, shared.clone()),
        SampleFormat::I32 => build::<i32>(device, stream_config, source, shared.clone()),
        SampleFormat::U16 => build::<u16>(device, stream_config, source, shared.clone()),
        other => Err(anyhow!("unsupported sample format {other}")),
    }
    .with_context(|| format!("cannot open \"{}\"", device_name(device)))?;

    stream.play().context("cannot start the stream")?;

    let started = Instant::now();
    while !shared.finished.load(Ordering::Relaxed) {
        on_tick();
        std::thread::sleep(Duration::from_millis(20));
        if shared.gone.load(Ordering::Relaxed) {
            bail!("\"{}\" has gone", device_name(device));
        }
        if shared.max_frames.load(Ordering::Relaxed) == 0
            && started.elapsed() > Duration::from_secs(3)
        {
            bail!("the device accepted the stream but never asked for audio");
        }
    }
    on_tick();
    // Let the last buffers reach the converter before closing.
    std::thread::sleep(Duration::from_millis(150));
    drop(stream);

    Ok(StreamReport {
        max_callback_frames: shared.max_frames.load(Ordering::Relaxed),
        stream_errors: shared.errors.load(Ordering::Relaxed),
    })
}

#[derive(Default)]
struct Shared {
    finished: AtomicBool,
    /// The device was unplugged, or the system moved the stream away from
    /// it: nothing more will be asked for, and waiting would be for ever.
    gone: AtomicBool,
    max_frames: AtomicU32,
    errors: AtomicU32,
}

fn build<T>(
    device: &Device,
    config: StreamConfig,
    mut source: impl Source,
    shared: Arc<Shared>,
) -> Result<cpal::Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels as usize;
    // Allocated here, before the stream starts; the callback only reuses it.
    let mut frame = vec![0.0f32; channels];
    let mut active = true;
    let for_errors = shared.clone();

    let stream = device.build_output_stream(
        config,
        move |out: &mut [T], _: &cpal::OutputCallbackInfo| {
            let frames = (out.len() / channels) as u32;
            shared.max_frames.fetch_max(frames, Ordering::Relaxed);
            if !write_frames(out, &mut frame, &mut source, &mut active) {
                shared.finished.store(true, Ordering::Relaxed);
            }
        },
        move |err| {
            if matches!(err.kind(), ErrorKind::DeviceNotAvailable | ErrorKind::DeviceChanged) {
                for_errors.gone.store(true, Ordering::Relaxed);
            }
            for_errors.errors.fetch_add(1, Ordering::Relaxed);
            eprintln!("audio stream: {err}");
        },
        None,
    )?;
    Ok(stream)
}

/// Fill `out` (interleaved, `frame.len()` channels) from `source`. Once the
/// source has finished, the rest is silence. Returns whether the source is
/// still active.
fn write_frames<T>(
    out: &mut [T],
    frame: &mut [f32],
    source: &mut impl Source,
    active: &mut bool,
) -> bool
where
    T: SizedSample + FromSample<f32>,
{
    for out_frame in out.chunks_exact_mut(frame.len()) {
        frame.fill(0.0);
        if *active && !source.render(frame) {
            *active = false;
            frame.fill(0.0);
        }
        for (dst, &src) in out_frame.iter_mut().zip(frame.iter()) {
            *dst = T::from_sample(src);
        }
    }
    *active
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plays a constant on two channels for a fixed number of frames.
    struct Constant {
        left: usize,
        remaining: usize,
    }

    impl Source for Constant {
        fn render(&mut self, frame: &mut [f32]) -> bool {
            if self.remaining == 0 {
                return false;
            }
            self.remaining -= 1;
            frame[self.left] = 0.5;
            frame[self.left + 1] = -0.5;
            true
        }
    }

    #[test]
    fn second_pair_lands_on_channels_3_and_4_only() {
        let mut out = [9.0f32; 4 * 3];
        let mut frame = [0.0f32; 4];
        let mut active = true;
        let mut source = Constant { left: 2, remaining: 100 };
        assert!(write_frames(&mut out, &mut frame, &mut source, &mut active));
        for f in out.chunks_exact(4) {
            assert_eq!(f, [0.0, 0.0, 0.5, -0.5]);
        }
    }

    #[test]
    fn output_is_silent_after_the_source_ends() {
        let mut out = [9.0f32; 2 * 4];
        let mut frame = [0.0f32; 2];
        let mut active = true;
        let mut source = Constant { left: 0, remaining: 1 };
        assert!(!write_frames(&mut out, &mut frame, &mut source, &mut active));
        assert_eq!(out, [0.5, -0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);

        // A later buffer stays silent and does not call the source again.
        let mut out = [9.0f32; 2 * 2];
        assert!(!write_frames(&mut out, &mut frame, &mut source, &mut active));
        assert_eq!(out, [0.0; 4]);
    }

    #[test]
    fn integer_formats_are_converted() {
        let mut out = [7i16; 2];
        let mut frame = [0.0f32; 2];
        let mut active = true;
        let mut source = Constant { left: 0, remaining: 1 };
        write_frames(&mut out, &mut frame, &mut source, &mut active);
        assert!((out[0] as i32 - 16384).abs() <= 1, "{}", out[0]);
        assert!((out[1] as i32 + 16384).abs() <= 1, "{}", out[1]);
    }
}
