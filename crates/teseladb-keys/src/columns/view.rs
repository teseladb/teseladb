//! A column block, read: the fields and paths it keeps and the values of each column.

use std::collections::HashSet;
use std::rc::Rc;

use teseladb_bson::{RawDoc, RawIter, RawValue, types};

use super::{
    ALL_NAMES, BOUNDS, BadColumns, Bounds, DICTIONARY, FIXED, MAX_DEPTH, MAX_DICT_BYTES,
    MAX_DICT_ENTRIES, MAX_NAMES, MAX_NAMES_WIDE, MAX_PATHS, NESTED, PATH_SEPARATOR, Pieces, TEXTS,
    WIDE, WITH, WITHOUT, fixed_width, get_varint, take,
};

/// What a block keeps of one field or path.
#[derive(Clone, Debug)]
enum Column<'a> {
    /// No column: a value that does not fit.
    Without,
    /// The values present, in order.
    Plain { present: &'a [u8], values: RawDoc<'a> },
    /// The distinct strings and the number of the entry of each value present, in order.
    Dict { present: &'a [u8], entries: Rc<[&'a str]>, width: usize, codes: &'a [u8] },
    /// The values present, all of BSON type `kind`, `width` little-endian bytes each, one after another.
    Fixed { present: &'a [u8], kind: u8, width: usize, values: &'a [u8] },
    /// The texts present with nothing between them, and where each ends as a little-endian `u32`.
    Texts { present: &'a [u8], ends: &'a [u8], bytes: &'a [u8] },
}

/// The little-endian `u32` that `bytes` starts with, as a count of bytes.
fn end_at(bytes: &[u8]) -> usize {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize
}

/// The value of BSON type `kind` of the little-endian bytes `bytes`, one of the types of fixed width.
fn fixed_value<'a>(kind: u8, bytes: &[u8]) -> Option<RawValue<'a>> {
    Some(match kind {
        types::DOUBLE => RawValue::Double(f64::from_le_bytes(bytes.try_into().ok()?)),
        types::INT64 => RawValue::Int64(i64::from_le_bytes(bytes.try_into().ok()?)),
        types::DATE_TIME => RawValue::DateTime(i64::from_le_bytes(bytes.try_into().ok()?)),
        types::INT32 => RawValue::Int32(i32::from_le_bytes(bytes.try_into().ok()?)),
        _ => return None,
    })
}

#[derive(Clone, Debug)]
struct Named<'a> {
    /// A top-level name, or a path as [`super::path_key`] names it.
    name: std::borrow::Cow<'a, str>,
    column: Column<'a>,
}

/// A column block, read.
#[derive(Clone, Debug)]
pub struct ColumnsView<'a> {
    /// The documents of the block.
    docs: usize,
    /// The documents the view gives, from the first to one past the last: all of the block's, or those of
    /// [`ColumnsView::rows`].
    rows: (usize, usize),
    all_names: bool,
    fields: Vec<Named<'a>>,
    paths: Vec<Named<'a>>,
    /// The bounds of each field, in the order of `fields`, when the block keeps them.
    bounds: Option<Vec<Option<Bounds>>>,
}

/// The codes of a dictionary column, read in order.
#[derive(Clone, Debug)]
struct Codes<'a> {
    entries: Rc<[&'a str]>,
    width: usize,
    codes: &'a [u8],
    at: usize,
}

/// The values of one field in the documents of a block, in their order: `None` where a document
/// does not hold it.
///
/// Which values a cell takes is fixed when the column is asked for: a field missing from every
/// document has no present bit, so no cell reaches a value; a plain column's cells take its next
/// value as the reader before the pieces did (a bit, then the values); only a dictionary's go past
/// that test to their code (MQL review, row 3).
#[derive(Clone, Debug)]
pub struct Cells<'a> {
    present: Option<&'a [u8]>,
    values: Option<RawIter<'a>>,
    codes: Option<Codes<'a>>,
    /// The values left of a column of plain buffers of one fixed width: their type, their width and their bytes.
    fixed: Option<(u8, usize, &'a [u8])>,
    /// The texts left of a column of plain buffers: the ends left, where the next text starts and the texts.
    texts: Option<(&'a [u8], usize, &'a [u8])>,
    row: usize,
    docs: usize,
}

/// The values of a column that are all of one type of fixed width (a double, a 64-bit or 32-bit integer, a date),
/// as the block keeps them: as plain buffers, the bytes of each value one after another, or as the elements of a
/// BSON document, each its type, an empty name and the value's bytes. Either way the values sit at a fixed stride
/// and are read without the element reader. [`ColumnsView::fixed`] gives it.
#[derive(Clone, Copy, Debug)]
pub struct FixedCells<'a> {
    present: &'a [u8],
    /// The document of the block the first one of the view is.
    first: usize,
    docs: usize,
    kind: u8,
    width: usize,
    /// The bytes before each value: an element's type and name, or none in plain buffers.
    head: usize,
    /// The values, one after another, each after its `head` bytes.
    elements: &'a [u8],
}

