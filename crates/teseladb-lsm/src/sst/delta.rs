//! Deltas between two versions of a key (FR-035): an old version in a history file is kept as
//! the edits that turn the next newer version of its key into it, when they take fewer bytes
//! than the version itself.
//!
//! ```text
//! delta   = segment*
//! segment = gap(varint) · removed(varint) · inserted(varint) · inserted bytes
//! ```
//!
//! Each segment skips `gap` bytes of the newer version, copying them, drops the next `removed`
//! and writes `inserted` bytes in their place; what follows the last segment is copied.

use super::{Bad, get_varint, put_varint};

/// Equal bytes between two changed runs below which the runs go in one segment: a segment
/// costs about three bytes of header.
const MERGE_GAP: usize = 4;

/// The bytes of a word: the equal stretches of two versions are compared a word at a time.
const WORD: usize = size_of::<u64>();

/// A word of `bytes` from `at`, its first byte lowest.
fn word(bytes: &[u8], at: usize) -> u64 {
    let mut w = [0u8; WORD];
    w.copy_from_slice(&bytes[at..at + WORD]);
    u64::from_le_bytes(w)
}

/// The bytes `a` and `b` start with in common. Two versions of a document differ in a few
/// bytes: compared one by one, the delta of a document of 1,700 bytes took 663 ns, and the
/// node of the one-node load spent 3.8 % of its CPU in them (002 run d14).
fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let mut i = 0;
    while i + WORD <= n {
        let differ = word(a, i) ^ word(b, i);
        if differ != 0 {
            return i + (differ.trailing_zeros() / 8) as usize;
        }
        i += WORD;
    }
    while i < n && a[i] == b[i] {
        i += 1;
    }
    i
}

/// The bytes `a` and `b` end with in common, `most` at the most.
fn common_suffix(a: &[u8], b: &[u8], most: usize) -> usize {
    let n = most.min(a.len()).min(b.len());
    let mut i = 0;
    while i + WORD <= n {
        let differ = word(a, a.len() - i - WORD) ^ word(b, b.len() - i - WORD);
        if differ != 0 {
            return i + (differ.leading_zeros() / 8) as usize;
        }
        i += WORD;
    }
    while i < n && a[a.len() - 1 - i] == b[b.len() - 1 - i] {
        i += 1;
    }
    i
}

/// The delta that turns `base` into `target`, or `None` when it would not be smaller than
/// `target`.
pub(crate) fn encode(base: &[u8], target: &[u8]) -> Option<Vec<u8>> {
    let prefix = common_prefix(base, target);
    let room = base.len().min(target.len()) - prefix;
    let suffix = common_suffix(base, target, room);
    let (old, new) = (&base[prefix..base.len() - suffix], &target[prefix..target.len() - suffix]);
    let mut out = Vec::new();
    match old.len() == new.len() {
        // The same length: one segment per run of changed bytes.
        true => {
            let mut copied = 0;
            for (start, end) in changed_runs(old, new) {
                put_segment(&mut out, prefix + start - copied, end - start, &new[start..end]);
                copied = prefix + end;
            }
        }
        false => put_segment(&mut out, prefix, old.len(), new),
    }
    (out.len() < target.len()).then_some(out)
}

/// The runs `[start, end)` where `old` and `new`, of one length, differ, joined across fewer
/// than [`MERGE_GAP`] equal bytes.
fn changed_runs(old: &[u8], new: &[u8]) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < old.len() {
        // The equal bytes up to the next changed one, a word at a time.
        i += common_prefix(&old[i..], &new[i..]);
        if i == old.len() {
            break;
        }
        let start = i;
        while i < old.len() && old[i] != new[i] {
            i += 1;
        }
        match runs.last_mut() {
            Some(last) if start - last.1 < MERGE_GAP => last.1 = i,
            _ => runs.push((start, i)),
        }
    }
    runs
}

fn put_segment(out: &mut Vec<u8>, gap: usize, removed: usize, inserted: &[u8]) {
    put_varint(out, gap as u64);
    put_varint(out, removed as u64);
    put_varint(out, inserted.len() as u64);
    out.extend_from_slice(inserted);
}

