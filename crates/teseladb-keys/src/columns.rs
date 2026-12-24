//! Column blocks (010 FR-033): the copy, field by field, of the fields of the documents of one
//! data block, shared by the LSM that writes and reads them and the executor that runs an
//! aggregation over them (`sst-format.md` of 004).
//!
//! ```text
//! columns   := docs(varint) · flags(u8) · fields(varint) · field* · [extension] · [bounds]
//! field     := name(bytes) · 0                                  no column
//!            | name(bytes) · 1 · present(⌈docs/8⌉ bytes) · values(BSON document)
//!            | name(bytes) · 2 · present · entries(varint) · entry(bytes)* · width(u8) · code*
//!            | name(bytes) · 3 · present · kind(u8) · held(varint) · value*        of the kind's width each
//!            | name(bytes) · 4 · present · held(varint) · end(u32)* · text bytes   each end past its text
//! extension := paths(varint) · path*                            with flag bit 1
//! path      := steps(varint) · name(bytes)* · present · values(BSON document)
//! bounds    := field_bounds*  (one for each field, in its order) with flag bit 4
//! field_bounds := 0  (a field without a column) | 1 · Bounds | 2 · Bounds · nans  (with a NaN)
//! ```
//!
//! Flag bit 4 (025, `min` and `max` from the blocks): the bounds of each field's values, type by
//! type ([`Bounds`]), written only by a writer told to ([`Pieces::bounds`]); a block without it is
//! written byte for byte as before, and a reader of an earlier binary refuses a block with it, so
//! the writer turns it on only when every node of the cluster reads it, as the pieces below.
//!
//! Flag bit 0: the block counted every top-level name of its documents (at most [`MAX_NAMES`]),
//! so a field it does not name is missing from all of them. A field has no column when one of
//! its values is a document, an array or code with scope, or takes more than [`MAX_CELL`] bytes.
//! Bit `j % 8` of byte `j / 8` of `present` says that document `j` of the block, in key order,
//! holds the field; `values` holds the values present, in that order, each with an empty name.
//!
//! Three pieces extend the block (025 FR-058). Each is written only when the writer is told to
//! ([`Pieces`]); a block that uses none is written byte for byte as before the pieces.
//!
//! - Nested paths, flag bit 1: after the fields, a column for each path into subdocuments that
//!   more than half of the block's documents hold, at most [`MAX_PATHS`] paths of at most
//!   [`MAX_DEPTH`] steps, never through an array, with the values of a field with a column.
//! - Dictionaries, tag 2: a field whose values are all strings, one of them longer than
//!   [`MAX_CELL`] bytes, keeps its distinct strings once (at most [`MAX_DICT_ENTRIES`], of
//!   [`MAX_DICT_BYTES`] in all) and, for each value present, the number of its entry in `width`
//!   bytes (1, 2 or 4, little-endian).
//! - Wide blocks, flag bit 2: the block counted its top-level names up to [`MAX_NAMES_WIDE`].
//!
//! Plain buffers, tags 3 and 4 ([`Pieces::typed`], 010 FR-033): a field whose values present are all of one type of
//! fixed width (a double, a 64-bit or 32-bit integer, a date) keeps their little-endian bytes one after another,
//! without the type and the empty name BSON writes before each, and one whose values are all texts that fit a
//! column keeps where each text ends, as a little-endian `u32` counted from the first, and then the texts with
//! nothing between them. A reader builds an array from them without walking a value: reading a double and a text of
//! each row cost 4.5 ns as BSON values and 0.8 ns as buffers, two numbers 1.1 and 0.2 ns (025 campaign,
//! `scan_floor`). `held` is the count of values present. A field of several types, or with a null, stays as it was.
//!
//! A path the block keeps no column for is missing from every document when a step before its
//! last is: a top-level field missing from all of them (flag bit 0) or whose values all have a
//! column, or a path with a column. Otherwise nothing is known of it.

use std::collections::{HashMap, HashSet};

use teseladb_bson::{RawDoc, RawValue, types};

mod bounds;
mod run;
mod view;

pub use bounds::Bounds;
pub use run::{RUN_DOCS, Run};
pub use view::{Cells, ColumnsView, FixedCells, TextCells};

