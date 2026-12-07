//! The cold tier's state of a range (025 FR-065, D-196, `contracts/archive.md`,
//! `spec/tla/ArchiveRelease.tla`): for each collection with `archive.release`, the cut below which
//! its documents are frozen and the spans of keys whose windows of dates were released to archived
//! files.
//!
//! - [`crate::command::Command::Freeze`] raises a collection's cut; it only rises. From its entry
//!   a write of a document whose rule field is a date below the cut is refused at every replica
//!   ([`crate::sm::RangeOutput::Frozen`]). The old version of a changed or deleted document is the
//!   leader's to check under the collection's latches before proposing, as for write fences.
//! - [`crate::command::Command::Release`] notes, at its mark, a span and a window `[low, high)`
//!   as released with the manifest entry that holds its rows. The window starts where the windows
//!   already released for every key of the span end, and ends at or below the cut: no key is
//!   released twice, and none skips a window.
//! - A read at a mark hides the local documents of the windows released at or below it
//!   ([`Archive::hides`], [`Archive::block`]), and reads the files' rows instead.
//! - A split gives each half the parts of the spans of its keys and the cuts; a merge takes the
//!   higher cut of a collection and both lists of released spans, without mixing them.
//!
//! The state lives in a local key of the range and in its snapshots.

use std::sync::atomic::{AtomicBool, Ordering};

use teseladb_bson::RawValue;
use teseladb_hlc::Hlc;
use teseladb_types::{DecodeError, Decoder, Encoder};

/// A span `[start, end)` of the data space.
pub type Span = (Vec<u8>, Vec<u8>);

/// The lowest date: the start of a collection's first window.
pub const FIRST: i64 = i64::MIN;

/// The code of a write refused by a release cut: the reference server's `IllegalOperation`.
pub const FROZEN_CODE: i32 = 20;
/// The message of a write refused by a release cut.
pub const FROZEN_MESSAGE: &str =
    "the document's archive date is below the release cut of its collection";

/// The refusal of a write that creates, changes or deletes a document below a release cut, in the
/// form `code\0message` the command layer reads back as `IllegalOperation` (20).
pub fn frozen_refusal() -> crate::host::MutationError {
    crate::host::MutationError(format!("{FROZEN_CODE}\u{0}{FROZEN_MESSAGE}"))
}

/// A window of dates released for a span of keys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Released {
    /// The keys.
    pub span: Span,
    /// The first date of the window, in milliseconds since the epoch ([`FIRST`] for the first).
    pub low: i64,
    /// The first date past the window.
    pub high: i64,
    /// The manifest entry whose file holds the window's rows.
    pub entry: u64,
    /// The mark of the `Release`: reads at or above it hide the local documents.
    pub mark: Hlc,
    /// The leader deleted the index entries of the window's documents
    /// ([`crate::command::Command::ClearedIndexes`], or a `Release` of a collection without
    /// indexes): only then may the compaction drop the documents, whose index keys nobody could
    /// compute afterwards.
    pub indexes_cleared: bool,
}

/// One collection's cut and released windows in the range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frozen {
    /// The keys of the collection's documents in the range.
    pub span: Span,
    /// The rule's date field: a dotted path.
    pub field: String,
    /// The cut: a document whose field is a date below it is frozen.
    pub below: i64,
    /// The released windows.
    pub released: Vec<Released>,
}

/// Why a `Freeze` or a `Release` changes nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// A `Freeze` whose cut is not above the collection's.
    CutDoesNotRise,
    /// A `Freeze` of another field than the collection's cut has.
    OtherField,
    /// A `Freeze` whose span overlaps another collection's.
    Overlaps,
    /// A `Release` of a collection the range has no cut for, or of keys outside it.
    NotFrozen,
    /// A `Release` whose window is empty or ends above the cut.
    AboveCut,
    /// A `Release` whose window does not start where every key's released windows end.
    NotNext,
    /// A `ClearedIndexes` of a window that was not released.
    NotReleased,
}

/// What a read does with the local documents of one data block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hide {
    /// Nothing of it is released: every document is read.
    Nothing,
    /// All of it is released: no document is read.
    All,
    /// Each document's date decides.
    Each,
}

/// The cold tier's state of a range.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Archive {
    frozen: Vec<Frozen>,
}

fn inside(span: &Span, key: &[u8]) -> bool {
    span.0.as_slice() <= key && (span.1.is_empty() || key < span.1.as_slice())
}

fn overlap(a: &Span, b: &Span) -> Option<Span> {
    let start = a.0.as_slice().max(b.0.as_slice()).to_vec();
    let end = match (a.1.is_empty(), b.1.is_empty()) {
        (true, true) => Vec::new(),
        (true, false) => b.1.clone(),
        (false, true) => a.1.clone(),
        (false, false) => a.1.as_slice().min(b.1.as_slice()).to_vec(),
    };
    (end.is_empty() || start < end).then_some((start, end))
}

