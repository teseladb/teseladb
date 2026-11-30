//! Zone maps (FR-039): for the top-level fields that most documents of a file hold, the lowest
//! and the highest value of each data block, so that a scan with a filter skips the blocks whose
//! interval the filter rules out without reading them.
//!
//! ```text
//! zones := fields(varint) · name(bytes)* · blocks(varint) · block*
//! block := flags(u8) · field*            (the fields only when the block is summarised)
//! field := 0 (unknown) | 1 (absent) | 2 · min(bytes) · max(bytes)
//!          | 3 · values(varint) · value(bytes)*
//! ```
//!
//! A field with at most [`MAX_SET`] distinct values in the block's versions, of at most
//! [`MAX_SET_BYTES`] encoded bytes in all, keeps them one by one in ascending order (3); with
//! more it keeps their bounds (2). A file written before the values were kept has none and
//! reads as it did.
//!
//! Flag bit 0: the block is summarised, every version in it is a document, the history of one or
//! a deletion. Flag bit 1: the logical key of its last version goes on in the next block.
//!
//! The last name of a zone map is [`MARK`], which is no field of a document (a name holds no
//! zero byte): its bounds in a summarised block are both the highest mark of the block's
//! versions, in 12 bytes. A file holds the keys of every range of its core, so its own highest
//! mark says little of one block: a read above every version of a block is often below a
//! newer version of another range in the same file (002 run m1: three plans in four read
//! their whole interval for it). A reader from before the marks takes the name for one more
//! field, which no filter names; a file from before them has none.
//!
//! A file written with the nested paths of 025 FR-058 also counts the paths into the subdocuments
//! of its documents, named as `teseladb_keys::columns::path_key` names them, down to
//! `MAX_DEPTH` steps, the first [`MAX_TRACKED`] of them besides the top-level fields it counts;
//! they take places among the [`MAX_FIELDS`] it keeps as top-level fields do. A path whose way crosses an array in a
//! version of a block is unknown in that block. A reader from before the paths takes their names
//! for fields no filter names.
//!
//! The bounds are encodings of `teseladb_keys::encode_value` and cover every version of the
//! block, old ones too, since a read below the newest version of a key sees an older one. A
//! deletion and a history value match no filter and leave the bounds as they are. A block with
//! an intent, a `Retract`, a value in a value file or a value that is not a document is not
//! summarised, nor is a field whose value is an array or encodes to more than [`MAX_VALUE`]
//! bytes in that block.

use teseladb_bson::{RawDoc, RawValue};
use teseladb_keys::columns::{MAX_DEPTH, PATH_SEPARATOR};
use teseladb_keys::zone::{Bounds, Zones};
use teseladb_keys::{Direction, Hlc, TypeBits, VERSION_LEN, encode_value, space};

use super::{Bad, get_bytes, get_varint, put_bytes, put_varint};
use crate::entry::{self, Kind};
use crate::{DOCUMENT_VALUE, HISTORY_VALUE};

/// Longest encoded value a zone keeps as a bound.
pub(crate) const MAX_VALUE: usize = 64;
/// Distinct top-level fields a file counts: the first ones its documents bring.
const MAX_TRACKED: usize = 64;
/// Names a zone map holds at the most: the fields a file keeps zones for, those most of its
/// documents hold, and [`MARK`].
const MAX_FIELDS: usize = 16;
/// The name under which a zone map keeps the highest mark of each summarised block.
pub(crate) const MARK: &str = "\0mark";

const SUMMARISED: u8 = 1;
const CONTINUES: u8 = 2;

/// Distinct values of a field a block keeps one by one; with more it keeps their bounds.
pub(crate) const MAX_SET: usize = 8;
/// Encoded bytes of the values a block keeps one by one, all of them together, at most.
pub(crate) const MAX_SET_BYTES: usize = 128;

const UNKNOWN: u8 = 0;
const ABSENT: u8 = 1;
const WITHIN: u8 = 2;
const AMONG: u8 = 3;

/// What a block, or a memtable's summary of a collection ([`crate::mem_zone`]), knows of one
/// field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Field {
    Unknown,
    Absent,
    /// Its distinct values, ascending: at most [`MAX_SET`], of [`MAX_SET_BYTES`] in all.
    Among(Vec<Box<[u8]>>),
    Within(Box<[u8]>, Box<[u8]>),
}

