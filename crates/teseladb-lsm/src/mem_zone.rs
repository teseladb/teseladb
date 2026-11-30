//! The zones of a memtable (FR-039): for each collection whose documents it holds versions of,
//! what those versions hold of their top-level fields, as the zone of a data block does
//! ([`crate::sst::zone`]). A scan with a filter asks them before it reads the memtable: a
//! collection whose summary rules the filter out holds no version the filter accepts.
//!
//! The summaries are the core's, as the rest of what a memtable keeps of itself: a version
//! widens its collection's summary before it goes into the tree, and only the scans of the core
//! ask them. The scans of other threads ask what the core published of them after its last
//! batch ([`ZonesSnapshot`]): a fold of an aggregation that runs off its core read its whole
//! interval without them, 61 % more entries on the one-node load (run n10f of 002).
//! A summary covers every version of its collection in the memtable, old ones too; a
//! deletion and a history value match no filter and leave it as it is. An intent, a `Retract` or
//! a value that is not a document leaves the collection without a summary until the memtable
//! goes.

use std::sync::Arc;

use teseladb_keys::space;
use teseladb_keys::zone::{Bounds, Zones};

use crate::entry::Kind;
use crate::sst::zone::{Field, bound};
use crate::{DOCUMENT_VALUE, HISTORY_VALUE};

/// Fields a summary keeps: the first ones its collection's documents bring.
const MAX_FIELDS: usize = 16;

/// What a memtable knows of the documents of one collection.
#[derive(Clone, Debug, Default)]
struct Summary {
    /// A version that is neither a document, the history of one nor a deletion came: the
    /// summary says nothing any more.
    unknown: bool,
    names: Vec<Box<str>>,
    /// By the place of its name.
    fields: Vec<Field>,
    /// A document brought a field beyond the ones kept: a field without a name here may be in
    /// some version.
    more: bool,
}

impl Summary {
    fn add(&mut self, kind: Kind, value: &[u8], buf: &mut Vec<u8>) {
        if self.unknown {
            return;
        }
        match (kind, value.first().copied()) {
            (Kind::Delete, _) | (Kind::Put, Some(HISTORY_VALUE)) => {}
            (Kind::Put, Some(DOCUMENT_VALUE)) => match teseladb_keys::stored::raw(&value[1..]) {
                Ok(doc) => {
                    for (name, value) in doc.iter() {
                        self.field(name, bound(value, buf));
                    }
                }
                Err(_) => self.unknown = true,
            },
            _ => self.unknown = true,
        }
    }

    fn field(&mut self, name: &str, encoded: Option<&[u8]>) {
        let at = match self.names.iter().position(|n| &**n == name) {
            Some(at) => at,
            None if self.names.len() < MAX_FIELDS => {
                self.names.push(name.into());
                self.fields.push(Field::Absent);
                self.names.len() - 1
            }
            None => {
                self.more = true;
                return;
            }
        };
        self.fields[at].widen(encoded);
    }

    /// The bytes the summary holds from the allocator.
    fn heap_bytes(&self) -> usize {
        self.names.capacity() * size_of::<Box<str>>()
            + self.names.iter().map(|n| n.len()).sum::<usize>()
            + self.fields.capacity() * size_of::<Field>()
            + self.fields.iter().map(Field::heap_bytes).sum::<usize>()
    }
}

impl Zones for Summary {
    fn field(&self, name: &str) -> Bounds<'_> {
        if self.unknown {
            return Bounds::Unknown;
        }
        match self.names.iter().position(|n| &**n == name) {
            Some(at) => self.fields[at].bounds(),
            None if self.more => Bounds::Unknown,
            // A nested path (025 FR-058): the summary counts top-level fields, so it knows the
            // path is absent only when the field it starts from is.
            None => match name.split_once(teseladb_keys::columns::PATH_SEPARATOR) {
                Some((top, _)) if self.names.iter().any(|n| &**n == top) => Bounds::Unknown,
                _ => Bounds::Absent,
            },
        }
    }
}

/// The summaries of a memtable, by the prefix of each collection's documents
/// ([`space::documents_prefix`]).
#[derive(Debug, Default)]
pub(crate) struct MemZones {
    /// Each summary is shared with the snapshots taken of it: the next version of its
    /// collection copies it first.
    collections: Collections,
    encoded: Vec<u8>,
}

/// The summaries by the prefix of their collection's documents.
type Collections = Vec<(Arc<[u8]>, Arc<Summary>)>;