/// The date of path `field` in document `doc`, when it is a date.
pub fn date_of(doc: teseladb_bson::RawDoc<'_>, field: &str) -> Option<i64> {
    let mut d = doc;
    let mut steps = field.split('.');
    let mut step = steps.next()?;
    loop {
        match (d.get(step)?, steps.next()) {
            (RawValue::DateTime(ms), None) => return Some(ms),
            (RawValue::Document(inner), Some(next)) => (d, step) = (inner, next),
            _ => return None,
        }
    }
}

/// Whether any range of this process ever had a cut or a proposed `Freeze` (025 FR-065): a cut
/// comes only from [`Archive::freeze`] or from reading one ([`Archive::get`]), and a proposal
/// from `RangeHost::archive`. Until then the leader's write evaluation looks at no archive
/// state (MQLR row 12): one load per write instead of a lookup of the range's state machine and
/// of its pending freezes. Never cleared: a node that once had a cut keeps the checks, which find
/// nothing for a range without one.
static IN_USE: AtomicBool = AtomicBool::new(false);

/// Whether any range of this process ever had a cut or a proposed `Freeze` ([`IN_USE`]).
#[must_use]
pub fn in_use() -> bool {
    IN_USE.load(Ordering::Relaxed)
}

/// Notes that a range of this process has a cut or proposes a `Freeze`.
pub(crate) fn note_in_use() {
    if !IN_USE.load(Ordering::Relaxed) {
        IN_USE.store(true, Ordering::Relaxed);
    }
}

impl Archive {
    /// The collections with a cut.
    #[must_use]
    pub fn frozen(&self) -> &[Frozen] {
        &self.frozen
    }