/// Top-level names a block keeps columns for: those its documents bring first.
pub const MAX_NAMES: usize = 64;
/// Top-level names a wide block keeps columns for (025 FR-058).
pub const MAX_NAMES_WIDE: usize = 1024;
/// Longest value, in the bytes BSON writes for it, a column keeps.
pub const MAX_CELL: usize = 64;
/// Most nested paths a block keeps columns for (025 FR-058).
pub const MAX_PATHS: usize = 32;
/// Steps of the longest nested path a block keeps a column for (025 FR-058).
pub const MAX_DEPTH: usize = 4;
/// Distinct paths a writer follows in one block before it chooses the ones it keeps: those its
/// documents bring first.
pub const MAX_PATH_CANDIDATES: usize = 256;
/// Most distinct strings in the dictionary of one column (025 FR-058).
pub const MAX_DICT_ENTRIES: usize = 1024;
/// Most bytes the distinct strings of one column take, all together (025 FR-058).
pub const MAX_DICT_BYTES: usize = 64 << 10;
/// What separates the steps of a nested path in its name: no name of a document holds it.
pub const PATH_SEPARATOR: char = '\0';

const ALL_NAMES: u8 = 1;
const NESTED: u8 = 2;
const WIDE: u8 = 4;
/// Not a flag of a block: the bit of [`Pieces::bits`] for dictionaries, which a block marks by
/// the tag of their fields.
const DICT: u8 = 8;
/// The bounds of the fields after the paths: a flag of a block and the bit of [`Pieces::bits`].
const BOUNDS: u8 = 16;
/// Not a flag of a block: the bit of [`Pieces::bits`] for runs, which a file marks in the
/// directory of its column blocks. Bit 32 is the long texts' (`sst-format.md` of 004).
const RUNS: u8 = 64;

/// Not a flag of a block: the bit of [`Pieces::bits`] for plain buffers, which a block marks by the tag of their
/// fields.
const TYPED: u8 = 128;
/// Bit of the rows of SQL among the pieces of a file.
const ROWS: u8 = 32;

const WITHOUT: u8 = 0;
const WITH: u8 = 1;
const DICTIONARY: u8 = 2;
const FIXED: u8 = 3;
const TEXTS: u8 = 4;

/// The width of a value of BSON type `kind`, for the types whose values all take the same bytes.
fn fixed_width(kind: u8) -> Option<usize> {
    match kind {
        types::DOUBLE | types::INT64 | types::DATE_TIME => Some(8),
        types::INT32 => Some(4),
        _ => None,
    }
}

/// Bytes that do not read as a column block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadColumns;

/// The pieces of 025 FR-058 a writer may use. A writer of the node turns each on only when every
/// node of the cluster reads it (FR-056) and its measure let it in (FR-059).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Pieces {
    /// Columns of nested paths.
    pub nested: bool,
    /// Strings longer than [`MAX_CELL`] bytes, with a dictionary in their block.
    pub dictionary: bool,
    /// More than [`MAX_NAMES`] top-level names in a block.
    pub wide: bool,
    /// The [`Bounds`] of each field with a column, by the type of its values (025, `min` and
    /// `max` from the blocks). Not one of FR-058's: [`Pieces::ALL`] leaves it out.
    pub bounds: bool,
    /// The column blocks of the data blocks that follow one another in a file, joined into runs
    /// ([`Run`], 010 FR-033). A block is written as without it; what changes is the file, which
    /// keeps one column block for each run. Not one of FR-058's: [`Pieces::ALL`] leaves it out.
    pub runs: bool,
    /// The values of a field that are all of one fixed width, or all texts, as plain buffers (010 FR-033). Not one
    /// of FR-058's: [`Pieces::ALL`] leaves it out.
    pub typed: bool,
    /// The rows of SQL with the type of each column (032 FR-013), whose blocks are not of documents. Not one of
    /// FR-058's: [`Pieces::ALL`] leaves it out.
    pub rows: bool,
}

impl Pieces {
    /// None of the pieces: blocks as they were written before them.
    pub const NONE: Pieces = Pieces {
        nested: false,
        dictionary: false,
        wide: false,
        bounds: false,
        runs: false,
        typed: false,
        rows: false,
    };
    /// Every piece of 025 FR-058.
    pub const ALL: Pieces = Pieces { nested: true, dictionary: true, wide: true, ..Pieces::NONE };
    /// Every piece this binary reads: what a node records in Group 0 as the pieces it reads
    /// (FR-056), and the most a writer of the cluster may use once every node records them.
    pub const READ: Pieces = Pieces {
        nested: true,
        dictionary: true,
        wide: true,
        bounds: true,
        runs: true,
        typed: true,
        rows: true,
    };