/// The encoding of `value` a zone keeps as a bound, written to `buf`: `None` for an array and
/// for a value that encodes to more than [`MAX_VALUE`] bytes, which leave their field unknown.
pub(crate) fn bound<'a>(value: RawValue<'_>, buf: &'a mut Vec<u8>) -> Option<&'a [u8]> {
    match value {
        RawValue::Array(_) => None,
        // A string encodes to its bytes at least: a long one is not encoded to be dropped.
        RawValue::String(s) if s.len() > MAX_VALUE => None,
        v => {
            buf.clear();
            encode_value(buf, v, Direction::Ascending, &mut TypeBits::default());
            (buf.len() <= MAX_VALUE).then_some(buf.as_slice())
        }
    }
}

impl Field {
    /// What the field says to a filter.
    pub(crate) fn bounds(&self) -> Bounds<'_> {
        match self {
            Field::Unknown => Bounds::Unknown,
            Field::Absent => Bounds::Absent,
            Field::Among(values) => Bounds::Among(values),
            Field::Within(min, max) => Bounds::Within { min, max },
        }
    }

    /// The bytes the field holds from the allocator.
    pub(crate) fn heap_bytes(&self) -> usize {
        match self {
            Field::Unknown | Field::Absent => 0,
            Field::Among(values) => {
                values.capacity() * size_of::<Box<[u8]>>()
                    + values.iter().map(|v| v.len()).sum::<usize>()
            }
            Field::Within(min, max) => min.len() + max.len(),
        }
    }

    pub(crate) fn widen(&mut self, encoded: Option<&[u8]>) {
        let Some(v) = encoded else {
            *self = Field::Unknown;
            return;
        };
        match self {
            Field::Unknown => {}
            Field::Absent => *self = Field::Among(vec![v.into()]),
            Field::Among(values) => {
                let Err(at) = values.binary_search_by(|x| (**x).cmp(v)) else { return };
                values.insert(at, v.into());
                let bytes: usize = values.iter().map(|x| x.len()).sum();
                if values.len() <= MAX_SET && bytes <= MAX_SET_BYTES {
                    return;
                }
                // Too many to keep one by one: their bounds from here on.
                if let (Some(min), Some(max)) = (values.first().cloned(), values.last().cloned()) {
                    *self = Field::Within(min, max);
                }
            }
            Field::Within(min, max) => {
                if v < &**min {
                    *min = v.into();
                }
                if v > &**max {
                    *max = v.into();
                }
            }
        }
    }
}

/// One block while it is written.
#[derive(Debug, Default)]
struct Open {
    summarised: bool,
    continues: bool,
    /// By tracked field; a field beyond the end is absent from every version so far.
    fields: Vec<Field>,
    /// The highest mark of its versions so far.
    mark: Option<Hlc>,
    /// The tracked fields that are an array in one of its versions: the paths under them are
    /// unknown in the block.
    opaque: Vec<usize>,
}

/// Builds the zone map of a file as its versions go in.
#[derive(Debug)]
pub(crate) struct ZoneBuilder {
    names: Vec<String>,
    /// Documents holding each tracked field.
    counts: Vec<u64>,
    docs: u64,
    blocks: Vec<Open>,
    open: Open,
    any: bool,
    encoded: Vec<u8>,
    /// Whether it counts nested paths (025 FR-058).
    nested: bool,
    /// How many of the tracked names are paths.
    paths: usize,
    /// The path of the subdocument being walked.
    path: String,
}

impl Default for ZoneBuilder {
    fn default() -> ZoneBuilder {
        ZoneBuilder {
            names: Vec::new(),
            counts: Vec::new(),
            docs: 0,
            blocks: Vec::new(),
            open: Open { summarised: true, ..Open::default() },
            any: false,
            encoded: Vec::new(),
            nested: false,
            paths: 0,
            path: String::new(),
        }
    }
}

impl ZoneBuilder {
    /// A builder that counts nested paths too when `nested` (025 FR-058).
    pub(crate) fn with_nested(nested: bool) -> ZoneBuilder {
        ZoneBuilder { nested, ..ZoneBuilder::default() }
    }

    /// Counts a version of the open block; `value` is `None` when it is in a value file.
    pub(crate) fn add(&mut self, ikey: &[u8], kind: Kind, value: Option<&[u8]>) {
        self.any = true;
        if !self.open.summarised {
            return;
        }
        let (logical, ts) = entry::split(ikey);
        self.open.mark = Some(self.open.mark.map_or(ts, |m| m.max(ts)));
        let tag = value.and_then(|v| v.first().copied());
        match (kind, tag) {
            (Kind::Delete, _) => {}
            (Kind::Put, Some(HISTORY_VALUE)) if space::in_documents(logical) => {}
            (Kind::Put, Some(DOCUMENT_VALUE)) if space::in_documents(logical) => {
                let doc = value.and_then(|v| teseladb_keys::stored::raw(&v[1..]).ok());
                match doc {
                    Some(doc) => self.document(doc),
                    None => self.open.summarised = false,
                }
            }
            _ => self.open.summarised = false,
        }
    }

