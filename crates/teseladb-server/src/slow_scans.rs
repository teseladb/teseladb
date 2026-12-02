//! The node's log of the parts of scans its ranges' cores served slowly (012 FR-015): the core
//! serves nothing else meanwhile, so which scans go there matters. A scan that crosses a large
//! collection gives one such part per thousand keys; on the shared cluster of dev a node wrote
//! about ten of those lines a second on its one core. Each thread now writes the first slow part
//! of a collection, then counts the others of that collection for [`WINDOW`], and writes them as
//! one line with the next slow part after it.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// How long a part may take in its range's core before the node's log names it.
pub const SLOW: Duration = Duration::from_millis(10);

/// How long the slow parts of one collection after the first are only counted.
pub const WINDOW: Duration = Duration::from_secs(10);

/// The bytes of a key that name its collection (`01 · tenant · collection`).
const COLLECTION_PREFIX: usize = 9;

/// The runs the thread keeps at most; past them it forgets those whose window ended.
const MOST_RUNS: usize = 256;

/// The slow parts of one collection since the last line about it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Run {
    /// When its line went out.
    pub since: Option<Instant>,
    /// Slow parts counted since, without a line of their own.
    pub parts: u64,
    /// Their milliseconds in the core.
    pub millis: u128,
    /// Their keys.
    pub rows: u64,
}

/// A line for the node's log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    /// The message.
    pub msg: &'static str,
    /// Its attributes, as JSON.
    pub attr: String,
}

/// The message of a slow part.
pub const ONE: &str = "a part of a scan was slow in its range's core";
/// The message of the slow parts counted in a window.
pub const MANY: &str = "more parts of scans were slow in their range's core";

/// A slow part: its time in the core, the start and end of its span, its keys and whether the
/// scan tried to read it outside the core first.
#[derive(Clone, Copy, Debug)]
pub struct Part<'a> {
    /// Time in the core.
    pub took: Duration,
    /// Start of the span.
    pub from: &'a [u8],
    /// End of the span.
    pub end: &'a [u8],
    /// Keys it gave.
    pub rows: usize,
    /// Whether the scan tried to read it outside the core first.
    pub outside: bool,
}

fn hex(k: &[u8]) -> String {
    k.iter().take(12).map(|b| format!("{b:02x}")).collect()
}

/// The lines `part`, seen at `now`, gives with the runs `runs` the thread keeps: none while its
/// collection's window is open, else the count of the window that ended, if any, and its own.
pub fn lines(runs: &mut BTreeMap<Vec<u8>, Run>, now: Instant, part: Part<'_>) -> Vec<Line> {
    if part.took < SLOW {
        return Vec::new();
    }
    let key = part.from[..part.from.len().min(COLLECTION_PREFIX)].to_vec();
    let run = runs.entry(key.clone()).or_default();
    if run.since.is_some_and(|s| now.duration_since(s) < WINDOW) {
        run.parts += 1;
        run.millis += part.took.as_millis();
        run.rows += part.rows as u64;
        return Vec::new();
    }
    let mut out = Vec::with_capacity(2);
    if run.parts > 0 {
        out.push(Line {
            msg: MANY,
            attr: format!(
                "{{\"collection\":\"{}\",\"parts\":{},\"millis\":{},\"rows\":{},\"seconds\":{}}}",
                hex(&key),
                run.parts,
                run.millis,
                run.rows,
                WINDOW.as_secs()
            ),
        });
    }
    *run = Run { since: Some(now), ..Run::default() };
    out.push(Line {
        msg: ONE,
        attr: format!(
            "{{\"millis\":{},\"from\":\"{}\",\"end\":\"{}\",\"rows\":{},\"triedOutside\":{}}}",
            part.took.as_millis(),
            hex(part.from),
            hex(part.end),
            part.rows,
            part.outside
        ),
    });
    if runs.len() > MOST_RUNS {
        runs.retain(|_, r| r.since.is_some_and(|s| now.duration_since(s) < WINDOW));
    }
    out
}

thread_local! {
    static RUNS: RefCell<BTreeMap<Vec<u8>, Run>> = const { RefCell::new(BTreeMap::new()) };
}

/// Writes `part`, which began at `began`, to the node's log as [`lines`] says.
pub fn note(began: Instant, (from, end): (&[u8], &[u8]), rows: usize, outside: bool) {
    let took = began.elapsed();
    if took < SLOW {
        return;
    }
    let part = Part { took, from, end, rows, outside };
    let out = RUNS.with(|r| lines(&mut r.borrow_mut(), Instant::now(), part));
    for l in out {
        crate::log::defer(crate::log::Pending { id: 0, msg: l.msg.to_owned(), attr: l.attr });
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    fn part(from: &[u8], took: Duration) -> Part<'_> {
        Part { took, from, end: b"\x02", rows: 1000, outside: true }
    }

    #[test]
    fn a_fast_part_writes_nothing() {
        let mut runs = BTreeMap::new();
        assert!(lines(&mut runs, Instant::now(), part(b"\x01aaaabbbbcc", 9 * MS)).is_empty());
    }

    #[test]
    fn the_slow_parts_of_a_collection_after_the_first_are_counted_into_one_line() {
        let mut runs = BTreeMap::new();
        let t0 = Instant::now();
        let first = lines(&mut runs, t0, part(b"\x01aaaabbbbcc", 12 * MS));
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].msg, ONE);
        assert!(first[0].attr.contains("\"millis\":12"), "{first:?}");
        // The same collection, further on in its keys, within the window: counted only.
        for i in 0..50u32 {
            let from = [b"\x01aaaabbbb".as_slice(), &i.to_be_bytes()].concat();
            assert!(lines(&mut runs, t0 + i * MS, part(&from, 20 * MS)).is_empty());
        }
        // Another collection has a line of its own.
        assert_eq!(lines(&mut runs, t0 + MS, part(b"\x01aaaacccc", 30 * MS)).len(), 1);
        // Past the window, the count of the fifty and the new part.
        let later = lines(&mut runs, t0 + WINDOW, part(b"\x01aaaabbbbzz", 15 * MS));
        assert_eq!(later.len(), 2, "{later:?}");
        assert_eq!(later[0].msg, MANY);
        assert!(later[0].attr.contains("\"parts\":50,\"millis\":1000,\"rows\":50000"), "{later:?}");
        assert_eq!(later[1].msg, ONE);
        // That window starts again from nothing.
        let next = lines(&mut runs, t0 + 2 * WINDOW + MS, part(b"\x01aaaabbbb", 11 * MS));
        assert_eq!(next.len(), 1, "{next:?}");
    }

    #[test]
    fn the_thread_forgets_the_runs_whose_window_ended_past_its_bound() {
        let mut runs = BTreeMap::new();
        let t0 = Instant::now();
        for i in 0..=MOST_RUNS as u32 {
            let from = [b"\x01".as_slice(), &i.to_be_bytes(), b"cccc"].concat();
            lines(&mut runs, t0, part(&from, 11 * MS));
        }
        assert!(runs.len() > MOST_RUNS);
        lines(&mut runs, t0 + WINDOW, part(b"\x01zzzzcccc", 11 * MS));
        assert_eq!(runs.len(), 1);
    }
}
