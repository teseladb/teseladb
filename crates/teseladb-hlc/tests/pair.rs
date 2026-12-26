//! The two clocks of a core, read as of one moment (005 FR-006): what a thread loses between one reading and the next is
//! no jump of the wall clock.

use std::cell::{Cell, RefCell};

use teseladb_hlc::{ClockGuard, ClockPairs};
use teseladb_types::Nanos;

/// Two clocks that go together, a reading of either takes a microsecond, and the thread loses the processor for `lost` ms
/// before the readings that it names, counted from the first.
struct Machine {
    at: Cell<Nanos>,
    readings: Cell<usize>,
    lost: RefCell<Vec<(usize, u64)>>,
    /// What the wall clock was set forward by.
    set_ms: Cell<u64>,
}

impl Machine {
    fn new(lost: &[(usize, u64)]) -> Machine {
        Machine {
            at: Cell::new(Nanos::from_secs(5)),
            readings: Cell::new(0),
            lost: RefCell::new(lost.to_vec()),
            set_ms: Cell::new(0),
        }
    }

    fn pass(&self, ms: u64) {
        self.at.set(self.at.get() + Nanos::from_millis(ms));
    }

    fn now(&self) -> Nanos {
        let n = self.readings.replace(self.readings.get() + 1);
        if let Some((_, ms)) = self.lost.borrow().iter().find(|(at, _)| *at == n) {
            self.pass(*ms);
        }
        self.at.set(self.at.get() + Nanos(1_000));
        self.at.get()
    }

    fn wall_ms(&self) -> u64 {
        1_800_000_000_000 + self.now().as_millis() + self.set_ms.get()
    }

    fn read(&self, pairs: &mut ClockPairs) -> (Nanos, u64) {
        pairs.read(|| self.now(), || self.wall_ms())
    }
}

/// How far the wall clock of a pair is from the one there was at its monotonic time.
fn behind(m: &Machine, (now, wall): (Nanos, u64)) -> i64 {
    let then = 1_800_000_000_000 + now.as_millis() + m.set_ms.get();
    i64::try_from(then).unwrap() - i64::try_from(wall).unwrap()
}

/// The first pair reads each clock again until one took little, 11 readings in all; then a pair costs two.
#[test]
fn a_pair_costs_one_reading_of_each_clock() {
    let (m, mut pairs) = (Machine::new(&[]), ClockPairs::default());
    m.read(&mut pairs);
    let first = m.readings.get();
    for turn in 1..=100 {
        m.pass(turn);
        let pair = m.read(&mut pairs);
        assert_eq!(behind(&m, pair), 0);
    }
    assert_eq!((first, m.readings.get()), (11, 11 + 2 * 100));
}

/// A core of three nodes on a busy machine said that its clock had jumped, handed its ranges over and lost what they kept
/// in memory (26-12-2026): its clocks go together, and it lost the processor between one reading and the other.
#[test]
fn a_thread_that_loses_the_processor_between_the_readings_sees_no_jump() {
    for lost_ms in [11, 200, 5_000] {
        // Between the two readings of a pair, and in the next tries but one.
        for lost in [vec![12], vec![12, 14], vec![12, 15, 18], vec![1], vec![1, 3, 6]] {
            let lost: Vec<(usize, u64)> = lost.into_iter().map(|at| (at, lost_ms)).collect();
            let (m, mut pairs) = (Machine::new(&lost), ClockPairs::default());
            let mut guard = ClockGuard::default();
            for _ in 0..5 {
                let (now, wall) = m.read(&mut pairs);
                assert_eq!(behind(&m, (now, wall)), 0, "{lost:?}");
                guard.tick(now, wall);
                assert_eq!(guard.reasons(now).jumped, None, "{lost:?}");
                m.pass(10);
            }
            assert!(m.readings.get() > lost.last().unwrap().0, "{lost:?} happened");
        }
    }
}

/// One that somebody made is seen at once, and it is one.
#[test]
fn a_wall_clock_that_is_set_jumps_once() {
    let (m, mut pairs) = (Machine::new(&[]), ClockPairs::default());
    let mut guard = ClockGuard::default();
    let mut tick = |m: &Machine| {
        m.pass(10);
        let (now, wall) = m.read(&mut pairs);
        guard.tick(now, wall);
        guard.reasons(now).jumped
    };
    assert_eq!(tick(&m), None);
    m.set_ms.set(1_000);
    assert_eq!(tick(&m), Some(Nanos(0)));
    let after = tick(&m).expect("for a second");
    assert!(after >= Nanos::from_millis(10), "{after:?}: the same one");
}

/// What is timed with the monotonic clock counts at least the time there was: a lease that holds at the time of a pair held
/// when its wall clock was read.
#[test]
fn the_wall_clock_is_read_first() {
    let (m, mut pairs) = (Machine::new(&[(12, 9)]), ClockPairs::default());
    m.read(&mut pairs);
    m.pass(3);
    let pair = m.read(&mut pairs);
    assert_eq!(behind(&m, pair), 9, "too little to look again, and the time is the later one");
}
