//! The local keys of a range that a split hands to the new range (007 FR-022): its GC threshold,
//! its last mark and the whole idempotence table go to both halves, because a retry can reach
//! either and its record carries no data key to say which. A merge joins them again: the range
//! that absorbs takes the other's table and the greater threshold and mark. The new range's end is a local key as
//! well, so that a replica that restarts after the split opens each half with its own bounds
//! whatever Group 0 said when it opened.

use teseladb_hlc::Hlc;
use teseladb_types::GroupId;

use crate::command::{CopiedRecord, DedupKey};
use crate::sm::{
    dedup_key, embed_mark_key, encode_hlc, end_key, gc_threshold_key, last_mark_key,
    parse_record_value, record_value, record_value_reaching,
};

/// The local keys and values with which `new_range`, ending at `new_end`, starts: its parent's
/// GC threshold `gc`, last mark `last` and idempotence records `records`.
pub fn split_writes(
    new_range: GroupId,
    new_end: &[u8],
    gc: Hlc,
    last: Hlc,
    records: &[CopiedRecord],
) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut out = vec![
        (gc_threshold_key(new_range), encode_hlc(gc).to_vec()),
        (last_mark_key(new_range), encode_hlc(last).to_vec()),
        (end_key(new_range), new_end.to_vec()),
    ];
    out.extend(records.iter().map(|r| {
        (
            dedup_key(new_range, r.key.lsid, r.key.txn_number, r.key.stmt_id),
            match &r.reach {
                Some(k) => record_value_reaching(r.mark, k, &r.result),
                None => record_value(r.mark, &r.result),
            },
        )
    }));
    out
}

/// The local keys and values a range takes when it absorbs its right neighbour (007 FR-022): its
/// new end `end`, the greater GC threshold `gc` and last mark `last` of the two, and the right
/// range's idempotence `records`, which join its own table: the same keys a split gives a new
/// range.
pub fn merge_writes(
    range: GroupId,
    end: &[u8],
    gc: Hlc,
    last: Hlc,
    records: &[CopiedRecord],
) -> Vec<(Vec<u8>, Vec<u8>)> {
    split_writes(range, end, gc, last, records)
}

/// The embedding mark of a search index of levels 2 and 3 in a range (026 FR-044): every
/// committed version up to `mark` of a document with the indexed field has its vectors applied,
/// was left without vector with its reason, or gives none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EmbedMark {
    /// The search index.
    pub index: u64,
    /// Its mark in the range.
    pub mark: Hlc,
}

/// The interval of range `g`'s embedding marks: what a split reads to hand them on.
pub fn embed_marks_interval(g: GroupId) -> (Vec<u8>, Vec<u8>) {
    crate::sm::embed_mark_interval(g)
}

/// The local keys and values of `marks` in `range`: a split gives the new range each mark as the
/// parent has it (`contracts/derived-writes.md` of 026), and a merge writes the joined ones.
pub fn embed_mark_writes(range: GroupId, marks: &[EmbedMark]) -> Vec<(Vec<u8>, Vec<u8>)> {
    marks.iter().map(|m| (embed_mark_key(range, m.index), encode_hlc(m.mark).to_vec())).collect()
}

/// Bytes of an embedding mark's local key: the local prefix of the range and the index.
const EMBED_MARK_KEY: usize = RECORD_PREFIX + 8;

/// The embedding mark of a local key and its stored value; `None` for any other local key.
pub fn embed_mark_of(key: &[u8], stored: &[u8]) -> Option<EmbedMark> {
    let range = GroupId(u64::from_be_bytes(key.get(1..9)?.try_into().ok()?));
    if key.len() != EMBED_MARK_KEY || !key.starts_with(&embed_marks_interval(range).0) {
        return None;
    }
    let index = u64::from_be_bytes(key[RECORD_PREFIX..].try_into().ok()?);
    let mark = crate::sm::decode_hlc(stored)?;
    Some(EmbedMark { index, mark })
}

