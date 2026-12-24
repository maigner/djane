//! The MIDI clock as arithmetic: when each tick is due, so that a sampler
//! following the ticks plays in step with the master deck. No MIDI and no
//! real time in here; [`crate::clock_out`] runs it against both.
//!
//! The clock is an oscillator of its own. Its tempo is the master deck's,
//! which is known exactly from the beat grid and the deck's speed, and its
//! ticks are steered gently onto the deck's beats. So the ticks stay even
//! whatever the timing of the reports they are steered by, and nothing a DJ
//! does to a deck (pause, seek, scratch) makes the clock jump or stop.

use djane_engine::{BeatReport, DeckId};

pub const TICKS_PER_BEAT: i64 = 24;
/// When another deck becomes the master, the clock's tempo glides to that
/// deck's instead of jumping: this is the glide's time constant in seconds.
/// (The tempo of one and the same master is followed exactly, at once.)
const TEMPO_GLIDE_S: f64 = 0.15;
/// The glide is over when the tempo is this close, as a fraction.
const GLIDE_DONE: f64 = 0.0005;
/// How fast ticks that are off the beat are brought back onto it, as a time
/// constant in seconds, and the most the clock is sped up or slowed down
/// for it, as a fraction of its tempo.
const LOCK_S: f64 = 0.5;
const MAX_TRIM: f64 = 0.03;
/// While nothing follows the clock (the sampler has not been started), it
/// is simply put where the master's beat is when it is further off than
/// this, in beats.
const SNAP_BEATS: f64 = 0.02;
/// Tempi outside this range, in beats per second, are not followed: 30 to
/// 480 beats per minute.
const TEMPO_RANGE: (f64, f64) = (0.5, 8.0);
/// With both decks playing, the clock goes over to deck A when the
/// crossfader is below the first of these and to deck B when it is above
/// the second; in between it stays with the deck it follows. A crossfader
/// on a controller comes in steps and may flicker by one of them: resting
/// near the middle, it must not send the clock from deck to deck.
const FADER_SWITCH: (f32, f32) = (0.45, 0.55);

/// Which deck the clock follows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MasterChoice {
    /// The playing deck that the crossfader favours.
    #[default]
    Auto,
    Deck(DeckId),
}

/// What the sampler has been told.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Transport {
    #[default]
    Stopped,
    /// Start will be sent just before the master's next ONE.
    Armed,
    Running,
}

/// A message for the sampler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Message {
    Tick,
    Start,
    Stop,
}

impl Message {
    pub fn byte(self) -> u8 {
        match self {
            Message::Tick => 0xF8,
            Message::Start => 0xFA,
            Message::Stop => 0xFC,
        }
    }
}

#[derive(Debug, Default)]
pub struct Clock {
    pub master_choice: MasterChoice,
    /// How much later than its beat is heard a tick goes out, in
    /// nanoseconds; negative for earlier.
    pub offset_ns: i64,

    /// Beats per second; zero until a deck has given a tempo.
    tempo: f64,
    /// The tempo with the trim that brings the ticks onto the beat.
    rate: f64,
    /// Where the clock is at `at_ns`, in beats. While the sampler is not
    /// running this is the master's beat count, so that whole bars are
    /// known; once it runs, only the fraction is kept on the master's.
    phase: f64,
    at_ns: u64,
    /// The next tick is due when the phase reaches this many 24ths.
    next_tick: i64,
    master: Option<DeckId>,
    /// The deck followed last, and whether the tempo is still gliding to
    /// its tempo from the one before.
    followed: Option<DeckId>,
    gliding: bool,
    /// Whether there was a deck to follow at the last look.
    had_master: bool,
    transport: Transport,
    /// Ticks in a bar of the master.
    bar_ticks: i64,
    steered_ns: u64,
}

impl Clock {
    /// Beats per minute, or `None` before any deck has given a tempo.
    pub fn bpm(&self) -> Option<f64> {
        (self.tempo > 0.0).then_some(self.tempo * 60.0)
    }

    /// The deck being followed right now, if any.
    pub fn master(&self) -> Option<DeckId> {
        self.master
    }

    pub fn transport(&self) -> Transport {
        self.transport
    }

