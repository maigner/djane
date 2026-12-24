//! The beat grid of a track: where its beats are, and which of them is the
//! first of a bar.

use serde::{Deserialize, Serialize};

/// A stretch of the track with a steady tempo. Its beats are at
/// `start_s + n · 60 / bpm` for `n` in `0..beats`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TempoSegment {
    /// Time of the segment's first beat, in seconds from the start of the track.
    pub start_s: f64,
    pub bpm: f64,
    /// Number of beats in the segment.
    pub beats: u32,
}

impl TempoSegment {
    pub fn period_s(&self) -> f64 {
        60.0 / self.bpm
    }

    pub fn beat_time(&self, n: u32) -> f64 {
        self.start_s + n as f64 * self.period_s()
    }

    /// Time just after the segment's last beat has run its length.
    fn end_s(&self) -> f64 {
        self.start_s + self.beats as f64 * self.period_s()
    }
}

/// All beats of a track: one segment for a steady track, several for a track
/// whose tempo changes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TempoMap {
    pub segments: Vec<TempoSegment>,
}

impl TempoMap {
    /// A steady grid over a whole track: beats every 60/bpm seconds, one of
    /// them at `anchor_s`, covering 0..`duration_s`.
    pub fn steady(bpm: f64, anchor_s: f64, duration_s: f64) -> TempoMap {
        TempoMap { segments: vec![segment_between(bpm, anchor_s, 0.0, duration_s)] }
    }

    pub fn is_empty(&self) -> bool {
        self.segments.iter().all(|s| s.beats == 0)
    }

    pub fn beat_count(&self) -> usize {
        self.segments.iter().map(|s| s.beats as usize).sum()
    }

    /// The track's tempo as one number: that of the segment with most beats.
    pub fn bpm(&self) -> f64 {
        self.segments.iter().max_by_key(|s| s.beats).map_or(0.0, |s| s.bpm)
    }

    /// Times of all beats, in order.
    pub fn beat_times(&self) -> impl Iterator<Item = f64> + '_ {
        self.segments.iter().flat_map(|s| (0..s.beats).map(|n| s.beat_time(n)))
    }

    /// Time of the beat with running number `index`, if there is one.
    pub fn beat_time(&self, index: usize) -> Option<f64> {
        let mut remaining = index;
        for segment in &self.segments {
            if remaining < segment.beats as usize {
                return Some(segment.beat_time(remaining as u32));
            }
            remaining -= segment.beats as usize;
        }
        None
    }

    /// Running number of the beat nearest to `time_s`.
    pub fn nearest_beat(&self, time_s: f64) -> Option<usize> {
        let position = self.beat_position(time_s)?;
        let last = self.beat_count().checked_sub(1)?;
        Some((position.round().max(0.0) as usize).min(last))
    }

    /// Running number of the beat nearest to `time_s`, counting on beyond
    /// both ends of the grid at the tempo there: −1 is where a beat before
    /// the first would be.
    pub fn beat_number(&self, time_s: f64) -> Option<i64> {
        self.beat_position(time_s).filter(|p| p.is_finite()).map(|p| p.round() as i64)
    }

    /// Running number of a beat of the grid that is a ONE, given that the
    /// beat nearest to `one_s` is one (also if that lies outside the grid:
    /// then a ONE whole bars from it is taken).
    pub fn one_within(&self, one_s: f64, beats_per_bar: u32) -> Option<usize> {
        let last = self.beat_count().checked_sub(1)? as i64;
        let per_bar = beats_per_bar.max(1) as i64;
        let mut beat = self.beat_number(one_s)?;
        if beat < 0 {
            beat += (-beat + per_bar - 1) / per_bar * per_bar;
        }
        if beat > last {
            beat -= (beat - last + per_bar - 1) / per_bar * per_bar;
        }
        // A grid shorter than a bar may have no ONE in it at all.
        Some(beat.clamp(0, last) as usize)
    }

    /// Where `time_s` falls on the grid, counted in beats: 3.5 is half-way
    /// between beat 3 and beat 4. Before the first beat it is negative. The
    /// last segment's tempo carries on past the last beat.
    pub fn beat_position(&self, time_s: f64) -> Option<f64> {
        let mut before = 0usize;
        let count = self.segments.iter().filter(|s| s.beats > 0).count();
        let mut seen = 0;
        for segment in self.segments.iter().filter(|s| s.beats > 0) {
            seen += 1;
            if time_s < segment.end_s() || seen == count {
                return Some(before as f64 + (time_s - segment.start_s) / segment.period_s());
            }
            before += segment.beats as usize;
        }
        None
    }

    /// The tempo at a point in the track.
    pub fn bpm_at(&self, time_s: f64) -> f64 {
        let mut playable = self.segments.iter().filter(|s| s.beats > 0);
        playable
            .find(|s| time_s < s.end_s())
            .or_else(|| self.segments.iter().rfind(|s| s.beats > 0))
            .map_or(0.0, |s| s.bpm)
    }

    /// Move every beat by `seconds`.
    pub fn shift(&mut self, seconds: f64) {
        for segment in &mut self.segments {
            segment.start_s += seconds;
        }
    }

    /// Twice as many beats: an extra beat half-way between each two.
    pub fn double(&mut self) {
        for segment in &mut self.segments {
            segment.bpm *= 2.0;
            segment.beats *= 2;
        }
    }

    /// Half as many beats: every second beat is dropped, the first of each
    /// segment kept.
    pub fn halve(&mut self) {
        for segment in &mut self.segments {
            segment.bpm /= 2.0;
            segment.beats = segment.beats.div_ceil(2);
        }
    }
}