/// The bytes of an element before its value: its type and its empty name.
const ELEMENT_HEAD: usize = 2;

impl<'a> FixedCells<'a> {
    /// The BSON type of every value.
    #[must_use]
    pub fn kind(&self) -> u8 {
        self.kind
    }

    /// The documents of the view.
    #[must_use]
    pub fn docs(&self) -> usize {
        self.docs
    }

    /// Whether document `row` of the view holds a value.
    #[must_use]
    pub fn holds(&self, row: usize) -> bool {
        let at = self.first + row;
        self.present[at / 8] & (1 << (at % 8)) != 0
    }

    /// How many documents hold a value: all of them when it is [`FixedCells::docs`], and then the values of
    /// [`FixedCells::values`] are those of the documents one by one.
    #[must_use]
    pub fn held(&self) -> usize {
        self.elements.len() / (self.head + self.width)
    }

    /// The little-endian bytes of each value present, in the order of their documents.
    pub fn values(&self) -> impl Iterator<Item = &'a [u8]> + use<'a> {
        let head = self.head;
        self.elements.chunks_exact(head + self.width).map(move |e| &e[head..])
    }

    /// The little-endian bytes of the values present, one after another with nothing between them, when the block
    /// keeps them so: an array takes them as they are.
    #[must_use]
    pub fn buffer(&self) -> Option<&'a [u8]> {
        (self.head == 0).then_some(self.elements)
    }

    /// The value of document `row` of the view, if it holds one, without a look at the values of the others: its
    /// place is its row when every document holds a value, and the count of those before it that do otherwise.
    #[must_use]
    pub fn cell(&self, row: usize) -> Option<RawValue<'a>> {
        if row >= self.docs || !self.holds(row) {
            return None;
        }
        let at = match self.held() == self.docs {
            true => row,
            false => held_between(self.present, self.first, self.first + row),
        };
        let stride = self.head + self.width;
        let value = self.elements.get(at * stride + self.head..(at + 1) * stride)?;
        fixed_value(self.kind, value)
    }
}

/// The values of a column that are all texts, as the block keeps them. As the elements of a BSON document, each is
/// its type, an empty name, the length of the text with its closing zero, the text and that zero: they are walked by
/// their lengths, without the element reader. As plain buffers they are the texts one after another and where each
/// ends. Either way they are given as bytes: whoever gathers them checks the text of the whole column at once.
/// [`ColumnsView::texts`] gives it.
#[derive(Clone, Copy, Debug)]
pub struct TextCells<'a> {
    present: &'a [u8],
    /// The document of the block the first one of the view is.
    first: usize,
    docs: usize,
    kept: Texts<'a>,
}

/// How a block keeps the texts of a column.
#[derive(Clone, Copy, Debug)]
enum Texts<'a> {
    /// The elements, one after another.
    Elements(&'a [u8]),
    /// Where each text ends in `bytes`, a little-endian `u32` each, the first one starting at `start`.
    Ends { ends: &'a [u8], start: usize, bytes: &'a [u8] },
}

/// The bytes of a text's element before the text: its type, its empty name and its length.
const TEXT_HEAD: usize = ELEMENT_HEAD + 4;

impl<'a> TextCells<'a> {
    /// The documents of the view.
    #[must_use]
    pub fn docs(&self) -> usize {
        self.docs
    }

    /// Whether document `row` of the view holds a value.
    #[must_use]
    pub fn holds(&self, row: usize) -> bool {
        let at = self.first + row;
        self.present[at / 8] & (1 << (at % 8)) != 0
    }

    /// The bytes of each text present, in the order of their documents.
    pub fn values(&self) -> impl Iterator<Item = &'a [u8]> + use<'a> {
        let mut kept = self.kept;
        std::iter::from_fn(move || match &mut kept {
            Texts::Elements(left) => {
                let (text, rest) = text_element(left)?;
                *left = rest;
                Some(text)
            }
            Texts::Ends { ends, start, bytes } => {
                let end = end_at(ends.get(..4)?);
                let text = bytes.get(*start..end)?;
                *ends = &ends[4..];
                *start = end;
                Some(text)
            }
        })
    }