/// The marks of the range that absorbs its right neighbour (026 FR-044): per index the smaller of
/// the two, and zero for an index one side has no mark for, which has embedded nothing there.
/// Sorted by index.
pub fn merge_embed_marks(left: &[EmbedMark], right: &[EmbedMark]) -> Vec<EmbedMark> {
    const ZERO: Hlc = Hlc { physical: 0, logical: 0 };
    let find = |side: &[EmbedMark], index: u64| {
        side.iter().find(|m| m.index == index).map_or(ZERO, |m| m.mark)
    };
    let mut indexes: Vec<u64> = left.iter().chain(right).map(|m| m.index).collect();
    indexes.sort_unstable();
    indexes.dedup();
    indexes
        .into_iter()
        .map(|index| EmbedMark { index, mark: find(left, index).min(find(right, index)) })
        .collect()
}

/// Bytes of a record's local key before its statement: the local prefix of the range.
const RECORD_PREFIX: usize = 10;

/// The record of an idempotence record's local key and stored value; the key is the inverse of
/// [`dedup_key`].
pub fn record_of(key: &[u8], stored: &[u8]) -> Option<CopiedRecord> {
    let s = key.get(RECORD_PREFIX..)?;
    if s.len() != 28 {
        return None;
    }
    let lsid = u128::from_be_bytes(s[..16].try_into().ok()?);
    let txn = u64::from_be_bytes(s[16..24].try_into().ok()?) ^ (1 << 63);
    let stmt_id = u32::from_be_bytes(s[24..].try_into().ok()?);
    let (mark, result) = parse_record_value(stored)?;
    let reach = crate::sm::record_reach(stored).map(<[u8]>::to_vec);
    let key = DedupKey { lsid, txn_number: txn as i64, stmt_id };
    Some(CopiedRecord { key, mark, result: result.to_vec(), reach })
}

/// Whether a split at `at` gives record `r` to its new range (007 FR-022): a retry goes to the
/// range of its first key, so only a statement that wrote a key at or past `at` can be retried
/// there. A record that does not keep its greatest key goes, as before records kept it.
pub fn reaches(r: &CopiedRecord, at: &[u8]) -> bool {
    r.reach.as_deref().is_none_or(|k| k >= at)
}

/// The leader's read of a range's whole idempotence table before a split.
pub struct RecordScan {
    cursor: teseladb_lsm::Scan,
    records: Vec<CopiedRecord>,
}

impl RecordScan {
    /// A read of range `g`'s live records.
    pub fn new(lsm: &std::cell::RefCell<teseladb_lsm::Lsm>, g: GroupId) -> RecordScan {
        let (start, end) = crate::sm::dedup_interval(g);
        let newest = Hlc { physical: u64::MAX, logical: u32::MAX };
        RecordScan { cursor: lsm.borrow().view().scan(&start, &end, newest), records: Vec::new() }
    }

    /// Moves the read on: every record once it ends, `None` while a block is being read and
    /// `Some(Err(()))` if the LSM failed or a key is not a record.
    pub fn step(
        &mut self,
        lsm: &std::cell::RefCell<teseladb_lsm::Lsm>,
    ) -> Option<Result<Vec<CopiedRecord>, ()>> {
        loop {
            match self.cursor.next(&mut lsm.borrow_mut()) {
                // One visible version per key: a purged record does not show up.
                teseladb_lsm::Step::Item(i) => match record_of(&i.key, &i.value) {
                    Some(r) => self.records.push(r),
                    None => return Some(Err(())),
                },
                teseladb_lsm::Step::Done => return Some(Ok(std::mem::take(&mut self.records))),
                teseladb_lsm::Step::Miss(_) => return None,
                teseladb_lsm::Step::Failed(_) => return Some(Err(())),
            }
        }
    }
}