    /// Start the sampler on the master's next ONE. If it is running, it is
    /// stopped first, so this also puts a sampler that has drifted off the
    /// bar back onto it. Returns what to send now.
    pub fn start(&mut self) -> Option<Message> {
        let stop = (self.transport == Transport::Running).then_some(Message::Stop);
        self.transport = Transport::Armed;
        stop
    }

    /// Stop the sampler. Returns what to send now.
    pub fn stop(&mut self) -> Option<Message> {
        self.transport = Transport::Stopped;
        Some(Message::Stop)
    }

    fn pick_master(&self, report: &BeatReport) -> Option<DeckId> {
        if !report.timed {
            return None;
        }
        let usable = |deck: DeckId| {
            let beat = &report.decks[deck.index()];
            let tempo_ok = (TEMPO_RANGE.0..=TEMPO_RANGE.1).contains(&beat.beats_per_second);
            (beat.steady && beat.beats_per_bar > 0 && tempo_ok && beat.beat.is_finite()).then_some(deck)
        };
        match self.master_choice {
            MasterChoice::Deck(deck) => usable(deck),
            MasterChoice::Auto => match (usable(DeckId::A), usable(DeckId::B)) {
                (Some(_), Some(_)) => Some(if report.crossfader < FADER_SWITCH.0 {
                    DeckId::A
                } else if report.crossfader > FADER_SWITCH.1 {
                    DeckId::B
                } else {
                    // Around the middle: stay with the deck being followed;
                    // with none yet, the side the crossfader leans to.
                    self.master.unwrap_or(if report.crossfader > 0.5 { DeckId::B } else { DeckId::A })
                }),
                (a, b) => a.or(b),
            },
        }
    }

    fn advance(&mut self, now_ns: u64) {
        if now_ns > self.at_ns {
            self.phase += self.rate * (now_ns - self.at_ns) as f64 / 1e9;
            self.at_ns = now_ns;
        }
    }

    /// Take in the engine's latest report: follow the master's tempo and
    /// steer the ticks toward its beats. Call often, at least once a tick.
    pub fn steer(&mut self, report: &BeatReport, now_ns: u64) {
        self.advance(now_ns);
        let since_s = now_ns.saturating_sub(self.steered_ns) as f64 / 1e9;
        self.steered_ns = now_ns;

        self.master = self.pick_master(report);
        let had_master = std::mem::replace(&mut self.had_master, self.master.is_some());
        let Some(master) = self.master else {
            // Nothing to follow: carry on at the tempo there was.
            self.rate = self.tempo;
            return;
        };
        let deck = &report.decks[master.index()];
        self.bar_ticks = deck.beats_per_bar as i64 * TICKS_PER_BEAT;

        // Another deck to follow, or the same one back after a while with
        // none (stopped, and perhaps given another track meanwhile): its
        // tempo is glided to, not jumped to. A sampler would stumble.
        let first = self.tempo == 0.0;
        if self.followed.replace(master) != Some(master) || !had_master {
            self.gliding = !first;
        }
        if self.gliding {
            let weight = 1.0 - (-since_s / TEMPO_GLIDE_S).exp();
            self.tempo += (deck.beats_per_second - self.tempo) * weight;
            self.gliding = (self.tempo / deck.beats_per_second - 1.0).abs() > GLIDE_DONE;
        } else {
            self.tempo = deck.beats_per_second;
        }

        // The master's beat at the moment whose tick goes out now.
        let heard_ns = (now_ns as i64).saturating_sub(self.offset_ns);
        let beat = deck.beat + (heard_ns - report.at_ns as i64) as f64 / 1e9 * deck.beats_per_second;
        let mut off = beat - self.phase;
        if self.transport == Transport::Running {
            // The sampler counts the ticks: none may be added or left out.
            // The nearest beat is as good as the right one.
            off -= off.round();
        } else if first || off.abs() > SNAP_BEATS {
            self.phase = beat;
            self.next_tick = (beat * TICKS_PER_BEAT as f64).ceil() as i64;
            off = 0.0;
        }
        let trim = (off / (LOCK_S * self.tempo)).clamp(-MAX_TRIM, MAX_TRIM);
        self.rate = self.tempo * (1.0 + trim);
    }

