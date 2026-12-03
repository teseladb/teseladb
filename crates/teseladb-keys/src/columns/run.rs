//! Runs of column blocks (010 FR-033): the column blocks of data blocks that follow one another in a file, joined
//! into one column block.
//!
//! A scan that reads a table by its columns pays for each column block whatever the block holds: finding it,
//! deciding whether it may be taken, opening it and setting up each of its columns. With the column block of one
//! data block, about a hundred documents, that took more than reading the values: 13.9 ns a row for a double and a
//! text against 4.5 ns with 8,192 rows a block, and 9.6 ns against 1.1 ns for an integer and a double (025
//! campaign, `scan_floor`, 3-12-2026).
//!
//! A run is a column block as any other, which [`super::ColumnsView`] reads: the documents of its blocks in their
//! order, each column the columns of its blocks one after the other. Blocks join only while the run says of every
//! field what each of them said: a field has a column in all of them or in none, and a field that only some of them
//! name has a column in those and is known to be missing from every document of the others, where its column holds
//! no value. The fields may come in another order in each block, as the documents brought them; the nested paths
//! and the flags are the same. A block that differs starts a run of its own, so a run keeps every column its blocks
//! kept. A block with a dictionary does not join: its codes number the strings of its own block.

use super::{
    ALL_NAMES, BOUNDS, BadColumns, Bounds, DICTIONARY, MAX_NAMES, MAX_NAMES_WIDE, NESTED, WIDE,
    WITH, WITHOUT, get_varint, put_varint, take,
};

/// The documents from which a run takes no more blocks. Past a few thousand rows a block, what a scan pays for
/// each block is under a hundredth of what it pays for its values (`scan_floor`: 0.03 ns a row to open the blocks at
/// 8,192 rows, 0.43 ns at 1,024), and a run is read whole from the disk and kept whole in the cache.
pub const RUN_DOCS: usize = 8192;

/// The present bits and the elements of a column, as a block keeps them.
struct Column<'a> {
    present: &'a [u8],
    /// The values present, each with an empty name: what the values' document holds between its length and its
    /// closing zero.
    elements: &'a [u8],
}

/// A field or a nested path of a block.
struct Part<'a> {
    /// What the block writes before the column: a field's name with its length, a path's steps.
    head: &'a [u8],
    /// `None` for a field without a column.
    column: Option<Column<'a>>,
    /// The bounds of a field, when the block keeps them and knows this one's.
    bounds: Option<Bounds>,
}

/// A column block taken apart.
struct Sections<'a> {
    docs: usize,
    flags: u8,
    fields: Vec<Part<'a>>,
    paths: Vec<Part<'a>>,
}

/// A column of present bits and a document of values.
fn column<'a>(b: &'a [u8], at: &mut usize, bitmap: usize) -> Result<Column<'a>, BadColumns> {
    let present = take(b, at, bitmap)?;
    let length = b.get(*at..).and_then(|rest| rest.get(..4)).ok_or(BadColumns)?;
    let length = u32::from_le_bytes(length.try_into().map_err(|_| BadColumns)?) as usize;
    let values = take(b, at, length)?;
    // A document: its length in four bytes, its elements and a closing zero.
    let elements = values.get(4..length.checked_sub(1).ok_or(BadColumns)?).ok_or(BadColumns)?;
    Ok(Column { present, elements })
}

/// A length-prefixed name, passed over.
fn pass_name(b: &[u8], at: &mut usize) -> Result<(), BadColumns> {
    let length = usize::try_from(get_varint(b, at)?).map_err(|_| BadColumns)?;
    take(b, at, length).map(|_| ())
}