/// Whether a version of the documents under `prefix` may be one `may_match` accepts, by the
/// summaries `collections`: `false` when there is none of them, or theirs rules it out.
fn asked(collections: &Collections, prefix: &[u8], may_match: &dyn Fn(&dyn Zones) -> bool) -> bool {
    match collections.iter().find(|(p, _)| &**p == prefix) {
        None => false,
        Some((_, s)) => s.unknown || may_match(s.as_ref()),
    }
}

/// The summaries of a memtable as they were once `noted` of its versions had come, which the
/// core publishes for the scans of other threads (FR-039).
#[derive(Debug, Default)]
pub(crate) struct ZonesSnapshot {
    noted: u64,
    collections: Collections,
}

impl ZonesSnapshot {
    /// How many versions of the memtable had come when it was taken.
    pub(crate) fn noted(&self) -> u64 {
        self.noted
    }

    /// As [`MemZones::may_match`], of the versions it covers.
    pub(crate) fn may_match(&self, prefix: &[u8], may_match: &dyn Fn(&dyn Zones) -> bool) -> bool {
        asked(&self.collections, prefix, may_match)
    }
}

impl MemZones {
    /// Counts a version of logical key `key` before it goes into the memtable; the bytes the
    /// summaries grew by.
    pub(crate) fn note(&mut self, key: &[u8], kind: Kind, value: &[u8]) -> u64 {
        let Some(prefix) = space::documents_prefix(key) else { return 0 };
        let mut grown = 0;
        let at = match self.collections.iter().position(|(p, _)| &**p == prefix) {
            Some(at) => at,
            None => {
                let before = self.collections.capacity();
                self.collections.push((prefix.into(), Arc::default()));
                let slots = self.collections.capacity() - before;
                grown += slots * size_of::<(Arc<[u8]>, Arc<Summary>)>()
                    + prefix.len()
                    + size_of::<Summary>();
                self.collections.len() - 1
            }
        };
        // Its own copy, if a snapshot holds the one it had.
        let summary = Arc::make_mut(&mut self.collections[at].1);
        let before = summary.heap_bytes();
        summary.add(kind, value, &mut self.encoded);
        // A set of values that became an interval holds less: the count only grows.
        grown += summary.heap_bytes().saturating_sub(before);
        grown as u64
    }

    /// Whether a version of the documents under `prefix` may be one `may_match` accepts:
    /// `false` when the memtable holds no version of them, or their summary rules it out.
    pub(crate) fn may_match(&self, prefix: &[u8], may_match: &dyn Fn(&dyn Zones) -> bool) -> bool {
        asked(&self.collections, prefix, may_match)
    }

