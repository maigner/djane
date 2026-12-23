//! Reading a track between its samples.

/// 4-point Hermite (Catmull-Rom) interpolation between `y0` and `y1`, with
/// `t` in 0..1; `ym1` and `y2` are the neighbours on either side.
#[inline]
pub fn hermite(ym1: f32, y0: f32, y1: f32, y2: f32, t: f32) -> f32 {
    let c1 = 0.5 * (y1 - ym1);
    let c2 = ym1 - 2.5 * y0 + 2.0 * y1 - 0.5 * y2;
    let c3 = 0.5 * (y2 - ym1) + 1.5 * (y0 - y1);
    ((c3 * t + c2) * t + c1) * t + y0
}

/// The stereo frame at fractional position `pos` (in frames) of interleaved
/// stereo `samples`. Exactly on a frame, the stored values are returned
/// untouched. Outside the track is silence.
#[inline]
pub fn read_stereo(samples: &[f32], pos: f64) -> [f32; 2] {
    let base = pos.floor();
    let t = (pos - base) as f32;
    let i = base as isize;
    let at = |frame: isize, ch: usize| -> f32 {
        if frame < 0 {
            return 0.0;
        }
        samples.get(frame as usize * 2 + ch).copied().unwrap_or(0.0)
    };
    if t == 0.0 {
        [at(i, 0), at(i, 1)]
    } else {
        [
            hermite(at(i - 1, 0), at(i, 0), at(i + 1, 0), at(i + 2, 0), t),
            hermite(at(i - 1, 1), at(i, 1), at(i + 1, 1), at(i + 2, 1), t),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hermite_hits_the_samples_and_follows_a_line() {
        assert_eq!(hermite(3.0, 5.0, -1.0, 2.0, 0.0), 5.0);
        assert!((hermite(3.0, 5.0, -1.0, 2.0, 1.0) - -1.0).abs() < 1e-6);
        assert!((hermite(1.0, 2.0, 3.0, 4.0, 0.25) - 2.25).abs() < 1e-6);
    }

    #[test]
    fn read_stereo_is_exact_on_frames_and_silent_outside() {
        let samples = [1.0, -1.0, 2.0, -2.0, 3.0, -3.0, 4.0, -4.0];
        assert_eq!(read_stereo(&samples, 2.0), [3.0, -3.0]);
        assert_eq!(read_stereo(&samples, -5.0), [0.0, 0.0]);
        assert_eq!(read_stereo(&samples, 99.0), [0.0, 0.0]);
        let mid = read_stereo(&samples, 1.5);
        assert!((mid[0] - 2.5).abs() < 1e-6 && (mid[1] + 2.5).abs() < 1e-6);
    }
}