/// Block `b` taken apart; an error for a block with a dictionary, whose column is not one of present bits and
/// values, and for bytes that do not read as a block.
fn sections(b: &[u8]) -> Result<Sections<'_>, BadColumns> {
    let mut at = 0;
    let docs = usize::try_from(get_varint(b, &mut at)?).map_err(|_| BadColumns)?;
    let flags = *take(b, &mut at, 1)?.first().ok_or(BadColumns)?;
    let names = get_varint(b, &mut at)?;
    if docs == 0 {
        return Err(BadColumns);
    }
    let bitmap = docs.div_ceil(8);
    let mut fields = Vec::new();
    for _ in 0..names {
        let from = at;
        pass_name(b, &mut at)?;
        let head = &b[from..at];
        let column = match *take(b, &mut at, 1)?.first().ok_or(BadColumns)? {
            WITHOUT => None,
            WITH => Some(column(b, &mut at, bitmap)?),
            DICTIONARY => return Err(BadColumns),
            _ => return Err(BadColumns),
        };
        fields.push(Part { head, column, bounds: None });
    }
    let mut paths = Vec::new();
    if flags & NESTED != 0 {
        for _ in 0..get_varint(b, &mut at)? {
            let from = at;
            for _ in 0..get_varint(b, &mut at)? {
                pass_name(b, &mut at)?;
            }
            let head = &b[from..at];
            paths.push(Part { head, column: Some(column(b, &mut at, bitmap)?), bounds: None });
        }
    }
    if flags & BOUNDS != 0 {
        for field in &mut fields {
            field.bounds = match *take(b, &mut at, 1)?.first().ok_or(BadColumns)? {
                0 => None,
                tag @ (1 | 2) => Some(Bounds::get(b, &mut at, tag == 2)?),
                _ => return Err(BadColumns),
            };
        }
    }
    if at != b.len() {
        return Err(BadColumns);
    }
    Ok(Sections { docs, flags, fields, paths })
}

/// A field or a nested path of a run of more than one block.
#[derive(Debug)]
struct Grown {
    head: Vec<u8>,
    /// The present bits and the elements of its column.
    column: Option<(Vec<u8>, Vec<u8>)>,
    /// The bounds of a field, while those of each of its blocks are known.
    bounds: Option<Bounds>,
}

impl Grown {
    fn of(part: &Part<'_>) -> Grown {
        let column = part.column.as_ref().map(|c| (c.present.to_vec(), c.elements.to_vec()));
        Grown { head: part.head.to_vec(), column, bounds: part.bounds.clone() }
    }

    /// The field `part` as a run that held `docs` documents before its block takes it in: none of them holds it.
    fn new_in(part: &Part<'_>, docs: usize) -> Grown {
        let column = part.column.as_ref().map(|_| (vec![0; docs.div_ceil(8)], Vec::new()));
        // The documents before held no value, so the bounds of the field are those of this block.
        Grown { head: part.head.to_vec(), column, bounds: None }
    }

    /// Puts the column of `part`, of `more` documents, after this one's, of `docs`, with the bounds of both.
    fn append(&mut self, docs: usize, part: &Part<'_>, more: usize, first: bool) {
        if let (Some((present, elements)), Some(c)) = (&mut self.column, &part.column) {
            append_bits(present, docs, c.present, more);
            elements.extend_from_slice(c.elements);
        }
        match (&mut self.bounds, &part.bounds) {
            // The field's first values in the run: its bounds are this block's.
            (kept, more) if first => kept.clone_from(more),
            (Some(bounds), Some(more)) => bounds.merge(more),
            // The bounds of one of them are not known: nor are those of both.
            (kept, _) => *kept = None,
        }
    }

    /// Takes in `more` documents of a block that does not name the field: none of them holds it.
    fn skip(&mut self, docs: usize, more: usize) {
        if let Some((present, _)) = &mut self.column {
            present.resize((docs + more).div_ceil(8), 0);
        }
    }
}

/// Puts the first `more` bits of `from` after the first `bits` bits of `to`. The bits of `from` past `more` are
/// zero, as a block keeps those past its last document.
fn append_bits(to: &mut Vec<u8>, bits: usize, from: &[u8], more: usize) {
    to.resize(bits.div_ceil(8), 0);
    let from = &from[..more.div_ceil(8)];
    let shift = bits % 8;
    if shift == 0 {
        to.extend_from_slice(from);
    } else {
        for &byte in from {
            if let Some(last) = to.last_mut() {
                *last |= byte << shift;
            }
            to.push(byte >> (8 - shift));
        }
    }
    to.truncate((bits + more).div_ceil(8));
}

/// The columns of a run of more than one block.
#[derive(Debug)]
struct Joined {
    flags: u8,
    fields: Vec<Grown>,
    paths: Vec<Grown>,
}