    /// The pieces on in both `self` and `other`.
    #[must_use]
    pub fn intersect(self, other: Pieces) -> Pieces {
        Pieces {
            nested: self.nested && other.nested,
            dictionary: self.dictionary && other.dictionary,
            wide: self.wide && other.wide,
            bounds: self.bounds && other.bounds,
            runs: self.runs && other.runs,
            typed: self.typed && other.typed,
            rows: self.rows && other.rows,
        }
    }

    /// One bit for each piece on: 2 nested paths, 4 wide blocks, 8 dictionaries, 16 bounds,
    /// 32 rows of SQL, 64 runs, 128 plain buffers.
    #[must_use]
    pub fn bits(self) -> u8 {
        (u8::from(self.nested) * NESTED)
            | (u8::from(self.wide) * WIDE)
            | (u8::from(self.dictionary) * DICT)
            | (u8::from(self.bounds) * BOUNDS)
            | (u8::from(self.runs) * RUNS)
            | (u8::from(self.typed) * TYPED)
            | (u8::from(self.rows) * ROWS)
    }

    /// The pieces of [`Pieces::bits`] `bits`; `None` when a bit is no piece's.
    #[must_use]
    pub fn from_bits(bits: u8) -> Option<Pieces> {
        (bits & !(NESTED | WIDE | DICT | BOUNDS | RUNS | TYPED | ROWS) == 0).then_some(Pieces {
            nested: bits & NESTED != 0,
            dictionary: bits & DICT != 0,
            wide: bits & WIDE != 0,
            bounds: bits & BOUNDS != 0,
            runs: bits & RUNS != 0,
            typed: bits & TYPED != 0,
            rows: bits & ROWS != 0,
        })
    }

    /// Whether no piece is on.
    #[must_use]
    pub fn is_none(self) -> bool {
        self == Pieces::NONE
    }

    /// The pieces on in `self` or in `other`.
    #[must_use]
    pub fn union(self, other: Pieces) -> Pieces {
        Pieces {
            nested: self.nested || other.nested,
            dictionary: self.dictionary || other.dictionary,
            wide: self.wide || other.wide,
            bounds: self.bounds || other.bounds,
            runs: self.runs || other.runs,
            typed: self.typed || other.typed,
            rows: self.rows || other.rows,
        }
    }
}

/// The name of the field that nested path `steps` reaches: its steps joined by
/// [`PATH_SEPARATOR`]. A path of one step is the top-level field's name.
#[must_use]
pub fn path_key<S: AsRef<str>>(steps: &[S]) -> String {
    let mut out = String::new();
    for (i, s) in steps.iter().enumerate() {
        if i > 0 {
            out.push(PATH_SEPARATOR);
        }
        out.push_str(s.as_ref());
    }
    out
}

/// Whether a value goes in a column: no document, array or code with scope, and at most
/// [`MAX_CELL`] bytes.
fn fits(value: &RawValue<'_>, bytes: &[u8]) -> bool {
    !matches!(
        value,
        RawValue::Document(_) | RawValue::Array(_) | RawValue::JavaScriptWithScope { .. }
    ) && bytes.len() <= MAX_CELL
}

/// One column while the block is written.
#[derive(Debug)]
struct Building {
    usable: bool,
    /// Every value so far is a string (a dictionary keeps only those).
    text: bool,
    /// A value is a string longer than [`MAX_CELL`] bytes, which only a dictionary keeps.
    long: bool,
    /// The BSON type of its first value, and whether every value since is of it too.
    kind: Option<u8>,
    one_kind: bool,
    present: Vec<u8>,
    /// The elements of the values present, each with an empty name.
    values: Vec<u8>,
}

impl Building {
    fn new() -> Building {
        Building {
            usable: true,
            text: true,
            long: false,
            kind: None,
            one_kind: true,
            present: Vec::new(),
            values: Vec::new(),
        }
    }

    fn drop_column(&mut self) {
        *self = Building { usable: false, ..Building::new() };
    }