    /// What the summaries hold now that `noted` versions have come, for the scans of other
    /// threads: the summaries themselves, shared.
    pub(crate) fn snapshot(&self, noted: u64) -> ZonesSnapshot {
        ZonesSnapshot { noted, collections: self.collections.clone() }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_bson::{Document, RawValue};
    use teseladb_keys::{Direction, KeyBuilder, TypeBits, encode_value};

    use super::*;

    fn key(collection: u32, id: i32) -> Vec<u8> {
        KeyBuilder::document(1, collection, RawValue::Int32(id)).as_bytes().to_vec()
    }

    fn stored(d: &Document) -> Vec<u8> {
        [&[DOCUMENT_VALUE][..], &d.to_bytes().unwrap()].concat()
    }

    fn doc(a: i32) -> Vec<u8> {
        stored(&Document::new().with("a", a).with("pad", "p".repeat(100)))
    }

    fn encoded(a: i32) -> Vec<u8> {
        let mut out = Vec::new();
        encode_value(&mut out, RawValue::Int32(a), Direction::Ascending, &mut TypeBits::default());
        out
    }

    /// Whether a summary may hold a document with field `a` equal to `x`.
    fn may_hold_a(x: i32) -> impl Fn(&dyn Zones) -> bool {
        move |z| z.field("a").may_hold(&encoded(x))
    }

    #[test]
    fn a_nested_path_is_absent_only_where_the_field_it_starts_from_is() {
        let mut s = Summary::default();
        let mut buf = Vec::new();
        let d = stored(&Document::new().with("o", Document::new().with("x", 1)));
        s.add(Kind::Put, &d, &mut buf);
        let path = |steps: &[&str]| teseladb_keys::columns::path_key(steps);
        assert_eq!(s.field(&path(&["o", "x"])), Bounds::Unknown);
        assert_eq!(s.field(&path(&["q", "x"])), Bounds::Absent);
        s.more = true;
        assert_eq!(s.field(&path(&["q", "x"])), Bounds::Unknown);
    }

    fn prefix(collection: u32) -> Vec<u8> {
        KeyBuilder::index_prefix(1, collection, 0).as_bytes().to_vec()
    }

    #[test]
    fn a_summary_holds_the_values_of_every_version_of_its_collection() {
        let mut z = MemZones::default();
        assert!(!z.may_match(&prefix(7), &may_hold_a(1)), "no version of the collection yet");
        for a in [1, 5, 9] {
            z.note(&key(7, a), Kind::Put, &doc(a));
        }
        z.note(&key(8, 1), Kind::Put, &doc(500));
        assert!(z.may_match(&prefix(7), &may_hold_a(5)));
        assert!(!z.may_match(&prefix(7), &may_hold_a(4)), "none of its three values");
        assert!(!z.may_match(&prefix(7), &may_hold_a(500)), "another collection's value");
        assert!(z.may_match(&prefix(8), &may_hold_a(500)));
        // A deletion, the history of a document and the entries of an index change nothing.
        z.note(&key(7, 1), Kind::Delete, &[]);
        z.note(&key(7, 5), Kind::Put, &[HISTORY_VALUE, 1, 2, 3]);
        let index = KeyBuilder::index_prefix(1, 7, 3);
        z.note(index.as_bytes(), Kind::Put, &[9, 9]);
        assert!(!z.may_match(&prefix(7), &may_hold_a(4)));
        // With a ninth value the field keeps its bounds, and a value between them may be there.
        for a in [20, 30, 40, 50, 60, 70] {
            z.note(&key(7, a), Kind::Put, &doc(a));
        }
        assert!(z.may_match(&prefix(7), &may_hold_a(4)));
        assert!(!z.may_match(&prefix(7), &may_hold_a(500)));
    }

    #[test]
    fn a_field_no_version_holds_is_absent_and_one_past_the_kept_ones_unknown() {
        let mut z = MemZones::default();
        z.note(&key(7, 1), Kind::Put, &doc(1));
        let has_b = |z: &dyn Zones| z.field("b") != Bounds::Absent;
        assert!(!z.may_match(&prefix(7), &has_b));
        // A long value leaves its field unknown.
        let unknown_pad = |z: &dyn Zones| z.field("pad") == Bounds::Unknown;
        assert!(z.may_match(&prefix(7), &unknown_pad));
        let mut wide = Document::new();
        for i in 0..MAX_FIELDS + 1 {
            wide = wide.with(format!("f{i}"), i as i32);
        }
        z.note(&key(7, 2), Kind::Put, &stored(&wide));
        assert!(z.may_match(&prefix(7), &has_b), "a field beyond the kept ones may be any");
    }

    #[test]
    fn an_intent_a_retraction_or_another_value_leaves_the_collection_unknown() {
        for (kind, value) in [
            (Kind::Intent, doc(1)),
            (Kind::Retract, Vec::new()),
            (Kind::Put, vec![2, 0, 0]),
            (Kind::Put, vec![DOCUMENT_VALUE, 0xFF]),
        ] {
            let mut z = MemZones::default();
            z.note(&key(7, 1), Kind::Put, &doc(1));
            assert!(!z.may_match(&prefix(7), &may_hold_a(500)));
            z.note(&key(7, 2), kind, &value);
            assert!(z.may_match(&prefix(7), &may_hold_a(500)), "{kind:?}");
            // And stays so whatever comes after.
            z.note(&key(7, 3), Kind::Put, &doc(1));
            assert!(z.may_match(&prefix(7), &may_hold_a(500)), "{kind:?}");
        }
    }

    #[test]
    fn the_summaries_count_the_bytes_they_hold() {
        let mut z = MemZones::default();
        let first = z.note(&key(7, 1), Kind::Put, &doc(1));
        assert!(first > 0);
        assert_eq!(z.note(&key(7, 2), Kind::Put, &doc(1)), 0, "nothing new to keep");
        assert!(z.note(&key(7, 3), Kind::Put, &doc(2)) > 0, "one more value");
        assert_eq!(z.note(&[0, 1, 2], Kind::Put, &doc(9)), 0, "no document's key");
    }
}