    /// The text of document `row` of the view, if it holds one, without a look at the others; only of texts kept
    /// as plain buffers ([`TextCells::buffers`]), since the elements of a document are found by walking them.
    #[must_use]
    pub fn cell(&self, row: usize) -> Option<&'a [u8]> {
        let Texts::Ends { ends, start, bytes } = self.kept else { return None };
        if row >= self.docs || !self.holds(row) {
            return None;
        }
        let at = match ends.len() == self.docs * 4 {
            true => row,
            false => held_between(self.present, self.first, self.first + row),
        };
        let from = match at {
            0 => start,
            _ => end_at(ends.get((at - 1) * 4..)?),
        };
        bytes.get(from..end_at(ends.get(at * 4..)?))
    }

    /// The texts present as plain buffers, when the block keeps them so: where each ends in the bytes, a
    /// little-endian `u32` each, where the first one starts, and the bytes. An array of texts takes the bytes
    /// between the start and the last end, and its offsets are the ends less the start.
    #[must_use]
    pub fn buffers(&self) -> Option<(&'a [u8], usize, &'a [u8])> {
        match self.kept {
            Texts::Elements(_) => None,
            Texts::Ends { ends, start, bytes } => Some((ends, start, bytes)),
        }
    }
}

/// The text of the element `elements` starts with, and the elements after it; `None` when what it starts with is
/// not the whole element of a text with an empty name.
fn text_element(elements: &[u8]) -> Option<(&[u8], &[u8])> {
    let head = elements.get(..TEXT_HEAD)?;
    if head[0] != types::STRING || head[1] != 0 {
        return None;
    }
    // The length counts the closing zero.
    let length = usize::try_from(i32::from_le_bytes(head[ELEMENT_HEAD..].try_into().ok()?)).ok()?;
    let end = TEXT_HEAD.checked_add(length)?;
    let (zero, text) = elements.get(TEXT_HEAD..end)?.split_last()?;
    (*zero == 0).then_some((text, &elements[end..]))
}

impl<'a> Iterator for Cells<'a> {
    type Item = Option<RawValue<'a>>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.row == self.docs {
            return None;
        }
        let row = self.row;
        self.row += 1;
        let holds = self.present.is_some_and(|p| p[row / 8] & (1 << (row % 8)) != 0);
        if !holds {
            return Some(None);
        }
        if let Some(values) = &mut self.values {
            return Some(values.next().map(|(_, v)| v));
        }
        if let Some((kind, width, values)) = &mut self.fixed {
            let (value, rest) = values.split_at_checked(*width)?;
            *values = rest;
            return Some(fixed_value(*kind, value));
        }
        if let Some((ends, start, bytes)) = &mut self.texts {
            let end = end_at(ends.get(..4)?);
            let text = bytes.get(*start..end)?;
            *ends = &ends[4..];
            *start = end;
            // The texts were checked when the block was read, each end between two characters.
            return Some(std::str::from_utf8(text).ok().map(RawValue::String));
        }
        let Some(Codes { entries, width, codes, at }) = &mut self.codes else {
            return Some(None);
        };
        let code = read_code(&codes[*at..*at + *width]);
        *at += *width;
        // The codes were checked when the block was read.
        Some(entries.get(code).map(|s| RawValue::String(s)))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = self.docs - self.row;
        (left, Some(left))
    }
}

impl ExactSizeIterator for Cells<'_> {}

/// A code of 1, 2 or 4 bytes, little-endian.
fn read_code(b: &[u8]) -> usize {
    let mut v = [0u8; 4];
    v[..b.len()].copy_from_slice(b);
    u32::from_le_bytes(v) as usize
}