    /// Whether the range has no cut.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.frozen.is_empty()
    }

    fn of(&self, key: &[u8]) -> Option<&Frozen> {
        self.frozen.iter().find(|f| inside(&f.span, key))
    }

    /// The state with the cut of the collection of `span` raised to `below` on `field`.
    ///
    /// # Errors
    ///
    /// A [`Refusal`]: a cut that does not rise, another field, a span over another collection's.
    pub fn freeze(&self, span: &Span, field: &str, below: i64) -> Result<Archive, Refusal> {
        note_in_use();
        let mut out = self.clone();
        match out.frozen.iter_mut().find(|f| f.span == *span) {
            Some(f) if f.field != field => return Err(Refusal::OtherField),
            Some(f) if below <= f.below => return Err(Refusal::CutDoesNotRise),
            Some(f) => f.below = below,
            None if self.frozen.iter().any(|f| overlap(&f.span, span).is_some()) => {
                return Err(Refusal::Overlaps);
            }
            None => {
                out.frozen.push(Frozen {
                    span: span.clone(),
                    field: field.to_owned(),
                    below,
                    released: Vec::new(),
                });
                out.frozen.sort_by(|a, b| a.span.cmp(&b.span));
            }
        }
        Ok(out)
    }

    /// The state with `part` released in the collection of `collection`.
    ///
    /// # Errors
    ///
    /// A [`Refusal`]: no cut for the collection or keys outside it, an empty window or one above
    /// the cut, or a window that does not start where every key's released windows end.
    pub fn release(&self, collection: &Span, part: Released) -> Result<Archive, Refusal> {
        let mut out = self.clone();
        let f = out.frozen.iter_mut().find(|f| f.span == *collection).ok_or(Refusal::NotFrozen)?;
        // An empty or reversed span has no overlap, so it is never within.
        let within = overlap(&f.span, &part.span).is_some_and(|o| o == part.span);
        if !within {
            return Err(Refusal::NotFrozen);
        }
        if part.low >= part.high || part.high > f.below {
            return Err(Refusal::AboveCut);
        }
        if !next_window(&f.released, &part) {
            return Err(Refusal::NotNext);
        }
        f.released.push(part);
        Ok(out)
    }

    /// The state with the index entries of the released window `[low, high)` of the keys `span`
    /// cleared, in the collection of `collection`: every released part of that window inside
    /// `span` gets the mark. Clearing again changes nothing (a new leader repeats the work).
    ///
    /// # Errors
    ///
    /// [`Refusal::NotFrozen`] without a cut for the collection, [`Refusal::NotReleased`] when no
    /// part of that window inside `span` was released.
    pub fn clear_indexes(
        &self,
        collection: &Span,
        span: &Span,
        low: i64,
        high: i64,
    ) -> Result<Archive, Refusal> {
        let mut out = self.clone();
        let f = out.frozen.iter_mut().find(|f| f.span == *collection).ok_or(Refusal::NotFrozen)?;
        let mut found = false;
        for r in f.released.iter_mut().filter(|r| r.low == low && r.high == high) {
            if overlap(&r.span, span).is_some_and(|o| o == r.span) {
                r.indexes_cleared = true;
                found = true;
            }
        }
        if found { Ok(out) } else { Err(Refusal::NotReleased) }
    }

    /// Whether a write of document `doc` at `key` is refused: its rule field is a date below
    /// the cut of its collection.
    #[must_use]
    pub fn refuses(&self, key: &[u8], doc: teseladb_bson::RawDoc<'_>) -> bool {
        self.of(key).is_some_and(|f| date_of(doc, &f.field).is_some_and(|d| d < f.below))
    }

    /// The cut of the collection of `key` and its field, when it has one: what the leader checks
    /// the old version of a document against.
    #[must_use]
    pub fn cut_of(&self, key: &[u8]) -> Option<(&str, i64)> {
        self.of(key).map(|f| (f.field.as_str(), f.below))
    }

    /// Whether a read at `read` hides the local document at `key` whose rule field is `date`.
    #[must_use]
    pub fn hides(&self, key: &[u8], date: i64, read: Hlc) -> bool {
        self.of(key).is_some_and(|f| {
            f.released
                .iter()
                .any(|r| r.mark <= read && inside(&r.span, key) && r.low <= date && date < r.high)
        })
    }

    /// Whether a read at `read` hides the version of `key` whose stored value is `value` (the
    /// LSM's value, its tag first): a document whose rule field is a date of a window released at
    /// or below the mark. What is not a document, or has no date there, is never hidden.
    #[must_use]
    pub fn hides_stored(&self, key: &[u8], value: &[u8], read: Hlc) -> bool {
        let Some(f) = self.of(key) else { return false };
        if f.released.is_empty() || value.first() != Some(&teseladb_lsm::DOCUMENT_VALUE) {
            return false;
        }
        let Ok(doc) = teseladb_keys::stored::raw(&value[1..]) else { return false };
        date_of(doc, &f.field).is_some_and(|d| self.hides(key, d, read))
    }

    /// Whether a write at `at` no longer sees the current version of `key`, of type `tag` and
    /// stored value `value` (without its tag): a document whose rule field is a date of a window
    /// released at or below the mark whose index entries were cleared (`contracts/archive.md`,
    /// «Lecturas»: a document already released is not seen by `update`, `delete`,
    /// `findAndModify` or an upsert, and an `_id` that only the files have gives no duplicate).
    /// Until its index entries are cleared the document is still local with them, so a write
    /// that touches it is refused by the cut ([`Archive::refuses`]) instead: writing over it
    /// would leave its index entries behind.
    #[must_use]
    pub fn released_for_writes(&self, key: &[u8], (tag, value): (u8, &[u8]), at: Hlc) -> bool {
        let Some(f) = self.of(key) else { return false };
        if tag != teseladb_lsm::DOCUMENT_VALUE || !f.released.iter().any(|r| r.indexes_cleared) {
            return false;
        }
        let Ok(doc) = teseladb_keys::stored::raw(value) else { return false };
        let Some(date) = date_of(doc, &f.field) else { return false };
        f.released.iter().any(|r| {
            r.indexes_cleared
                && r.mark <= at
                && inside(&r.span, key)
                && r.low <= date
                && date < r.high
        })
    }

    /// What a read at `read` does with a data block whose keys go from `first` to `last` (both
    /// included) and whose rule field's dates, as its zone map gives them, lie in `dates`
    /// (`None`: the zone map does not know, or a document has a value that is not a date).
    #[must_use]
    pub fn block(&self, first: &[u8], last: &[u8], dates: Option<(i64, i64)>, read: Hlc) -> Hide {
        let Some(f) = self.of(first) else { return Hide::Nothing };
        let seen: Vec<&Released> = f
            .released
            .iter()
            .filter(|r| r.mark <= read)
            .filter(|r| {
                r.span.0.as_slice() <= last && (r.span.1.is_empty() || first < r.span.1.as_slice())
            })
            .collect();
        if seen.is_empty() {
            return Hide::Nothing;
        }
        let Some((min, max)) = dates else { return Hide::Each };
        if seen.iter().all(|r| max < r.low || min >= r.high) {
            return Hide::Nothing;
        }
        let whole = seen.iter().any(|r| {
            inside(&r.span, first) && inside(&r.span, last) && r.low <= min && max < r.high
        });
        // A released span lies inside its collection's, so `last` is inside the collection too.
        if whole { Hide::All } else { Hide::Each }
    }

    /// The part of the state for keys `[start, end)` (an empty `end`: no end): what each half of a
    /// split keeps.
    #[must_use]
    pub fn clip(&self, start: &[u8], end: &[u8]) -> Archive {
        let bounds = (start.to_vec(), end.to_vec());
        let frozen = self
            .frozen
            .iter()
            .filter_map(|f| {
                let span = overlap(&f.span, &bounds)?;
                let released = f
                    .released
                    .iter()
                    .filter_map(|r| {
                        let span = overlap(&r.span, &bounds)?;
                        Some(Released { span, ..r.clone() })
                    })
                    .collect();
                Some(Frozen { span, field: f.field.clone(), below: f.below, released })
            })
            .collect();
        Archive { frozen }
    }

    /// The state of a merge with `right`'s: a collection on both sides takes the higher cut and
    /// both lists of released windows; one on a side keeps its own.
    #[must_use]
    pub fn merged(&self, right: &Archive) -> Archive {
        let mut out = self.clone();
        for r in &right.frozen {
            let joined =
                out.frozen.iter_mut().find(|f| f.field == r.field && touches(&f.span, &r.span));
            match joined {
                Some(f) => {
                    f.span =
                        (f.span.0.clone().min(r.span.0.clone()), wider_end(&f.span.1, &r.span.1));
                    f.below = f.below.max(r.below);
                    f.released.extend(r.released.iter().cloned());
                }
                None => out.frozen.push(r.clone()),
            }
        }
        out.frozen.sort_by(|a, b| a.span.cmp(&b.span));
        out
    }

    /// Writes the state with `e`.
    pub fn put(&self, e: &mut Encoder) {
        e.var(self.frozen.len() as u64);
        for f in &self.frozen {
            e.bytes(&f.span.0).bytes(&f.span.1).bytes(f.field.as_bytes()).i64(f.below);
            e.var(f.released.len() as u64);
            for r in &f.released {
                e.bytes(&r.span.0).bytes(&r.span.1).i64(r.low).i64(r.high).u64(r.entry);
                e.u64(r.mark.physical).u32(r.mark.logical).bool(r.indexes_cleared);
            }
        }
    }

    /// Reads a state [`Archive::put`] wrote.
    ///
    /// # Errors
    ///
    /// A [`DecodeError`] for bytes it did not write.
    pub fn get(d: &mut Decoder<'_>) -> Result<Archive, DecodeError> {
        let n = d.var()?;
        if n > 0 {
            note_in_use();
        }
        let mut frozen = Vec::new();
        for _ in 0..n {
            let span = (d.bytes()?.to_vec(), d.bytes()?.to_vec());
            let at = d.position();
            let field = String::from_utf8(d.bytes()?.to_vec())
                .map_err(|_| DecodeError::InvalidValue { offset: at })?;
            let below = d.i64()?;
            let m = d.var()?;
            let mut released = Vec::new();
            for _ in 0..m {
                let span = (d.bytes()?.to_vec(), d.bytes()?.to_vec());
                let (low, high, entry) = (d.i64()?, d.i64()?, d.u64()?);
                let mark = Hlc { physical: d.u64()?, logical: d.u32()? };
                let indexes_cleared = d.bool()?;
                released.push(Released { span, low, high, entry, mark, indexes_cleared });
            }
            frozen.push(Frozen { span, field, below, released });
        }
        Ok(Archive { frozen })
    }

    /// The value of the range's local key.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut e = Encoder::new();
        self.put(&mut e);
        e.finish()
    }

    /// The state from the value [`Archive::encode`] gave.
    ///
    /// # Errors
    ///
    /// A [`DecodeError`] for bytes it did not write.
    pub fn decode(v: &[u8]) -> Result<Archive, DecodeError> {
        let mut d = Decoder::new(v);
        let out = Archive::get(&mut d)?;
        d.finish()?;
        Ok(out)
    }
}

