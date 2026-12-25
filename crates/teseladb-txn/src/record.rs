//! The coordinator's side of its transaction record (008 FR-001, FR-007): the intervals of keys
//! with intents that the record keeps, and when the next heartbeat is due so that no reader or
//! reaper takes the transaction for abandoned.

use teseladb_range::intents::ABANDONED_AFTER_MS;
use teseladb_types::Nanos;

/// A heartbeat goes this often: five per abandonment window, so a lost one or two do not let the
/// transaction be aborted.
pub const HEARTBEAT_EVERY_MS: u64 = ABANDONED_AFTER_MS / 5;

/// How long what a transaction reads counts after its record last heard of it. Nobody undoes the transaction meanwhile:
/// the rest of the time is for clocks that differ and for requests on their way.
pub const STANDS_MS: u64 = ABANDONED_AFTER_MS / 2;

/// Longest key the record keeps whole: a longer one goes as the interval of the keys that start
/// with its first bytes, so that a document whose index entries carry megabytes (008 T036) does not
/// make a record too large for its Raft entry.
pub const SPAN_KEY_BYTES: usize = 1024;

/// With more intervals than this, those whose keys are most alike are joined: the record of a transaction that writes a
/// million rows does not have a million of them, which every heartbeat would write again. Whoever goes through an interval
/// looks for the intents of its transaction, so what lies between two keys does no harm.
pub const MOST_SPANS: usize = 1_000;

/// The intervals of keys with a transaction's intents, `[start, end)`, merged when they touch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Spans {
    /// Up to twice [`MOST_SPANS`], in the order they came since they were joined.
    spans: Vec<Span>,
}

type Span = (Vec<u8>, Vec<u8>);

/// The first key after every key that starts with `p`, if `p` has a byte below `FF`.
fn after_prefix(p: &[u8]) -> Option<Vec<u8>> {
    let last = p.iter().rposition(|b| *b != u8::MAX)?;
    let mut end = p[..=last].to_vec();
    end[last] += 1;
    Some(end)
}

impl Spans {
    /// Adds a key with an intent.
    pub fn add(&mut self, key: &[u8]) {
        let cut = &key[..key.len().min(SPAN_KEY_BYTES)];
        let span = match after_prefix(cut).filter(|_| cut.len() < key.len()) {
            Some(end) => (cut.to_vec(), end),
            None => (key.to_vec(), [key, &[0]].concat()),
        };
        if self.spans.last().is_some_and(|(start, end)| *start <= span.0 && span.1 <= *end) {
            return;
        }
        self.spans.push(span);
        if self.spans.len() >= 2 * MOST_SPANS {
            self.spans = joined(std::mem::take(&mut self.spans));
        }
    }

    /// Whether no key has an intent.
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    /// The intervals: each key `k` covers `[k, k · 00)`, a cut one every key that starts with it,
    /// and intervals that touch or overlap merge. There are [`MOST_SPANS`] at most.
    pub fn intervals(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        joined(self.spans.clone())
    }
}

/// Intervals in order and apart, [`MOST_SPANS`] at most.
fn joined(mut spans: Vec<Span>) -> Vec<Span> {
    spans.sort_unstable();
    let apart = merge(spans, |last, next| next.0 <= last.1);
    let extra = apart.len().saturating_sub(MOST_SPANS);
    if extra == 0 {
        return apart;
    }
    // How many bytes the keys of each one and the next share.
    let alike = |(a, b): (&Span, &Span)| a.0.iter().zip(&b.0).take_while(|(x, y)| x == y).count();
    let shared: Vec<usize> = apart.iter().zip(&apart[1..]).map(alike).collect();
    let mut order: Vec<usize> = (0..shared.len()).collect();
    order.sort_by_key(|at| std::cmp::Reverse(shared[*at]));
    let mut joins = vec![false; shared.len()];
    order[..extra].iter().for_each(|at| joins[*at] = true);
    let mut joins = joins.into_iter();
    merge(apart, |_, _| joins.next() == Some(true))
}