impl<'a> ColumnsView<'a> {
    /// Reads the payload of a column block.
    ///
    /// # Errors
    ///
    /// [`BadColumns`] for bytes [`super::ColumnsBuilder::finish`] did not write.
    pub fn parse(b: &'a [u8]) -> Result<ColumnsView<'a>, BadColumns> {
        ColumnsView::open(b, Values::Check)
    }

    /// Opens again the payload of a column block that [`ColumnsView::parse`] already read, such as a block of the
    /// storage, checked when it came from the disk and kept since under its checksum: its frame is read as `parse`
    /// reads it, and the values of its columns are neither validated nor walked a second time. Every scan opens a
    /// block twice (to see whether it gives its fields, then to read them), and validating and counting its values
    /// each time took 65 % of a scan's CPU (025 campaign, cycle 1). Values that are not what `parse` accepts may
    /// panic when read, so any other payload goes through `parse`.
    ///
    /// # Errors
    ///
    /// [`BadColumns`] when the frame does not hold.
    pub fn checked(b: &'a [u8]) -> Result<ColumnsView<'a>, BadColumns> {
        ColumnsView::open(b, Values::Checked)
    }

    fn open(b: &'a [u8], values: Values) -> Result<ColumnsView<'a>, BadColumns> {
        let mut at = 0;
        let docs = usize::try_from(get_varint(b, &mut at)?).map_err(|_| BadColumns)?;
        let flags = *take(b, &mut at, 1)?.first().ok_or(BadColumns)?;
        if flags & !(ALL_NAMES | NESTED | WIDE | BOUNDS) != 0 {
            return Err(BadColumns);
        }
        let n = usize::try_from(get_varint(b, &mut at)?).map_err(|_| BadColumns)?;
        let most = if flags & WIDE != 0 { MAX_NAMES_WIDE } else { MAX_NAMES };
        if docs == 0 || n > most {
            return Err(BadColumns);
        }
        let bitmap = docs.div_ceil(8);
        let mut fields = Vec::with_capacity(n);
        // A block read for the first time has each name once; one checked when it was read is not asked again:
        // comparing each name with those before it, in every block of a scan, cost as much as opening the rest of
        // the block (025 campaign, pass c3-texts). A wide block's names are too many to compare one by one.
        let first_read = values == Values::Check;
        let mut names = (first_read && n > MAX_NAMES).then(HashSet::new);
        for _ in 0..n {
            let name = name(b, &mut at)?;
            if first_read {
                let twice = match &mut names {
                    Some(set) => !set.insert(name),
                    None => fields.iter().any(|f: &Named<'_>| f.name == name),
                };
                // A name of a document never holds the separator: a block whose name does is refused
                // here, once per block, so that `cells` may take the top-level names first and look
                // at the asked name only when none has it (the bytes of each name are walked once
                // already, to check they are UTF-8).
                if twice || name.as_bytes().contains(&0) {
                    return Err(BadColumns);
                }
            }
            let column = match *take(b, &mut at, 1)?.first().ok_or(BadColumns)? {
                WITHOUT => Column::Without,
                WITH => plain(b, &mut at, docs, bitmap, values)?,
                DICTIONARY => dict(b, &mut at, docs, bitmap, values)?,
                FIXED => fixed(b, &mut at, docs, bitmap, values)?,
                TEXTS => texts(b, &mut at, docs, bitmap, values)?,
                _ => return Err(BadColumns),
            };
            fields.push(Named { name: name.into(), column });
        }
        let paths = match flags & NESTED != 0 {
            true => paths(b, &mut at, docs, bitmap, values)?,
            false => Vec::new(),
        };
        let bounds = match flags & BOUNDS != 0 {
            true => Some(field_bounds(b, &mut at, &fields)?),
            false => None,
        };
        if at != b.len() {
            return Err(BadColumns);
        }
        let all_names = flags & ALL_NAMES != 0;
        Ok(ColumnsView { docs, rows: (0, docs), all_names, fields, paths, bounds })
    }

    /// The documents of block `b`, checked when it was read, when it gives the values of every name of `want`: what
    /// [`ColumnsView::has_all`] says of the block opened, from the names and the kind of each of its columns alone.
    /// No column is read, nor the names after the last one asked. A scan asks this of every block before it takes
    /// its columns. `None` too for bytes that do not read as a block. A name that is a nested path, or more names
    /// than a mask numbers, needs the block open, and [`ColumnsView::checked`] answers.
    #[must_use]
    pub fn serves<S: AsRef<str>>(b: &'a [u8], want: &[S]) -> Option<usize> {
        if want.len() > u64::BITS as usize
            || want.iter().any(|n| n.as_ref().contains(PATH_SEPARATOR))
        {
            let view = Self::checked(b).ok()?;
            return view.has_all(want).then(|| view.docs());
        }
        let mut at = 0;
        let docs = usize::try_from(get_varint(b, &mut at).ok()?).ok()?;
        let flags = *take(b, &mut at, 1).ok()?.first()?;
        let n = usize::try_from(get_varint(b, &mut at).ok()?).ok()?;
        if docs == 0 {
            return None;
        }
        let bitmap = docs.div_ceil(8);
        // A bit for each name asked, set when the block has its column.
        let every = if want.is_empty() { 0 } else { u64::MAX >> (u64::BITS as usize - want.len()) };
        let mut found = 0_u64;
        for _ in 0..n {
            if found == every {
                return Some(docs);
            }
            let length = usize::try_from(get_varint(b, &mut at).ok()?).ok()?;
            let name = take(b, &mut at, length).ok()?;
            let asked = want
                .iter()
                .enumerate()
                .filter(|(_, w)| w.as_ref().as_bytes() == name)
                .fold(0_u64, |bits, (i, _)| bits | (1 << i));
            match *take(b, &mut at, 1).ok()?.first()? {
                // A field asked for that the block keeps no column of.
                WITHOUT if asked != 0 => return None,
                WITHOUT => {}
                WITH => {
                    take(b, &mut at, bitmap).ok()?;
                    // The values' document, whose first four bytes are its length.
                    let values =
                        u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?);
                    take(b, &mut at, usize::try_from(values).ok()?).ok()?;
                }
                DICTIONARY => {
                    let held = held(take(b, &mut at, bitmap).ok()?);
                    let entries = usize::try_from(get_varint(b, &mut at).ok()?).ok()?;
                    for _ in 0..entries {
                        let length = usize::try_from(get_varint(b, &mut at).ok()?).ok()?;
                        take(b, &mut at, length).ok()?;
                    }
                    let width = usize::from(*take(b, &mut at, 1).ok()?.first()?);
                    take(b, &mut at, held.checked_mul(width)?).ok()?;
                }
                FIXED => {
                    take(b, &mut at, bitmap).ok()?;
                    let width = fixed_width(*take(b, &mut at, 1).ok()?.first()?)?;
                    let held = usize::try_from(get_varint(b, &mut at).ok()?).ok()?;
                    take(b, &mut at, held.checked_mul(width)?).ok()?;
                }
                TEXTS => {
                    take(b, &mut at, bitmap).ok()?;
                    let held = usize::try_from(get_varint(b, &mut at).ok()?).ok()?;
                    let ends = take(b, &mut at, held.checked_mul(4)?).ok()?;
                    // The texts end where the last one does.
                    let bytes = ends.rchunks_exact(4).next().map_or(0, end_at);
                    take(b, &mut at, bytes).ok()?;
                }
                _ => return None,
            }
            found |= asked;
        }
        // A name the block does not have is missing from every document only if the block counted all its names.
        (found == every || flags & ALL_NAMES != 0).then_some(docs)
    }

    /// The bounds of the values of top-level field `name` in the block, type by type ([`Bounds`]),
    /// when the block keeps them: those of its column, or none at all for a field the block knows
    /// is missing from every document. `None` when the block keeps no bounds, keeps no column for
    /// the field, or `name` is a nested path.
    #[must_use]
    pub fn bounds(&self, name: &str) -> Option<Bounds> {
        let kept = self.bounds.as_ref()?;
        // The bounds are those of every document of the block: of some of them alone, nothing is known.
        if name.contains(PATH_SEPARATOR) || self.is_part() {
            return None;
        }
        match self.fields.iter().position(|f| f.name == name) {
            Some(i) => kept.get(i).cloned().flatten(),
            None => self.all_names.then(Bounds::default),
        }
    }

    /// Documents of the view: those of the block, or those [`ColumnsView::rows`] left.
    #[must_use]
    pub fn docs(&self) -> usize {
        self.rows.1 - self.rows.0
    }

    /// Whether the view gives some documents of the block and not all ([`ColumnsView::rows`]).
    #[must_use]
    pub fn is_part(&self) -> bool {
        self.rows != (0, self.docs)
    }

    /// The view of documents `rows` of the block alone, in their order: what a scan reads of a run of column
    /// blocks ([`super::Run`]) when it takes some of its data blocks and not others (010 FR-033). Every column
    /// gives the values of those documents and [`ColumnsView::docs`] counts them. Their bounds are not known:
    /// the block keeps those of all its documents. Rows past the block's last document are left out.
    #[must_use]
    pub fn rows(mut self, rows: std::ops::Range<usize>) -> ColumnsView<'a> {
        let end = rows.end.min(self.docs);
        self.rows = (rows.start.min(end), end);
        self
    }

    /// The pieces of 025 FR-058 the block uses.
    #[must_use]
    pub fn pieces(&self) -> Pieces {
        Pieces {
            nested: !self.paths.is_empty(),
            wide: self.fields.len() > MAX_NAMES,
            dictionary: self.fields.iter().any(|f| matches!(f.column, Column::Dict { .. })),
            bounds: self.bounds.is_some(),
            runs: false,
            rows: false,
            typed: self
                .fields
                .iter()
                .any(|f| matches!(f.column, Column::Fixed { .. } | Column::Texts { .. })),
        }
    }

    fn find<'v>(list: &'v [Named<'a>], name: &str) -> Option<&'v Column<'a>> {
        list.iter().find(|f| f.name == name).map(|f| &f.column)
    }

    /// The values of field `name` (a top-level name, or a nested path as [`super::path_key`]
    /// names it) in each document; `None` when the block keeps no column for it and does not
    /// know it is missing from every document.
    #[must_use]
    pub fn cells(&self, name: &str) -> Option<Cells<'a>> {
        let (row, docs) = self.rows;
        let missing =
            Cells { present: None, values: None, codes: None, fixed: None, texts: None, row, docs };
        // A top-level field first, as the reader before the pieces looked it up: no name of a
        // document holds the separator, so a nested path never matches one, and the asked name is
        // looked at for it only when no field has it.
        if let Some(column) = Self::find(&self.fields, name) {
            return Self::cells_of(column, missing);
        }
        if !name.contains(PATH_SEPARATOR) {
            return self.all_names.then_some(missing);
        }
        match Self::find(&self.paths, name) {
            Some(column) => Self::cells_of(column, missing),
            None => self.path_missing(name).then_some(missing),
        }
    }

    /// The values of top-level field `name` at a fixed stride, when the block keeps them in a plain column and they
    /// are all of one type of fixed width: one look at the type of each element, and no element is read. `None` for
    /// any other column (several types, texts, a dictionary, a nested path, a field without column), whose values
    /// [`ColumnsView::cells`] gives one by one.
    #[must_use]
    pub fn fixed(&self, name: &str) -> Option<FixedCells<'a>> {
        let (first, end) = self.rows;
        let (present, values) = match Self::find(&self.fields, name)? {
            Column::Fixed { present, kind, width, values } => {
                // Plain buffers: the values of the documents of the view, after those of the documents before.
                let (before, through) = (held_before(present, first), held_before(present, end));
                return Some(FixedCells {
                    present,
                    first,
                    docs: end - first,
                    kind: *kind,
                    width: *width,
                    head: 0,
                    elements: values.get(before * width..through * width)?,
                });
            }
            Column::Plain { present, values } => (present, values),
            _ => return None,
        };
        let bytes = values.as_bytes();
        // A document: its length in four bytes, its elements and a closing zero.
        let elements = bytes.get(4..bytes.len().checked_sub(1)?)?;
        let kind = *elements.first()?;
        let stride = ELEMENT_HEAD + fixed_width(kind)?;
        let whole = elements.len().is_multiple_of(stride)
            && elements.len() / stride == held(present)
            && elements.chunks_exact(stride).all(|e| e[0] == kind && e[1] == 0);
        if !whole {
            return None;
        }
        // The values of the documents of the view: those the documents before them hold come first.
        let (before, through) = (held_before(present, first), held_before(present, end));
        Some(FixedCells {
            present,
            first,
            docs: end - first,
            kind,
            width: stride - ELEMENT_HEAD,
            head: ELEMENT_HEAD,
            elements: &elements[before * stride..through * stride],
        })
    }

