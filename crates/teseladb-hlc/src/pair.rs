//! A core reads two clocks that move on their own: the wall clock, which its marks come from, and the monotonic one, which
//! says how long things take. A jump of the first is told by the second (005 FR-006), so the two have to be of the same
//! moment: a thread that loses the processor between one reading and the next sees a jump that nobody made.

use teseladb_types::Nanos;

/// Two pairs in a row whose clocks moved apart this much, in milliseconds, are looked at again: no clock that is being
/// set right moves so much between two turns, and the clock rule only counts what goes past its margin.
const APART_MS: i128 = 10;
/// How many times both clocks are read again. The thread would have to lose the processor in each of them.
const AGAIN: usize = 3;

/// The readings of a core's two clocks.
#[derive(Clone, Copy, Debug, Default)]
pub struct ClockPairs {
    last: Option<(Nanos, u64)>,
}

impl ClockPairs {
    /// The two clocks, read with `now` and `wall_ms`: the wall clock's milliseconds are never of after the monotonic time,
    /// so a lease that holds at the time returned held when the wall clock was read. A first pair, and one that says that
    /// the clocks moved apart, are read again, and the pair that took the least is the one that counts.
    pub fn read(
        &mut self,
        mut now: impl FnMut() -> Nanos,
        mut wall_ms: impl FnMut() -> u64,
    ) -> (Nanos, u64) {
        let wall = wall_ms();
        let first = (now(), wall);
        let pair = if self.last.is_some_and(|last| !apart(last, first)) {
            first
        } else {
            let mut tightest = (u64::MAX, first);
            for _ in 0..AGAIN {
                let from = now();
                let wall = wall_ms();
                let to = now();
                let took = to.0.saturating_sub(from.0);
                if took < tightest.0 {
                    tightest = (took, (to, wall));
                }
            }
            tightest.1
        };
        self.last = Some(pair);
        pair
    }
}

/// Whether one clock moved [`APART_MS`] more than the other between two pairs.
fn apart(before: (Nanos, u64), after: (Nanos, u64)) -> bool {
    let elapsed = i128::from(after.0.0.saturating_sub(before.0.0) / 1_000_000);
    let moved = i128::from(after.1) - i128::from(before.1);
    (moved - elapsed).abs() >= APART_MS
}
