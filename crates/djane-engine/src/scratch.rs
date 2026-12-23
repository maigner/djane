//! A hand on the record: the path a controller (the mouse, later a touch
//! pad) wants the playhead to take, replayed smoothly on the audio thread.
//!
//! A controller reports where the playhead should be a few dozen times a
//! second, at uneven moments. Jumping the playhead to each report would
//! sound like a zipper. Instead each report carries the controller's own
//! time, and the path through the reports is replayed a fixed, short delay
//! later: by the time a stretch of the path is needed, both its ends are
//! known, and the playhead can glide along it. The price is that delay
//! between the hand and the sound.

/// Reports kept; more than a controller sends within the delay.
const CAPACITY: usize = 64;

#[derive(Clone, Copy, Debug)]
struct Point {
    /// Controller time, in seconds.
    time_s: f64,
    /// Where the playhead should be at that time, in seconds of track.
    position_s: f64,
}

/// The reports that have not been played through yet, oldest first.
#[derive(Clone, Debug)]
pub struct Hand {
    points: [Point; CAPACITY],
    len: usize,
    /// Controller time = engine time − `shift_s`.
    shift_s: f64,
}

impl Hand {
    /// The hand comes down at controller time `at_s` with the playhead at
    /// `position_s`. `now_s` is the engine's time at this moment, and
    /// `delay_s` how much later than reported the path is replayed.
    pub fn grab(at_s: f64, position_s: f64, now_s: f64, delay_s: f64) -> Hand {
        let first = Point { time_s: at_s, position_s };
        Hand { points: [first; CAPACITY], len: 1, shift_s: now_s - at_s + delay_s.max(0.0) }
    }

    /// The hand reports a new place for the playhead. Reports must come in
    /// order of time; one that is not later than the last replaces it.
    pub fn move_to(&mut self, at_s: f64, position_s: f64) {
        let point = Point { time_s: at_s, position_s };
        if at_s <= self.points[self.len - 1].time_s {
            self.points[self.len - 1].position_s = position_s;
            return;
        }
        if self.len == CAPACITY {
            self.points.copy_within(1.., 0);
            self.len -= 1;
        }
        self.points[self.len] = point;
        self.len += 1;
    }

    /// Where the playhead should be at engine time `now_s`: on the straight
    /// line between the two reports either side of that moment; at the last
    /// report once the path has run out (the hand is holding still).
    pub fn position_at(&mut self, now_s: f64) -> f64 {
        let time_s = now_s - self.shift_s;
        // Reports that lie wholly in the past are done with.
        while self.len >= 2 && self.points[1].time_s <= time_s {
            self.points.copy_within(1..self.len, 0);
            self.len -= 1;
        }
        let from = self.points[0];
        if self.len < 2 || time_s <= from.time_s {
            return from.position_s;
        }
        let to = self.points[1];
        let along = (time_s - from.time_s) / (to.time_s - from.time_s);
        from.position_s + (to.position_s - from.position_s) * along
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_path_is_replayed_a_delay_later() {
        // Grabbed at controller time 10.0 with the playhead at 50 s; the
        // engine's clock reads 3.0 at that moment; delay 0.03 s.
        let mut hand = Hand::grab(10.0, 50.0, 3.0, 0.03);
        hand.move_to(10.02, 50.1);
        hand.move_to(10.04, 50.0);

        let at = |hand: &mut Hand, now: f64| (hand.position_at(now) * 1e6).round() / 1e6;
        assert_eq!(at(&mut hand, 3.0), 50.0, "holding where it was grabbed");
        assert_eq!(at(&mut hand, 3.03), 50.0, "the path starts after the delay");
        assert_eq!(at(&mut hand, 3.04), 50.05, "half-way along the first stretch");
        assert_eq!(at(&mut hand, 3.05), 50.1);
        assert_eq!(at(&mut hand, 3.06), 50.05, "and back along the second");
        assert_eq!(at(&mut hand, 3.07), 50.0);
        assert_eq!(at(&mut hand, 9.0), 50.0, "holding at the last report");
    }

    #[test]
    fn late_and_out_of_order_reports_are_coped_with() {
        let mut hand = Hand::grab(0.0, 1.0, 0.0, 0.01);
        hand.move_to(0.1, 2.0);
        // The same moment again: the newer place counts.
        hand.move_to(0.1, 3.0);
        assert_eq!(hand.position_at(0.11), 3.0);
        // A report from the past does the same to the last one.
        hand.move_to(0.05, 4.0);
        assert_eq!(hand.position_at(0.2), 4.0);
    }

    #[test]
    fn more_reports_than_fit_push_the_oldest_out() {
        let mut hand = Hand::grab(0.0, 0.0, 0.0, 0.0);
        for n in 1..=200 {
            hand.move_to(n as f64 * 0.001, n as f64);
        }
        // Still in order and usable: the newest report is the last.
        assert_eq!(hand.position_at(1.0), 200.0);
    }
}