    /// Whether the block keeps the texts of top-level field `name` as plain buffers, each read at the place of its
    /// document: the answer without the walk [`ColumnsView::texts`] makes over texts kept another way.
    #[must_use]
    pub fn places_texts(&self, name: &str) -> bool {
        matches!(Self::find(&self.fields, name), Some(Column::Texts { .. }))
    }

    /// The values of top-level field `name` as bytes walked by their lengths, when the block keeps them in a plain
    /// column and they are all texts: one walk over the lengths says so, and no element is read. `None` for any other
    /// column (a value that is not a text, a dictionary, a nested path, a field without column), whose values
    /// [`ColumnsView::cells`] gives one by one.
    #[must_use]
    pub fn texts(&self, name: &str) -> Option<TextCells<'a>> {
        let (first, end) = self.rows;
        let (present, values) = match Self::find(&self.fields, name)? {
            Column::Texts { present, ends, bytes } => {
                // Plain buffers: the texts of the documents of the view start where those before them end.
                let (before, through) = (held_before(present, first), held_before(present, end));
                let start = match before {
                    0 => 0,
                    _ => end_at(ends.get((before - 1) * 4..)?),
                };
                let ends = ends.get(before * 4..through * 4)?;
                let kept = Texts::Ends { ends, start, bytes };
                return Some(TextCells { present, first, docs: end - first, kept });
            }
            Column::Plain { present, values } => (present, values),
            _ => return None,
        };
        let bytes = values.as_bytes();
        // A document: its length in four bytes, its elements and a closing zero.
        let elements = bytes.get(4..bytes.len().checked_sub(1)?)?;
        // The texts of the documents of the view: those the documents before them hold come first, and where
        // each starts is known only by walking them.
        let (before, through) = (held_before(present, first), held_before(present, end));
        let (mut from, mut to) = (None, None);
        let mut left = elements;
        let mut texts = 0;
        loop {
            let at = elements.len() - left.len();
            if texts == before {
                from = Some(at);
            }
            if texts == through {
                to = Some(at);
            }
            if left.is_empty() {
                break;
            }
            left = text_element(left)?.1;
            texts += 1;
        }
        if texts != held(present) {
            return None;
        }
        let kept = Texts::Elements(&elements[from?..to?]);
        Some(TextCells { present, first, docs: end - first, kept })
    }

    /// The cells of `column`, from `missing`'s.
    fn cells_of(column: &Column<'a>, missing: Cells<'a>) -> Option<Cells<'a>> {
        match column {
            Column::Plain { present, values } => {
                let mut values = values.iter();
                // The values of the documents before the view's first are passed over.
                if let Some(last) = held_before(present, missing.row).checked_sub(1) {
                    values.nth(last);
                }
                Some(Cells { present: Some(present), values: Some(values), ..missing })
            }
            Column::Dict { present, entries, width, codes } => {
                let at = held_before(present, missing.row) * *width;
                let codes = Codes { entries: entries.clone(), width: *width, codes, at };
                Some(Cells { present: Some(present), codes: Some(codes), ..missing })
            }
            Column::Fixed { present, kind, width, values } => {
                let values = values.get(held_before(present, missing.row) * width..)?;
                Some(Cells {
                    present: Some(present),
                    fixed: Some((*kind, *width, values)),
                    ..missing
                })
            }
            Column::Texts { present, ends, bytes } => {
                let before = held_before(present, missing.row);
                let start = match before {
                    0 => 0,
                    _ => end_at(ends.get((before - 1) * 4..)?),
                };
                let texts = Some((ends.get(before * 4..)?, start, *bytes));
                Some(Cells { present: Some(present), texts, ..missing })
            }
            Column::Without => None,
        }
    }

    /// Whether path `name`, which the block keeps no column for, is missing from every
    /// document: a step before its last is a top-level field missing from all of them or whose
    /// values all have a column, or a path with a column.
    fn path_missing(&self, name: &str) -> bool {
        name.match_indices(PATH_SEPARATOR).enumerate().any(|(i, (end, _))| {
            let prefix = &name[..end];
            if i > 0 {
                return Self::find(&self.paths, prefix).is_some();
            }
            match Self::find(&self.fields, prefix) {
                None => self.all_names,
                Some(c) => !matches!(c, Column::Without),
            }
        })
    }

    /// Whether the block gives the values of each of `names`.
    #[must_use]
    pub fn has_all<S: AsRef<str>>(&self, names: &[S]) -> bool {
        names.iter().all(|n| self.cells(n.as_ref()).is_some())
    }
}

