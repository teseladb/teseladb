//! Spans with candidates (FR-039): before a scan with a filter opens its sources, the spans of
//! keys of its interval where some source may hold a version the filter accepts. The scan reads
//! those spans alone, and of the rest it reads no source.
//!
//! Block by block, a block its zone rules out is passed over only when no older source may hold
//! a key of it: an older version that does match would show through the newer one passed over.
//! Outside a span with candidates nothing is read in any source, so nothing shows through.
//!
//! A source gives a span with candidates where it cannot say that none of its versions matches:
//! a memtable whose summary of the scan's collection does not rule the filter out
//! ([`crate::mem_zone`]), a data block without zones or whose zones do not, and a history file,
//! which keeps no zones, when the scan opens it from its start (FR-031).
//!
//! A history file the scan leaves closed gives none for the keys of a block whose versions are
//! all at or below the read: what it holds of such a key is older than a value or a deletion of
//! that key that the read sees, and only a `Retract` of that mark in a newer source would
//! uncover it. That `Retract` sits in a memtable or in a block without zones, whose span is one
//! with candidates already, or in another history file under a newer value of the key, which is
//! then the one the read sees. A block with a version above the read is another matter: the
//! version the read sees of that key may be under it, in the history file, so the block gives
//! its span. The zones keep the highest mark of each block for this; the file's own highest
//! mark is of every range of its core, and a read is seldom above it.
//!
//! A plan looks at the zones of every block of its interval, on the core and in one go, so it
//! takes an interval a piece at a time: up to [`PIECE_BLOCKS`] blocks of the file that has the
//! most there, and the scan plans the next piece when it comes to it. The first piece of a scan
//! is of [`FIRST_PIECE_BLOCKS`] and each one after it of twice the blocks of the one before: a
//! scan that stops early looked at few. The memtables are asked first: when one may hold a
//! match the scan reads its whole interval, and no block is looked at.

use std::sync::atomic::{AtomicU64, Ordering};

use teseladb_keys::zone::Zones;
use teseladb_keys::{Hlc, space};

use crate::sst::reader::Table;
use crate::version::Version;

/// The most spans of a piece a scan reads one by one: with more it reads the whole piece, since
/// opening its sources at each span would cost more than walking past what the filter rules
/// out.
const MOST_SPANS: usize = 32;

/// The most blocks of one file a plan looks at: the piece of the interval it plans ends where
/// the file with the most blocks there has this many. A plan runs in one go on its core, and
/// at some tens of nanoseconds a block this keeps it far under the core's turn.
const PIECE_BLOCKS: usize = 1024;

/// The blocks of one file the first plan of a scan looks at. A read of a table in parts opens a
/// scan for each part, of some thousands of documents, and each looked at the zones of 1,024
/// blocks to read some eighty: 5.8 % of the CPU of a filtered scan of ten million rows (025
/// campaign, profiled pass `g9-all`).
pub(crate) const FIRST_PIECE_BLOCKS: u16 = 128;

/// The blocks of one file a scan's plan looks at after one that looked at `blocks`: twice as
/// many, [`PIECE_BLOCKS`] at most.
pub(crate) fn next_piece(blocks: u16) -> u16 {
    blocks.saturating_mul(2).min(u16::try_from(PIECE_BLOCKS).unwrap_or(u16::MAX))
}

/// What a scan with a filter found when it looked for its spans with candidates, and why it
/// reads its whole interval when it does (012 FR-015): the node counts each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanPlan {
    /// It does not run on the core that writes the memtables and reads its whole interval. No
    /// scan counts it since those of other threads ask the published zones of the memtables;
    /// the label stays for the node's metrics.
    OffCore,
    /// Its interval reaches beyond one collection: the whole interval.
    Beyond,
    /// A memtable may hold a match among the collection's documents: the whole interval.
    Memtable,
    /// A history file the read opens covers the piece.
    History,
    /// The blocks without zones, and those whose zones do not rule the filter out, cover it.
    Blocks,
    /// More spans than a scan reads one by one: the whole piece.
    Many,
    /// It reads some spans of the piece.
    Spans,
    /// No source may hold a match in the piece: it reads nothing of it.
    Nothing,
}

impl ScanPlan {
    /// Every outcome, in the order of [`scan_plans`].
    pub const ALL: [ScanPlan; 8] = [
        ScanPlan::OffCore,
        ScanPlan::Beyond,
        ScanPlan::Memtable,
        ScanPlan::History,
        ScanPlan::Blocks,
        ScanPlan::Many,
        ScanPlan::Spans,
        ScanPlan::Nothing,
    ];

