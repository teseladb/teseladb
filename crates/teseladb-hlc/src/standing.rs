//! What the cores of a node say of its wall clock (005 FR-006), for those who give marks or measure time outside them: the
//! sessions of SQL. A core checks its clock at each tick, and a session reads the wall clock between two of them, so what
//! it reads is compared again with the monotonic clock before it is used.

use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};

use teseladb_types::Nanos;

use crate::MAX_CLOCK_OFFSET_MS;

/// The cores that have a place.
const CORES: usize = 256;
/// How far what a core saw of the clock goes from what it left written before it writes it again, in milliseconds.
const STEP_MS: i64 = 5;
const SAYS_BITS: u32 = 2;

/// What a core says of the wall clock of its node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Says {
    /// Out of margin, or it jumped a moment ago: no mark.
    Out = 1,
    /// Nothing against it, but the core has other voters and no clock of theirs vouches for it.
    Unknown = 2,
    /// It may give marks.
    Good = 3,
}

/// One word for each core, which only that core writes and which rarely changes: what it says, and how far the wall clock
/// was from the monotonic one when it was good, in milliseconds.
#[derive(Debug)]
pub(crate) struct Standing {
    words: Box<[AtomicU64]>,
    known: AtomicU16,
}

impl Default for Standing {
    fn default() -> Standing {
        let words = (0..CORES).map(|_| AtomicU64::new(0)).collect();
        Standing { words, known: AtomicU16::new(0) }
    }
}

fn millis(now: Nanos) -> i64 {
    i64::try_from(now.0 / 1_000_000).unwrap_or(i64::MAX)
}

fn apart(now: Nanos, wall_ms: u64) -> i64 {
    i64::try_from(wall_ms).unwrap_or(i64::MAX).saturating_sub(millis(now))
}

fn pack(says: Says, apart: i64) -> u64 {
    ((apart as u64) << SAYS_BITS) | says as u64
}

fn unpack(word: u64) -> Option<(Says, i64)> {
    let says = match word & ((1 << SAYS_BITS) - 1) {
        1 => Says::Out,
        2 => Says::Unknown,
        3 => Says::Good,
        _ => return None,
    };
    Some((says, (word as i64) >> SAYS_BITS))
}

impl Standing {
    pub(crate) fn say(&self, core: u16, says: Says, now: Nanos, wall_ms: u64) {
        let place = usize::from(core) % CORES;
        let word = &self.words[place];
        let seen = apart(now, wall_ms);
        let before = unpack(word.load(Ordering::Relaxed));
        let kept = match before {
            // The time goes on from the last one that was good.
            Some((_, kept)) if says != Says::Good => kept,
            Some((_, kept)) if seen.abs_diff(kept) < STEP_MS.unsigned_abs() => kept,
            _ => seen,
        };
        if before != Some((says, kept)) {
            word.store(pack(says, kept), Ordering::Release);
            let known = u16::try_from(place + 1).unwrap_or(u16::MAX);
            self.known.fetch_max(known, Ordering::Release);
        }
    }

    fn all(&self) -> impl Iterator<Item = (Says, i64)> {
        let known = usize::from(self.known.load(Ordering::Acquire));
        self.words[..known].iter().filter_map(|w| unpack(w.load(Ordering::Acquire)))
    }

    pub(crate) fn is_good(&self, now: Nanos, wall_ms: u64) -> bool {
        // Faulty variant: a session trusts the wall clock whatever the cores say of it.
        if cfg!(teseladb_bug = "session_trusts_its_clock") {
            return true;
        }
        let seen = apart(now, wall_ms);
        let mut good = false;
        for (says, kept) in self.all() {
            if says == Says::Out || seen.abs_diff(kept) > MAX_CLOCK_OFFSET_MS.unsigned_abs() {
                return false;
            }
            good |= says == Says::Good;
        }
        good
    }