/// The bounds section: for each of `fields`, in order, none (0) or its [`Bounds`] (1), or its
/// bounds with their least and greatest NaN (2); a field without a column has none.
fn field_bounds(
    b: &[u8],
    at: &mut usize,
    fields: &[Named<'_>],
) -> Result<Vec<Option<Bounds>>, BadColumns> {
    let mut out = Vec::with_capacity(fields.len());
    for f in fields {
        match *take(b, at, 1)?.first().ok_or(BadColumns)? {
            0 => out.push(None),
            tag @ (1 | 2) if !matches!(f.column, Column::Without) => {
                out.push(Some(Bounds::get(b, at, tag == 2)?));
            }
            _ => return Err(BadColumns),
        }
    }
    Ok(out)
}

/// A length-prefixed UTF-8 name.
fn name<'a>(b: &'a [u8], at: &mut usize) -> Result<&'a str, BadColumns> {
    let len = usize::try_from(get_varint(b, at)?).map_err(|_| BadColumns)?;
    std::str::from_utf8(take(b, at, len)?).map_err(|_| BadColumns)
}

/// The documents present bits a column holds.
fn held(present: &[u8]) -> usize {
    present.iter().map(|x| x.count_ones() as usize).sum()
}

/// How many of the documents `from..to` of a column hold a value, by its present bits.
fn held_between(present: &[u8], from: usize, to: usize) -> usize {
    held_before(present, to) - held_before(present, from)
}