    /// Its name in the node's metrics.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            ScanPlan::OffCore => "off_core",
            ScanPlan::Beyond => "beyond_a_collection",
            ScanPlan::Memtable => "memtable",
            ScanPlan::History => "history",
            ScanPlan::Blocks => "blocks",
            ScanPlan::Many => "many_spans",
            ScanPlan::Spans => "spans",
            ScanPlan::Nothing => "nothing",
        }
    }
}

static PLANS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// The plans of the scans with a filter since the process started, by what they found
/// ([`ScanPlan::ALL`]): one for each piece of an interval a scan planned.
#[must_use]
pub fn scan_plans() -> [u64; 8] {
    std::array::from_fn(|i| PLANS[i].load(Ordering::Relaxed))
}

fn count(outcome: ScanPlan) {
    PLANS[outcome as usize].fetch_add(1, Ordering::Relaxed);
}

/// A span `[from, to)` of logical keys.
pub(crate) type Span = (Vec<u8>, Vec<u8>);

/// What a scan with a filter reads of its interval.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Plan {
    /// The whole interval, as a scan without a filter.
    Whole,
    /// These spans alone, in key order, none next to another, of the piece of the interval up
    /// to `next`; `skipped` data blocks of the files lie outside them. From `next` on, when
    /// there is one, the interval is still to plan.
    Spans { spans: Vec<Span>, skipped: u64, next: Option<Vec<u8>> },
}

/// The first key after logical key `key`.
fn after(key: &[u8]) -> Vec<u8> {
    [key, &[0]].concat()
}

/// The spans of `[start, end)` where a source of `v` may hold a version that `may_match`
/// accepts, for a read at `read`. `core`: the scan runs on the core that writes the memtables,
/// the only one that may ask them for their summaries; any other asks what the core published
/// of them. `piece`: the most blocks of one file the plan looks at.
pub(crate) fn plan(
    v: &Version,
    (start, end): (&[u8], &[u8]),
    (read, piece): (Hlc, u16),
    core: bool,
    may_match: &dyn Fn(&dyn Zones) -> bool,
) -> Plan {
    let piece = usize::from(piece).clamp(1, PIECE_BLOCKS);
    let Some((docs, docs_end)) = space::documents_span(start, end) else {
        count(ScanPlan::Beyond);
        return Plan::Whole;
    };
    // The memtables first: the documents of the collection, which their summary speaks of, and
    // what the interval holds before and after them (the entries of its indexes), which no
    // summary does. One that may hold a match among the documents keeps them all read.
    let parts =
        [(start, docs.as_slice(), false), (&docs, &docs_end, true), (&docs_end, end, false)];
    let mut held = Vec::new();
    for m in &v.memtables {
        for (lo, hi, summarised) in parts {
            let (lo, hi) = (lo.max(start), hi.min(end));
            let matches = || match core {
                true => m.may_match(&docs, may_match),
                false => m.may_match_published(&docs, may_match),
            };
            if lo < hi && m.holds_in(lo, hi) && (!summarised || matches()) {
                if lo == start && hi == end {
                    count(ScanPlan::Memtable);
                    return Plan::Whole;
                }
                held.push((lo.to_vec(), hi.to_vec()));
            }
        }
    }
    // The piece planned now: up to where the file with the most blocks has its share of them.
    let reads = |f: &Table| {
        let apart = f.props.hi.as_slice() < start || f.props.lo.as_slice() >= end;
        !apart && f.props.min_ts <= read && f.props.versions > 0
    };
    let cut = v
        .tables()
        .filter(|t| reads(t))
        .filter_map(|t| {
            let blocks = t.blocks_over(start, end);
            (blocks.len() > piece).then(|| t.block_span(blocks.start + piece).0)
        })
        .filter(|at| *at > start)
        .min();
    let piece_end = cut.unwrap_or(end);
    let mut found = Found {
        start,
        end: piece_end,
        spans: held,
        ruled_out: Vec::new(),
        whole: ScanPlan::Blocks,
    };
    for t in v.tables() {
        let history = t.history.as_ref().filter(|h| reads(h));
        if reads(t) {
            // With a history file, a block rules itself out only when the read is not below
            // one of its versions: the one it then sees may be under it, in that file.
            found.of_blocks(t, may_match, history.map(|_| read));
        }
        let Some(h) = history else { continue };
        // The history file the scan opens from its start (FR-031).
        if t.props.apart.is_some_and(|a| read < a) || read < t.props.min_ts {
            found.add(&h.props.lo, &after(&h.props.hi));
            found.whole = ScanPlan::History;
        }
    }
    found.plan(cut.map(<[u8]>::to_vec))
}

/// The spans found so far of a piece of an interval.
struct Found<'a> {
    start: &'a [u8],
    end: &'a [u8],
    spans: Vec<Span>,
    /// The runs of data blocks whose zones rule the filter out: a file and its blocks
    /// `[from, to)`.
    ruled_out: Vec<(&'a Table, usize, usize)>,
    /// What to say when the spans cover the piece: a history file gave one that does so by
    /// itself, or the blocks did.
    whole: ScanPlan,
}