/// A steady segment with a beat at `anchor_s`, holding the beats that fall
/// in `from_s..to_s`.
pub fn segment_between(bpm: f64, anchor_s: f64, from_s: f64, to_s: f64) -> TempoSegment {
    let period = 60.0 / bpm;
    // The first beat at or after `from_s` (a hair of tolerance for rounding).
    let first = ((from_s - anchor_s) / period - 1e-9).ceil();
    let start_s = anchor_s + first * period;
    let beats = ((to_s - start_s) / period - 1e-9).ceil().max(0.0) as u32;
    TempoSegment { start_s, bpm, beats }
}

/// Which beats start a bar.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BarGrid {
    pub beats_per_bar: u32,
    /// Time of a beat that is the ONE of a bar.
    pub one_s: f64,
    /// Set once the user has corrected the grid; analysis then leaves the
    /// tempo and the ONE alone.
    #[serde(default)]
    pub edited_by_user: bool,
}

impl BarGrid {
    /// Position within the bar of the beat with running number `beat`:
    /// 0 for the ONE, up to `beats_per_bar − 1`.
    pub fn beat_in_bar(&self, tempo: &TempoMap, beat: usize) -> u32 {
        let per_bar = self.beats_per_bar.max(1) as i64;
        let one = tempo.beat_number(self.one_s).unwrap_or(0);
        (beat as i64 - one).rem_euclid(per_bar) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn a_steady_grid_covers_the_track_from_its_first_beat_on() {
        // 120 BPM with a beat at 10.25 s: beats at 0.25, 0.75, … up to 59.75.
        let map = TempoMap::steady(120.0, 10.25, 60.0);
        let s = &map.segments[0];
        assert!(close(s.start_s, 0.25), "{}", s.start_s);
        assert_eq!(s.beats, 120);
        assert!(close(map.beat_times().last().unwrap(), 59.75));
        assert_eq!(map.bpm(), 120.0);
    }

    #[test]
    fn a_beat_exactly_at_the_start_is_included() {
        let map = TempoMap::steady(120.0, 2.0, 10.0);
        assert!(close(map.segments[0].start_s, 0.0));
        assert_eq!(map.beat_count(), 20);
    }

    fn two_tempi() -> TempoMap {
        TempoMap {
            segments: vec![
                TempoSegment { start_s: 1.0, bpm: 120.0, beats: 8 }, // 1.0 … 4.5
                TempoSegment { start_s: 5.0, bpm: 60.0, beats: 4 },  // 5, 6, 7, 8
            ],
        }
    }

    #[test]
    fn beats_are_numbered_across_segments() {
        let map = two_tempi();
        assert_eq!(map.beat_count(), 12);
        assert!(close(map.beat_time(0).unwrap(), 1.0));
        assert!(close(map.beat_time(7).unwrap(), 4.5));
        assert!(close(map.beat_time(8).unwrap(), 5.0));
        assert!(close(map.beat_time(11).unwrap(), 8.0));
        assert_eq!(map.beat_time(12), None);
        assert_eq!(map.bpm(), 120.0);
        assert_eq!(map.bpm_at(2.0), 120.0);
        assert_eq!(map.bpm_at(6.0), 60.0);
        assert_eq!(map.bpm_at(100.0), 60.0);
    }

    #[test]
    fn beat_position_and_nearest_beat() {
        let map = two_tempi();
        assert!(close(map.beat_position(1.0).unwrap(), 0.0));
        assert!(close(map.beat_position(1.25).unwrap(), 0.5));
        assert!(close(map.beat_position(0.5).unwrap(), -1.0));
        assert!(close(map.beat_position(5.5).unwrap(), 8.5));
        assert!(close(map.beat_position(10.0).unwrap(), 13.0));
        assert_eq!(map.nearest_beat(0.0), Some(0));
        assert_eq!(map.nearest_beat(1.3), Some(1));
        assert_eq!(map.nearest_beat(6.4), Some(9));
        assert_eq!(map.nearest_beat(99.0), Some(11));
        assert_eq!(TempoMap::default().nearest_beat(1.0), None);
    }

    #[test]
    fn shifting_doubling_and_halving() {
        let mut map = TempoMap::steady(100.0, 0.0, 6.0); // beats every 0.6 s: 10 of them
        assert_eq!(map.beat_count(), 10);
        map.shift(0.1);
        assert!(close(map.beat_time(0).unwrap(), 0.1));
        map.double();
        assert_eq!((map.bpm(), map.beat_count()), (200.0, 20));
        assert!(close(map.beat_time(1).unwrap(), 0.4));
        map.halve();
        map.halve();
        assert_eq!((map.bpm(), map.beat_count()), (50.0, 5));
        assert!(close(map.beat_time(1).unwrap(), 1.3));
    }

    #[test]
    fn bars_count_from_the_one() {
        let tempo = TempoMap::steady(120.0, 0.0, 10.0);
        // The ONE is the beat at 1.0 s, which is beat number 2.
        let bars = BarGrid { beats_per_bar: 4, one_s: 1.02, edited_by_user: false };
        let in_bar: Vec<u32> = (0..8).map(|b| bars.beat_in_bar(&tempo, b)).collect();
        assert_eq!(in_bar, [2, 3, 0, 1, 2, 3, 0, 1]);
    }
}