/// How many of the first `rows` documents of a column hold a value, by its present bits.
fn held_before(present: &[u8], rows: usize) -> usize {
    let whole = rows / 8;
    let rest = match rows % 8 {
        0 => 0,
        bits => (present[whole] & ((1_u8 << bits) - 1)).count_ones() as usize,
    };
    held(&present[..whole]) + rest
}

/// A column's present bits, checked: no bit is set past the last document.
fn present<'a>(
    b: &'a [u8],
    at: &mut usize,
    docs: usize,
    bitmap: usize,
) -> Result<&'a [u8], BadColumns> {
    let present = take(b, at, bitmap)?;
    let past = bitmap * 8 - docs;
    if past > 0 && present[bitmap - 1] >> (8 - past) != 0 {
        return Err(BadColumns);
    }
    Ok(present)
}

/// What opening a block does with the values of its plain columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Values {
    /// Validates them and counts them against the bits: a payload read for the first time.
    Check,
    /// Takes them as they are: [`ColumnsView::parse`] read this payload before.
    Checked,
}

/// A column of present bits and a BSON document of a value with an empty name for each bit set,
/// none a document or an array.
fn plain<'a>(
    b: &'a [u8],
    at: &mut usize,
    docs: usize,
    bitmap: usize,
    how: Values,
) -> Result<Column<'a>, BadColumns> {
    let present = present(b, at, docs, bitmap)?;
    let len = u32::from_le_bytes(
        b.get(*at..*at + 4).ok_or(BadColumns)?.try_into().map_err(|_| BadColumns)?,
    ) as usize;
    if how == Values::Checked {
        // Checked when the block was read: only the document's frame, as a stored document's.
        let values = RawDoc::from_stored(take(b, at, len)?).map_err(|_| BadColumns)?;
        return Ok(Column::Plain { present, values });
    }
    let values = RawDoc::from_bytes(take(b, at, len)?).map_err(|_| BadColumns)?;
    let mut seen = 0;
    for (name, value) in values.iter() {
        if !name.is_empty() || matches!(value.element_type(), types::DOCUMENT | types::ARRAY) {
            return Err(BadColumns);
        }
        seen += 1;
    }
    if seen != held(present) {
        return Err(BadColumns);
    }
    Ok(Column::Plain { present, values })
}