    fn push(&mut self, row: usize, value: &RawValue<'_>, bytes: &[u8]) {
        if self.present.len() <= row / 8 {
            self.present.resize(row / 8 + 1, 0);
        }
        self.present[row / 8] |= 1 << (row % 8);
        let kind = value.element_type();
        self.one_kind &= *self.kind.get_or_insert(kind) == kind;
        self.values.push(kind);
        self.values.push(0);
        self.values.extend_from_slice(bytes);
    }

    /// The type of its values when they are all of one, for the plain buffers.
    fn typed(&self) -> Option<u8> {
        self.kind.filter(|_| self.usable && self.one_kind && !self.long)
    }
}

/// One nested path while the block is written.
#[derive(Debug)]
struct Path {
    key: String,
    column: Building,
    /// Documents that hold it.
    held: usize,
    /// One past the last document that held it: a document that holds it twice leaves it
    /// without a column.
    last: usize,
}

/// The nested paths of a block while it is written.
#[derive(Debug, Default)]
struct Paths {
    paths: Vec<Path>,
    numbers: HashMap<String, usize>,
    /// The paths that are an array in some document: no path under them has a column.
    arrays: HashSet<String>,
    walking: String,
}

impl Paths {
    /// Adds the fields of `doc`, the subdocument at `self.walking`, a path of `depth` steps.
    fn walk(&mut self, doc: RawDoc<'_>, row: usize, depth: usize) {
        let base = self.walking.len();
        for (name, value, bytes) in doc.elements() {
            self.walking.push(PATH_SEPARATOR);
            self.walking.push_str(name);
            self.add(row, &value, bytes);
            match value {
                RawValue::Document(inner) if depth < MAX_DEPTH => self.walk(inner, row, depth + 1),
                RawValue::Array(_) => {
                    self.arrays.insert(self.walking.clone());
                }
                _ => {}
            }
            self.walking.truncate(base);
        }
    }

    fn add(&mut self, row: usize, value: &RawValue<'_>, bytes: &[u8]) {
        let at = match self.numbers.get(&self.walking) {
            Some(at) => *at,
            None if self.paths.len() < MAX_PATH_CANDIDATES => {
                self.numbers.insert(self.walking.clone(), self.paths.len());
                let key = self.walking.clone();
                self.paths.push(Path { key, column: Building::new(), held: 0, last: 0 });
                self.paths.len() - 1
            }
            None => return,
        };
        let p = &mut self.paths[at];
        if p.last == row + 1 {
            p.column.drop_column();
            return;
        }
        p.last = row + 1;
        p.held += 1;
        if !p.column.usable {
            return;
        }
        if fits(value, bytes) {
            p.column.push(row, value, bytes);
        } else {
            p.column.drop_column();
        }
    }

    /// The paths the block keeps: those with a column that more than half of `docs` documents
    /// hold, not through an array, the most held first, at most [`MAX_PATHS`].
    fn chosen(self, docs: usize) -> Vec<Path> {
        let mut kept: Vec<Path> = Vec::new();
        let arrays = &self.arrays;
        let through = |key: &str| {
            key.match_indices(PATH_SEPARATOR).any(|(end, _)| arrays.contains(&key[..end]))
        };
        for p in self.paths {
            if p.column.usable && 2 * p.held > docs && !through(&p.key) {
                kept.push(p);
            }
        }
        // Stable: among paths held as often, the first one the documents brought.
        kept.sort_by_key(|p| std::cmp::Reverse(p.held));
        kept.truncate(MAX_PATHS);
        kept
    }
}

/// Builds the column block of one data block as its documents go in, in key order.
#[derive(Debug)]
pub struct ColumnsBuilder {
    pieces: Pieces,
    docs: usize,
    names: Vec<String>,
    fields: Vec<Building>,
    /// The number of each name, kept for a wide block, whose names are too many to look for
    /// one by one.
    numbers: Option<HashMap<String, usize>>,
    all_names: bool,
    spoiled: bool,
    /// The fields the document going in has shown so far.
    seen: Vec<bool>,
    /// The nested paths, when the writer keeps them.
    paths: Option<Paths>,
    /// No piece changes how a document goes in (no nested paths, dictionaries or wide blocks):
    /// [`ColumnsBuilder::add`] takes the path of the blocks written before the pieces, decided
    /// once for the block instead of per field of every document.
    plain: bool,
}

