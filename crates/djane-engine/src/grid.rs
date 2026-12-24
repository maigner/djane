//! A track's beat grid as the engine needs it for sync: where the beats
//! are, and which of them start a bar.
//!
//! Everything here is plain arithmetic on a fixed list, safe to call from
//! the audio thread.

/// A stretch of steady tempo: beats at `start_s + n · period_s` for `n` in
/// `0..beats`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridSegment {
    pub start_s: f64,
    pub period_s: f64,
    pub beats: u32,
}

impl GridSegment {
    fn end_s(&self) -> f64 {
        self.start_s + self.beats as f64 * self.period_s
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BeatGrid {
    /// In order of time; segments without beats are not allowed.
    segments: Vec<GridSegment>,
    pub beats_per_bar: u32,
    /// Running number of a beat that is the ONE of its bar.
    pub one_beat: i64,
}

impl BeatGrid {
    /// `None` if there is not a single beat. Segments that make no sense
    /// (no beats, or a beat length or start that is not a positive, finite
    /// number: a tempo of 0 in a damaged file, say) are left out, so that
    /// everything worked out from a grid is a finite number.
    pub fn new(segments: Vec<GridSegment>, beats_per_bar: u32, one_beat: i64) -> Option<BeatGrid> {
        let segments: Vec<GridSegment> = segments
            .into_iter()
            .filter(|s| {
                s.beats > 0 && s.period_s.is_finite() && s.period_s > 0.0 && s.start_s.is_finite()
            })
            .collect();
        (!segments.is_empty()).then_some(BeatGrid {
            segments,
            beats_per_bar: beats_per_bar.max(1),
            one_beat,
        })
    }

    /// The segment in force at `time_s`, and how many beats come before it.
    /// Before the first beat that is the first segment; after the last beat,
    /// the last.
    fn segment_at(&self, time_s: f64) -> (&GridSegment, f64) {
        let mut before = 0.0;
        let last = self.segments.len() - 1;
        for (i, segment) in self.segments.iter().enumerate() {
            if time_s < segment.end_s() || i == last {
                return (segment, before);
            }
            before += segment.beats as f64;
        }
        unreachable!("a grid has at least one segment")
    }

    /// Where `time_s` falls on the grid, counted in beats: 3.5 is half-way
    /// between beat 3 and beat 4. Negative before the first beat; the last
    /// tempo carries on past the last beat.
    pub fn beat_position(&self, time_s: f64) -> f64 {
        let (segment, before) = self.segment_at(time_s);
        before + (time_s - segment.start_s) / segment.period_s
    }

    /// The time of a position counted in beats: the reverse of
    /// [`BeatGrid::beat_position`].
    pub fn time_at(&self, beats: f64) -> f64 {
        let mut before = 0.0;
        let last = self.segments.len() - 1;
        for (i, segment) in self.segments.iter().enumerate() {
            if beats < before + segment.beats as f64 || i == last {
                return segment.start_s + (beats - before) * segment.period_s;
            }
            before += segment.beats as f64;
        }
        unreachable!("a grid has at least one segment")
    }

    /// Length of a beat at `time_s`, in seconds.
    pub fn period_at(&self, time_s: f64) -> f64 {
        self.segment_at(time_s).0.period_s
    }

    /// Position within the bar at `time_s`, in beats: 0 on the ONE, up to
    /// (not including) `beats_per_bar`.
    pub fn bar_position(&self, time_s: f64) -> f64 {
        (self.beat_position(time_s) - self.one_beat as f64).rem_euclid(self.beats_per_bar as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two_tempi() -> BeatGrid {
        BeatGrid::new(
            vec![
                GridSegment { start_s: 1.0, period_s: 0.5, beats: 8 }, // beats at 1.0 … 4.5
                GridSegment { start_s: 5.0, period_s: 1.0, beats: 4 }, // 5, 6, 7, 8
            ],
            4,
            2,
        )
        .unwrap()
    }

    #[test]
    fn beat_positions_run_across_segments() {
        let grid = two_tempi();
        assert_eq!(grid.beat_position(1.0), 0.0);
        assert_eq!(grid.beat_position(1.25), 0.5);
        assert_eq!(grid.beat_position(0.5), -1.0);
        assert_eq!(grid.beat_position(5.5), 8.5);
        assert_eq!(grid.beat_position(10.0), 13.0);
        assert_eq!(grid.period_at(2.0), 0.5);
        assert_eq!(grid.period_at(7.0), 1.0);
        assert_eq!(grid.period_at(-3.0), 0.5);
    }

    #[test]
    fn time_at_reverses_beat_position() {
        let grid = two_tempi();
        for time in [-0.7, 1.0, 2.2, 4.99, 5.0, 6.3, 12.0] {
            let back = grid.time_at(grid.beat_position(time));
            assert!((back - time).abs() < 1e-9, "{time} came back as {back}");
        }
    }

    #[test]
    fn bars_count_from_the_one() {
        let grid = two_tempi(); // the ONE is beat 2, at 2.0 s
        assert_eq!(grid.bar_position(2.0), 0.0);
        assert_eq!(grid.bar_position(2.75), 1.5);
        assert_eq!(grid.bar_position(1.0), 2.0);
        assert_eq!(grid.bar_position(4.0), 0.0);
    }

    #[test]
    fn a_grid_needs_a_beat() {
        assert!(BeatGrid::new(vec![], 4, 0).is_none());
        let empty = GridSegment { start_s: 0.0, period_s: 0.5, beats: 0 };
        assert!(BeatGrid::new(vec![empty], 4, 0).is_none());
        let bad = GridSegment { start_s: 0.0, period_s: 0.0, beats: 9 };
        assert!(BeatGrid::new(vec![bad], 4, 0).is_none());
        // A tempo of 0 BPM gives a beat that never ends.
        for period_s in [f64::INFINITY, f64::NAN, -0.5] {
            let bad = GridSegment { start_s: 0.0, period_s, beats: 9 };
            assert!(BeatGrid::new(vec![bad], 4, 0).is_none(), "{period_s}");
        }
        let bad = GridSegment { start_s: f64::NAN, period_s: 0.5, beats: 9 };
        assert!(BeatGrid::new(vec![bad], 4, 0).is_none());
    }
}