    /// When the next tick is due, or `None` while there is no tempo. This
    /// may be in the past: a tick that is overdue still knows when it
    /// should have gone.
    pub fn next_due_ns(&self) -> Option<u64> {
        if self.rate <= 0.0 {
            return None;
        }
        let beats = self.next_tick as f64 / TICKS_PER_BEAT as f64 - self.phase;
        let due_ns = self.at_ns as f64 + beats / self.rate * 1e9;
        Some(due_ns.max(0.0) as u64)
    }

    /// The next tick's time has come: what to send, in order.
    pub fn tick(&mut self) -> [Option<Message>; 2] {
        let Some(due_ns) = self.next_due_ns() else {
            return [None; 2];
        };
        // The clock is at this tick's place at the time the tick was due,
        // whenever it is really sent. Taking the time of sending instead
        // would push every later tick back by as much as this one is late.
        self.phase = self.next_tick as f64 / TICKS_PER_BEAT as f64;
        self.at_ns = due_ns;
        self.next_tick += 1;

        // Start goes out a tick ahead of the ONE: a sampler starts on the
        // first tick after it.
        let one_is_next = self.bar_ticks > 0 && self.next_tick.rem_euclid(self.bar_ticks) == 0;
        if self.transport == Transport::Armed && self.master.is_some() && one_is_next {
            self.transport = Transport::Running;
            return [Some(Message::Tick), Some(Message::Start)];
        }
        [Some(Message::Tick), None]
    }

