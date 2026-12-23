//! How control positions (a knob or fader at 0..1) translate into the gains
//! the engine works with. Shared by the UI and, later, MIDI controllers.

use crate::EQ_MAX_GAIN;

/// Gain for an EQ knob. 0 is kill, 0.5 (centre) is flat, 1 is +6 dB.
///
/// Below centre the gain falls with the square of the travel, which reaches
/// silence at the bottom without a dead zone; above centre it rises evenly
/// in decibels.
pub fn eq_gain(knob: f32) -> f32 {
    let knob = knob.clamp(0.0, 1.0);
    if knob <= 0.5 {
        let x = knob * 2.0;
        x * x
    } else {
        EQ_MAX_GAIN.powf((knob - 0.5) * 2.0)
    }
}

/// Gain for a level fader. 0 is silent, 1 is unity; half-way is −12 dB.
pub fn level_gain(fader: f32) -> f32 {
    let fader = fader.clamp(0.0, 1.0);
    fader * fader
}

/// Playback speed for a pitch control given in percent.
pub fn speed_from_percent(percent: f32) -> f64 {
    1.0 + percent as f64 / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eq_knob_landmarks() {
        assert_eq!(eq_gain(0.0), 0.0);
        assert_eq!(eq_gain(0.5), 1.0);
        assert!((eq_gain(1.0) - EQ_MAX_GAIN).abs() < 1e-6);
        assert!((eq_gain(0.25) - 0.25).abs() < 1e-6);
        assert!((eq_gain(0.75) - 2f32.sqrt()).abs() < 1e-6);
        // Out-of-range positions are clamped.
        assert_eq!(eq_gain(-1.0), 0.0);
        assert!((eq_gain(7.0) - EQ_MAX_GAIN).abs() < 1e-6);
    }

    #[test]
    fn eq_knob_is_monotonic() {
        let mut prev = -1.0;
        for step in 0..=1000 {
            let g = eq_gain(step as f32 / 1000.0);
            assert!(g >= prev);
            prev = g;
        }
    }

    #[test]
    fn level_fader_landmarks() {
        assert_eq!(level_gain(0.0), 0.0);
        assert_eq!(level_gain(1.0), 1.0);
        assert_eq!(level_gain(0.5), 0.25);
    }

    #[test]
    fn pitch_percent() {
        assert_eq!(speed_from_percent(0.0), 1.0);
        assert!((speed_from_percent(6.0) - 1.06).abs() < 1e-9);
        assert!((speed_from_percent(-8.0) - 0.92).abs() < 1e-9);
    }
}