/// The part among `parts` with the head `head`.
fn part_of<'p, 'a>(parts: &'p [Part<'a>], head: &[u8]) -> Option<&'p Part<'a>> {
    parts.iter().find(|part| part.head == head)
}

impl Joined {
    fn of(first: &Sections<'_>) -> Joined {
        Joined {
            flags: first.flags,
            fields: first.fields.iter().map(Grown::of).collect(),
            paths: first.paths.iter().map(Grown::of).collect(),
        }
    }

    /// Whether the run with `next` says of every field and path what the run and `next` say of it.
    fn is(&self, next: &Sections<'_>) -> bool {
        if self.flags != next.flags || self.paths.len() != next.paths.len() {
            return false;
        }
        // The same nested paths, each with its column, in whatever order.
        if !self.paths.iter().all(|path| part_of(&next.paths, &path.head).is_some()) {
            return false;
        }
        let mut names = self.fields.len();
        for part in &next.fields {
            match self.fields.iter().find(|field| field.head == part.head) {
                Some(field) if field.column.is_some() != part.column.is_some() => return false,
                Some(_) => {}
                // A field the run does not name: with a column, the documents before it hold no value of it.
                None if part.column.is_some() => names += 1,
                None => return false,
            }
        }
        let same_names = names == self.fields.len() && next.fields.len() == self.fields.len();
        if same_names {
            return true;
        }
        // A field one of them does not name is missing from all its documents only if it counted all its names,
        // and it must have a column where it is named: without one, the others would lose what they knew of it.
        let most = if self.flags & WIDE != 0 { MAX_NAMES_WIDE } else { MAX_NAMES };
        let missing = |field: &&Grown| part_of(&next.fields, &field.head).is_none();
        self.flags & ALL_NAMES != 0
            && names <= most
            && self.fields.iter().filter(missing).all(|field| field.column.is_some())
    }

    /// Puts the columns of `next` after those of the run's `docs` documents.
    fn append(&mut self, docs: usize, next: &Sections<'_>) {
        for field in &mut self.fields {
            match part_of(&next.fields, &field.head) {
                Some(part) => field.append(docs, part, next.docs, false),
                None => field.skip(docs, next.docs),
            }
        }
        for part in &next.fields {
            if !self.fields.iter().any(|field| field.head == part.head) {
                let mut field = Grown::new_in(part, docs);
                field.append(docs, part, next.docs, true);
                self.fields.push(field);
            }
        }
        for path in &mut self.paths {
            if let Some(part) = part_of(&next.paths, &path.head) {
                path.append(docs, part, next.docs, false);
            }
        }
    }
}

/// Writes a column's present bits, of `bitmap` bytes, and its values.
fn put_column(out: &mut Vec<u8>, (present, elements): &(Vec<u8>, Vec<u8>), bitmap: usize) {
    out.extend_from_slice(present);
    out.resize(out.len() + bitmap.saturating_sub(present.len()), 0);
    out.extend_from_slice(&((4 + elements.len() + 1) as u32).to_le_bytes());
    out.extend_from_slice(elements);
    out.push(0);
}

/// Joins the column blocks of data blocks that follow one another, in their order.
#[derive(Debug, Default)]
pub struct Run {
    /// The first block as it came: a run of one block is that block, byte for byte.
    first: Vec<u8>,
    blocks: usize,
    docs: usize,
    /// The columns of the run from its second block on.
    joined: Option<Joined>,
}

impl Run {
    /// A run without blocks.
    #[must_use]
    pub fn new() -> Run {
        Run::default()
    }

    /// The blocks of the run.
    #[must_use]
    pub fn blocks(&self) -> usize {
        self.blocks
    }

    /// The documents of the run.
    #[must_use]
    pub fn docs(&self) -> usize {
        self.docs
    }

    /// Whether the run takes no more blocks: it holds [`RUN_DOCS`] documents.
    #[must_use]
    pub fn is_full(&self) -> bool {
        self.docs >= RUN_DOCS
    }