    fn document(&mut self, doc: RawDoc<'_>) {
        self.docs += 1;
        if self.nested {
            self.path.clear();
            self.walk(doc, 1);
            return;
        }
        for (name, value) in doc.iter() {
            if let Some(at) = self.tracked(name) {
                self.count(at, value);
            }
        }
    }

    /// The number of tracked field `name`, taking a new one while there is room: the paths
    /// have their own room, so they leave the top-level fields theirs.
    fn tracked(&mut self, name: &str) -> Option<usize> {
        if let Some(at) = self.names.iter().position(|n| n == name) {
            return Some(at);
        }
        // Only for a name not tracked yet (MQLR row 5): a top-level name, all there is with the
        // nested piece off, never holds the separator, which BSON keeps out of names.
        let path = self.nested && name.contains(PATH_SEPARATOR);
        if (if path { self.paths } else { self.names.len() - self.paths }) >= MAX_TRACKED {
            return None;
        }
        self.names.push(name.to_owned());
        self.counts.push(0);
        self.paths += usize::from(path);
        Some(self.names.len() - 1)
    }

    fn count(&mut self, at: usize, value: RawValue<'_>) {
        self.counts[at] += 1;
        if self.open.fields.len() <= at {
            self.open.fields.resize(at + 1, Field::Absent);
        }
        self.open.fields[at].widen(bound(value, &mut self.encoded));
    }

    /// Counts the fields of `doc`, the subdocument at `self.path`, at step `depth` of their
    /// paths.
    fn walk(&mut self, doc: RawDoc<'_>, depth: usize) {
        let base = self.path.len();
        for (name, value) in doc.iter() {
            if depth > 1 {
                self.path.push(PATH_SEPARATOR);
            }
            self.path.push_str(name);
            // The one path whose name is that of the marks keeps no zone.
            let at = if self.path == MARK {
                None
            } else {
                let path = std::mem::take(&mut self.path);
                let at = self.tracked(&path);
                self.path = path;
                at
            };
            if let Some(at) = at {
                self.count(at, value);
            }
            match value {
                RawValue::Document(inner) if depth < MAX_DEPTH => self.walk(inner, depth + 1),
                RawValue::Array(_) => {
                    if let Some(at) = at.filter(|at| !self.open.opaque.contains(at)) {
                        self.open.opaque.push(at);
                    }
                }
                _ => {}
            }
            self.path.truncate(base);
        }
    }

    /// Whether a step before the last of path `name` is an array in a version of `block`, or is
    /// not tracked: the path is unknown there.
    fn under_array(&self, name: &str, block: &Open) -> bool {
        name.match_indices(PATH_SEPARATOR).any(|(end, _)| {
            let prefix = &name[..end];
            self.names.iter().position(|n| n == prefix).is_none_or(|i| block.opaque.contains(&i))
        })
    }

    /// Ends the open block.
    pub(crate) fn end_block(&mut self) {
        let next = Open { summarised: true, ..Open::default() };
        self.blocks.push(std::mem::replace(&mut self.open, next));
    }

    /// The block just ended ends with a key whose versions go on in the next one.
    pub(crate) fn continues(&mut self) {
        if let Some(b) = self.blocks.last_mut() {
            b.continues = true;
        }
    }