/// The version that `delta` makes of `base`.
pub(crate) fn apply(base: &[u8], delta: &[u8]) -> Result<Vec<u8>, Bad> {
    let mut out = Vec::with_capacity(base.len());
    let (mut at, mut from) = (0usize, 0usize);
    let number = |at: &mut usize| usize::try_from(get_varint(delta, at)?).map_err(|_| Bad);
    while at < delta.len() {
        let gap = number(&mut at)?;
        let removed = number(&mut at)?;
        let inserted = number(&mut at)?;
        let keep = from.checked_add(gap).filter(|k| *k <= base.len()).ok_or(Bad)?;
        out.extend_from_slice(&base[from..keep]);
        from = keep.checked_add(removed).filter(|f| *f <= base.len()).ok_or(Bad)?;
        let bytes = at.checked_add(inserted).filter(|e| *e <= delta.len()).ok_or(Bad)?;
        out.extend_from_slice(&delta[at..bytes]);
        at = bytes;
    }
    out.extend_from_slice(&base[from..]);
    Ok(out)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    /// The encoder as it was, a byte at a time: what [`encode`] is checked against.
    fn encode_by_bytes(base: &[u8], target: &[u8]) -> Option<Vec<u8>> {
        let prefix = base.iter().zip(target).take_while(|(a, b)| a == b).count();
        let room = base.len().min(target.len()) - prefix;
        let suffix = base
            .iter()
            .rev()
            .zip(target.iter().rev())
            .take(room)
            .take_while(|(a, b)| a == b)
            .count();
        let (old, new) =
            (&base[prefix..base.len() - suffix], &target[prefix..target.len() - suffix]);
        let mut out = Vec::new();
        if old.len() != new.len() {
            put_segment(&mut out, prefix, old.len(), new);
            return (out.len() < target.len()).then_some(out);
        }
        let (mut runs, mut i): (Vec<(usize, usize)>, usize) = (Vec::new(), 0);
        while i < old.len() {
            if old[i] == new[i] {
                i += 1;
                continue;
            }
            let start = i;
            while i < old.len() && old[i] != new[i] {
                i += 1;
            }
            match runs.last_mut() {
                Some(last) if start - last.1 < MERGE_GAP => last.1 = i,
                _ => runs.push((start, i)),
            }
        }
        let mut copied = 0;
        for (start, end) in runs {
            put_segment(&mut out, prefix + start - copied, end - start, &new[start..end]);
            copied = prefix + end;
        }
        (out.len() < target.len()).then_some(out)
    }

    /// A word at a time gives the delta a byte at a time gave, whatever the lengths of the
    /// versions, where they differ and how their ends fall on the words.
    #[test]
    fn the_delta_is_the_one_made_a_byte_at_a_time() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..4000 {
            let len = (next() % 70) as usize;
            let base: Vec<u8> = (0..len).map(|_| (next() % 3) as u8).collect();
            let mut target = base.clone();
            // A few bytes changed, and in some rounds bytes taken away or put in.
            for _ in 0..next() % 4 {
                if !target.is_empty() {
                    let at = (next() % target.len() as u64) as usize;
                    target[at] = (next() % 3) as u8;
                }
            }
            match round % 4 {
                1 if !target.is_empty() => {
                    let at = (next() % target.len() as u64) as usize;
                    target.remove(at);
                }
                2 => {
                    let at = (next() % (target.len() as u64 + 1)) as usize;
                    target.insert(at, 9);
                }
                _ => {}
            }
            let got = encode(&base, &target);
            assert_eq!(got, encode_by_bytes(&base, &target), "{base:?} -> {target:?}");
            if let Some(d) = got {
                assert_eq!(apply(&base, &d).unwrap(), target);
            }
        }
        // Long versions: every place of one changed byte, and two of them.
        let base: Vec<u8> = (0..200u32).map(|i| (i % 7) as u8).collect();
        for at in 0..base.len() {
            let mut target = base.clone();
            target[at] ^= 0x55;
            assert_eq!(encode(&base, &target), encode_by_bytes(&base, &target), "byte {at}");
            target[(at + 37) % 200] ^= 0x33;
            assert_eq!(encode(&base, &target), encode_by_bytes(&base, &target), "bytes from {at}");
        }
    }

    fn round_trip(base: &[u8], target: &[u8]) -> Option<usize> {
        let d = encode(base, target)?;
        assert_eq!(apply(base, &d).unwrap(), target, "{base:?} -> {target:?}");
        Some(d.len())
    }

    #[test]
    fn a_few_changed_bytes_take_a_few_bytes() {
        let base: Vec<u8> = (0..300u32).map(|i| (i % 251) as u8).collect();
        let mut target = base.clone();
        target[10] ^= 1;
        target[11] ^= 1;
        target[200] = 7;
        assert!(round_trip(&base, &target).unwrap() <= 10);
        // A field that grows and one that shrinks: one segment between them.
        let mut grown = base.clone();
        grown.splice(50..52, [1, 2, 3, 4, 5]);
        assert!(round_trip(&base, &grown).unwrap() < 20);
        let shrunk = [&base[..100], &base[140..]].concat();
        assert!(round_trip(&base, &shrunk).unwrap() <= 4);
        // Runs a few bytes apart go together.
        let mut near = base.clone();
        near[30] ^= 9;
        near[32] ^= 9;
        let d = encode(&base, &near).unwrap();
        assert_eq!(d.len(), 3 + 3);
        assert_eq!(apply(&base, &d).unwrap(), near);
    }

    #[test]
    fn a_delta_that_does_not_save_bytes_is_not_used() {
        assert_eq!(encode(&[1; 300], &[2; 300]), None);
        assert_eq!(encode(b"abc", b"xyz"), None);
        assert_eq!(encode(b"", b""), None);
        assert_eq!(round_trip(&[5; 64], &[5; 64]), Some(0));
        // An empty delta is the newer version unchanged.
        assert_eq!(apply(b"same", &[]).unwrap(), b"same");
    }

    #[test]
    fn edge_versions_round_trip() {
        let long: Vec<u8> = (0..500u32).map(|i| (i * 7 % 256) as u8).collect();
        round_trip(&long, &long[..10]);
        round_trip(&long[..400], &long);
        round_trip(&long, &[&long[..250], &long[260..]].concat());
        round_trip(&[&[0u8; 100][..], &long[..]].concat(), &long);
    }

    /// What a delta of a document of the one-node load costs: 1,700 bytes with two counters
    /// that changed near its start. Not a check: `cargo test --release -p teseladb-lsm --lib
    /// what_a_delta_costs -- --ignored --nocapture` prints it.
    #[test]
    #[ignore = "a measure, run by hand"]
    fn what_a_delta_costs() {
        let base: Vec<u8> = (0..1700u32).map(|i| (i * 31 % 251) as u8).collect();
        let mut target = base.clone();
        target[120] ^= 3;
        target[150] ^= 5;
        let rounds = 200_000u32;
        let began = std::time::Instant::now();
        let mut bytes = 0;
        for _ in 0..rounds {
            bytes += encode(std::hint::black_box(&base), std::hint::black_box(&target))
                .map_or(0, |d| d.len());
        }
        let each = began.elapsed().as_nanos() / u128::from(rounds);
        println!("delta of a document of 1,700 bytes: {each} ns ({} bytes)", bytes / 200_000);
    }

    #[test]
    fn a_damaged_delta_is_refused() {
        // A gap past the newer version.
        let mut d = Vec::new();
        put_segment(&mut d, 10, 0, b"x");
        assert_eq!(apply(b"short", &d), Err(Bad));
        // Removed bytes past it.
        let mut d = Vec::new();
        put_segment(&mut d, 1, 10, b"");
        assert_eq!(apply(b"short", &d), Err(Bad));
        // Inserted bytes the delta does not have.
        let mut d = Vec::new();
        put_segment(&mut d, 0, 0, b"abc");
        d.truncate(d.len() - 1);
        assert_eq!(apply(b"short", &d), Err(Bad));
        // A varint cut short.
        assert_eq!(apply(b"short", &[0x80]), Err(Bad));
    }
}