/// Whether two spans of one collection meet or overlap: the two halves of a split meet.
fn touches(a: &Span, b: &Span) -> bool {
    overlap(a, b).is_some() || a.1 == b.0 || b.1 == a.0
}

fn wider_end(a: &[u8], b: &[u8]) -> Vec<u8> {
    if a.is_empty() || b.is_empty() { Vec::new() } else { a.max(b).to_vec() }
}

/// Whether `part` starts where the windows released for each of its keys end: with [`FIRST`],
/// no window overlaps its span; otherwise none ends past its start, and those that end there
/// cover its whole span.
fn next_window(released: &[Released], part: &Released) -> bool {
    let mine: Vec<(Span, i64)> =
        released.iter().filter_map(|r| overlap(&r.span, &part.span).map(|s| (s, r.high))).collect();
    if part.low == FIRST {
        return mine.is_empty();
    }
    if mine.iter().any(|(_, high)| *high > part.low) {
        return false;
    }
    let mut ending: Vec<Span> =
        mine.into_iter().filter(|(_, high)| *high == part.low).map(|(s, _)| s).collect();
    ending.sort();
    // The spans that end at the window's start, in order, cover the part's span with no gap.
    let mut at = part.span.0.clone();
    for (s, e) in ending {
        if s > at {
            return false;
        }
        if e.is_empty() {
            return true;
        }
        if e > at {
            at = e;
        }
    }
    !part.span.1.is_empty() && at >= part.span.1
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_bson::Document;

    use super::*;

    fn span(s: &[u8], e: &[u8]) -> Span {
        (s.to_vec(), e.to_vec())
    }

    fn mark(p: u64) -> Hlc {
        Hlc { physical: p, logical: 0 }
    }

    fn part(s: &[u8], e: &[u8], low: i64, high: i64, entry: u64, at: u64) -> Released {
        Released { span: span(s, e), low, high, entry, mark: mark(at), indexes_cleared: false }
    }

    const C: (&[u8], &[u8]) = (b"\x01c", b"\x01p");

    fn coll() -> Span {
        span(C.0, C.1)
    }

    #[test]
    fn a_cut_only_rises_on_its_field() {
        let a = Archive::default().freeze(&coll(), "t", 100).unwrap();
        assert_eq!(a.freeze(&coll(), "t", 100), Err(Refusal::CutDoesNotRise));
        assert_eq!(a.freeze(&coll(), "t", 50), Err(Refusal::CutDoesNotRise));
        assert_eq!(a.freeze(&coll(), "u", 200), Err(Refusal::OtherField));
        assert_eq!(a.freeze(&span(b"\x01d", b"\x01z"), "t", 200), Err(Refusal::Overlaps));
        let b = a.freeze(&coll(), "t", 200).unwrap();
        assert_eq!(b.cut_of(b"\x01d"), Some(("t", 200)));
        assert_eq!(b.cut_of(b"\x01p"), None);
    }

    #[test]
    fn a_write_of_a_date_below_the_cut_is_refused() {
        let a = Archive::default().freeze(&coll(), "o.t", 100).unwrap();
        let doc = |d: Document| d.to_bytes().unwrap();
        let old = doc(Document::new()
            .with("o", Document::new().with("t", teseladb_bson::Value::DateTime(50))));
        let new = doc(Document::new()
            .with("o", Document::new().with("t", teseladb_bson::Value::DateTime(150))));
        let none = doc(Document::new().with("x", 1));
        let number = doc(Document::new().with("o", Document::new().with("t", 5)));
        fn raw(b: &[u8]) -> teseladb_bson::RawDoc<'_> {
            teseladb_bson::RawDoc::from_bytes(b).unwrap()
        }
        assert!(a.refuses(b"\x01d", raw(&old)));
        assert!(!a.refuses(b"\x01d", raw(&new)));
        assert!(!a.refuses(b"\x01d", raw(&none)), "without the field it stays local");
        assert!(!a.refuses(b"\x01d", raw(&number)), "a field that is no date stays local");
        assert!(!a.refuses(b"\x01b", raw(&old)), "outside the collection");
    }

    #[test]
    fn windows_are_released_one_after_the_other_below_the_cut() {
        let a = Archive::default().freeze(&coll(), "t", 100).unwrap();
        let first = part(C.0, C.1, FIRST, 50, 1, 10);
        assert_eq!(Archive::default().release(&coll(), first.clone()), Err(Refusal::NotFrozen));
        assert_eq!(a.release(&coll(), part(C.0, C.1, FIRST, 150, 1, 10)), Err(Refusal::AboveCut));
        assert_eq!(
            a.release(&coll(), part(C.0, b"\x01z", FIRST, 50, 1, 10)),
            Err(Refusal::NotFrozen)
        );
        assert_eq!(a.release(&coll(), part(C.0, C.1, 10, 50, 1, 10)), Err(Refusal::NotNext));
        let b = a.release(&coll(), first.clone()).unwrap();
        assert_eq!(b.release(&coll(), first), Err(Refusal::NotNext), "the same window twice");
        assert_eq!(b.release(&coll(), part(C.0, C.1, 40, 90, 2, 11)), Err(Refusal::NotNext));
        assert_eq!(b.release(&coll(), part(C.0, C.1, 60, 90, 2, 11)), Err(Refusal::NotNext));
        // A part of the span may go on alone, and the rest after it.
        let c = b.release(&coll(), part(C.0, b"\x01h", 50, 90, 2, 11)).unwrap();
        assert_eq!(c.release(&coll(), part(C.0, C.1, 90, 100, 3, 12)), Err(Refusal::NotNext));
        let d = c.release(&coll(), part(b"\x01h", C.1, 50, 90, 3, 12)).unwrap();
        assert!(d.release(&coll(), part(C.0, C.1, 90, 100, 4, 13)).is_ok());
    }

    #[test]
    fn a_read_hides_the_released_documents_from_the_mark_of_the_release() {
        let a = Archive::default().freeze(&coll(), "t", 100).unwrap();
        let a = a.release(&coll(), part(C.0, C.1, FIRST, 50, 1, 10)).unwrap();
        assert!(a.hides(b"\x01d", 20, mark(10)));
        assert!(!a.hides(b"\x01d", 20, mark(9)), "a read before the release sees it");
        assert!(!a.hides(b"\x01d", 50, mark(10)), "past the window");
        assert!(!a.hides(b"\x01b", 20, mark(10)), "outside the collection");
        let (first, last) = (b"\x01d".as_slice(), b"\x01f".as_slice());
        assert_eq!(a.block(first, last, Some((10, 40)), mark(10)), Hide::All);
        assert_eq!(a.block(first, last, Some((10, 40)), mark(9)), Hide::Nothing);
        assert_eq!(a.block(first, last, Some((60, 90)), mark(10)), Hide::Nothing);
        assert_eq!(a.block(first, last, Some((40, 60)), mark(10)), Hide::Each);
        assert_eq!(a.block(first, last, None, mark(10)), Hide::Each);
        assert_eq!(a.block(b"\x01d", b"\x01q", Some((10, 40)), mark(10)), Hide::Each);
        assert_eq!(a.block(b"\x01a", b"\x01b", Some((10, 40)), mark(10)), Hide::Nothing);
    }

    #[test]
    fn a_write_no_longer_sees_a_released_document_once_its_index_entries_are_cleared() {
        let a = Archive::default().freeze(&coll(), "t", 100).unwrap();
        let a = a.release(&coll(), part(C.0, C.1, FIRST, 50, 1, 10)).unwrap();
        let old = Document::new().with("t", teseladb_bson::Value::DateTime(20)).to_bytes().unwrap();
        let new = Document::new().with("t", teseladb_bson::Value::DateTime(60)).to_bytes().unwrap();
        let doc = teseladb_lsm::DOCUMENT_VALUE;
        assert!(
            !a.released_for_writes(b"\x01d", (doc, &old), mark(10)),
            "still local with its index entries: the cut refuses the write instead"
        );
        let a = a.clear_indexes(&coll(), &coll(), FIRST, 50).unwrap();
        assert!(a.released_for_writes(b"\x01d", (doc, &old), mark(10)));
        assert!(!a.released_for_writes(b"\x01d", (doc, &old), mark(9)), "before the release");
        assert!(!a.released_for_writes(b"\x01d", (doc, &new), mark(10)), "past the window");
        assert!(!a.released_for_writes(b"\x01b", (doc, &old), mark(10)), "another collection");
        assert!(!a.released_for_writes(b"\x01d", (doc + 1, &old), mark(10)), "not a document");
    }

    #[test]
    fn a_bucket_is_frozen_hidden_and_released_by_its_last_measurement() {
        // A time series' cut is on `control.max.<timeField>` (the archive job's choice): a
        // bucket goes with the window of its last measurement.
        let a = Archive::default().freeze(&coll(), "control.max.t", 100).unwrap();
        let bucket = |min: i64, max: i64| {
            let control = Document::new()
                .with("min", Document::new().with("t", teseladb_bson::Value::DateTime(min)))
                .with("max", Document::new().with("t", teseladb_bson::Value::DateTime(max)));
            Document::new().with("control", control).to_bytes().unwrap()
        };
        let under = bucket(10, 40);
        let across = bucket(40, 120);
        assert!(a.refuses(b"\x01d", teseladb_bson::RawDoc::from_bytes(&under).unwrap()));
        assert!(!a.refuses(b"\x01d", teseladb_bson::RawDoc::from_bytes(&across).unwrap()));
        let a = a.release(&coll(), part(C.0, C.1, FIRST, 50, 1, 10)).unwrap();
        let stored = |b: &[u8]| [&[teseladb_lsm::DOCUMENT_VALUE][..], b].concat();
        assert!(a.hides_stored(b"\x01d", &stored(&under), mark(10)));
        assert!(!a.hides_stored(b"\x01d", &stored(&across), mark(10)));
    }

    #[test]
    fn a_split_cuts_the_spans_and_a_merge_joins_them_without_mixing() {
        let a = Archive::default().freeze(&coll(), "t", 100).unwrap();
        let a = a.release(&coll(), part(C.0, C.1, FIRST, 50, 1, 10)).unwrap();
        let (left, right) = (a.clip(b"\x01a", b"\x01h"), a.clip(b"\x01h", b""));
        assert_eq!(left.frozen()[0].span, span(C.0, b"\x01h"));
        assert_eq!(right.frozen()[0].released[0].span, span(b"\x01h", C.1));
        assert!(left.hides(b"\x01d", 20, mark(10)) && right.hides(b"\x01k", 20, mark(10)));
        assert!(!left.hides(b"\x01k", 20, mark(10)));
        // The right half goes on alone: a higher cut and a window of its own.
        let right = right.freeze(&span(b"\x01h", C.1), "t", 200).unwrap();
        let right =
            right.release(&span(b"\x01h", C.1), part(b"\x01h", C.1, 50, 150, 2, 20)).unwrap();
        let joined = left.merged(&right);
        assert_eq!(joined.frozen().len(), 1);
        assert_eq!(joined.frozen()[0].span, coll());
        assert_eq!(joined.frozen()[0].below, 200, "the higher cut");
        assert!(joined.hides(b"\x01k", 120, mark(20)) && !joined.hides(b"\x01d", 120, mark(20)));
        assert_eq!(joined.frozen()[0].released.len(), 3, "the windows are not mixed");
        assert_eq!(Archive::decode(&joined.encode()), Ok(joined.clone()));
        assert!(Archive::decode(&[1]).is_err());
        assert_eq!(Archive::default().clip(b"\x01a", b""), Archive::default());
    }

    /// A collection whose span has no end holds every key past its start; the collections stay in key order.
    #[test]
    fn a_span_without_an_end_holds_every_key_past_its_start() {
        let open = span(b"\x01p", b"");
        let a = Archive::default().freeze(&open, "t", 100).unwrap();
        let a = a.freeze(&coll(), "t", 100).unwrap();
        assert_eq!(a.frozen()[0].span, coll(), "in key order");
        assert_eq!(a.cut_of(b"\x01zz"), Some(("t", 100)));
        assert_eq!(a.freeze(&span(b"\x01q", b""), "t", 200), Err(Refusal::Overlaps));
        let b = a.release(&open, part(b"\x01p", b"", FIRST, 50, 1, 10)).unwrap();
        assert!(b.hides(b"\x01zz", 20, mark(10)));
        assert_eq!(b.block(b"\x01q", b"\x01r", Some((10, 40)), mark(10)), Hide::All);
        // The next window of a part of the open span starts where the first ended.
        assert!(b.release(&open, part(b"\x01q", b"", 50, 90, 2, 11)).is_ok());
    }

    #[test]
    fn a_release_of_an_empty_window_or_span_or_after_a_gap_is_refused() {
        let a = Archive::default().freeze(&coll(), "t", 100).unwrap();
        assert_eq!(a.release(&coll(), part(C.0, C.1, 50, 50, 1, 10)), Err(Refusal::AboveCut));
        assert_eq!(
            a.release(&coll(), part(b"\x01h", b"\x01d", FIRST, 50, 1, 10)),
            Err(Refusal::NotFrozen),
            "a reversed span"
        );
        assert_eq!(
            a.release(&span(b"\x01x", b""), part(b"\x01x", b"", FIRST, 50, 1, 10)),
            Err(Refusal::NotFrozen)
        );
        // Only the upper half released its first window: the whole span cannot go on after it.
        let b = a.release(&coll(), part(b"\x01h", C.1, FIRST, 50, 1, 10)).unwrap();
        assert_eq!(b.release(&coll(), part(C.0, C.1, 50, 90, 2, 11)), Err(Refusal::NotNext));
    }

    #[test]
    fn clearing_needs_a_window_released_whole_inside_the_span() {
        let a = Archive::default().freeze(&coll(), "t", 100).unwrap();
        let a = a.release(&coll(), part(C.0, C.1, FIRST, 50, 1, 10)).unwrap();
        let half = span(C.0, b"\x01h");
        assert_eq!(a.clear_indexes(&coll(), &half, FIRST, 50), Err(Refusal::NotReleased));
        assert_eq!(a.clear_indexes(&coll(), &coll(), FIRST, 40), Err(Refusal::NotReleased));
        assert_eq!(a.clear_indexes(&half, &half, FIRST, 50), Err(Refusal::NotFrozen));
    }

    #[test]
    fn what_is_not_a_released_document_is_never_hidden() {
        let date = |ms: i64| Document::new().with("t", teseladb_bson::Value::DateTime(ms));
        let stored =
            |d: Document| [&[teseladb_lsm::DOCUMENT_VALUE][..], &d.to_bytes().unwrap()].concat();
        let a = Archive::default().freeze(&coll(), "t", 100).unwrap();
        assert!(!a.hides_stored(b"\x01d", &stored(date(20)), mark(10)), "nothing released");
        let a = a.release(&coll(), part(C.0, C.1, FIRST, 50, 1, 10)).unwrap();
        assert!(a.hides_stored(b"\x01d", &stored(date(20)), mark(10)));
        assert!(!a.hides_stored(b"\x01b", &stored(date(20)), mark(10)), "another collection");
        let mut other = stored(date(20));
        other[0] = teseladb_lsm::DOCUMENT_VALUE + 1;
        assert!(!a.hides_stored(b"\x01d", &other, mark(10)), "not a document");
        let broken = [teseladb_lsm::DOCUMENT_VALUE, 9, 0];
        assert!(!a.hides_stored(b"\x01d", &broken, mark(10)), "not readable");
    }

    #[test]
    fn a_write_sees_documents_of_windows_not_cleared_or_outside_the_cleared_part() {
        let doc = teseladb_lsm::DOCUMENT_VALUE;
        let date = |ms: i64| {
            Document::new().with("t", teseladb_bson::Value::DateTime(ms)).to_bytes().unwrap()
        };
        let a = Archive::default().freeze(&coll(), "t", 100).unwrap();
        let a = a.release(&coll(), part(C.0, b"\x01h", FIRST, 50, 1, 10)).unwrap();
        let a = a.release(&coll(), part(b"\x01h", C.1, FIRST, 50, 2, 10)).unwrap();
        let a = a.release(&coll(), part(C.0, b"\x01h", 50, 90, 3, 11)).unwrap();
        let a = a.clear_indexes(&coll(), &span(C.0, b"\x01h"), 50, 90).unwrap();
        assert!(a.released_for_writes(b"\x01d", (doc, &date(60)), mark(11)));
        assert!(
            !a.released_for_writes(b"\x01d", (doc, &date(20)), mark(11)),
            "a window not cleared"
        );
        assert!(
            !a.released_for_writes(b"\x01k", (doc, &date(60)), mark(11)),
            "outside the cleared part"
        );
        let none = Document::new().with("x", 1).to_bytes().unwrap();
        assert!(!a.released_for_writes(b"\x01d", (doc, &none), mark(11)), "no date");
        assert!(!a.released_for_writes(b"\x01d", (doc, &[9, 0]), mark(11)), "not readable");
    }

    #[test]
    fn a_block_before_every_released_part_is_read_whole() {
        let a = Archive::default().freeze(&coll(), "t", 100).unwrap();
        let a = a.release(&coll(), part(b"\x01h", C.1, FIRST, 50, 1, 10)).unwrap();
        assert_eq!(a.block(b"\x01d", b"\x01f", Some((10, 40)), mark(10)), Hide::Nothing);
        assert_eq!(a.block(b"\x01d", b"\x01k", Some((10, 40)), mark(10)), Hide::Each);
    }

    /// A merge joins the parts of one collection that meet, in either order and with an open end, and keeps
    /// apart those of another field or that do not meet.
    #[test]
    fn a_merge_joins_only_parts_of_one_collection_that_meet() {
        let freeze = |s: Span, field: &str| Archive::default().freeze(&s, field, 100).unwrap();
        let low = freeze(span(C.0, b"\x01h"), "t");
        let joined = freeze(span(b"\x01h", b""), "t").merged(&low);
        assert_eq!(joined.frozen().len(), 1);
        assert_eq!(joined.frozen()[0].span, span(C.0, b""), "the open end stays open");
        let apart = low.merged(&freeze(span(b"\x01x", b"\x01z"), "t"));
        assert_eq!(apart.frozen().len(), 2, "parts that do not meet");
        let other =
            freeze(span(b"\x01x", b"\x01z"), "t").merged(&freeze(span(b"\x01h", b"\x01x"), "u"));
        assert_eq!(other.frozen().len(), 2, "another field");
        assert_eq!(other.frozen()[0].field, "u", "in key order");
    }

    #[test]
    fn a_field_name_that_is_not_utf8_does_not_decode() {
        let mut e = Encoder::new();
        e.var(1);
        e.bytes(C.0).bytes(C.1).bytes(&[0xff]).i64(100);
        e.var(0);
        assert!(matches!(Archive::decode(&e.finish()), Err(DecodeError::InvalidValue { .. })));
    }

    #[test]
    fn a_date_is_found_under_documents_only_at_the_end_of_its_path() {
        let raw = |d: &Document| d.to_bytes().unwrap();
        let at =
            |d: &Document, f: &str| date_of(teseladb_bson::RawDoc::from_bytes(&raw(d)).unwrap(), f);
        let inner = Document::new().with("t", teseladb_bson::Value::DateTime(7));
        let d = Document::new().with("o", inner.clone()).with("n", 3);
        assert_eq!(at(&d, "o.t"), Some(7));
        assert_eq!(at(&d, "o"), None, "a document is no date");
        assert_eq!(at(&d, "o.t.x"), None, "past a date");
        assert_eq!(at(&d, "n.t"), None, "under a number");
        assert_eq!(at(&d, "o.u"), None, "missing");
    }

    fn window(span: (&[u8], &[u8]), low: i64, high: i64) -> super::Released {
        let mark = teseladb_hlc::Hlc { physical: 1, logical: 0 };
        let span = (span.0.to_vec(), span.1.to_vec());
        super::Released { span, low, high, entry: 1, mark, indexes_cleared: false }
    }

    /// 025 FR-065: a window starts where the windows released before it end over every key of its span, with no gap;
    /// a window released over keys without an end covers whatever follows.
    #[test]
    fn a_window_follows_the_released_ones_only_where_they_end_over_its_keys() {
        use super::next_window;
        let part = window((b"b", b"f"), 10, 20);
        let first_half = window((b"a", b"d"), 0, 10);
        let second_half = window((b"c", b"g"), 0, 10);
        assert!(
            next_window(&[first_half.clone(), second_half.clone()], &part),
            "two windows that overlap cover it"
        );
        assert!(!next_window(std::slice::from_ref(&first_half), &part), "a gap after the first");
        let open = window((b"a", b""), 0, 10);
        assert!(
            next_window(std::slice::from_ref(&open), &part),
            "a window without an end covers it"
        );
        assert!(next_window(&[open], &window((b"b", b""), 10, 20)));
        assert!(
            !next_window(&[first_half], &window((b"b", b""), 10, 20)),
            "a part without an end needs an open one"
        );
        let (outer, inner) = (window((b"a", b"d"), 0, 10), window((b"b", b"c"), 0, 10));
        assert!(next_window(&[outer, inner], &window((b"a", b"d"), 10, 20)), "one inside another");
        assert!(
            !next_window(&[second_half], &window((b"a", b"g"), 5, 20)),
            "it starts inside a released window"
        );
    }

    /// The span of two windows that meet reaches the wider end, an empty end being past every key.
    #[test]
    fn the_wider_end_of_two_spans_is_the_later_or_none() {
        assert_eq!(super::wider_end(b"c", b"e"), b"e".to_vec());
        assert_eq!(super::wider_end(b"", b"e"), Vec::<u8>::new());
        assert_eq!(super::wider_end(b"c", b""), Vec::<u8>::new());
    }
}