    /// The zone block's payload, when a field is held by most documents and a block is
    /// summarised.
    pub(crate) fn finish(self) -> Option<Vec<u8>> {
        if !self.any || self.blocks.iter().all(|b| !b.summarised) {
            return None;
        }
        let mut kept: Vec<usize> =
            (0..self.names.len()).filter(|&i| 2 * self.counts[i] > self.docs).collect();
        kept.sort_by_key(|&i| std::cmp::Reverse(self.counts[i]));
        kept.truncate(MAX_FIELDS - 1);
        if kept.is_empty() {
            return None;
        }
        let mut out = Vec::new();
        put_varint(&mut out, kept.len() as u64 + 1);
        for &i in &kept {
            put_bytes(&mut out, self.names[i].as_bytes());
        }
        put_bytes(&mut out, MARK.as_bytes());
        put_varint(&mut out, self.blocks.len() as u64);
        for b in &self.blocks {
            let flags = (u8::from(b.summarised) * SUMMARISED) | (u8::from(b.continues) * CONTINUES);
            out.push(flags);
            if !b.summarised {
                continue;
            }
            for &i in &kept {
                if self.nested && self.under_array(&self.names[i], b) {
                    out.push(UNKNOWN);
                    continue;
                }
                match b.fields.get(i).unwrap_or(&Field::Absent) {
                    Field::Unknown => out.push(UNKNOWN),
                    Field::Absent => out.push(ABSENT),
                    Field::Among(values) => {
                        out.push(AMONG);
                        put_varint(&mut out, values.len() as u64);
                        for v in values {
                            put_bytes(&mut out, v);
                        }
                    }
                    Field::Within(min, max) => {
                        out.push(WITHIN);
                        put_bytes(&mut out, min);
                        put_bytes(&mut out, max);
                    }
                }
            }
            match b.mark {
                None => out.push(UNKNOWN),
                Some(ts) => {
                    out.push(WITHIN);
                    put_bytes(&mut out, &ts.to_be_bytes());
                    put_bytes(&mut out, &ts.to_be_bytes());
                }
            }
        }
        Some(out)
    }
}

/// One block of a zone map.
#[derive(Debug, PartialEq, Eq)]
struct Block {
    flags: u8,
    fields: Box<[Field]>,
}

/// The zone map of a file.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ZoneMap {
    names: Box<[Box<str>]>,
    blocks: Box<[Block]>,
    /// The highest mark of the versions of each summarised block, by block; empty in a file
    /// written before the marks.
    marks: Box<[Option<Hlc>]>,
}

impl ZoneMap {
    /// From the zone block's payload, for a file of `blocks` data blocks.
    pub(crate) fn decode(b: &[u8], blocks: usize) -> Result<ZoneMap, Bad> {
        let mut at = 0;
        let n = usize::try_from(get_varint(b, &mut at)?).map_err(|_| Bad)?;
        if n == 0 || n > MAX_FIELDS {
            return Err(Bad);
        }
        let mut names: Vec<Box<str>> = Vec::with_capacity(n);
        for _ in 0..n {
            let name = std::str::from_utf8(get_bytes(b, &mut at)?).map_err(|_| Bad)?;
            names.push(Box::from(name));
        }
        if get_varint(b, &mut at)? != blocks as u64 {
            return Err(Bad);
        }
        // The marks go apart from the fields: no filter asks for them by name.
        let mark_at = names.iter().position(|n| &**n == MARK);
        if let Some(i) = mark_at {
            names.swap_remove(i);
        }
        let mut marks = Vec::with_capacity(if mark_at.is_some() { blocks } else { 0 });
        let mut out = Vec::with_capacity(blocks);
        for _ in 0..blocks {
            let flags = *b.get(at).ok_or(Bad)?;
            at += 1;
            if flags & !(SUMMARISED | CONTINUES) != 0 {
                return Err(Bad);
            }
            let mut fields = Vec::new();
            if flags & SUMMARISED != 0 {
                for _ in 0..n {
                    let tag = *b.get(at).ok_or(Bad)?;
                    at += 1;
                    fields.push(match tag {
                        UNKNOWN => Field::Unknown,
                        ABSENT => Field::Absent,
                        WITHIN => {
                            let min = get_bytes(b, &mut at)?;
                            let max = get_bytes(b, &mut at)?;
                            if min > max {
                                return Err(Bad);
                            }
                            Field::Within(min.into(), max.into())
                        }
                        AMONG => {
                            let count =
                                usize::try_from(get_varint(b, &mut at)?).map_err(|_| Bad)?;
                            if count == 0 || count > MAX_SET {
                                return Err(Bad);
                            }
                            let mut values: Vec<Box<[u8]>> = Vec::with_capacity(count);
                            for _ in 0..count {
                                let v = get_bytes(b, &mut at)?;
                                // Distinct and ascending, as they were written.
                                if values.last().is_some_and(|last| &**last >= v) {
                                    return Err(Bad);
                                }
                                values.push(v.into());
                            }
                            Field::Among(values)
                        }
                        _ => return Err(Bad),
                    });
                }
            }
            if let Some(i) = mark_at {
                let mark = match (flags & SUMMARISED != 0).then(|| fields.swap_remove(i)) {
                    Some(Field::Within(_, max)) => {
                        let bytes: [u8; VERSION_LEN] = (&*max).try_into().map_err(|_| Bad)?;
                        Some(Hlc::from_be_bytes(bytes))
                    }
                    _ => None,
                };
                marks.push(mark);
            }
            out.push(Block { flags, fields: fields.into() });
        }
        if at != b.len() {
            return Err(Bad);
        }
        Ok(ZoneMap { names: names.into(), blocks: out.into(), marks: marks.into() })
    }