    /// The clock could not run for a while (the computer was busy or
    /// asleep): leave out the ticks that are overdue instead of sending
    /// them all at once.
    ///
    /// A running sampler counts the ticks it gets, so what is left out for
    /// it is a whole number of bars: it stands still for that long and
    /// then goes on where it would be, on the beat and on the bar.
    pub fn skip_to(&mut self, now_ns: u64) {
        self.advance(now_ns);
        let next = (self.phase * TICKS_PER_BEAT as f64).ceil() as i64;
        if self.transport == Transport::Running {
            let cycle = if self.bar_ticks > 0 { self.bar_ticks } else { TICKS_PER_BEAT };
            let left_out = (next - self.next_tick).max(0);
            self.next_tick += (left_out + cycle - 1) / cycle * cycle;
        } else {
            self.next_tick = next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use djane_engine::DeckBeat;

    const A: DeckId = DeckId::A;
    const B: DeckId = DeckId::B;
    const MS: u64 = 1_000_000;
    const S: u64 = 1_000_000_000;

    /// A deck playing steadily: on its ONE at `one_ns`, `bps` beats a second.
    #[derive(Clone, Copy)]
    struct Playing {
        one_ns: u64,
        bps: f64,
    }

    impl Playing {
        fn beat_at(&self, ns: u64) -> f64 {
            (ns as f64 - self.one_ns as f64) / 1e9 * self.bps
        }

        fn at(&self, ns: u64) -> DeckBeat {
            DeckBeat { beat: self.beat_at(ns), beats_per_second: self.bps, beats_per_bar: 4, steady: true }
        }
    }

    /// The report the engine would put up at `now`, for audio heard `ahead`
    /// later, as buffers are.
    fn report(a: Option<Playing>, b: Option<Playing>, now: u64, ahead: u64, crossfader: f32) -> BeatReport {
        let at_ns = now + ahead;
        let deck = |p: Option<Playing>| p.map(|p| p.at(at_ns)).unwrap_or_default();
        BeatReport { at_ns, timed: true, crossfader, decks: [deck(a), deck(b)] }
    }

    /// Run the clock from `from` to `to` the way its thread does, steering
    /// by `reports` every 5 ms. Returns what was sent and when.
    fn run(
        clock: &mut Clock,
        from: u64,
        to: u64,
        mut reports: impl FnMut(u64) -> BeatReport,
    ) -> Vec<(u64, Message)> {
        let mut sent = Vec::new();
        let mut now = from;
        while now < to {
            clock.steer(&reports(now), now);
            let wake = now + 5 * MS;
            match clock.next_due_ns() {
                Some(due) if due <= wake => {
                    now = due.max(now);
                    sent.extend(clock.tick().into_iter().flatten().map(|m| (now, m)));
                }
                _ => now = wake,
            }
        }
        sent
    }

    fn ticks(sent: &[(u64, Message)]) -> Vec<u64> {
        sent.iter().filter(|(_, m)| *m == Message::Tick).map(|(t, _)| *t).collect()
    }

    /// The largest and smallest gap between ticks, in seconds.
    fn gaps(ticks: &[u64]) -> (f64, f64) {
        let gaps = ticks.windows(2).map(|w| (w[1] - w[0]) as f64 / 1e9);
        gaps.fold((f64::MAX, 0.0), |(min, max), g| (min.min(g), max.max(g)))
    }

    /// How far a tick at `ns` is from a beat of `deck`, in seconds.
    fn off_beat_s(deck: &Playing, ns: u64) -> f64 {
        let beats = deck.beat_at(ns) * TICKS_PER_BEAT as f64;
        (beats - beats.round()) / TICKS_PER_BEAT as f64 / deck.bps
    }

    #[test]
    fn no_ticks_before_a_deck_gives_a_tempo() {
        let mut clock = Clock::default();
        let sent = run(&mut clock, 0, S, |now| report(None, None, now, 12 * MS, 0.5));
        assert!(sent.is_empty());
        assert_eq!(clock.bpm(), None);
        assert_eq!(clock.master(), None);

        // A report without a time (no output device) is not followed.
        let deck = Playing { one_ns: 0, bps: 2.0 };
        let sent = run(&mut clock, S, 2 * S, |now| BeatReport {
            timed: false,
            ..report(Some(deck), None, now, 0, 0.5)
        });
        assert!(sent.is_empty());
    }

    #[test]
    fn ticks_come_24_to_the_beat_and_on_the_beat() {
        let mut clock = Clock::default();
        let deck = Playing { one_ns: 300 * MS, bps: 2.1 }; // 126 BPM
        let sent = run(&mut clock, S, 11 * S, |now| report(Some(deck), None, now, 12 * MS, 0.5));
        let ticks = ticks(&sent);

        assert_eq!(clock.master(), Some(A));
        assert!((clock.bpm().unwrap() - 126.0).abs() < 1e-9);
        // Ten seconds at 2.1 beats a second.
        assert!((ticks.len() as i64 - 504).abs() <= 1, "{}", ticks.len());
        let (shortest, longest) = gaps(&ticks);
        let nominal = 1.0 / 2.1 / 24.0;
        assert!((shortest - nominal).abs() < 2e-9 && (longest - nominal).abs() < 2e-9);
        for tick in &ticks {
            assert!(off_beat_s(&deck, *tick).abs() < 1e-6, "a tick {} s off", off_beat_s(&deck, *tick));
        }
    }

    #[test]
    fn the_offset_moves_the_ticks_against_the_beat() {
        for offset_ms in [-20i64, 35] {
            let mut clock = Clock { offset_ns: offset_ms * MS as i64, ..Default::default() };
            let deck = Playing { one_ns: 0, bps: 2.0 };
            let sent = run(&mut clock, S, 3 * S, |now| report(Some(deck), None, now, 12 * MS, 0.5));
            for tick in ticks(&sent) {
                // Each tick is as late as asked: taken back, it is on the beat.
                let moved_back = (tick as i64 - offset_ms * MS as i64) as u64;
                assert!(off_beat_s(&deck, moved_back).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn a_tempo_change_is_followed_and_the_ticks_stay_on_the_beat() {
        let mut clock = Clock::default();
        // At 5 s the pitch control goes from 120 to 126 BPM; the deck's
        // beat carries on from where it was.
        let before = Playing { one_ns: 0, bps: 2.0 };
        let after = Playing { one_ns: 5 * S - (10.0 / 2.1 * 1e9) as u64, bps: 2.1 };
        let deck_at = |ns: u64| if ns < 5 * S { before } else { after };
        let sent = run(&mut clock, S, 12 * S, |now| {
            // The buffer heard 12 ms from now is what the report is about.
            report(Some(deck_at(now + 12 * MS)), None, now, 12 * MS, 0.5)
        });
        let ticks = ticks(&sent);
        assert!((clock.bpm().unwrap() - 126.0).abs() < 0.01);

        // Never a gap outside what the two tempi and the trim allow.
        let (shortest, longest) = gaps(&ticks);
        assert!(shortest > 1.0 / 2.1 / 24.0 / (1.0 + MAX_TRIM) - 1e-6, "{shortest}");
        assert!(longest < 1.0 / 2.0 / 24.0 + 1e-6, "{longest}");
        // The ticks stay within a millisecond of the beat right through the
        // change (the clock hears of the new tempo 12 ms before the ears
        // do, which puts it out by that much of the difference), and are
        // back on it to 0.1 ms two seconds later.
        for tick in &ticks {
            let deck = deck_at(*tick);
            let limit = if (5 * S - 20 * MS..7 * S).contains(tick) { 1e-3 } else { 1e-4 };
            assert!(off_beat_s(&deck, *tick).abs() < limit, "{} s off", off_beat_s(&deck, *tick));
        }
    }

    #[test]
    fn reports_with_uneven_timing_do_not_shake_the_ticks() {
        let mut clock = Clock::default();
        let deck = Playing { one_ns: 0, bps: 2.1 };
        // The moment a buffer is said to be heard is up to a millisecond
        // out either way, differently every time.
        let mut seed = 12345u64;
        let sent = run(&mut clock, S, 21 * S, |now| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let wrong_by = (seed >> 33) % (2 * MS);
            let mut report = report(Some(deck), None, now, 12 * MS, 0.5);
            report.at_ns = report.at_ns + wrong_by - MS;
            report
        });
        let ticks: Vec<u64> = ticks(&sent).into_iter().filter(|t| *t > 3 * S).collect();
        let (shortest, longest) = gaps(&ticks);
        let nominal = 1.0 / 2.1 / 24.0;
        // A millisecond of error in the reports leaves under 0.05 ms in
        // the gaps between ticks, and the ticks within 0.5 ms of the beat.
        assert!(longest - nominal < 5e-5 && nominal - shortest < 5e-5, "{shortest} {longest}");
        for tick in &ticks {
            assert!(off_beat_s(&deck, *tick).abs() < 5e-4, "{} s off", off_beat_s(&deck, *tick));
        }
    }

    #[test]
    fn a_pause_or_a_scratch_leaves_the_clock_running() {
        let mut clock = Clock::default();
        let deck = Playing { one_ns: 0, bps: 2.0 };
        let sent = run(&mut clock, S, 9 * S, |now| {
            let mut report = report(Some(deck), None, now, 12 * MS, 0.5);
            // From 3 s to 6 s the deck is in a hand, going anywhere.
            if (3 * S..6 * S).contains(&now) {
                report.decks[0].steady = false;
                report.decks[0].beat = 777.7;
                report.decks[0].beats_per_second = 9.0;
            }
            report
        });
        let ticks = ticks(&sent);
        let (shortest, longest) = gaps(&ticks);
        let nominal = 1.0 / 2.0 / 24.0;
        assert!((shortest - nominal).abs() < 2e-9 && (longest - nominal).abs() < 2e-9);
        assert!((ticks.len() as i64 - 8 * 48).abs() <= 1, "{}", ticks.len());
    }

    #[test]
    fn start_goes_out_one_tick_before_the_one() {
        let mut clock = Clock::default();
        // A bar is 2 s; the ONEs are at 0.5 s, 2.5 s, 4.5 s, …
        let deck = Playing { one_ns: 500 * MS, bps: 2.0 };
        let reports = |now| report(Some(deck), None, now, 12 * MS, 0.5);

        let sent = run(&mut clock, S, 3 * S, reports);
        assert!(sent.iter().all(|(_, m)| *m == Message::Tick), "nothing but ticks until asked");
        assert_eq!(clock.transport(), Transport::Stopped);

        // Asked at 3 s: the next ONE is at 4.5 s.
        assert_eq!(clock.start(), None);
        assert_eq!(clock.transport(), Transport::Armed);
        let sent = run(&mut clock, 3 * S, 7 * S, reports);
        let starts: Vec<usize> =
            sent.iter().enumerate().filter(|(_, (_, m))| *m == Message::Start).map(|(i, _)| i).collect();
        assert_eq!(starts.len(), 1);
        let (start_ns, _) = sent[starts[0]];
        let (first_tick_ns, first) = sent[starts[0] + 1];
        assert_eq!(first, Message::Tick);
        assert!((first_tick_ns as i64 - 4500 * MS as i64).abs() < 1000, "first tick at {first_tick_ns}");
        let tick_ns = S as f64 / 48.0;
        assert!(((first_tick_ns - start_ns) as f64 - tick_ns).abs() < 1000.0, "Start a tick ahead");
        assert_eq!(clock.transport(), Transport::Running);

        // Asked again while running: Stop at once, Start before the next ONE.
        assert_eq!(clock.start(), Some(Message::Stop));
        let sent = run(&mut clock, 7 * S, 10 * S, reports);
        let start = sent.iter().position(|(_, m)| *m == Message::Start).unwrap();
        assert!((sent[start + 1].0 as i64 - 8500 * MS as i64).abs() < 1000);

        assert_eq!(clock.stop(), Some(Message::Stop));
        assert_eq!(clock.transport(), Transport::Stopped);
    }

    #[test]
    fn start_waits_for_a_deck_to_play() {
        let mut clock = Clock::default();
        let deck = Playing { one_ns: 6 * S, bps: 2.0 };
        clock.start();
        // Nothing plays for five seconds: armed, and nothing is sent.
        let sent = run(&mut clock, 0, 5 * S, |now| report(None, None, now, 12 * MS, 0.5));
        assert!(sent.is_empty());
        assert_eq!(clock.transport(), Transport::Armed);
        // The deck starts: Start comes before its first ONE from then on.
        let sent = run(&mut clock, 5 * S, 9 * S, |now| report(Some(deck), None, now, 12 * MS, 0.5));
        let start = sent.iter().position(|(_, m)| *m == Message::Start).unwrap();
        assert!((sent[start + 1].0 as i64 - 6 * S as i64).abs() < 1000);
    }

    #[test]
    fn a_jump_of_the_master_is_glided_out_while_the_sampler_runs() {
        let mut clock = Clock::default();
        let deck = Playing { one_ns: 0, bps: 2.0 };
        clock.start();
        run(&mut clock, S, 4 * S, |now| report(Some(deck), None, now, 12 * MS, 0.5));
        assert_eq!(clock.transport(), Transport::Running);

        // At 4 s the DJ jumps the deck forward by 0.3 beat.
        let jumped = Playing { one_ns: deck.one_ns + 2 * S - 150 * MS, bps: 2.0 };
        let sent = run(&mut clock, 4 * S, 20 * S, |now| report(Some(jumped), None, now, 12 * MS, 0.5));
        let ticks = ticks(&sent);
        // No tick is left out or doubled: the gaps stay within the trim.
        let (shortest, longest) = gaps(&ticks);
        let nominal = 1.0 / 2.0 / 24.0;
        assert!(shortest > nominal / (1.0 + MAX_TRIM) - 1e-6, "{shortest}");
        assert!(longest < nominal + 1e-6, "{longest}");
        // 0.3 beat at 3 % of 2 beats a second takes 5 s; by 12 s it is done.
        for tick in ticks.iter().filter(|t| **t > 16 * S) {
            assert!(off_beat_s(&jumped, *tick).abs() < 1e-4, "{} s off", off_beat_s(&jumped, *tick));
        }
        // The same jump with the sampler stopped is taken at once.
        let mut clock = Clock::default();
        run(&mut clock, S, 4 * S, |now| report(Some(deck), None, now, 12 * MS, 0.5));
        let sent = run(&mut clock, 4 * S, 5 * S, |now| report(Some(jumped), None, now, 12 * MS, 0.5));
        for tick in ticks_after(&sent, 4 * S + 30 * MS) {
            assert!(off_beat_s(&jumped, tick).abs() < 1e-6);
        }
    }

    fn ticks_after(sent: &[(u64, Message)], ns: u64) -> Vec<u64> {
        ticks(sent).into_iter().filter(|t| *t > ns).collect()
    }

    #[test]
    fn the_master_is_the_deck_the_crossfader_favours() {
        let a = Playing { one_ns: 0, bps: 2.0 };
        let b = Playing { one_ns: 100 * MS, bps: 2.2 };
        let mut clock = Clock::default();

        run(&mut clock, 0, S, |now| report(Some(a), Some(b), now, 12 * MS, 0.2));
        assert_eq!(clock.master(), Some(A));
        // Dead centre: stays with A.
        run(&mut clock, S, 2 * S, |now| report(Some(a), Some(b), now, 12 * MS, 0.5));
        assert_eq!(clock.master(), Some(A));
        // Over to B: the tempo glides there, without a jump.
        let sent = run(&mut clock, 2 * S, 6 * S, |now| report(Some(a), Some(b), now, 12 * MS, 0.8));
        assert_eq!(clock.master(), Some(B));
        assert!((clock.bpm().unwrap() - 132.0).abs() < 0.01);
        let all = ticks(&sent);
        for pair in all.windows(3) {
            let (first, second) = ((pair[1] - pair[0]) as f64, (pair[2] - pair[1]) as f64);
            assert!((second / first - 1.0).abs() < 0.05, "a jump from {first} to {second} ns");
        }
        for tick in ticks_after(&sent, 5 * S) {
            assert!(off_beat_s(&b, tick).abs() < 1e-4);
        }
        // Only A playing: A, wherever the crossfader is.
        run(&mut clock, 6 * S, 7 * S, |now| report(Some(a), None, now, 12 * MS, 0.8));
        assert_eq!(clock.master(), Some(A));

        // A deck chosen by hand is followed whatever the crossfader says,
        // and nothing is followed while it does not play.
        clock.master_choice = MasterChoice::Deck(B);
        run(&mut clock, 7 * S, 8 * S, |now| report(Some(a), Some(b), now, 12 * MS, 0.0));
        assert_eq!(clock.master(), Some(B));
        run(&mut clock, 8 * S, 9 * S, |now| report(Some(a), None, now, 12 * MS, 0.0));
        assert_eq!(clock.master(), None);
        assert!(clock.bpm().is_some(), "the tempo stays");
    }

    #[test]
    fn a_thread_that_wakes_late_does_not_push_the_clock_late() {
        let mut clock = Clock::default();
        let deck = Playing { one_ns: 0, bps: 2.1 };
        clock.start();
        // The thread running the clock gets to each tick up to 4 ms after
        // it was due, as on a busy machine.
        let mut seed = 99u64;
        let mut now = S;
        let (mut due_times, mut sent_times) = (Vec::new(), Vec::new());
        while now < 21 * S {
            clock.steer(&report(Some(deck), None, now, 12 * MS, 0.5), now);
            match clock.next_due_ns() {
                Some(due) if due <= now + 5 * MS => {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    let late = (seed >> 33) % (4 * MS);
                    now = now.max(due + late);
                    // As the thread does: look at the decks, then send.
                    clock.steer(&report(Some(deck), None, now, 12 * MS, 0.5), now);
                    let due = clock.next_due_ns().unwrap();
                    assert!(clock.tick()[0].is_some());
                    due_times.push(due);
                    sent_times.push(now);
                }
                _ => now += 5 * MS,
            }
        }
        // 20 s at 2.1 beats a second: no tick lost, none doubled.
        assert!((due_times.len() as i64 - 1008).abs() <= 1, "{}", due_times.len());
        for (due, sent) in due_times.iter().zip(&sent_times).skip(48) {
            // Each tick knows when it should have gone, on the beat, and
            // goes no later than the thread was late: nothing adds up.
            assert!(off_beat_s(&deck, *due).abs() < 1e-4, "due {} s off the beat", off_beat_s(&deck, *due));
            assert!(*sent >= *due && *sent - *due <= 4 * MS, "sent {} ns after it was due", *sent - *due);
        }
    }

    #[test]
    fn overdue_ticks_are_left_out_not_sent_in_a_burst() {
        let mut clock = Clock::default();
        let deck = Playing { one_ns: 0, bps: 2.0 };
        run(&mut clock, S, 2 * S, |now| report(Some(deck), None, now, 12 * MS, 0.5));
        // The thread did not run for three seconds.
        clock.skip_to(5 * S);
        let due = clock.next_due_ns().unwrap();
        assert!((5 * S..5 * S + 21 * MS).contains(&due), "{due}");
    }

    #[test]
    fn a_running_sampler_is_left_out_whole_bars_only() {
        let mut clock = Clock::default();
        let deck = Playing { one_ns: 0, bps: 2.0 };
        clock.start();
        let sent = run(&mut clock, S, 4 * S, |now| report(Some(deck), None, now, 12 * MS, 0.5));
        assert!(sent.iter().any(|(_, m)| *m == Message::Start));
        assert_eq!(clock.transport(), Transport::Running);
        // The thread did not run for 1.3 seconds: 62 ticks and a bit.
        let before = clock.next_tick;
        clock.skip_to(4 * S + 1300 * MS);
        let left_out = clock.next_tick - before;
        assert_eq!(left_out, 96, "one whole bar of four beats, where 63 ticks were overdue");
        // The sampler stands still until then, and goes on on the beat.
        let sent = run(&mut clock, 4 * S + 1300 * MS, 9 * S, |now| report(Some(deck), None, now, 12 * MS, 0.5));
        let first = ticks(&sent)[0];
        assert!(first > 4 * S + 1300 * MS && first < 6 * S + 100 * MS, "{first}");
        for tick in ticks_after(&sent, 7 * S) {
            assert!(off_beat_s(&deck, tick).abs() < 1e-4);
        }
    }

    #[test]
    fn a_crossfader_flickering_around_the_middle_does_not_change_the_master() {
        let a = Playing { one_ns: 0, bps: 2.0 };
        let b = Playing { one_ns: 100 * MS, bps: 2.2 };
        let mut clock = Clock::default();
        run(&mut clock, 0, S, |now| report(Some(a), Some(b), now, 12 * MS, 0.2));
        assert_eq!(clock.master(), Some(A));
        // Steps 63 and 64 of a controller's 127, in turn.
        let mut masters = Vec::new();
        let mut now = S;
        while now < 3 * S {
            let fader = if (now / (5 * MS)).is_multiple_of(2) { 63.0 / 127.0 } else { 64.0 / 127.0 };
            clock.steer(&report(Some(a), Some(b), now, 12 * MS, fader), now);
            masters.push(clock.master());
            now += 5 * MS;
        }
        assert!(masters.iter().all(|m| *m == Some(A)));
        assert!((clock.bpm().unwrap() - 120.0).abs() < 1e-9, "the tempo was not pulled about");
        // Clearly over: B. Back to the middle: still B.
        run(&mut clock, 3 * S, 4 * S, |now| report(Some(a), Some(b), now, 12 * MS, 0.6));
        assert_eq!(clock.master(), Some(B));
        run(&mut clock, 4 * S, 5 * S, |now| report(Some(a), Some(b), now, 12 * MS, 0.5));
        assert_eq!(clock.master(), Some(B));

        // With no deck followed yet, the side the crossfader leans to.
        let mut fresh = Clock::default();
        fresh.steer(&report(Some(a), Some(b), 0, 12 * MS, 0.52), 0);
        assert_eq!(fresh.master(), Some(B));
    }

    #[test]
    fn the_same_deck_back_with_another_tempo_is_glided_to() {
        let slow = Playing { one_ns: 0, bps: 2.1 };
        let fast = Playing { one_ns: 0, bps: 2.9 };
        let mut clock = Clock::default();
        clock.start();
        let mut sent = run(&mut clock, 0, 3 * S, |now| report(Some(slow), None, now, 12 * MS, 0.0));
        // The deck stops, gets another track, and plays again.
        sent.extend(run(&mut clock, 3 * S, 4 * S, |now| report(None, None, now, 12 * MS, 0.0)));
        sent.extend(run(&mut clock, 4 * S, 8 * S, |now| report(Some(fast), None, now, 12 * MS, 0.0)));
        assert!((clock.bpm().unwrap() - 174.0).abs() < 0.01);
        // From 126 to 174 BPM the ticks come 28 % closer together. Not from
        // one tick to the next, though: by a few per cent at a time.
        for pair in ticks(&sent).windows(3) {
            let (first, second) = ((pair[1] - pair[0]) as f64, (pair[2] - pair[1]) as f64);
            assert!((second / first - 1.0).abs() < 0.1, "a jump from {first} to {second} ns");
        }
    }

    #[test]
    fn a_report_that_is_not_a_number_is_not_followed() {
        let mut clock = Clock::default();
        let deck = Playing { one_ns: 0, bps: 2.0 };
        run(&mut clock, 0, S, |now| report(Some(deck), None, now, 12 * MS, 0.0));
        let mut broken = report(Some(deck), None, S, 12 * MS, 0.0);
        broken.decks[0].beat = f64::NAN;
        clock.offset_ns = i64::MIN;
        clock.steer(&broken, S);
        assert_eq!(clock.master(), None);
        assert!(clock.next_due_ns().is_some_and(|due| due < 2 * S), "the clock carries on");
    }

    #[test]
    fn messages_have_their_midi_bytes() {
        assert_eq!(
            [Message::Tick.byte(), Message::Start.byte(), Message::Stop.byte()],
            [0xF8, 0xFA, 0xFC]
        );
    }
}