    /// Puts column block `block`, of `docs` documents, after the blocks of the run; whether it joined. The first
    /// block always does. Another one does while the run has room and the block is, field by field, the block the
    /// run is; one that does not join is left for a run of its own.
    pub fn push(&mut self, block: &[u8], docs: usize) -> bool {
        if self.blocks == 0 {
            self.first = block.to_vec();
            self.blocks = 1;
            self.docs = docs;
            return true;
        }
        if self.is_full() {
            return false;
        }
        let Ok(next) = sections(block) else { return false };
        if next.docs != docs {
            return false;
        }
        if self.joined.is_none() {
            let Ok(first) = sections(&self.first) else { return false };
            if first.docs != self.docs {
                return false;
            }
            let joined = Joined::of(&first);
            if !joined.is(&next) {
                return false;
            }
            self.joined = Some(joined);
        }
        let Some(joined) = &mut self.joined else { return false };
        if !joined.is(&next) {
            return false;
        }
        joined.append(self.docs, &next);
        self.docs += docs;
        self.blocks += 1;
        true
    }

    /// The run's column block: the one block of a run of one, as it came; `None` for a run without blocks.
    #[must_use]
    pub fn finish(self) -> Option<Vec<u8>> {
        if self.blocks == 0 {
            return None;
        }
        let Some(joined) = self.joined else { return Some(self.first) };
        let bitmap = self.docs.div_ceil(8);
        let mut out = Vec::new();
        put_varint(&mut out, self.docs as u64);
        out.push(joined.flags);
        put_varint(&mut out, joined.fields.len() as u64);
        for field in &joined.fields {
            out.extend_from_slice(&field.head);
            match &field.column {
                None => out.push(WITHOUT),
                Some(column) => {
                    out.push(WITH);
                    put_column(&mut out, column, bitmap);
                }
            }
        }
        if joined.flags & NESTED != 0 {
            put_varint(&mut out, joined.paths.len() as u64);
            for path in &joined.paths {
                out.extend_from_slice(&path.head);
                if let Some(column) = &path.column {
                    put_column(&mut out, column, bitmap);
                }
            }
        }
        if joined.flags & BOUNDS != 0 {
            for field in &joined.fields {
                // A field without a column has no bounds, as in any block.
                match field.bounds.as_ref().filter(|_| field.column.is_some()) {
                    None => out.push(0),
                    Some(bounds) => {
                        out.push(if bounds.with_nans() { 2 } else { 1 });
                        bounds.put(&mut out);
                    }
                }
            }
        }
        Some(out)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_bson::{Document, RawDoc, RawValue};

    use super::super::{ColumnsBuilder, ColumnsView, Pieces};
    use super::*;

    /// The column block of `docs`, built with `pieces`.
    fn block(pieces: Pieces, docs: &[Document]) -> Vec<u8> {
        let mut builder = ColumnsBuilder::with_pieces(pieces);
        for doc in docs {
            let bytes = doc.to_bytes().expect("a document");
            builder.add(RawDoc::from_bytes(&bytes).expect("a document"));
        }
        builder.finish().expect("a block with columns")
    }

    /// Event `n`: a number every document holds, a text and a number some do not.
    fn event(n: i64) -> Document {
        let doc = Document::new().with("n", n).with("country", ["ES", "FR", "PT"][n as usize % 3]);
        if n % 4 == 0 { doc } else { doc.with("amount", n as f64 / 2.0) }
    }

    fn events(range: std::ops::Range<i64>) -> Vec<Document> {
        range.map(event).collect()
    }

    /// What each cell of field `name` reads as.
    fn cells(payload: &[u8], name: &str) -> Vec<Option<String>> {
        let view = ColumnsView::parse(payload).expect("a block");
        view.cells(name).expect("a column").map(|cell| cell.map(|v| format!("{v:?}"))).collect()
    }

    /// The run of `blocks`, each given with its documents, which must all join.
    fn joined(blocks: &[(Vec<u8>, usize)]) -> Vec<u8> {
        let mut run = Run::new();
        for (payload, docs) in blocks {
            assert!(run.push(payload, *docs), "the block joins");
        }
        run.finish().expect("a run with blocks")
    }

    /// The reason of a run: the blocks of three data blocks read as one block of their documents in order, each
    /// column the columns of the three one after the other, also where a block ends in the middle of a byte of the
    /// present bits (7 and 13 documents) and where documents hold no value.
    #[test]
    fn a_run_reads_as_the_block_of_all_its_documents() {
        let cuts = [0..7, 7..20, 20..29];
        let blocks: Vec<(Vec<u8>, usize)> = cuts
            .iter()
            .map(|cut| (block(Pieces::NONE, &events(cut.clone())), cut.clone().count()))
            .collect();

        let run = joined(&blocks);

        let whole = block(Pieces::NONE, &events(0..29));
        assert_eq!(ColumnsView::parse(&run).expect("a run reads as a block").docs(), 29);
        for name in ["n", "country", "amount"] {
            assert_eq!(cells(&run, name), cells(&whole, name), "{name}");
        }
        assert_eq!(run, whole, "the run is the block a builder gives for the same documents");
    }

    #[test]
    fn a_run_of_one_block_is_that_block() {
        let only = block(Pieces::NONE, &events(0..9));
        let mut run = Run::new();
        assert!(run.push(&only, 9));
        assert_eq!((run.blocks(), run.docs()), (1, 9));
        assert_eq!(run.finish(), Some(only));
        assert_eq!(Run::new().finish(), None);
    }

    /// A block that would lose or gain a column in the run starts one of its own: a run keeps every column its
    /// blocks kept.
    #[test]
    fn a_block_of_another_shape_does_not_join() {
        let plain = block(Pieces::NONE, &events(0..9));
        let mut run = Run::new();
        assert!(run.push(&plain, 9));

        // A value that fits no column leaves its field without one in its block.
        let long = "x".repeat(super::super::MAX_CELL + 1);
        let without = block(Pieces::NONE, &[event(9).with("country", long.as_str())]);
        assert!(!run.push(&without, 1), "a field without its column");
        // A field the run does not name, without a column: the run's documents are known not to hold it, and
        // with it in the run nothing would be known.
        let nested = event(9).with("device", Document::new().with("kind", "tv"));
        assert!(
            !run.push(&block(Pieces::NONE, &[nested]), 1),
            "a field without a column the run lacks"
        );
        // A count of documents that is not the block's.
        let next = block(Pieces::NONE, &events(9..12));
        assert!(!run.push(&next, 2), "a count that is not the block's");

        assert!(run.push(&next, 3), "the block that follows as it is joins");
        assert_eq!((run.blocks(), run.docs()), (2, 12));
    }

    /// Documents bring their fields in the order each was written, and a field only some hold comes first in one
    /// block and last in another, or is in no document of a block: the blocks join all the same, by the names of
    /// their fields, and a block that does not name a field holds no value of it.
    #[test]
    fn blocks_join_by_the_names_of_their_fields() {
        let pieces = Pieces { bounds: true, ..Pieces::NONE };
        let doc = |n: i64| {
            let doc = Document::new().with("n", n);
            let doc = if n % 3 == 0 { doc.with("s", format!("v{n}").as_str()) } else { doc };
            doc.with("x", n as f64)
        };
        let docs = |range: std::ops::Range<i64>| range.map(doc).collect::<Vec<_>>();
        // The first block meets `s` after `x`, the second before it, the third holds no `s`, the fourth no `x`.
        let fourth: Vec<Document> =
            (8..10_i64).map(|n| Document::new().with("n", n).with("s", "z")).collect();
        let parts = [
            (block(pieces, &docs(1..4)), 3),
            (block(pieces, &docs(3..6)), 3),
            (block(pieces, &docs(7..9)), 2),
            (block(pieces, &fourth), 2),
        ];

        let run = joined(&parts);

        let view = ColumnsView::parse(&run).expect("a run reads as a block");
        assert_eq!(view.docs(), 10);
        let ns: Vec<Option<RawValue<'_>>> = view.cells("n").expect("a column").collect();
        let expected = [1, 2, 3, 3, 4, 5, 7, 8, 8, 9].map(|n| Some(RawValue::Int64(n)));
        assert_eq!(ns, expected);
        let texts = |cell: Option<RawValue<'_>>| match cell {
            Some(RawValue::String(s)) => Some(s.to_owned()),
            _ => None,
        };
        let s: Vec<Option<String>> = view.cells("s").expect("a column").map(texts).collect();
        let held = |s: &str| Some(s.to_owned());
        let none = None;
        assert_eq!(
            s,
            [
                none.clone(),
                none.clone(),
                held("v3"),
                held("v3"),
                none.clone(),
                none.clone(),
                none.clone(),
                none,
                held("z"),
                held("z")
            ]
        );
        let x: Vec<bool> = view.cells("x").expect("a column").map(|cell| cell.is_some()).collect();
        assert_eq!(x, [true, true, true, true, true, true, true, true, false, false]);
        // The bounds of each field are those of the blocks that hold it.
        assert_eq!(view.bounds("n").and_then(|b| b.ints), Some((1, 9)));
        assert_eq!(view.bounds("x").and_then(|b| b.doubles), Some((1.0, 8.0)));
        let strings = view.bounds("s").and_then(|b| b.strings);
        assert_eq!(strings, Some(("v3".to_owned(), "z".to_owned())));
    }