    /// The zones of block `i`, when it was summarised and its last key does not go on in the
    /// next block: only such a block may be skipped whole.
    pub(crate) fn block(&self, i: usize) -> Option<BlockZones<'_>> {
        let b = self.blocks.get(i)?;
        (b.flags == SUMMARISED).then_some(BlockZones { map: self, block: b })
    }

    /// The zones of block `i` when it was summarised, also when its last key goes on in the
    /// next block: what a scan that passes over a span of keys in every source at once asks,
    /// since the zones cover every version of the block.
    pub(crate) fn summary(&self, i: usize) -> Option<BlockZones<'_>> {
        let b = self.blocks.get(i)?;
        (b.flags & SUMMARISED != 0).then_some(BlockZones { map: self, block: b })
    }

    /// The highest mark of the versions of block `i`, when the block was summarised and its
    /// file keeps the marks: `None` says nothing of them.
    pub(crate) fn mark(&self, i: usize) -> Option<Hlc> {
        self.marks.get(i).copied().flatten()
    }

    /// Whether the logical key of the last version of block `i` goes on in the next block.
    pub(crate) fn continues(&self, i: usize) -> bool {
        self.blocks.get(i).is_some_and(|b| b.flags & CONTINUES != 0)
    }
}

/// The zones of one data block.
#[derive(Debug)]
pub(crate) struct BlockZones<'a> {
    map: &'a ZoneMap,
    block: &'a Block,
}