/// A column of plain buffers of values of one fixed width, checked: a type of fixed width and a value for each bit
/// set.
fn fixed<'a>(
    b: &'a [u8],
    at: &mut usize,
    docs: usize,
    bitmap: usize,
    how: Values,
) -> Result<Column<'a>, BadColumns> {
    let present = present(b, at, docs, bitmap)?;
    let kind = *take(b, at, 1)?.first().ok_or(BadColumns)?;
    let width = fixed_width(kind).ok_or(BadColumns)?;
    let count = usize::try_from(get_varint(b, at)?).map_err(|_| BadColumns)?;
    let values = take(b, at, count.checked_mul(width).ok_or(BadColumns)?)?;
    if how == Values::Check && count != held(present) {
        return Err(BadColumns);
    }
    Ok(Column::Fixed { present, kind, width, values })
}

/// A column of plain buffers of texts, checked: an end for each bit set, none before the one before it, the last
/// one at the end of the texts, which are UTF-8, and each between two characters.
fn texts<'a>(
    b: &'a [u8],
    at: &mut usize,
    docs: usize,
    bitmap: usize,
    how: Values,
) -> Result<Column<'a>, BadColumns> {
    let present = present(b, at, docs, bitmap)?;
    let count = usize::try_from(get_varint(b, at)?).map_err(|_| BadColumns)?;
    let ends = take(b, at, count.checked_mul(4).ok_or(BadColumns)?)?;
    let bytes = take(b, at, ends.rchunks_exact(4).next().map_or(0, end_at))?;
    if how == Values::Check {
        let text = std::str::from_utf8(bytes).map_err(|_| BadColumns)?;
        let mut before = 0;
        for end in ends.as_chunks::<4>().0.iter().map(|end| u32::from_le_bytes(*end) as usize) {
            if end < before || !text.is_char_boundary(end) {
                return Err(BadColumns);
            }
            before = end;
        }
        if count != held(present) {
            return Err(BadColumns);
        }
    }
    Ok(Column::Texts { present, ends, bytes })
}

/// A dictionary column, checked: its strings within their bounds, and a code of 1, 2 or 4 bytes
/// for each value present, each the number of an entry.
fn dict<'a>(
    b: &'a [u8],
    at: &mut usize,
    docs: usize,
    bitmap: usize,
    how: Values,
) -> Result<Column<'a>, BadColumns> {
    let present = present(b, at, docs, bitmap)?;
    let count = held(present);
    let n = usize::try_from(get_varint(b, at)?).map_err(|_| BadColumns)?;
    if n == 0 || n > MAX_DICT_ENTRIES || n > count {
        return Err(BadColumns);
    }
    let mut entries = Vec::with_capacity(n);
    let mut bytes = 0;
    for _ in 0..n {
        let s = name(b, at)?;
        bytes += s.len();
        entries.push(s);
    }
    let width = usize::from(*take(b, at, 1)?.first().ok_or(BadColumns)?);
    if bytes > MAX_DICT_BYTES || !matches!(width, 1 | 2 | 4) {
        return Err(BadColumns);
    }
    let codes = take(b, at, count.checked_mul(width).ok_or(BadColumns)?)?;
    // Each code is the number of an entry: looked at when the block is read, not again.
    if how == Values::Check && codes.chunks_exact(width).any(|c| read_code(c) >= n) {
        return Err(BadColumns);
    }
    Ok(Column::Dict { present, entries: entries.into(), width, codes })
}

/// The columns of the nested paths, checked: of 2 to [`MAX_DEPTH`] steps, each once.
fn paths<'a>(
    b: &'a [u8],
    at: &mut usize,
    docs: usize,
    bitmap: usize,
    values: Values,
) -> Result<Vec<Named<'a>>, BadColumns> {
    let n = usize::try_from(get_varint(b, at)?).map_err(|_| BadColumns)?;
    if n == 0 || n > MAX_PATHS {
        return Err(BadColumns);
    }
    let mut out: Vec<Named<'a>> = Vec::with_capacity(n);
    for _ in 0..n {
        let steps = usize::try_from(get_varint(b, at)?).map_err(|_| BadColumns)?;
        if !(2..=MAX_DEPTH).contains(&steps) {
            return Err(BadColumns);
        }
        let mut key = String::new();
        for i in 0..steps {
            let step = name(b, at)?;
            if step.contains(PATH_SEPARATOR) {
                return Err(BadColumns);
            }
            if i > 0 {
                key.push(PATH_SEPARATOR);
            }
            key.push_str(step);
        }
        if out.iter().any(|p| p.name == key.as_str()) {
            return Err(BadColumns);
        }
        let column = plain(b, at, docs, bitmap, values)?;
        out.push(Named { name: key.into(), column });
    }
    Ok(out)
}