    #[test]
    fn a_block_with_a_dictionary_is_a_run_on_its_own() {
        let pieces = Pieces { dictionary: true, ..Pieces::NONE };
        let long = "y".repeat(super::super::MAX_CELL + 1);
        let texts = |n: i64| vec![Document::new().with("n", n).with("note", long.as_str())];
        let (first, second) = (block(pieces, &texts(1)), block(pieces, &texts(2)));
        assert!(ColumnsView::parse(&first).expect("a block").pieces().dictionary);

        let mut run = Run::new();
        assert!(run.push(&first, 1), "the first block of a run always joins");
        assert!(!run.push(&second, 1), "nothing joins a block with a dictionary");
        assert_eq!(run.finish(), Some(first));

        let mut run = Run::new();
        assert!(run.push(&block(Pieces::NONE, &events(0..3)), 3));
        assert!(!run.push(&second, 1), "a block with a dictionary joins no run");
    }

    #[test]
    fn a_run_takes_blocks_until_it_holds_its_documents() {
        let mut run = Run::new();
        let mut next = 0_i64;
        while !run.is_full() {
            let docs = events(next..next + 100);
            assert!(run.push(&block(Pieces::NONE, &docs), 100));
            next += 100;
        }
        assert_eq!(run.docs(), 8200, "the block that reaches the documents of a run is its last");
        assert!(!run.push(&block(Pieces::NONE, &events(next..next + 100)), 100));
        let payload = run.finish().expect("a run");
        let view = ColumnsView::parse(&payload).expect("a run reads as a block");
        assert_eq!(view.docs(), 8200);
        let last = view.cells("n").expect("a column").last().flatten();
        assert_eq!(last, Some(RawValue::Int64(8199)));
    }