/// What a split at `at` of a range ending at `end` counts for the right half's live bytes
/// (D-068, 026 FR-066): the data of `[at, end)` and, for each interval of the range's derived
/// writes in `derived` (one per search index, [`crate::sm::RangeState::embed_gc_intervals`]),
/// the derived writes of the documents from `at` on, which a split cuts by the same key.
#[must_use]
pub fn split_count_spans(
    at: &[u8],
    end: &[u8],
    derived: &[(Vec<u8>, Vec<u8>)],
) -> Vec<(Vec<u8>, Vec<u8>)> {
    let indexes = derived.iter().filter_map(|(lo, _)| teseladb_keys::space::derived_index(lo));
    std::iter::once((at.to_vec(), end.to_vec()))
        .chain(indexes.map(|index| teseladb_keys::space::derived_span(index, at, end)))
        .collect()
}

/// The leader's count of the live bytes of `[at, end)` before a split (D-068): the right half's
/// counter goes in `Split`, and the left half keeps the rest.
pub struct LiveScan {
    cursor: teseladb_lsm::Scan,
    /// The intervals still to count after the one the cursor reads.
    rest: std::vec::IntoIter<(Vec<u8>, Vec<u8>)>,
    bytes: u64,
    /// Faulty variant (007 T017): the intents it passes over, which the split drops.
    #[cfg(teseladb_bug = "split_loses_intents")]
    pub intents: Vec<(Vec<u8>, Hlc, Vec<u8>)>,
}

/// The newest mark: a count reads every key at its last version.
const NEWEST: Hlc = Hlc { physical: u64::MAX, logical: u32::MAX };

impl LiveScan {
    /// A count of `[start, end)` at its newest versions.
    pub fn new(lsm: &std::cell::RefCell<teseladb_lsm::Lsm>, start: &[u8], end: &[u8]) -> LiveScan {
        LiveScan::over(lsm, vec![(start.to_vec(), end.to_vec())])
    }

    /// A count of each interval of `spans` at its newest versions, one after the other.
    #[must_use]
    pub fn over(
        lsm: &std::cell::RefCell<teseladb_lsm::Lsm>,
        spans: Vec<(Vec<u8>, Vec<u8>)>,
    ) -> LiveScan {
        let mut rest = spans.into_iter();
        let (start, end) = rest.next().unwrap_or_default();
        LiveScan {
            cursor: lsm.borrow().view().scan(&start, &end, NEWEST),
            rest,
            bytes: 0,
            #[cfg(teseladb_bug = "split_loses_intents")]
            intents: Vec::new(),
        }
    }

    /// Moves the count on: the bytes once it ends, `None` while a block is being read and
    /// `Some(Err(()))` if the LSM failed. A version's bytes are those `Write` counts: its key, its
    /// type and its value; a derived write's, its key and its stored value.
    pub fn step(&mut self, lsm: &std::cell::RefCell<teseladb_lsm::Lsm>) -> Option<Result<u64, ()>> {
        loop {
            let step = self.cursor.next(&mut lsm.borrow_mut());
            match step {
                // The stored value is the type followed by the value: the same bytes.
                teseladb_lsm::Step::Item(i) => {
                    self.bytes += (i.key.len() + i.value.len()) as u64;
                    #[cfg(teseladb_bug = "split_loses_intents")]
                    if i.kind == teseladb_lsm::Kind::Intent {
                        self.intents.push((i.key.clone(), i.ts, i.value.to_vec()));
                    }
                }
                teseladb_lsm::Step::Done => match self.rest.next() {
                    Some((start, end)) => {
                        self.cursor = lsm.borrow().view().scan(&start, &end, NEWEST);
                    }
                    None => return Some(Ok(self.bytes)),
                },
                teseladb_lsm::Step::Miss(_) => return None,
                teseladb_lsm::Step::Failed(_) => return Some(Err(())),
            }
        }
    }
}