/// The first key of data block `k` of `t`, and whether the block starts right after it: its
/// first key is past the last one of the block before it, unless that key's versions go on in
/// this block. A file without zones does not say, and the block is taken to start at that key.
fn block_start(t: &Table, k: usize) -> (&[u8], bool) {
    let apart = k > 0 && t.zones.as_ref().is_some_and(|z| !z.continues(k - 1));
    (t.block_span(k).0, apart)
}

impl<'a> Found<'a> {
    /// Adds what `[lo, hi)` holds of the piece.
    fn add(&mut self, lo: &[u8], hi: &[u8]) {
        let (lo, hi) = (lo.max(self.start), hi.min(self.end));
        if lo < hi {
            self.spans.push((lo.to_vec(), hi.to_vec()));
        }
    }

    /// The spans of the data blocks of `t` over the piece that have no zones, or whose zones
    /// `may_match` does not rule out: one for each run of them, and the runs in between.
    /// `below`: the read's mark when `t` has a history file, whose versions a block with one
    /// above that mark may show; such a block, and one whose highest mark the zones do not
    /// keep, gives its span as well.
    fn of_blocks(
        &mut self,
        t: &'a Table,
        may_match: &dyn Fn(&dyn Zones) -> bool,
        below: Option<Hlc>,
    ) {
        let blocks = t.blocks_over(self.start, self.end);
        let ruled = |k: usize| {
            let Some(zones) = t.zones.as_ref() else { return false };
            let closed = below.is_none_or(|read| zones.mark(k).is_some_and(|mark| mark <= read));
            closed && zones.summary(k).is_some_and(|z| !may_match(&z))
        };
        let mut k = blocks.start;
        while k < blocks.end {
            let out = ruled(k);
            let mut to = k + 1;
            while to < blocks.end && ruled(to) == out {
                to += 1;
            }
            if out {
                self.ruled_out.push((t, k, to));
            } else {
                let (lo, apart) = block_start(t, k);
                let hi = after(t.block_span(to - 1).1);
                match apart {
                    true => self.add(&after(lo), &hi),
                    false => self.add(lo, &hi),
                }
            }
            k = to;
        }
    }

    /// The data blocks ruled out that no span reaches: inside a span the scan decides block by
    /// block, and counts those it passes over there.
    fn skipped(&self, spans: &[Span]) -> u64 {
        let outside = |t: &Table, k: usize| {
            let (lo, apart) = block_start(t, k);
            let hi = t.block_span(k).1;
            // The first span that ends after the block's first key: it reaches the block when
            // it starts at or before its last one.
            let next = spans.partition_point(|(_, to)| match apart {
                true => to.as_slice() <= lo || to.strip_suffix(&[0]) == Some(lo),
                false => to.as_slice() <= lo,
            });
            spans.get(next).is_none_or(|(from, _)| from.as_slice() > hi)
        };
        let all = |&(_, from, to): &(&Table, usize, usize)| (to - from) as u64;
        if spans.is_empty() {
            return self.ruled_out.iter().map(all).sum();
        }
        self.ruled_out
            .iter()
            .map(|&(t, from, to)| (from..to).filter(|&k| outside(t, k)).count() as u64)
            .sum()
    }

    /// The plan of the piece: the spans in key order, those that touch joined. `next`: where
    /// the interval goes on after the piece.
    fn plan(mut self, next: Option<Vec<u8>>) -> Plan {
        self.spans.sort();
        let mut spans: Vec<Span> = Vec::new();
        for (lo, hi) in std::mem::take(&mut self.spans) {
            match spans.last_mut() {
                Some((_, to)) if lo <= *to => {
                    if hi > *to {
                        *to = hi;
                    }
                }
                _ => spans.push((lo, hi)),
            }
        }
        let whole = spans.len() == 1 && spans[0].0 == self.start && spans[0].1 == self.end;
        let outcome = match spans.len() {
            _ if whole => self.whole,
            0 => ScanPlan::Nothing,
            n if n > MOST_SPANS => ScanPlan::Many,
            _ => ScanPlan::Spans,
        };
        count(outcome);
        if whole || outcome == ScanPlan::Many {
            // The whole piece; with nothing after it, the whole interval.
            return match next {
                None => Plan::Whole,
                Some(_) => Plan::Spans {
                    spans: vec![(self.start.to_vec(), self.end.to_vec())],
                    skipped: 0,
                    next,
                },
            };
        }
        let skipped = self.skipped(&spans);
        Plan::Spans { spans, skipped, next }
    }
}