impl Zones for BlockZones<'_> {
    fn field(&self, name: &str) -> Bounds<'_> {
        let Some(i) = self.map.names.iter().position(|n| &**n == name) else {
            return Bounds::Unknown;
        };
        self.block.fields[i].bounds()
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_bson::Document;
    use teseladb_keys::{Hlc, KeyBuilder};

    use super::*;

    fn ikey(id: i32, ts: u64) -> Vec<u8> {
        let key = KeyBuilder::document(1, 7, RawValue::Int32(id));
        entry::internal_key(key.as_bytes(), Hlc { physical: ts, logical: 0 })
    }

    fn stored(d: Document) -> Vec<u8> {
        [&[DOCUMENT_VALUE][..], &d.to_bytes().unwrap()].concat()
    }

    fn enc(v: RawValue<'_>) -> Vec<u8> {
        let mut out = Vec::new();
        encode_value(&mut out, v, Direction::Ascending, &mut TypeBits::default());
        out
    }

    #[test]
    fn a_zone_map_keeps_the_highest_mark_of_each_summarised_block() {
        let at = |ts: u64| Hlc { physical: ts, logical: 0 };
        let mut z = ZoneBuilder::default();
        z.add(&ikey(1, 5), Kind::Put, Some(&stored(Document::new().with("a", 1))));
        z.add(&ikey(1, 3), Kind::Put, Some(&stored(Document::new().with("a", 2))));
        z.end_block();
        z.add(&ikey(2, 9), Kind::Delete, None);
        z.add(&ikey(2, 7), Kind::Put, Some(&stored(Document::new().with("a", 3))));
        z.end_block();
        z.add(&ikey(3, 4), Kind::Intent, Some(b"x"));
        z.end_block();
        let map = ZoneMap::decode(&z.finish().unwrap(), 3).unwrap();
        assert_eq!(map.mark(0), Some(at(5)));
        assert_eq!(map.mark(1), Some(at(9)), "a deletion's mark counts");
        assert_eq!(map.mark(2), None, "a block that is not summarised keeps none");
        assert_eq!(map.mark(3), None, "no such block");
        // The marks are no field of the documents: the fields read as they did.
        let b = map.block(0).unwrap();
        assert_eq!(
            b.field("a").span(),
            Some((&enc(RawValue::Int32(1))[..], &enc(RawValue::Int32(2))[..]))
        );
        assert_eq!(b.field(MARK), Bounds::Unknown);
    }

    #[test]
    fn a_zone_map_written_before_the_marks_has_none() {
        // One field, one summarised block that holds no document with it.
        let mut old = Vec::new();
        put_varint(&mut old, 1);
        put_bytes(&mut old, b"a");
        put_varint(&mut old, 1);
        old.extend([SUMMARISED, ABSENT]);
        let map = ZoneMap::decode(&old, 1).unwrap();
        assert_eq!(map.mark(0), None);
        assert_eq!(map.block(0).unwrap().field("a"), Bounds::Absent);
    }

    #[test]
    fn a_zone_map_bounds_every_version_and_round_trips() {
        let mut z = ZoneBuilder::default();
        let doc = |a: i32, b: &str| stored(Document::new().with("a", a).with("b", b));
        z.add(&ikey(1, 9), Kind::Put, Some(&doc(5, "x")));
        // An older version of the same key widens the bounds too.
        z.add(&ikey(1, 3), Kind::Put, Some(&doc(40, "y")));
        z.add(&ikey(2, 9), Kind::Delete, Some(b""));
        z.end_block();
        z.add(&ikey(3, 9), Kind::Put, Some(&doc(7, "z")));
        z.end_block();
        // The next block starts with a version of key 3: the block just ended goes on there.
        z.continues();
        // A block with an intent is not summarised.
        z.add(&ikey(4, 9), Kind::Intent, Some(b"i"));
        z.end_block();
        // A block with only a deletion holds none of the fields.
        z.add(&ikey(5, 9), Kind::Delete, Some(b""));
        z.end_block();
        let map = ZoneMap::decode(&z.finish().unwrap(), 4).unwrap();
        let b0 = map.block(0).unwrap();
        let both: [Box<[u8]>; 2] =
            [enc(RawValue::Int32(5)).into(), enc(RawValue::Double(40.0)).into()];
        assert_eq!(b0.field("a"), Bounds::Among(&both));
        assert_eq!(b0.field("missing"), Bounds::Unknown);
        assert!(map.block(1).is_none(), "its last key goes on");
        assert!(map.block(2).is_none(), "not summarised");
        assert_eq!(map.block(3).unwrap().field("b"), Bounds::Absent);
        assert!(ZoneMap::decode(&ZoneBuilder::default().finish().unwrap_or_default(), 0).is_err());
    }

    #[test]
    fn a_document_stored_with_its_table_is_summarised_as_its_bson() {
        let wide = |a: i32| {
            let mut d = Document::new().with("a", a);
            for i in 0..teseladb_keys::stored::MIN_TABLE_FIELDS {
                d.push(format!("f{i}"), i as i32);
            }
            d
        };
        let (mut plain, mut tabled) = (ZoneBuilder::default(), ZoneBuilder::default());
        for a in [3, 11] {
            let bson = wide(a).to_bytes().unwrap();
            let kept = teseladb_keys::stored::encode(bson.clone());
            assert!(kept.len() > bson.len());
            plain.add(&ikey(a, 9), Kind::Put, Some(&[&[DOCUMENT_VALUE][..], &bson].concat()));
            tabled.add(&ikey(a, 9), Kind::Put, Some(&[&[DOCUMENT_VALUE][..], &kept].concat()));
        }
        plain.end_block();
        tabled.end_block();
        let (p, t) = (plain.finish().unwrap(), tabled.finish().unwrap());
        assert_eq!(p, t);
        let map = ZoneMap::decode(&t, 1).unwrap();
        let both: [Box<[u8]>; 2] =
            [enc(RawValue::Int32(3)).into(), enc(RawValue::Int32(11)).into()];
        assert_eq!(map.block(0).unwrap().field("a"), Bounds::Among(&both));
    }

    #[test]
    fn arrays_long_values_and_rare_fields_are_not_bounded() {
        let mut z = ZoneBuilder::default();
        let arr = Document::new()
            .with("a", vec![teseladb_bson::Value::from(1i32), teseladb_bson::Value::from(2i32)])
            .with("s", "x".repeat(MAX_VALUE));
        z.add(&ikey(1, 9), Kind::Put, Some(&stored(arr.with("rare", 1i32))));
        for i in 2..5 {
            z.add(
                &ikey(i, 9),
                Kind::Put,
                Some(&stored(Document::new().with("a", i).with("s", "y"))),
            );
        }
        z.end_block();
        let map = ZoneMap::decode(&z.finish().unwrap(), 1).unwrap();
        let b = map.block(0).unwrap();
        assert_eq!(b.field("a"), Bounds::Unknown);
        assert_eq!(b.field("s"), Bounds::Unknown);
        assert_eq!(b.field("rare"), Bounds::Unknown, "held by one document in four");
    }

    #[test]
    fn values_that_are_not_documents_leave_the_block_unsummarised() {
        for (key, value) in [
            (ikey(1, 9), vec![9u8, 1, 2]),
            (ikey(1, 9), vec![DOCUMENT_VALUE, 1, 2, 3]),
            (
                entry::internal_key(b"\x02system", Hlc { physical: 1, logical: 0 }),
                stored(Document::new()),
            ),
        ] {
            let mut z = ZoneBuilder::default();
            z.add(&ikey(2, 9), Kind::Put, Some(&stored(Document::new().with("a", 1i32))));
            z.add(&key, Kind::Put, Some(&value));
            z.end_block();
            z.add(&ikey(3, 9), Kind::Put, Some(&stored(Document::new().with("a", 1i32))));
            z.end_block();
            let map = ZoneMap::decode(&z.finish().unwrap(), 2).unwrap();
            assert!(map.block(0).is_none());
            assert!(map.block(1).is_some());
        }
        let mut z = ZoneBuilder::default();
        z.add(&ikey(2, 9), Kind::Put, None);
        z.end_block();
        assert!(z.finish().is_none(), "a value in a value file");
    }

    #[test]
    fn a_damaged_zone_block_does_not_decode() {
        let mut z = ZoneBuilder::default();
        z.add(&ikey(1, 9), Kind::Put, Some(&stored(Document::new().with("a", 1i32))));
        z.end_block();
        let good = z.finish().unwrap();
        assert!(ZoneMap::decode(&good, 1).is_ok());
        assert!(ZoneMap::decode(&good, 2).is_err(), "another number of blocks");
        assert!(ZoneMap::decode(&good[..good.len() - 1], 1).is_err());
        assert!(ZoneMap::decode(&[good.clone(), vec![0]].concat(), 1).is_err());
        let mut flags = good.clone();
        // The block's flags come before its one field, a tag, a count and a value, and its
        // mark: a tag and the mark twice, each with its length.
        let mark = 1 + 2 * (1 + VERSION_LEN);
        let at = good.len() - mark - 2 - (1 + enc(RawValue::Int32(1)).len()) - 1;
        flags[at] = 0x80;
        assert!(ZoneMap::decode(&flags, 1).is_err());
    }

    #[test]
    fn a_zone_block_with_no_fields_too_many_or_bounds_upside_down_does_not_decode() {
        // One field `a`, one summarised block with `a` within `[min, max]`.
        let payload = |min: &[u8], max: &[u8]| {
            let mut out = Vec::new();
            put_varint(&mut out, 1);
            put_bytes(&mut out, b"a");
            put_varint(&mut out, 1);
            out.push(SUMMARISED);
            out.push(WITHIN);
            put_bytes(&mut out, min);
            put_bytes(&mut out, max);
            out
        };
        let (three, five) = (enc(RawValue::Int32(3)), enc(RawValue::Int32(5)));
        let map = ZoneMap::decode(&payload(&three, &five), 1).unwrap();
        assert_eq!(map.block(0).unwrap().field("a"), Bounds::Within { min: &three, max: &five });
        assert!(ZoneMap::decode(&payload(&five, &three), 1).is_err());
        let mut unknown_tag = payload(&three, &five);
        let tag_at = unknown_tag.len() - 2 * (1 + three.len()) - 1;
        unknown_tag[tag_at] = 9;
        assert!(ZoneMap::decode(&unknown_tag, 1).is_err());
        let mut none = Vec::new();
        put_varint(&mut none, 0);
        put_varint(&mut none, 0);
        assert!(ZoneMap::decode(&none, 0).is_err());
        let mut many = Vec::new();
        put_varint(&mut many, (MAX_FIELDS + 1) as u64);
        assert!(ZoneMap::decode(&many, 0).is_err());
    }

    #[test]
    fn a_field_of_few_values_keeps_them_one_by_one_and_of_many_its_bounds() {
        let mut z = ZoneBuilder::default();
        // Twenty documents: `g` takes four values over and over, `n` twenty, `s` three long
        // strings (more than MAX_SET_BYTES together) and `t` exactly MAX_SET values.
        for i in 0..20i32 {
            let d = Document::new()
                .with("g", (i % 4) * 4)
                .with("n", i)
                .with("s", format!("{}{}", "x".repeat(50), i % 3))
                .with("t", i % MAX_SET as i32);
            z.add(&ikey(i, 9), Kind::Put, Some(&stored(d)));
        }
        z.end_block();
        let map = ZoneMap::decode(&z.finish().unwrap(), 1).unwrap();
        let b = map.block(0).unwrap();
        let ints = |vs: &[i32]| -> Vec<Box<[u8]>> {
            vs.iter().map(|v| enc(RawValue::Int32(*v)).into()).collect()
        };
        assert_eq!(b.field("g"), Bounds::Among(&ints(&[0, 4, 8, 12])));
        let (first, last) = (enc(RawValue::Int32(0)), enc(RawValue::Int32(19)));
        assert_eq!(b.field("n"), Bounds::Within { min: &first, max: &last });
        let s = |i: i32| enc(RawValue::String(&format!("{}{i}", "x".repeat(50))));
        assert_eq!(b.field("s"), Bounds::Within { min: &s(0), max: &s(2) });
        assert_eq!(b.field("t"), Bounds::Among(&ints(&[0, 1, 2, 3, 4, 5, 6, 7])));
        // What the zone says of a value: none of the block's four, inside their interval.
        assert!(b.field("g").may_hold(&enc(RawValue::Int32(8))));
        assert!(!b.field("g").may_hold(&enc(RawValue::Int32(5))));
        assert!(b.field("n").may_hold(&enc(RawValue::Int32(5))));
        assert!(!b.field("n").may_hold(&enc(RawValue::Int32(20))));
        assert_eq!(b.field("g").span(), Some((&*ints(&[0])[0], &*ints(&[12])[0])));
        assert_eq!(b.field("n").span(), Some((first.as_slice(), last.as_slice())));
        assert_eq!(b.field("missing").span(), None);
        assert!(b.field("missing").may_hold(&first));
        assert!(!Bounds::Absent.may_hold(&first));
    }

    #[test]
    fn a_set_of_values_empty_too_long_or_out_of_order_does_not_decode() {
        // One field `a`, one summarised block that keeps the values of `a` one by one.
        let payload = |values: &[Vec<u8>]| {
            let mut out = Vec::new();
            put_varint(&mut out, 1);
            put_bytes(&mut out, b"a");
            put_varint(&mut out, 1);
            out.push(SUMMARISED);
            out.push(AMONG);
            put_varint(&mut out, values.len() as u64);
            for v in values {
                put_bytes(&mut out, v);
            }
            out
        };
        let n = |i: i32| enc(RawValue::Int32(i));
        let map = ZoneMap::decode(&payload(&[n(3), n(5)]), 1).unwrap();
        let both: [Box<[u8]>; 2] = [n(3).into(), n(5).into()];
        assert_eq!(map.block(0).unwrap().field("a"), Bounds::Among(&both));
        assert!(ZoneMap::decode(&payload(&[]), 1).is_err(), "no value");
        assert!(ZoneMap::decode(&payload(&[n(5), n(3)]), 1).is_err(), "descending");
        assert!(ZoneMap::decode(&payload(&[n(3), n(3)]), 1).is_err(), "twice the same");
        let many: Vec<Vec<u8>> = (0..=MAX_SET as i32).map(n).collect();
        assert!(ZoneMap::decode(&payload(&many), 1).is_err(), "more than a block keeps");
        assert!(ZoneMap::decode(&payload(&many[..MAX_SET]), 1).is_ok());
    }

    #[test]
    fn history_values_keep_the_block_summarised_and_fields_past_the_tracked_ones_are_dropped() {
        let mut z = ZoneBuilder::default();
        // Nothing ended yet: there is no block whose versions go on.
        z.continues();
        let mut wide = Document::new().with("a", 1i32);
        for i in 0..MAX_TRACKED {
            wide = wide.with(format!("f{i:02}").as_str(), 1i32);
        }
        z.add(&ikey(1, 9), Kind::Put, Some(&stored(wide.clone())));
        z.add(&ikey(1, 5), Kind::Put, Some(&[HISTORY_VALUE, 1, 2]));
        z.add(&ikey(2, 9), Kind::Put, Some(&stored(wide)));
        z.end_block();
        let map = ZoneMap::decode(&z.finish().unwrap(), 1).unwrap();
        let b = map.block(0).expect("summarised, its last key does not go on");
        let one: [Box<[u8]>; 1] = [enc(RawValue::Int32(1)).into()];
        assert_eq!(b.field("a"), Bounds::Among(&one));
        let last = format!("f{:02}", MAX_TRACKED - 1);
        assert_eq!(b.field(&last), Bounds::Unknown, "past the names it tracks");
    }
}