    /// A scan that takes some data blocks of a run and not others reads the documents of those blocks alone: each
    /// kind of column gives their values, the documents without a value counted where they are.
    #[test]
    fn a_run_read_in_part_gives_the_documents_asked_for() {
        let cuts = [0..7, 7..20, 20..29];
        let blocks: Vec<(Vec<u8>, usize)> = cuts
            .iter()
            .map(|cut| (block(Pieces::NONE, &events(cut.clone())), cut.clone().count()))
            .collect();
        let run = joined(&blocks);
        let whole = ColumnsView::parse(&run).expect("a run reads as a block");

        for rows in [0..29, 7..20, 20..29, 0..7, 3..3, 5..22] {
            let view = whole.clone().rows(rows.clone());
            assert_eq!(view.docs(), rows.len(), "{rows:?}");
            let expected: Vec<i64> = rows.clone().map(|n| n as i64).collect();

            // Every document holds `n`: a column of one fixed width.
            let fixed = view.fixed("n").expect("integers at a fixed stride");
            assert_eq!((fixed.docs(), fixed.held()), (rows.len(), rows.len()), "{rows:?}");
            let numbers: Vec<i64> = fixed
                .values()
                .map(|bytes| i64::from_le_bytes(bytes.try_into().expect("eight bytes")))
                .collect();
            assert_eq!(numbers, expected, "{rows:?}");

            // One document in four holds no `amount`.
            let amounts = view.fixed("amount").expect("doubles at a fixed stride");
            let holds: Vec<bool> = (0..rows.len()).map(|row| amounts.holds(row)).collect();
            assert_eq!(holds, expected.iter().map(|n| n % 4 != 0).collect::<Vec<_>>(), "{rows:?}");
            let values: Vec<f64> = amounts
                .values()
                .map(|bytes| f64::from_le_bytes(bytes.try_into().expect("eight bytes")))
                .collect();
            let present: Vec<f64> =
                expected.iter().filter(|n| *n % 4 != 0).map(|n| *n as f64 / 2.0).collect();
            assert_eq!(values, present, "{rows:?}");

            // The texts, walked by their lengths.
            let texts = view.texts("country").expect("texts");
            let countries: Vec<&[u8]> = texts.values().collect();
            let names: Vec<&[u8]> =
                expected.iter().map(|n| ["ES", "FR", "PT"][*n as usize % 3].as_bytes()).collect();
            assert_eq!((texts.docs(), countries), (rows.len(), names), "{rows:?}");

            // The cells, one by one, and those of a field no document holds.
            let cells: Vec<Option<RawValue<'_>>> =
                view.cells("amount").expect("a column").collect();
            let amounts: Vec<Option<RawValue<'_>>> = expected
                .iter()
                .map(|n| (n % 4 != 0).then(|| RawValue::Double(*n as f64 / 2.0)))
                .collect();
            assert_eq!(cells, amounts, "{rows:?}");
            assert_eq!(view.cells("missing").expect("known to be missing").count(), rows.len());
        }
        // Rows past the last document are left out.
        assert_eq!(whole.clone().rows(25..40).docs(), 4);
        assert_eq!(whole.rows(40..50).docs(), 0);
    }