/// Joins each interval to the one before when `with` says so.
fn merge(spans: Vec<Span>, mut with: impl FnMut(&Span, &Span) -> bool) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::with_capacity(spans.len());
    for span in spans {
        match out.last_mut() {
            Some(last) if with(last, &span) => {
                if span.1 > last.1 {
                    last.1 = span.1;
                }
            }
            _ => out.push(span),
        }
    }
    out
}

/// When the next heartbeat is due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Heartbeat {
    last: Nanos,
    /// When the last one that the record took was sent.
    heard: Nanos,
}

impl Heartbeat {
    /// The record was written (created or beaten) at `now`.
    pub fn new(now: Nanos) -> Heartbeat {
        Heartbeat { last: now, heard: now }
    }

    /// Whether a heartbeat is due at `now`.
    pub fn due(&self, now: Nanos) -> bool {
        now.0.saturating_sub(self.last.0) >= Nanos::from_millis(HEARTBEAT_EVERY_MS).0
    }

    /// A heartbeat went at `now`.
    pub fn sent(&mut self, now: Nanos) {
        self.last = now;
    }

    /// The record took the last one.
    pub fn taken(&mut self) {
        self.heard = self.last;
    }

    /// Whether somebody may have undone the transaction by `now`.
    pub fn in_doubt(&self, now: Nanos) -> bool {
        now.0.saturating_sub(self.heard.0) >= Nanos::from_millis(STANDS_MS).0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn covered(spans: &[Span], key: &[u8]) -> bool {
        spans.iter().any(|(start, end)| start.as_slice() <= key && key < end.as_slice())
    }

    fn of(keys: impl IntoIterator<Item = Vec<u8>>) -> Vec<Span> {
        let mut spans = Spans::default();
        keys.into_iter().for_each(|k| spans.add(&k));
        spans.intervals()
    }

    #[test]
    fn a_heartbeat_counts_once_the_record_has_it() {
        let ms = Nanos::from_millis;
        let mut h = Heartbeat::new(ms(0));
        assert!(!h.in_doubt(ms(STANDS_MS - 1)) && h.in_doubt(ms(STANDS_MS)));
        h.sent(ms(2_000));
        assert!(h.in_doubt(ms(STANDS_MS)), "it is on its way");
        h.taken();
        assert!(!h.in_doubt(ms(STANDS_MS)), "it counts from when it was sent");
        assert!(h.in_doubt(ms(2_000 + STANDS_MS)));
    }

    #[test]
    fn a_few_keys_have_an_interval_each() {
        let one = |k: &str| (k.as_bytes().to_vec(), [k.as_bytes(), &[0]].concat());
        let keys = ["c", "a", "b", "a", "c"].map(|k| k.as_bytes().to_vec());
        assert_eq!(of(keys), ["a", "b", "c"].map(one));
        assert!(Spans::default().is_empty() && of([]).is_empty());
        // Those of a long key hold the ones that start as it does.
        let long = vec![b'k'; SPAN_KEY_BYTES + 5];
        let cut = (vec![b'k'; SPAN_KEY_BYTES], [&[b'k'; SPAN_KEY_BYTES - 1][..], b"l"].concat());
        assert_eq!(of([long.clone(), [&long[..], b"m"].concat()]), [cut]);
        let end = vec![u8::MAX; SPAN_KEY_BYTES + 5];
        assert_eq!(of([end.clone()]), [(end.clone(), [&end[..], &[0]].concat())]);
    }

    /// Whatever it writes, its record stays small, every key is in it, and what lies between two tables is not.
    #[test]
    fn many_keys_share_their_intervals() {
        let key = |table: u8, n: u32| [&[table, 7][..], &n.to_be_bytes()].concat();
        // In an order of its own, as the rows of an index come.
        let place = |n: u32| n.wrapping_mul(7_919) % 20_011;
        let keys = || (0..20_011).map(|n| key(if n % 2 == 0 { 3 } else { 5 }, place(n) * 2));
        let spans = of(keys());
        assert!((2..=MOST_SPANS).contains(&spans.len()), "{}", spans.len());
        assert!(spans.windows(2).all(|w| w[0].1 < w[1].0));
        assert!(keys().all(|k| covered(&spans, &k)));
        assert!(!covered(&spans, &key(4, 1)) && !covered(&spans, &[3, 8]));
    }
}
