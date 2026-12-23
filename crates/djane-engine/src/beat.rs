//! What the engine tells the outside about its decks' beats, for a clock
//! that wants to run in step with them: where each deck is on its beat
//! grid, how fast its beats come, and the moment that will be heard.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Instant;

/// Nanoseconds on the clock that beat reports are stamped with: one
/// steady clock for the whole program, starting near zero.
pub fn now_ns() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

/// One deck's beat, at the moment a [`BeatReport`] is for.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DeckBeat {
    /// Where the deck is, in beats from a ONE of its grid: 5.25 is a
    /// quarter of the way from the second beat of the second bar (in 4/4)
    /// to the third.
    pub beat: f64,
    /// How fast its beats come as it plays now, in beats per second.
    pub beats_per_second: f64,
    /// Beats in a bar; 0 for a deck without a beat grid.
    pub beats_per_bar: u32,
    /// Whether the deck is playing under its motor (not paused, not in a
    /// hand): only then is its beat something to keep in step with.
    pub steady: bool,
}

/// Both decks' beats at one moment.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BeatReport {
    /// When the positions in this report are heard, on the clock of
    /// [`now_ns`]. Only meaningful if `timed`.
    pub at_ns: u64,
    /// Whether the engine runs on an output device and so knows `at_ns`.
    pub timed: bool,
    /// Where the crossfader is: 0 is deck A, 1 is deck B.
    pub crossfader: f32,
    pub decks: [DeckBeat; 2],
}

const WORDS_PER_DECK: usize = 3;
const STEADY_BIT: u64 = 1 << 32;

/// The latest [`BeatReport`], written by the audio thread and read by
/// anyone, neither waiting for the other.
#[derive(Default)]
pub struct BeatFeed {
    /// Odd while a report is being written; changes with every report.
    sequence: AtomicU64,
    at_ns: AtomicU64,
    timed_and_crossfader: AtomicU64,
    decks: [[AtomicU64; WORDS_PER_DECK]; 2],
    /// Reports written, for readers that want to know about new ones.
    count: AtomicU32,
}

impl BeatFeed {
    /// Put up a new report. For the one thread that writes.
    pub(crate) fn write(&self, report: &BeatReport) {
        self.sequence.fetch_add(1, Ordering::SeqCst);
        self.at_ns.store(report.at_ns, Ordering::SeqCst);
        let word = (report.timed as u64) << 32 | report.crossfader.to_bits() as u64;
        self.timed_and_crossfader.store(word, Ordering::SeqCst);
        for (deck, words) in report.decks.iter().zip(&self.decks) {
            words[0].store(deck.beat.to_bits(), Ordering::SeqCst);
            words[1].store(deck.beats_per_second.to_bits(), Ordering::SeqCst);
            let flags = if deck.steady { STEADY_BIT } else { 0 };
            words[2].store(deck.beats_per_bar as u64 | flags, Ordering::SeqCst);
        }
        self.count.fetch_add(1, Ordering::SeqCst);
        self.sequence.fetch_add(1, Ordering::SeqCst);
    }

    /// The latest report, whole: never half of one and half of the next.
    pub fn read(&self) -> BeatReport {
        loop {
            let before = self.sequence.load(Ordering::SeqCst);
            if before % 2 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let word = self.timed_and_crossfader.load(Ordering::SeqCst);
            let mut report = BeatReport {
                at_ns: self.at_ns.load(Ordering::SeqCst),
                timed: word >> 32 != 0,
                crossfader: f32::from_bits(word as u32),
                decks: [DeckBeat::default(); 2],
            };
            for (deck, words) in report.decks.iter_mut().zip(&self.decks) {
                let last = words[2].load(Ordering::SeqCst);
                *deck = DeckBeat {
                    beat: f64::from_bits(words[0].load(Ordering::SeqCst)),
                    beats_per_second: f64::from_bits(words[1].load(Ordering::SeqCst)),
                    beats_per_bar: last as u32,
                    steady: last & STEADY_BIT != 0,
                };
            }
            if self.sequence.load(Ordering::SeqCst) == before {
                return report;
            }
        }
    }

    /// How many reports have been put up so far.
    pub fn count(&self) -> u32 {
        self.count.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn report(n: u64) -> BeatReport {
        let deck = |k: u64| DeckBeat {
            beat: (n * 10 + k) as f64 + 0.25,
            beats_per_second: n as f64 / 7.0,
            beats_per_bar: (n % 7) as u32,
            steady: n.is_multiple_of(2),
        };
        BeatReport { at_ns: n, timed: n.is_multiple_of(3), crossfader: n as f32 / 8.0, decks: [deck(1), deck(2)] }
    }

    #[test]
    fn a_report_comes_back_as_it_went_in() {
        let feed = BeatFeed::default();
        assert_eq!(feed.read(), BeatReport::default());
        for n in [1, 2, 3, 600] {
            feed.write(&report(n));
            assert_eq!(feed.read(), report(n));
        }
        assert_eq!(feed.count(), 4);
    }

    #[test]
    fn a_reader_never_sees_parts_of_two_reports() {
        let feed = Arc::new(BeatFeed::default());
        feed.write(&report(1));
        let writer = {
            let feed = feed.clone();
            std::thread::spawn(move || {
                for n in 2..200_000u64 {
                    feed.write(&report(n));
                }
            })
        };
        let mut seen = 0u64;
        while !writer.is_finished() {
            let read = feed.read();
            // Every field of a report follows from its time stamp.
            assert_eq!(read, report(read.at_ns));
            assert!(read.at_ns >= seen, "reports do not go backward");
            seen = read.at_ns;
        }
        writer.join().unwrap();
        assert_eq!(feed.read(), report(199_999));
    }

    #[test]
    fn the_clock_runs_forward() {
        let first = now_ns();
        std::thread::sleep(std::time::Duration::from_millis(2));
        assert!(now_ns() - first >= 2_000_000);
    }
}