    /// The bounds a block keeps are those of all its documents: a view of some of them gives none.
    #[test]
    fn a_run_read_in_part_gives_no_bounds() {
        let pieces = Pieces { bounds: true, ..Pieces::NONE };
        let run = block(pieces, &events(0..20));
        let view = ColumnsView::parse(&run).expect("a block");
        assert_eq!(view.bounds("n").and_then(|b| b.ints), Some((0, 19)));
        assert_eq!(view.clone().rows(0..20).bounds("n").and_then(|b| b.ints), Some((0, 19)));
        assert_eq!(view.rows(5..9).bounds("n"), None);
    }

    /// A dictionary's codes are passed over as a plain column's values are.
    #[test]
    fn a_block_with_a_dictionary_read_in_part_gives_the_documents_asked_for() {
        let pieces = Pieces { dictionary: true, ..Pieces::NONE };
        let long = |n: i64| format!("{}{n}", "z".repeat(super::super::MAX_CELL));
        let docs: Vec<Document> = (0..12_i64)
            .map(|n| {
                let doc = Document::new().with("n", n);
                if n % 3 == 0 { doc } else { doc.with("note", long(n % 5).as_str()) }
            })
            .collect();
        let payload = block(pieces, &docs);
        let view = ColumnsView::parse(&payload).expect("a block");
        assert!(view.pieces().dictionary);

        let cells: Vec<Option<String>> = view
            .rows(4..10)
            .cells("note")
            .expect("a column")
            .map(|cell| match cell {
                Some(RawValue::String(s)) => Some(s.to_owned()),
                _ => None,
            })
            .collect();
        let expected: Vec<Option<String>> =
            (4..10_i64).map(|n| (n % 3 != 0).then(|| long(n % 5))).collect();
        assert_eq!(cells, expected);
    }

    /// The bounds of a run are those of its blocks together, and its nested paths go on as its fields do.
    #[test]
    fn a_run_keeps_the_bounds_and_the_nested_paths_of_its_blocks() {
        let pieces = Pieces { bounds: true, nested: true, ..Pieces::NONE };
        let nested =
            |n: i64| Document::new().with("n", n).with("at", Document::new().with("x", n * 10));
        let part = |range: std::ops::Range<i64>| -> (Vec<u8>, usize) {
            let docs: Vec<Document> = range.clone().map(nested).collect();
            (block(pieces, &docs), range.count())
        };

        let run = joined(&[part(0..5), part(5..11)]);

        let whole = block(pieces, &(0..11).map(nested).collect::<Vec<_>>());
        assert_eq!(run, whole);
        let view = ColumnsView::parse(&run).expect("a run reads as a block");
        assert_eq!(view.bounds("n").and_then(|b| b.ints), Some((0, 10)));
        let path = super::super::path_key(&["at", "x"]);
        assert_eq!(view.cells(&path).expect("the path's column").count(), 11);
    }
}