    pub(crate) fn time_ms(&self, now: Nanos, wall_ms: u64) -> u64 {
        if self.is_good(now, wall_ms) {
            return wall_ms;
        }
        // Before the first tick of a core there is nothing better.
        self.all().map(|(_, kept)| kept).max().map_or(wall_ms, |kept| {
            u64::try_from(kept.saturating_add(millis(now))).unwrap_or(wall_ms)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClockGuard, HlcClock, Next};
    use teseladb_types::NodeId;

    const WALL: u64 = 1_800_000_000_000;

    fn at(ms: u64) -> Nanos {
        Nanos::from_millis(ms)
    }

    /// A core that hears another one with the same time, as [`crate::ClockGuard`] judges it.
    struct Core(ClockGuard, u16);

    impl Core {
        fn tick(&mut self, clock: &HlcClock, ms: u64, wall: u64, heard: Option<u64>) {
            if let Some(peer) = heard {
                self.0.observe(NodeId(2), true, peer, wall, at(ms));
                self.0.told(NodeId(2), peer.cast_signed() - wall.cast_signed(), at(ms));
            }
            self.0.tick(at(ms), wall);
            clock.say(self.1, self.0.says(at(ms), true), at(ms), wall);
        }
    }

    fn started() -> (HlcClock, Core) {
        let clock = HlcClock::new(1).unwrap();
        let mut core = Core(ClockGuard::default(), 0);
        assert_eq!(clock.mark(at(0), WALL), None, "no core said anything");
        core.tick(&clock, 0, WALL, None);
        assert_eq!(clock.mark(at(0), WALL), None, "nobody vouches for it");
        core.tick(&clock, 100, WALL + 100, Some(WALL + 100));
        assert!(matches!(clock.mark(at(101), WALL + 101), Some(Next::Mark(_))));
        (clock, core)
    }

    /// Between two ticks the word of the core is still the old one.
    #[test]
    fn a_clock_that_jumps_between_two_ticks_gives_no_mark() {
        for by in [-1_056_i64, 1_056, -126, 127] {
            let (clock, mut core) = started();
            let before = clock.peek();
            let wall = (WALL + 110).checked_add_signed(by).unwrap();
            assert_eq!(clock.mark(at(110), wall), None, "{by}");
            assert_eq!(clock.peek(), before, "the wall clock went into the marks");
            assert_eq!(clock.time_ms(at(110), wall), WALL + 110, "the time does not jump");
            // The core sees it, and it is out for a second though its peers were heard.
            core.tick(&clock, 120, wall + 10, None);
            assert_eq!(clock.mark(at(500), wall + 390), None);
            assert_eq!(clock.time_ms(at(500), wall + 390), WALL + 500);
        }
        // What the rule allows is not a jump.
        let (clock, _) = started();
        assert!(clock.mark(at(110), WALL + 110 - 124).is_some());
    }

    #[test]
    fn a_clock_that_went_back_gives_marks_once_it_passes_its_peak() {
        let (clock, mut core) = started();
        for ms in (120..=3_000).step_by(20) {
            // The clocks of the others are as they were, and this one was corrected.
            let wall = if ms < 1_300 { WALL + ms - 100 } else { WALL + ms };
            core.tick(&clock, ms, wall, Some(WALL + ms));
        }
        assert!(clock.mark(at(3_001), WALL + 3_001).is_some());
    }

    #[test]
    fn one_core_that_is_out_is_enough_and_one_that_is_vouched_too() {
        let clock = HlcClock::new(1).unwrap();
        clock.say(0, Says::Good, at(0), WALL);
        clock.say(3, Says::Unknown, at(0), WALL);
        assert!(clock.mark(at(1), WALL + 1).is_some());
        clock.say(3, Says::Out, at(2), WALL + 2);
        assert_eq!(clock.mark(at(3), WALL + 3), None);
        clock.say(3, Says::Unknown, at(4), WALL + 4);
        clock.say(0, Says::Unknown, at(4), WALL + 4);
        assert_eq!(clock.mark(at(5), WALL + 5), None);
    }

    #[test]
    fn a_word_keeps_what_it_says_with_any_distance() {
        for says in [Says::Out, Says::Unknown, Says::Good] {
            for apart in [0, -1, 1, -1_056, i64::MAX >> 3, i64::MIN >> 3] {
                assert_eq!(unpack(pack(says, apart)), Some((says, apart)));
            }
        }
        assert_eq!(unpack(0), None);
        // A clock that drifts slowly is followed.
        let s = Standing::default();
        for ms in 0..2_000 {
            s.say(0, Says::Good, at(ms), WALL + ms + ms / 10);
        }
        assert!(s.is_good(at(2_000), WALL + 2_200));
    }
}