#[cfg(test)]
thread_local! {
    /// Documents this thread's builders took through the path with pieces
    /// ([`ColumnsBuilder::add`]); a writer with the pieces off never adds to it.
    static ADDED_WITH_PIECES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many documents went into column blocks through the path with pieces on this thread.
#[cfg(test)]
fn added_with_pieces() -> u64 {
    ADDED_WITH_PIECES.with(std::cell::Cell::get)
}

impl Default for ColumnsBuilder {
    fn default() -> ColumnsBuilder {
        ColumnsBuilder::with_pieces(Pieces::NONE)
    }
}

impl ColumnsBuilder {
    /// A builder that may use `pieces`.
    #[must_use]
    pub fn with_pieces(pieces: Pieces) -> ColumnsBuilder {
        ColumnsBuilder {
            pieces,
            docs: 0,
            names: Vec::new(),
            fields: Vec::new(),
            numbers: pieces.wide.then(HashMap::new),
            all_names: true,
            spoiled: false,
            seen: Vec::new(),
            paths: pieces.nested.then(Paths::default),
            plain: !pieces.nested && !pieces.dictionary && !pieces.wide,
        }
    }

    /// The number of top-level field `name`, taking a new one while there is room.
    fn number(&mut self, name: &str) -> Option<usize> {
        let found = match &self.numbers {
            Some(numbers) => numbers.get(name).copied(),
            None => self.names.iter().position(|n| n == name),
        };
        if found.is_some() {
            return found;
        }
        let most = if self.pieces.wide { MAX_NAMES_WIDE } else { MAX_NAMES };
        if self.names.len() == most {
            self.all_names = false;
            return None;
        }
        if let Some(numbers) = &mut self.numbers {
            numbers.insert(name.to_owned(), self.names.len());
        }
        self.names.push(name.to_owned());
        self.fields.push(Building::new());
        self.seen.push(false);
        Some(self.names.len() - 1)
    }

    /// Adds the next document of the block. A document with two fields of the same name leaves
    /// the block without columns.
    pub fn add(&mut self, doc: RawDoc<'_>) {
        if self.spoiled {
            return;
        }
        let row = self.docs;
        self.docs += 1;
        self.seen.iter_mut().for_each(|s| *s = false);
        // Decided once per block (MQLR row 5): with the pieces off, nothing per field checks them.
        if self.plain {
            self.add_plain(doc, row);
        } else {
            self.add_with_pieces(doc, row);
        }
    }

    /// [`ColumnsBuilder::add`] with no piece that changes how a document goes in: the blocks of
    /// before the pieces, byte for byte.
    fn add_plain(&mut self, doc: RawDoc<'_>, row: usize) {
        for (name, value, bytes) in doc.elements() {
            let at = match self.names.iter().position(|n| n == name) {
                Some(at) => at,
                None if self.names.len() < MAX_NAMES => {
                    self.names.push(name.to_owned());
                    self.fields.push(Building::new());
                    self.seen.push(false);
                    self.names.len() - 1
                }
                None => {
                    self.all_names = false;
                    continue;
                }
            };
            if std::mem::replace(&mut self.seen[at], true) {
                self.spoiled = true;
                return;
            }
            let f = &mut self.fields[at];
            if !f.usable {
                continue;
            }
            if !fits(&value, bytes) {
                f.drop_column();
                continue;
            }
            f.push(row, &value, bytes);
        }
    }

    /// [`ColumnsBuilder::add`] with nested paths, dictionaries or wide blocks.
    fn add_with_pieces(&mut self, doc: RawDoc<'_>, row: usize) {
        #[cfg(test)]
        ADDED_WITH_PIECES.with(|n| n.set(n.get() + 1));
        for (name, value, bytes) in doc.elements() {
            if let Some(paths) = &mut self.paths {
                paths.walking.clear();
                paths.walking.push_str(name);
                match value {
                    RawValue::Document(inner) => paths.walk(inner, row, 2),
                    RawValue::Array(_) => {
                        paths.arrays.insert(name.to_owned());
                    }
                    _ => {}
                }
            }
            let Some(at) = self.number(name) else { continue };
            if std::mem::replace(&mut self.seen[at], true) {
                self.spoiled = true;
                return;
            }
            let dictionary = self.pieces.dictionary;
            let f = &mut self.fields[at];
            if !f.usable {
                continue;
            }
            let string = matches!(value, RawValue::String(_));
            if fits(&value, bytes) {
                f.text &= string;
            } else if dictionary && string {
                f.long = true;
            } else {
                f.drop_column();
                continue;
            }
            if f.long && !f.text {
                f.drop_column();
                continue;
            }
            f.push(row, &value, bytes);
        }
    }

    /// The block cannot have columns (an entry that is not a document of one version).
    pub fn spoil(&mut self) {
        self.spoiled = true;
    }

    /// Whether the block may still have columns.
    #[must_use]
    pub fn is_spoiled(&self) -> bool {
        self.spoiled
    }

    /// The documents that went in.
    #[must_use]
    pub fn docs(&self) -> usize {
        self.docs
    }

    /// The block's payload; `None` when it has no columns.
    #[must_use]
    pub fn finish(self) -> Option<Vec<u8>> {
        self.finish_with_pieces().map(|(payload, _)| payload)
    }

    /// The block's payload and the pieces it uses; `None` when it has no columns.
    #[must_use]
    pub fn finish_with_pieces(self) -> Option<(Vec<u8>, Pieces)> {
        if self.spoiled || self.docs == 0 {
            return None;
        }
        let paths = self.paths.map(|p| p.chosen(self.docs)).unwrap_or_default();
        let mut used = Pieces {
            nested: !paths.is_empty(),
            wide: self.names.len() > MAX_NAMES,
            dictionary: false,
            bounds: self.pieces.bounds,
            // A file's, not a block's: whoever joins the blocks marks it.
            runs: false,
            typed: false,
            rows: false,
        };
        let mut out = Vec::new();
        put_varint(&mut out, self.docs as u64);
        let flags = (u8::from(self.all_names) * ALL_NAMES)
            | (u8::from(used.nested) * NESTED)
            | (u8::from(used.wide) * WIDE)
            | (u8::from(used.bounds) * BOUNDS);
        out.push(flags);
        put_varint(&mut out, self.names.len() as u64);
        let bitmap = self.docs.div_ceil(8);
        // The bounds of each field with a column, when the block keeps them.
        let mut bounds: Vec<Option<Bounds>> = Vec::new();
        for (name, mut f) in self.names.iter().zip(self.fields) {
            put_varint(&mut out, name.len() as u64);
            out.extend_from_slice(name.as_bytes());
            let kept = (used.bounds && f.usable).then(|| values_bounds(&f.values)).flatten();
            if f.usable && f.long {
                f.present.resize(bitmap, 0);
                if put_dictionary(&mut out, &f.present, &f.values) {
                    used.dictionary = true;
                    bounds.push(kept);
                    continue;
                }
                f.usable = false;
            }
            if !f.usable {
                out.push(WITHOUT);
                bounds.push(None);
                continue;
            }
            bounds.push(kept);
            if self.pieces.typed && put_buffers(&mut out, &mut f, bitmap) {
                used.typed = true;
                continue;
            }
            out.push(WITH);
            put_column(&mut out, f, bitmap);
        }
        if used.nested {
            put_varint(&mut out, paths.len() as u64);
            for p in paths {
                let steps: Vec<&str> = p.key.split(PATH_SEPARATOR).collect();
                put_varint(&mut out, steps.len() as u64);
                for s in steps {
                    put_varint(&mut out, s.len() as u64);
                    out.extend_from_slice(s.as_bytes());
                }
                put_column(&mut out, p.column, bitmap);
            }
        }
        if used.bounds {
            for b in &bounds {
                match b {
                    None => out.push(0),
                    Some(b) => {
                        out.push(if b.with_nans() { 2 } else { 1 });
                        b.put(&mut out);
                    }
                }
            }
        }
        Some((out, used))
    }
}

/// The bounds of `values`, the elements of a column's values each with an empty name; `None`
/// when they do not read as such.
fn values_bounds(values: &[u8]) -> Option<Bounds> {
    let framed = [&((values.len() + 5) as u32).to_le_bytes()[..], values, &[0]].concat();
    RawDoc::from_stored(&framed).ok().map(Bounds::of)
}

/// Writes the column of `f` as plain buffers when its values are all of one fixed width (tag 3) or all texts (tag
/// 4); whether it did.
fn put_buffers(out: &mut Vec<u8>, f: &mut Building, bitmap: usize) -> bool {
    let Some(kind) = f.typed() else { return false };
    // An element is its type, an empty name and its value.
    const HEAD: usize = 2;
    if let Some(width) = fixed_width(kind) {
        f.present.resize(bitmap, 0);
        let held = f.values.len() / (HEAD + width);
        out.push(FIXED);
        out.extend_from_slice(&f.present);
        out.push(kind);
        put_varint(out, held as u64);
        for element in f.values.chunks_exact(HEAD + width) {
            out.extend_from_slice(&element[HEAD..]);
        }
        return true;
    }
    if kind != types::STRING {
        return false;
    }
    // A text's element: its length with its closing zero in four bytes, the text and that zero.
    let mut ends: Vec<u8> = Vec::new();
    let mut texts: Vec<u8> = Vec::new();
    let mut left = f.values.as_slice();
    while let Some(length) = left.get(HEAD..HEAD + 4) {
        let length = u32::from_le_bytes([length[0], length[1], length[2], length[3]]) as usize;
        let Some(text) = length.checked_sub(1).and_then(|n| left.get(HEAD + 4..HEAD + 4 + n))
        else {
            return false;
        };
        texts.extend_from_slice(text);
        let Ok(end) = u32::try_from(texts.len()) else { return false };
        ends.extend_from_slice(&end.to_le_bytes());
        left = &left[HEAD + 4 + length..];
    }
    if !left.is_empty() {
        return false;
    }
    f.present.resize(bitmap, 0);
    out.push(TEXTS);
    out.extend_from_slice(&f.present);
    put_varint(out, (ends.len() / 4) as u64);
    out.extend_from_slice(&ends);
    out.extend_from_slice(&texts);
    true
}

/// Writes a column's present bits and values.
fn put_column(out: &mut Vec<u8>, mut f: Building, bitmap: usize) {
    f.present.resize(bitmap, 0);
    out.extend_from_slice(&f.present);
    let len = 4 + f.values.len() + 1;
    out.extend_from_slice(&(len as u32).to_le_bytes());
    out.extend_from_slice(&f.values);
    out.push(0);
}

/// Writes the dictionary column of the string elements `values` with present bits `present`,
/// when its distinct strings fit; whether it did.
fn put_dictionary(out: &mut Vec<u8>, present: &[u8], values: &[u8]) -> bool {
    let framed = [&((values.len() + 5) as u32).to_le_bytes()[..], values, &[0]].concat();
    let Ok(doc) = RawDoc::from_stored(&framed) else { return false };
    let mut numbers: HashMap<&str, u32> = HashMap::new();
    let mut entries: Vec<&str> = Vec::new();
    let mut codes: Vec<u32> = Vec::new();
    let mut bytes = 0;
    for (_, value) in doc.iter() {
        let RawValue::String(s) = value else { return false };
        let code = *numbers.entry(s).or_insert_with(|| {
            entries.push(s);
            bytes += s.len();
            (entries.len() - 1) as u32
        });
        if entries.len() > MAX_DICT_ENTRIES || bytes > MAX_DICT_BYTES {
            return false;
        }
        codes.push(code);
    }
    let width: usize = match entries.len() {
        0..=256 => 1,
        257..=65_536 => 2,
        _ => 4,
    };
    out.push(DICTIONARY);
    out.extend_from_slice(present);
    put_varint(out, entries.len() as u64);
    for e in &entries {
        put_varint(out, e.len() as u64);
        out.extend_from_slice(e.as_bytes());
    }
    out.push(width as u8);
    for c in codes {
        out.extend_from_slice(&c.to_le_bytes()[..width]);
    }
    true
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn get_varint(b: &[u8], at: &mut usize) -> Result<u64, BadColumns> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *b.get(*at).ok_or(BadColumns)?;
        *at += 1;
        v |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Ok(v);
        }
    }
    Err(BadColumns)
}

fn take<'a>(b: &'a [u8], at: &mut usize, n: usize) -> Result<&'a [u8], BadColumns> {
    let end = at.checked_add(n).ok_or(BadColumns)?;
    let s = b.get(*at..end).ok_or(BadColumns)?;
    *at = end;
    Ok(s)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
