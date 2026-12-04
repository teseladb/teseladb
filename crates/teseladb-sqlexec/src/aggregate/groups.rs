//! The groups of an aggregation: the values of the group keys of each group, in the row format, and the node's open
//! hash table from the hash of those bytes to the number of the group. It is the original's grouping by rows
//! (`GroupValuesRows`) over the node's table, which grows in stretches so no insertion rebuilds it whole.
//!
//! With millions of groups every row of the input goes to places of memory of its own: the block of the table its
//! hash names, the slot there, and, for a key the table does not keep beside its group, where the keys are kept.
//! Searched one row after another, each waits for its own places before the next starts, and whether its group is
//! new, which no processor guesses, undoes what it had begun of the next: 81 ns a row with 4.3 million groups of a
//! number and a text (025 campaign, profiled pass `u1-all`). The rows of a batch whose keys are kept apart are
//! searched in stages instead ([`GroupTable::intern`]): first every row by its hash alone, then the keys those
//! searches found against the rows', and only then, in the order of the rows, the groups that are new. Within a
//! stage no row waits for another, and the processor fetches the places of several at once. The example
//! `aggregate_floor` measures it: the whole operator took 93.7 ns a row and takes 50.3.
//!
//! The stages are for that case alone. A key the table keeps beside its group is told in the slot, with no other
//! place to wait for, and its rows searched in stages took longer than one after another (28 ns against 20); and
//! a table of a few groups is all in the cache, where three passes over the rows cost more than one.
//!
//! Measured and left out: keys written as the bytes of their values in place of the row format, short enough to
//! stay in the table beside their group. Writing them took 9.0 ns a row against 7.8, and the table, with slots
//! twice as large, was searched in 32 ns against 35 for half the memory: 56 ns a row for the operator.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, AsArray, UInt32Array, make_array, new_null_array};
use teseladb_columns::buffer::{Buffer, NullBuffer, NullBufferBuilder};
use teseladb_columns::compute::cast;
use teseladb_columns::data::{ArrayData, ArrayDataBuilder};
use teseladb_columns::datatypes::{DataType, UInt32Type};
use teseladb_columns::hash_table::{HashTable, prefetch};
use teseladb_columns::row::{Row, RowConverter, Rows, SortField};
use teseladb_hash::Keyed;
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::common::float_semantics::normalize_floats;

use crate::error;
use crate::error::Invariant;

/// The most bytes of a key the table of groups keeps beside the number of its group, and the table of a hash join
/// beside the head of its chain.
pub(crate) const INLINE_BYTES: usize = 16;

/// The bytes a key of `data_type` takes in the row format when every key of the type takes the same: a mark of
/// whether it is null, then its value.
fn fixed_bytes(data_type: &DataType) -> Option<usize> {
    match data_type {
        DataType::Boolean => Some(2),
        other => other.primitive_width().map(|width| 1 + width),
    }
}

/// The bytes of each value of `data_type` when it is a number, a date or a time of at most eight bytes: two such
/// values are the same key when their bytes are the same, once the two zeros of a float are one.
pub(crate) fn number_bytes(data_type: &DataType) -> Option<usize> {
    match data_type {
        DataType::Int8
        | DataType::Int16
        | DataType::Int32
        | DataType::Int64
        | DataType::UInt8
        | DataType::UInt16
        | DataType::UInt32
        | DataType::UInt64
        | DataType::Float32
        | DataType::Float64
        | DataType::Date32
        | DataType::Date64
        | DataType::Time32(_)
        | DataType::Time64(_)
        | DataType::Timestamp(_, _)
        | DataType::Duration(_) => data_type.primitive_width(),
        _ => None,
    }
}

/// The length of every key of `types` in the rows of `converter`, when they all have one of at most
/// [`INLINE_BYTES`]: the length the types say, held only if the converter gives it to a key of nulls. A type whose
/// rows the converter writes another way keeps its keys where they were.
pub(crate) fn inline_length(converter: &RowConverter, types: &[DataType]) -> Result<Option<usize>> {
    let said: Option<usize> = types.iter().map(fixed_bytes).sum();
    let Some(bytes) = said.filter(|bytes| (1..=INLINE_BYTES).contains(bytes)) else {
        return Ok(None);
    };
    let nulls: Vec<ArrayRef> = types.iter().map(|t| new_null_array(t, 1)).collect();
    let rows = converter.convert_columns(&nulls)?;
    Ok((rows.row(0).data().len() == bytes).then_some(bytes))
}

/// The key `key`, of `bytes` bytes, filled with zeros to [`INLINE_BYTES`]. It is copied as words of one size that
/// overlap, the first of the key and the last, so that a key of any length is two moves and no call: copied by
/// its length, each key of each row was a call to the copy of the C library.
#[inline]
pub(crate) fn inline_key(key: &[u8], bytes: usize) -> [u8; INLINE_BYTES] {
    let mut inline = [0_u8; INLINE_BYTES];
    let key = &key[..bytes];
    if let (Some(first), Some(last)) = (key.first_chunk::<8>(), key.last_chunk::<8>()) {
        inline[..8].copy_from_slice(first);
        inline[bytes - 8..bytes].copy_from_slice(last);
    } else if let (Some(first), Some(last)) = (key.first_chunk::<4>(), key.last_chunk::<4>()) {
        inline[..4].copy_from_slice(first);
        inline[bytes - 4..bytes].copy_from_slice(last);
    } else {
        for (to, from) in inline.iter_mut().zip(key) {
            *to = *from;
        }
    }
    inline
}

/// The keys of the rows of a batch, as their aggregation tells them apart.
#[derive(Debug)]
pub(crate) enum KeyBatch {
    /// In the row format.
    Rows(Rows),
    /// The one key column, of texts or binary values, as it came.
    Texts(ArrayData),
    /// The one key column, of numbers: the bytes of each value as a word, the rest zeros, and which are null.
    Numbers { words: Vec<u64>, nulls: Option<NullBuffer> },
    /// The two key columns of a key of a number and a text told by its code ([`PairGroups`]): the word of each
    /// number, zero for a null, and the tag of each row, the code of its text with [`NULL_NUMBER`] when its
    /// number is null.
    Pairs { words: Vec<u64>, tags: Vec<u32> },
}

impl KeyBatch {
    /// Bytes that tell the key of row `row` from every other key of the batch.
    #[cfg(test)]
    fn key(&self, row: usize) -> Vec<u8> {
        match self {
            KeyBatch::Rows(rows) => rows.row(row).data().to_vec(),
            KeyBatch::Texts(data) => match texts_of(data).0(row) {
                Some(text) => [&[1], text].concat(),
                None => Vec::new(),
            },
            KeyBatch::Numbers { words, nulls } => {
                match nulls.as_ref().is_some_and(|nulls| nulls.is_null(row)) {
                    true => Vec::new(),
                    false => words[row].to_le_bytes().to_vec(),
                }
            }
            KeyBatch::Pairs { words, tags } => {
                [&words[row].to_le_bytes()[..], &tags[row].to_le_bytes()[..]].concat()
            }
        }
    }
}

/// The text of each row of `data`, a column of texts or binary values with 32-bit offsets, `None` for a null; and
/// its rows.
fn texts_of<'a>(data: &'a ArrayData) -> (impl Fn(usize) -> Option<&'a [u8]> + 'a, usize) {
    let offsets = &data.buffers()[0].typed_data::<i32>()[data.offset()..];
    let values = data.buffers()[1].as_slice();
    let nulls = data.nulls();
    let text = move |row: usize| {
        let held = nulls.is_none_or(|nulls| nulls.is_valid(row));
        held.then(|| &values[offsets[row] as usize..offsets[row + 1] as usize])
    };
    (text, data.len())
}

/// The value of each row of `data`, a column of numbers of `bytes` bytes each, as a word: its bytes and, after
/// them, zeros. The word of a null row is whatever its place holds.
pub(crate) fn words_of(data: &ArrayData, bytes: usize) -> Result<Vec<u64>> {
    let values = &data.buffers()[0];
    let rows = data.offset()..data.offset() + data.len();
    Ok(match bytes {
        8 => values.typed_data::<u64>()[rows].to_vec(),
        4 => values.typed_data::<u32>()[rows].iter().map(|&value| u64::from(value)).collect(),
        2 => values.typed_data::<u16>()[rows].iter().map(|&value| u64::from(value)).collect(),
        1 => values.typed_data::<u8>()[rows].iter().map(|&value| u64::from(value)).collect(),
        _ => {
            return Err(error::internal(
                "a key of numbers whose values are not of 1, 2, 4 or 8 bytes",
            ));
        }
    })
}

/// The texts a key column is told by its codes up to: with more, the aggregation stops telling its texts by codes
/// ([`KeyRows::outgrew`]). Its texts are kept once each for as long as the aggregation runs, whatever spills.
const MOST_CODES: usize = 65_536;

/// Whether a key column of `data_type` is of texts or binary values with offsets of 32 bits.
fn is_texts(data_type: &DataType) -> bool {
    matches!(data_type, DataType::Utf8 | DataType::Binary)
}

/// The texts of the key columns of a key of several columns told by codes. A key of a number and a text is of
/// variable length in the row format and its table keeps it apart: every row went to the table, to where the
/// keys are kept and to their bytes, 52 ns a row with 4.3 million groups; with the number of five values the text
/// stands for in its place, a key of one short length the table keeps beside its group, 27 (example
/// `aggregate_floor`). Each text of such a column takes, as it comes, the number of texts the column had: its
/// code, a number of 32 bits that goes into the key in its place, and back to its text when the groups go out.
#[derive(Debug)]
struct Codes {
    /// The texts of each key column of texts, in the order they came; `None` for a column of numbers.
    texts: Vec<Option<RefCell<TextGroups>>>,
    /// The converter of the keys with the codes in place of the texts.
    converter: RowConverter,
    /// The length of every key so written, when the table keeps keys of that length beside their group.
    inline: Option<usize>,
}

impl Codes {
    fn try_new(types: &[DataType], keyed: Keyed) -> Result<Self> {
        let coded: Vec<DataType> = types
            .iter()
            .map(|data_type| if is_texts(data_type) { DataType::UInt32 } else { data_type.clone() })
            .collect();
        let converter =
            RowConverter::new(coded.iter().map(|t| SortField::new(t.clone())).collect())?;
        let inline = inline_length(&converter, &coded)?;
        let texts = types
            .iter()
            .map(|data_type| is_texts(data_type).then(|| RefCell::new(TextGroups::new(keyed))))
            .collect();
        Ok(Self { texts, converter, inline })
    }

    /// The key columns of `rows`, written with codes, with the texts of `types` back in their place.
    fn columns<'a>(
        &self,
        rows: impl IntoIterator<Item = Row<'a>>,
        types: &[DataType],
    ) -> Result<Vec<ArrayRef>> {
        self.converter
            .convert_rows(rows)?
            .into_iter()
            .zip(&self.texts)
            .zip(types)
            .map(|((column, texts), data_type)| match texts {
                Some(texts) => {
                    let codes = column.as_primitive::<UInt32Type>();
                    texts.borrow().texts_of_codes(codes.values(), data_type)
                }
                None if column.data_type() == data_type => Ok(column),
                None => Ok(cast(column.as_ref(), data_type)?),
            })
            .collect()
    }

    fn size(&self) -> usize {
        self.converter.size()
            + self.texts.iter().flatten().map(|texts| texts.borrow().size()).sum::<usize>()
    }
}

/// The most bytes of a text that is told as one word ([`short_word`]).
const WORD_TEXT: usize = 8;

/// The bytes of `text`, of at most [`WORD_TEXT`] bytes, as a word: its bytes and, after them, zeros. Read with
/// loads of one size that overlap, and no copy by its length: a text of a few bytes, a country or a device, was
/// copied by its length into its key and hashed by its length, each a call for every row, and the table of its
/// groups was 29 % of the CPU of an aggregation by a text of two letters (025 campaign, profiled pass `t1-all`).
#[inline]
fn short_word(text: &[u8]) -> u64 {
    let bytes = text.len();
    if let (Some(first), Some(last)) = (text.first_chunk::<4>(), text.last_chunk::<4>()) {
        return u64::from(u32::from_le_bytes(*first))
            | (u64::from(u32::from_le_bytes(*last)) << ((bytes - 4) * 8));
    }
    if let (Some(first), Some(last)) = (text.first_chunk::<2>(), text.last_chunk::<2>()) {
        return u64::from(u16::from_le_bytes(*first))
            | (u64::from(u16::from_le_bytes(*last)) << ((bytes - 2) * 8));
    }
    text.first().map_or(0, |&byte| u64::from(byte))
}

/// [`short_word`] of the text of `len` bytes, at most [`WORD_TEXT`], that starts at `start` of `values`. Where
/// `values` has eight bytes from there they are read at once, and those after the text cleared: no step depends
/// on the length of the text, which a column of texts of several lengths changes from a row to the next. The
/// last texts of a column, with fewer bytes after them, are put together by their length.
#[inline]
fn word_at(values: &[u8], start: usize, len: usize) -> u64 {
    match values.get(start..).and_then(|rest| rest.first_chunk::<WORD_TEXT>()) {
        Some(eight) => {
            let after = (WORD_TEXT.saturating_sub(len) * 8) as u32;
            u64::from_le_bytes(*eight) & u64::MAX.checked_shr(after).unwrap_or(0)
        }
        None => short_word(&values[start..start + len]),
    }
}

/// The hash of a text of one word, `word` with `len` bytes, as the key of its groups: what a number's costs.
#[inline]
fn word_hash(keyed: &Keyed, word: u64, len: usize) -> u64 {
    hashed();
    keyed.pair(word, len as u64)
}

/// The hash of a text as the key of its groups: that of its word and its length when it is short
/// ([`word_hash`]), and that of its bytes when it is not.
#[inline]
fn text_hash(keyed: &Keyed, text: &[u8]) -> u64 {
    match text.len() <= WORD_TEXT {
        true => word_hash(keyed, short_word(text), text.len()),
        false => {
            hashed();
            keyed.bytes(text)
        }
    }
}

/// The hash of the text of each row of `data`, a column of texts, after those `hashes` has.
fn hash_texts(keyed: &Keyed, data: &ArrayData, hashes: &mut Vec<u64>) {
    let (text, rows) = texts_of(data);
    hashes.extend((0..rows).map(|row| match text(row) {
        Some(text) => text_hash(keyed, text),
        None => keyed.word(NULL_TEXT),
    }));
}

#[cfg(test)]
thread_local! {
    /// The texts this thread's aggregations hashed ([`texts_hashed`]).
    static HASHED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts, in the tests, a text hashed.
#[inline]
fn hashed() {
    #[cfg(test)]
    HASHED.with(|texts| texts.set(texts.get() + 1));
}

/// The texts this thread's aggregations hashed since the last call.
#[cfg(test)]
pub(crate) fn texts_hashed() -> u64 {
    HASHED.with(|texts| texts.replace(0))
}

/// What a null key hashes as, when the key is one column of texts.
const NULL_TEXT: u64 = 0x6e75_6c6c_206b_6579;

/// The key rows of the batches of an aggregation, their hashes, and the converter every partition shares.
#[derive(Debug)]
pub(crate) struct KeyRows {
    converter: RowConverter,
    keyed: Keyed,
    types: Vec<DataType>,
    /// The length of every key, when they all have one of at most [`INLINE_BYTES`]: the table keeps such keys.
    inline: Option<usize>,
    /// Whether the key is one column of texts or binary values, told apart as it comes ([`TextGroups`]).
    texts: bool,
    /// The bytes of each value when the key is one column of numbers, told apart by its value ([`NumberGroups`]).
    numbers: Option<usize>,
    /// Whether the key has several columns, each of numbers or of texts and one of texts at least: its hash is
    /// then that of its columns, one after another, the same whether its texts are told by codes or not.
    by_columns: bool,
    /// The codes of the texts of such a key, while its aggregation tells them by codes.
    codes: Option<Codes>,
    /// When the key is a number and a text: the column of the number, that of the text and the bytes of each
    /// number. While its text is told by codes such a key is a word and a tag ([`PairGroups`]).
    pair: Option<(usize, usize, usize)>,
}

impl KeyRows {
    /// Keys of `types`, hashed with `seed`.
    pub(crate) fn try_new(types: &[DataType], seed: u64) -> Result<Self> {
        let converter =
            RowConverter::new(types.iter().map(|t| SortField::new(t.clone())).collect())?;
        let inline = inline_length(&converter, types)?;
        let texts = matches!(types, [DataType::Utf8 | DataType::Binary]);
        let numbers = match types {
            [data_type] => number_bytes(data_type),
            _ => None,
        };
        let by_columns = types.len() > 1
            && types.iter().any(is_texts)
            && types.iter().all(|t| is_texts(t) || number_bytes(t).is_some());
        let keyed = Keyed::new(seed);
        let codes = if by_columns { Some(Codes::try_new(types, keyed)?) } else { None };
        let pair = match types {
            [number, text] if is_texts(text) => number_bytes(number).map(|bytes| (0, 1, bytes)),
            [text, number] if is_texts(text) => number_bytes(number).map(|bytes| (1, 0, bytes)),
            _ => None,
        };
        Ok(Self {
            converter,
            keyed,
            types: types.to_vec(),
            inline,
            texts,
            numbers,
            by_columns,
            codes,
            pair,
        })
    }

    /// The same keys, their texts never told by codes: for the states read back from a spill, whose keys did not
    /// fit already.
    pub(crate) fn without_codes(mut self) -> Self {
        self.codes = None;
        self
    }

    /// Whether a key column has more texts than its codes are for: the aggregation then empties its groups and
    /// stops telling the texts by codes ([`KeyRows::stop_coding`]).
    pub(crate) fn outgrew(&self) -> bool {
        self.codes.as_ref().is_some_and(|codes| {
            codes.texts.iter().flatten().any(|texts| texts.borrow().len() > MOST_CODES)
        })
    }

    /// From now on the keys are written with their texts. The tables made before hold keys written with codes:
    /// whoever calls this has emptied them and makes them again ([`KeyRows::table`]). The hash of a key stays.
    pub(crate) fn stop_coding(&mut self) {
        self.codes = None;
    }

    /// The rows and the hashes of a key of several columns of numbers and texts. The hash of a key is that of its
    /// columns, one after another, and not that of its bytes, which change when its texts stop being told by
    /// codes: a group stays in its partition all the same.
    fn rows_by_columns(&self, columns: &[ArrayRef], hashes: &mut Vec<u64>) -> Result<KeyBatch> {
        let written = self.coded(columns, hashes, true)?;
        if let Some((number, text, bytes)) = self.pair() {
            return pairs_of(&written[number], &written[text], bytes);
        }
        let converter = match &self.codes {
            Some(codes) => &codes.converter,
            None => &self.converter,
        };
        converted(columns.first().map_or(0, |column| column.len()));
        Ok(KeyBatch::Rows(converter.convert_columns(&written)?))
    }

    /// The number, the text and the bytes of each number of a key of a number and a text, while the text is told
    /// by its code.
    fn pair(&self) -> Option<(usize, usize, usize)> {
        self.codes.as_ref().and(self.pair)
    }

    /// The key columns `columns` as they are written: the numbers with one zero, the texts by their codes while
    /// they are told by them. With `hashed`, the hash of each key goes to `hashes`.
    fn coded(
        &self,
        columns: &[ArrayRef],
        hashes: &mut Vec<u64>,
        hashed: bool,
    ) -> Result<Vec<ArrayRef>> {
        let rows = columns.first().map_or(0, |column| column.len());
        hashes.clear();
        hashes.resize(rows, 0);
        let mut written: Vec<ArrayRef> = Vec::with_capacity(columns.len());
        let mut of_column: Vec<u64> = Vec::with_capacity(rows);
        for (at, column) in columns.iter().enumerate() {
            of_column.clear();
            if is_texts(&self.types[at]) {
                let data = column.to_data();
                match self.codes.as_ref().and_then(|codes| codes.texts[at].as_ref()) {
                    // Its table gives the hash of each text with its code: that of a text seen last is kept.
                    Some(texts) => written.push(texts.borrow_mut().codes(&data, &mut of_column)),
                    None => {
                        hash_texts(&self.keyed, &data, &mut of_column);
                        written.push(Rc::clone(column));
                    }
                }
            } else {
                let column = normalize_floats(column);
                if hashed {
                    let data = column.to_data();
                    let bytes =
                        number_bytes(&self.types[at]).invariant("a key column of numbers")?;
                    let words = words_of(&data, bytes)?;
                    match data.nulls() {
                        Some(nulls) => of_column.extend(words.iter().zip(nulls.iter()).map(
                            |(&word, valid)| match valid {
                                true => self.keyed.word(word),
                                false => self.keyed.word(NULL_TEXT),
                            },
                        )),
                        None => of_column.extend(words.iter().map(|&word| self.keyed.word(word))),
                    }
                }
                written.push(column);
            }
            if hashed {
                for (hash, &next) in hashes.iter_mut().zip(&of_column) {
                    *hash = self.keyed.pair(*hash, next);
                }
            }
        }
        if !hashed {
            hashes.clear();
        }
        Ok(written)
    }

    /// The key columns of `rows` with the keys' types. The row format keeps a dictionary's (or a run-end encoded
    /// array's) values, so a key of such a type, also inside a list or a struct, comes back as its values and is
    /// encoded again.
    fn columns<'a>(&self, rows: impl IntoIterator<Item = Row<'a>>) -> Result<Vec<ArrayRef>> {
        self.converter
            .convert_rows(rows)?
            .into_iter()
            .zip(&self.types)
            .map(|(column, data_type)| {
                if column.data_type() == data_type {
                    Ok(column)
                } else {
                    Ok(cast(column.as_ref(), data_type)?)
                }
            })
            .collect()
    }

    /// The rows of `columns` and the hash of each. A float key is normalized first (`-0.0` is `0.0`), so that the two
    /// zeros SQL holds equal fall into one group, as the original's grouping by rows does; the group keeps `0.0`.
    pub(crate) fn rows(&self, columns: &[ArrayRef], hashes: &mut Vec<u64>) -> Result<KeyBatch> {
        hashes.clear();
        if let (true, [column]) = (self.texts, columns) {
            // One column of texts: each is hashed where it is, and no key is written.
            let data = column.to_data();
            hash_texts(&self.keyed, &data, hashes);
            return Ok(KeyBatch::Texts(data));
        }
        if let (Some(bytes), [column]) = (self.numbers, columns) {
            // One column of numbers: each value is its own key, hashed as a word, and no key is written.
            let data = normalize_floats(column).to_data();
            let words = words_of(&data, bytes)?;
            hashes.extend(words.iter().map(|&word| self.keyed.word(word)));
            return Ok(KeyBatch::Numbers { words, nulls: data.nulls().cloned() });
        }
        if self.by_columns {
            return self.rows_by_columns(columns, hashes);
        }
        let columns: Vec<ArrayRef> = columns.iter().map(normalize_floats).collect();
        let rows = self.converter.convert_columns(&columns)?;
        hashes.extend(rows.iter().map(|row| self.keyed.bytes(row.data())));
        Ok(KeyBatch::Rows(rows))
    }

    /// [`KeyRows::rows`] for a batch whose rows all go to `table`, the one table of its aggregation: the texts of
    /// a key of one column of texts are not hashed here while the table is of few groups, which hashes those it
    /// has not seen last ([`TextGroups::intern`]). `hashes` is then left empty.
    pub(crate) fn rows_of_one_table(
        &self,
        columns: &[ArrayRef],
        table: &GroupTable,
        hashes: &mut Vec<u64>,
    ) -> Result<KeyBatch> {
        if let (true, [column]) = (self.texts && table.len() < STAGED_FROM, columns) {
            hashes.clear();
            return Ok(KeyBatch::Texts(column.to_data()));
        }
        // A table of numbers by place searches no hash: the numbers are their own keys, as they are.
        let placed = table.numbers.as_ref().is_some_and(|numbers| numbers.places.is_some());
        if let (Some(bytes), [column], true) = (self.numbers, columns, placed) {
            hashes.clear();
            let data = normalize_floats(column).to_data();
            let words = words_of(&data, bytes)?;
            return Ok(KeyBatch::Numbers { words, nulls: data.nulls().cloned() });
        }
        // Nor does a table of pairs by place: the texts take their codes, and no key is hashed.
        let placed = table.pairs.as_ref().is_some_and(|pairs| pairs.places.is_some());
        if let (Some((number, text, bytes)), true) = (self.pair(), placed) {
            let written = self.coded(columns, hashes, false)?;
            return pairs_of(&written[number], &written[text], bytes);
        }
        self.rows(columns, hashes)
    }

    /// The empty groups of a partition.
    pub(crate) fn table(&self) -> GroupTable {
        // The keys as they are written now: with codes in place of their texts, or as they are.
        let (converter, inline) = match &self.codes {
            Some(codes) => (&codes.converter, codes.inline),
            None => (&self.converter, self.inline),
        };
        let table = match inline {
            Some(bytes) => Table::Inline { table: HashTable::new(), bytes },
            None => Table::Kept(HashTable::new()),
        };
        GroupTable {
            values: converter.empty_rows(0, 0),
            table,
            texts: self.texts.then(|| TextGroups::new(self.keyed)),
            numbers: self.numbers.map(|bytes| NumberGroups::new(bytes, self.keyed)),
            pairs: self.pair().map(|(_, _, bytes)| PairGroups::new(bytes, self.keyed)),
            reads: 0,
            found: Vec::new(),
        }
    }

    /// The key columns of the groups numbered `from..from + count` of `groups`.
    fn decoded(&self, groups: &GroupTable, from: usize, count: usize) -> Result<Vec<ArrayRef>> {
        if let (Some(pairs), Some((number, text, _)), Some(codes)) =
            (&groups.pairs, self.pair(), &self.codes)
        {
            // The number of each group as it is, and the text its code stands for.
            let numbers = pairs.numbers(&self.types[number], from, count)?;
            let texts = codes.texts[text].as_ref().invariant("a text told by no code")?;
            let texts =
                texts.borrow().texts_of_codes(&pairs.codes(from, count), &self.types[text])?;
            return Ok(match number < text {
                true => vec![numbers, texts],
                false => vec![texts, numbers],
            });
        }
        match (&groups.texts, &groups.numbers, self.types.as_slice()) {
            (Some(texts), _, [data_type]) => Ok(vec![texts.column(data_type, from, count)?]),
            (_, Some(numbers), [data_type]) => Ok(vec![numbers.column(data_type, from, count)?]),
            _ => {
                let rows = groups.values.iter().skip(from).take(count);
                match &self.codes {
                    Some(codes) => codes.columns(rows, &self.types),
                    None => self.columns(rows),
                }
            }
        }
    }

    /// The key columns of every group of `groups`, in the order of their numbers, leaving it empty.
    pub(crate) fn take_columns(&self, groups: &mut GroupTable) -> Result<Vec<ArrayRef>> {
        let columns = self.decoded(groups, 0, groups.len())?;
        *groups = self.table();
        Ok(columns)
    }

    /// The key columns of the groups numbered `from..from + count` of `groups`, which keeps them.
    pub(crate) fn columns_of(
        &self,
        groups: &GroupTable,
        from: usize,
        count: usize,
    ) -> Result<Vec<ArrayRef>> {
        self.decoded(groups, from, count.min(groups.len().saturating_sub(from)))
    }

    /// The bytes the converter holds, and the texts told by codes.
    pub(crate) fn size(&self) -> usize {
        self.converter.size() + self.codes.as_ref().map_or(0, Codes::size)
    }
}

/// The most bytes of a text the table of [`TextGroups`] keeps beside its group: with its length and the number
/// of the group, a slot of 24 bytes.
const SHORT_TEXT: usize = 19;

/// The length a slot says of a text it does not keep, which is read from the texts of the groups.
const LONG_TEXT: u8 = u8::MAX;

/// A text of at most [`SHORT_TEXT`] bytes, filled with zeros, with its length, or the mark of a longer one, beside
/// the number of its group.
#[derive(Debug, Clone, Copy)]
struct TextSlot {
    key: [u8; SHORT_TEXT],
    len: u8,
    group: u32,
}

/// The groups of an aggregation by one column of texts or binary values. Its keys do not go through the row
/// format: a text is hashed and compared where its column has it, and a short one stays in the table beside its
/// group. An aggregation by a text of a few values, a country or a segment, wrote every row's key in the row
/// format and read its group's back to compare them: the two were 29 % and 34 % of the CPU of such an aggregation
/// of ten million rows (025 campaign, profiled pass `p2-all`).
#[derive(Debug)]
struct TextGroups {
    /// Where the text of each group ends in `bytes`, in the order of the groups; the null key's is empty.
    ends: Vec<usize>,
    bytes: Vec<u8>,
    /// The group of the null key, once a row had it.
    null: Option<u32>,
    table: HashTable<TextSlot>,
    /// What hashes its texts: a text is hashed when its table is searched for it, and not before.
    keyed: Keyed,
    /// The texts of one word seen last, each at the place a few bits of its word say ([`seen_place`]): asked
    /// before the table, for the group of their text and for its hash. Empty until a row comes, and once the
    /// groups are as many as those of a table asked ahead ([`STAGED_FROM`]).
    seen: Vec<Seen>,
    /// The groups of the texts of at most [`TINY_TEXT`] bytes by the text itself ([`tiny_place`]): at the place
    /// of each, the word of the text that holds it in its high half and the group of that text plus one in its
    /// low half, or zero. Empty until a batch of texts of one such length comes ([`TextGroups::intern_tiny`]).
    tiny: Vec<u32>,
}

/// The most bytes of the texts of a batch, all of one length, whose groups are kept at the place of the text.
const TINY_TEXT: usize = 2;

/// The places of the texts of at most [`TINY_TEXT`] bytes: one of the text of no byte, 256 of those of one and
/// 4,096 of those of two, 17 KiB in all. Every fragment of a statement has its own table of groups: with a place
/// for each text of two bytes, 263 KiB a table, an aggregation by a code of two letters over 53 fragments was
/// 5 % slower in the node than with no places at all (025 campaign, series `t3m`, configuration `y10`).
const TINY_PLACES: usize = 1 + 256 + 4_096;

/// The most groups a place of the tiny texts tells: the group plus one is the low half of the place.
const TINY_GROUPS: u32 = 0xFFFF;

/// The place of a text of `len` bytes, at most [`TINY_TEXT`], whose word is `word`: the text itself, or six bits
/// of each byte of a text of two. The codes of capital letters have then a place each, and so have those of
/// small letters and those of digits; two texts of one place are told by the word the place keeps.
#[inline]
fn tiny_place(word: u64, len: usize) -> usize {
    match len {
        0 => 0,
        1 => 1 + (word & 0xFF) as usize,
        _ => 257 + (((word & 0x3F) << 6) | ((word >> 8) & 0x3F)) as usize,
    }
}

/// The length of the texts of the `rows` rows whose offsets `offsets` start with, when they are all of one
/// length of at most [`TINY_TEXT`] bytes: the codes of countries or currencies, a letter that stands for a kind.
fn one_tiny_length(offsets: &[i32], rows: usize) -> Option<usize> {
    let offsets = offsets.get(..=rows)?;
    let len = offsets.get(1)? - offsets.first()?;
    let tiny = (0..=TINY_TEXT as i32).contains(&len);
    (tiny && offsets.windows(2).all(|pair| pair[1] - pair[0] == len)).then_some(len as usize)
}

#[cfg(test)]
thread_local! {
    /// The texts of one word this thread's tables asked the texts seen last for ([`seen_asked`]).
    static SEEN_ASKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts, in the tests, a text of one word asked of the texts seen last.
#[inline]
fn seen_asked() {
    #[cfg(test)]
    SEEN_ASKED.with(|texts| texts.set(texts.get() + 1));
}

/// A text of one word seen last: its word and its length, with its hash and its group.
#[derive(Debug, Clone, Copy)]
struct Seen {
    word: u64,
    hash: u64,
    group: u32,
    len: u8,
}

/// The place of no text: the length of none of one word.
const NOT_SEEN: Seen = Seen { word: 0, hash: 0, group: 0, len: u8::MAX };

/// The fewest places of the texts seen last a table of texts keeps.
const SEEN_LEAST: usize = 256;

/// The most: a table of more groups than an eighth of them finds more and more of its texts in the place of
/// another, and searches for those as it did all.
const SEEN_MOST: usize = 4096;

/// The places a table of texts keeps for each of its groups, so that few of its texts share one: with 200 texts
/// in 256 places, more than half of them did.
const SEEN_A_GROUP: usize = 8;

/// Where a text of one word, `word` with `len` bytes, is among the `places` texts seen last, a power of two or
/// none.
#[inline]
fn seen_place(word: u64, len: u8, places: usize) -> usize {
    let mixed = (word ^ u64::from(len)).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32;
    mixed as usize & places.saturating_sub(1)
}

#[cfg(test)]
thread_local! {
    /// The texts of one word this thread's tables of texts searched in their table ([`searched`]).
    static SEARCHED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts, in the tests, a text of one word searched in its table.
#[inline]
fn searched() {
    #[cfg(test)]
    SEARCHED.with(|texts| texts.set(texts.get() + 1));
}

/// The offsets, the bytes and the nulls of `data`, a column of texts or binary values with 32-bit offsets.
fn text_parts(data: &ArrayData) -> (&[i32], &[u8], Option<&NullBuffer>) {
    let offsets = &data.buffers()[0].typed_data::<i32>()[data.offset()..];
    (offsets, data.buffers()[1].as_slice(), data.nulls())
}

impl TextGroups {
    fn new(keyed: Keyed) -> Self {
        Self {
            ends: Vec::new(),
            bytes: Vec::new(),
            null: None,
            table: HashTable::new(),
            keyed,
            seen: Vec::new(),
            tiny: Vec::new(),
        }
    }

    fn len(&self) -> usize {
        self.ends.len()
    }

    fn size(&self) -> usize {
        self.ends.capacity() * size_of::<usize>()
            + self.bytes.capacity()
            + self.table.allocated_bytes()
            + self.seen.capacity() * size_of::<Seen>()
            + self.tiny.capacity() * size_of::<u32>()
    }

    /// A new group of `text`, after the others: its number.
    fn push(&mut self, text: &[u8]) -> u32 {
        self.bytes.extend_from_slice(text);
        self.ends.push(self.bytes.len());
        (self.ends.len() - 1) as u32
    }

    /// The group of the null key.
    fn null_group(&mut self) -> u32 {
        match self.null {
            Some(group) => group,
            None => {
                let group = self.push(&[]);
                self.null = Some(group);
                group
            }
        }
    }

    /// The texts seen last as a batch wants them: [`SEEN_A_GROUP`] places for each group there is, from
    /// [`SEEN_LEAST`] to [`SEEN_MOST`], and none for a table of many groups, whose rows would find theirs taken.
    /// A table that grows starts them empty again.
    fn ready_seen(&mut self) {
        if self.len() >= STAGED_FROM {
            self.seen = Vec::new();
            return;
        }
        let wanted = (self.len() * SEEN_A_GROUP).next_power_of_two().clamp(SEEN_LEAST, SEEN_MOST);
        if self.seen.len() < wanted {
            self.seen = vec![NOT_SEEN; wanted];
        }
    }

    /// The group of `text`, of one word `number`, from its table, searched with `hash`; a text that was not there
    /// is a new group. It is kept at `place` of the texts seen last, when there are any.
    fn search_word(&mut self, text: &[u8], number: u64, hash: u64, place: usize) -> u32 {
        searched();
        let len = text.len() as u8;
        let word = number.to_le_bytes();
        let same =
            |slot: &TextSlot| slot.len == len && slot.key.first_chunk::<WORD_TEXT>() == Some(&word);
        let group = match self.table.find(hash, same) {
            Some(slot) => slot.group,
            None => {
                let group = self.push(text);
                let mut key = [0_u8; SHORT_TEXT];
                key[..WORD_TEXT].copy_from_slice(&word);
                self.table.insert(hash, TextSlot { key, len, group });
                group
            }
        };
        if let Some(seen) = self.seen.get_mut(place) {
            *seen = Seen { word: number, hash, group, len };
        }
        group
    }

    /// The group of `text`, of more than one word, from its table, searched with `hash`; a text that was not there
    /// is a new group.
    fn search_long(&mut self, text: &[u8], hash: u64) -> u32 {
        if text.len() <= SHORT_TEXT {
            let mut key = [0_u8; SHORT_TEXT];
            key[..text.len()].copy_from_slice(text);
            let len = text.len() as u8;
            return match self.table.find(hash, |slot| slot.len == len && slot.key == key) {
                Some(slot) => slot.group,
                None => {
                    let group = self.push(text);
                    self.table.insert(hash, TextSlot { key, len, group });
                    group
                }
            };
        }
        let (ends, bytes) = (&self.ends, &self.bytes);
        let kept = |slot: &TextSlot| {
            let group = slot.group as usize;
            let start = if group == 0 { 0 } else { ends[group - 1] };
            slot.len == LONG_TEXT && bytes[start..ends[group]] == *text
        };
        match self.table.find(hash, kept) {
            Some(slot) => slot.group,
            None => {
                let group = self.push(text);
                let slot = TextSlot { key: [0; SHORT_TEXT], len: LONG_TEXT, group };
                self.table.insert(hash, slot);
                group
            }
        }
    }

    /// The number of the group of each of the rows `which` of `data`, adding the groups not seen yet. `hashes`
    /// has the hash of the text of each row of `data`, or nothing: a text is then hashed when its table is
    /// searched for it.
    ///
    /// A text of one word is its word, read at once where its column has it ([`word_at`]), and the texts seen
    /// last are asked for it first: the rows of a column of a few values, a country or a segment, find their
    /// group there, and neither hash their text nor go to the table. Hashed every one and searched with its hash,
    /// with its word put together by its length twice, the rows of an aggregation by a text of five values spent
    /// 83 % of its time in their keys (025 campaign, sampled run of `aggregate_floor`, line `device`).
    fn intern(&mut self, data: &ArrayData, which: &[usize], hashes: &[u64], out: &mut Vec<usize>) {
        let (offsets, values, nulls) = text_parts(data);
        if data.null_count() == 0
            && let Some(len) = one_tiny_length(offsets, data.len())
        {
            return self.intern_tiny((offsets[0] as usize, len), values, which, hashes, out);
        }
        self.ready_seen();
        let far = self.len() >= STAGED_FROM && !hashes.is_empty();
        let keyed = self.keyed;
        out.reserve(which.len());
        for (at, &row) in which.iter().enumerate() {
            if far && let Some(&ahead) = which.get(at + ASKED_AHEAD) {
                self.table.prefetch(hashes[ahead]);
            }
            if nulls.is_some_and(|nulls| nulls.is_null(row)) {
                out.push(self.null_group() as usize);
                continue;
            }
            let (start, end) = (offsets[row] as usize, offsets[row + 1] as usize);
            let len = end.saturating_sub(start);
            if len <= WORD_TEXT {
                let number = word_at(values, start, len);
                seen_asked();
                let place = seen_place(number, len as u8, self.seen.len());
                if let Some(last) = self.seen.get(place)
                    && last.word == number
                    && usize::from(last.len) == len
                {
                    out.push(last.group as usize);
                    continue;
                }
                let hash = match hashes.get(row) {
                    Some(&hash) => hash,
                    None => word_hash(&keyed, number, len),
                };
                out.push(self.search_word(&values[start..end], number, hash, place) as usize);
            } else {
                let text = &values[start..end];
                let hash = match hashes.get(row) {
                    Some(&hash) => hash,
                    None => text_hash(&keyed, text),
                };
                out.push(self.search_long(text, hash) as usize);
            }
        }
    }

    /// The groups of the rows `which` of a batch whose texts are all of `len` bytes, [`TINY_TEXT`] at most, and
    /// none null: the text of row `r` is the `len` bytes of `values` from `first` plus `r` times `len`. The text
    /// is the place of its group: no row reads where its text starts and ends, puts a word together by its
    /// length, or asks the texts seen last. That took 2.0 ns a row for a code of two letters of two hundred
    /// values, 26.7 % of the CPU of an aggregation of ten million rows by it (025 campaign, profiled pass
    /// `g9-all`; example `aggregate_floor`, line `country`). A text not seen before is searched in the table, as
    /// any other, and so is a new group in the order it came; and so is, each time, a text whose place another
    /// text holds, or whose group is past [`TINY_GROUPS`].
    fn intern_tiny(
        &mut self,
        (first, len): (usize, usize),
        values: &[u8],
        which: &[usize],
        hashes: &[u64],
        out: &mut Vec<usize>,
    ) {
        if self.tiny.is_empty() {
            self.tiny = vec![0; TINY_PLACES];
        }
        let keyed = self.keyed;
        out.reserve(which.len());
        for &row in which {
            let at = first + row * len;
            let number = match len {
                0 => 0,
                1 => u64::from(values[at]),
                _ => u64::from(u16::from_le_bytes([values[at], values[at + 1]])),
            };
            let place = tiny_place(number, len);
            let kept = self.tiny[place];
            let group = if kept != 0 && u64::from(kept >> 16) == number {
                (kept & TINY_GROUPS) - 1
            } else {
                let hash = match hashes.get(row) {
                    Some(&hash) => hash,
                    None => word_hash(&keyed, number, len),
                };
                let group = self.search_word(&values[at..at + len], number, hash, usize::MAX);
                if kept == 0 && group < TINY_GROUPS {
                    self.tiny[place] = ((number as u32) << 16) | (group + 1);
                }
                group
            };
            out.push(group as usize);
        }
    }

    /// The code of the text of each row of `data`: the number of texts there were when its text came first, as a
    /// column of numbers of 32 bits; and, in `hashes`, the hash of the text of each row. A null is a text as any
    /// other. A text seen last gives its code and its hash, and is not hashed again.
    fn codes(&mut self, data: &ArrayData, hashes: &mut Vec<u64>) -> ArrayRef {
        let rows = data.len();
        if self.len() >= STAGED_FROM {
            // Many texts: each is hashed first, so that the table is asked for the places of the rows ahead.
            hash_texts(&self.keyed, data, hashes);
            let all: Vec<usize> = (0..rows).collect();
            let mut codes = Vec::with_capacity(rows);
            self.intern(data, &all, hashes, &mut codes);
            return Rc::new(UInt32Array::from_iter_values(
                codes.into_iter().map(|code| code as u32),
            ));
        }
        let (offsets, values, nulls) = text_parts(data);
        self.ready_seen();
        let keyed = self.keyed;
        let mut codes: Vec<u32> = Vec::with_capacity(rows);
        hashes.reserve(rows);
        for row in 0..rows {
            if nulls.is_some_and(|nulls| nulls.is_null(row)) {
                hashes.push(keyed.word(NULL_TEXT));
                codes.push(self.null_group());
                continue;
            }
            let (start, end) = (offsets[row] as usize, offsets[row + 1] as usize);
            let len = end.saturating_sub(start);
            if len <= WORD_TEXT {
                let number = word_at(values, start, len);
                let place = seen_place(number, len as u8, self.seen.len());
                if let Some(last) = self.seen.get(place)
                    && last.word == number
                    && usize::from(last.len) == len
                {
                    hashes.push(last.hash);
                    codes.push(last.group);
                    continue;
                }
                let hash = word_hash(&keyed, number, len);
                hashes.push(hash);
                codes.push(self.search_word(&values[start..end], number, hash, place));
            } else {
                let text = &values[start..end];
                let hash = text_hash(&keyed, text);
                hashes.push(hash);
                codes.push(self.search_long(text, hash));
            }
        }
        Rc::new(UInt32Array::from_iter_values(codes))
    }

    /// The text of each of the codes `codes`, as a column of `data_type`.
    fn texts_of_codes(&self, codes: &[u32], data_type: &DataType) -> Result<ArrayRef> {
        let mut offsets: Vec<i32> = Vec::with_capacity(codes.len() + 1);
        let mut bytes: Vec<u8> = Vec::new();
        let mut nulls = NullBufferBuilder::new(codes.len());
        offsets.push(0);
        for &code in codes {
            let code = code as usize;
            let start = if code == 0 { 0 } else { self.ends[code - 1] };
            bytes.extend_from_slice(&self.bytes[start..self.ends[code]]);
            let end = i32::try_from(bytes.len())
                .map_err(|_| error::internal("the texts of the keys of a batch pass 2 GiB"))?;
            offsets.push(end);
            nulls.append(self.null != Some(code as u32));
        }
        let data = ArrayDataBuilder::new(data_type.clone())
            .len(codes.len())
            .nulls(nulls.finish())
            .buffers(vec![Buffer::from_vec(offsets), Buffer::from_vec(bytes)])
            .build()?;
        Ok(make_array(data))
    }

    /// The texts of the groups numbered `from..from + count`, as a column of `data_type`.
    fn column(&self, data_type: &DataType, from: usize, count: usize) -> Result<ArrayRef> {
        let first = if from == 0 { 0 } else { self.ends[from - 1] };
        let ends = &self.ends[from..from + count];
        let offsets = std::iter::once(Ok(0))
            .chain(ends.iter().map(|end| i32::try_from(end - first)))
            .collect::<std::result::Result<Vec<i32>, _>>()
            .map_err(|_| error::internal("the texts of the keys of a batch pass 2 GiB"))?;
        let last = ends.last().copied().unwrap_or(first);
        let data = ArrayDataBuilder::new(data_type.clone())
            .len(count)
            .nulls(one_null(self.null, from, count))
            .buffers(vec![
                Buffer::from_vec(offsets),
                Buffer::from_vec(self.bytes[first..last].to_vec()),
            ])
            .build()?;
        Ok(make_array(data))
    }
}

/// The validity of the groups numbered `from..from + count` when `null`, the group of the null key, is among
/// them: every one valid but that one.
fn one_null(null: Option<u32>, from: usize, count: usize) -> Option<NullBuffer> {
    let group =
        null.map(|group| group as usize).filter(|group| (from..from + count).contains(group))?;
    let mut nulls = NullBufferBuilder::new(count);
    nulls.append_n_non_nulls(group - from);
    nulls.append_null();
    nulls.append_n_non_nulls(from + count - group - 1);
    nulls.finish()
}

/// The groups of an aggregation by one column of numbers, dates or times. Its keys do not go through the row
/// format: the value is hashed as a word and kept in the table as it is, beside its group. In the row format a
/// number of eight bytes was written as nine, hashed as bytes and kept in a slot of 32 with its hash: grouping
/// ten million rows by a number of a million values took 32 to 35 ns a row (025 campaign, profiled pass
/// `p2-all`), and with the number as the key of the table 7 to 10 (example `key_floor`).
#[derive(Debug)]
struct NumberGroups {
    /// The bytes of each value.
    bytes: usize,
    /// The word of each group, in the order of the groups; the null key's is zero.
    words: Vec<u64>,
    /// The group of the null key, once a row had it.
    null: Option<u32>,
    table: HashTable<(u64, u32)>,
    /// What hashes its numbers, when the caller did not.
    keyed: Keyed,
    /// The least and the greatest word of its groups, the null key's apart.
    least: u64,
    most: u64,
    /// The groups by the place of their number, once they are many and their numbers close together
    /// ([`Places`]): the table of hashes is then empty.
    places: Option<Places>,
    /// Whether its numbers were found far apart once: it stays a table of hashes.
    apart: bool,
}

/// The groups of numbers close together by the place of each number: for the word `least + n`, at place `n`, its
/// group plus one, or zero when no group has it. The identifiers of a table are such numbers. A row finds its
/// group with one read, and its number is not hashed: in the table of the hashes of a million groups a row took
/// 8.7 ns, and at the place of its number 2.6 (example `aggregate_floor`, line `user_id`).
#[derive(Debug)]
struct Places {
    least: u64,
    groups: Vec<u32>,
}

/// The groups from which a table of numbers close together is searched by the place of each number: a table of
/// fewer is in the cache whatever it is.
const PLACED_FROM: usize = 4096;

/// The places a table of numbers may have for each of its groups: with more, its numbers are not close together,
/// and the table of their hashes is smaller.
const PLACES_A_GROUP: u64 = 8;

/// The most places of a table of numbers, whatever its groups: 512 MiB of them.
const MOST_PLACES: u64 = 1 << 27;

/// The places from which a table by place asks the processor for the place of a row some rows before it reads
/// it: 8 MiB of them, which fit no cache whole. A table of fewer is read faster without asking.
const ASKED_FROM_PLACES: usize = 1 << 21;

impl NumberGroups {
    fn new(bytes: usize, keyed: Keyed) -> Self {
        Self {
            bytes,
            words: Vec::new(),
            null: None,
            table: HashTable::new(),
            keyed,
            least: u64::MAX,
            most: 0,
            places: None,
            apart: false,
        }
    }

    fn len(&self) -> usize {
        self.words.len()
    }

    fn size(&self) -> usize {
        self.words.capacity() * size_of::<u64>()
            + self.table.allocated_bytes()
            + self.places.as_ref().map_or(0, |places| places.groups.capacity() * size_of::<u32>())
    }

    /// The groups whose key is a number, and the places a table by place has for them, or zero when it has too
    /// many: more than [`PLACES_A_GROUP`] a group or than [`MOST_PLACES`].
    fn span(&self, groups: usize) -> usize {
        let keys = (groups as u64).saturating_sub(u64::from(self.null.is_some()));
        if keys == 0 {
            return 0;
        }
        let span = (self.most - self.least).saturating_add(1);
        match span <= MOST_PLACES && span <= keys.saturating_mul(PLACES_A_GROUP) {
            true => span as usize,
            false => 0,
        }
    }

    /// A new group of `word`, after the others: its number.
    fn push(&mut self, word: u64) -> u32 {
        let group = self.words.len() as u32;
        self.words.push(word);
        self.least = self.least.min(word);
        self.most = self.most.max(word);
        group
    }

    /// Puts the groups at the places of their numbers, when they are many and their numbers close together: the
    /// table of hashes is given back.
    fn place_groups(&mut self) {
        if self.places.is_some() || self.apart || self.len() < PLACED_FROM {
            return;
        }
        let span = self.span(self.len());
        if span == 0 {
            return;
        }
        let mut groups = vec![0_u32; span];
        for (group, &word) in self.words.iter().enumerate() {
            if self.null != Some(group as u32) {
                groups[(word - self.least) as usize] = group as u32 + 1;
            }
        }
        self.places = Some(Places { least: self.least, groups });
        self.table = HashTable::new();
    }

    /// Makes room in the places for `word`, a number before or after them: twice the places there were on the
    /// side the numbers grow to, while the groups allow them. Numbers too far apart for it go back to the table
    /// of their hashes, for good; whether the places are still there.
    fn reach(&mut self, word: u64) -> bool {
        let Some(places) = self.places.take() else { return false };
        let (least, most) = (self.least.min(word), self.most.max(word));
        let span = (most - least).saturating_add(1);
        let keys = (self.len() as u64 + 1).saturating_sub(u64::from(self.null.is_some()));
        let allowed = keys.saturating_mul(PLACES_A_GROUP).min(MOST_PLACES);
        if span > allowed {
            self.apart = true;
            let mut table = HashTable::with_capacity(self.len());
            for (group, &word) in self.words.iter().enumerate() {
                if self.null != Some(group as u32) {
                    table.insert(self.keyed.word(word), (word, group as u32));
                }
            }
            self.table = table;
            return false;
        }
        let room = span.max((places.groups.len() as u64).saturating_mul(2)).min(allowed.max(span));
        // The greatest number may be the greatest word there is, a number of minus one: the first place is told
        // from it without adding to it.
        let first = match word < places.least {
            true => most.saturating_sub(room - 1),
            false => least,
        };
        let mut groups = vec![0_u32; room as usize];
        // The places of the groups there are: those from the least to the greatest of their numbers.
        let (from, to) =
            ((self.least - places.least) as usize, (self.most - places.least) as usize);
        let at = (self.least - first) as usize;
        groups[at..=at + (to - from)].copy_from_slice(&places.groups[from..=to]);
        self.places = Some(Places { least: first, groups });
        true
    }

    /// The group of `word` by its place, a new one if no group has it; `None` when the groups are not kept by
    /// place, or no longer are after this number.
    #[inline]
    fn placed(&mut self, word: u64) -> Option<usize> {
        loop {
            let places = self.places.as_mut()?;
            match places.groups.get_mut(word.wrapping_sub(places.least) as usize) {
                Some(&mut group) if group != 0 => return Some(group as usize - 1),
                Some(place) => {
                    let group = self.words.len() as u32;
                    *place = group + 1;
                    self.words.push(word);
                    self.least = self.least.min(word);
                    self.most = self.most.max(word);
                    return Some(group as usize);
                }
                None => {
                    if !self.reach(word) {
                        return None;
                    }
                }
            }
        }
    }

    /// The number of the group of each of the rows `which`, whose values are `words` and whose nulls `nulls`,
    /// adding the groups not seen yet. `hashes` has the hash of the value of each row, or nothing: a value is
    /// then hashed when the table of hashes is searched for it, which a table by place never is.
    fn intern(
        &mut self,
        words: &[u64],
        nulls: Option<&NullBuffer>,
        which: &[usize],
        hashes: &[u64],
        out: &mut Vec<usize>,
    ) {
        self.place_groups();
        let far = self.len() >= STAGED_FROM && !hashes.is_empty();
        out.reserve(which.len());
        for (at, &row) in which.iter().enumerate() {
            if far
                && self.places.is_none()
                && let Some(&ahead) = which.get(at + ASKED_AHEAD)
            {
                self.table.prefetch(hashes[ahead]);
            }
            if nulls.is_some_and(|nulls| nulls.is_null(row)) {
                let group = match self.null {
                    Some(group) => group,
                    None => {
                        let group = self.words.len() as u32;
                        self.words.push(0);
                        self.null = Some(group);
                        group
                    }
                };
                out.push(group as usize);
                continue;
            }
            let word = words[row];
            if let Some(group) = self.placed(word) {
                out.push(group);
                continue;
            }
            let hash = match hashes.get(row) {
                Some(&hash) => hash,
                None => self.keyed.word(word),
            };
            let next = self.words.len() as u32;
            searched_number();
            let (entry, new) =
                self.table.find_or_insert_with(hash, |entry| entry.0 == word, || (word, next));
            let group = entry.1;
            if new {
                self.push(word);
            }
            out.push(group as usize);
        }
    }

    /// The values of the groups numbered `from..from + count`, as a column of `data_type`.
    fn column(&self, data_type: &DataType, from: usize, count: usize) -> Result<ArrayRef> {
        let nulls = one_null(self.null, from, count);
        words_column(&self.words[from..from + count], self.bytes, nulls, data_type)
    }
}

/// The numbers whose words are `words`, of `bytes` bytes each, as a column of `data_type` with the nulls `nulls`.
fn words_column(
    words: &[u64],
    bytes: usize,
    nulls: Option<NullBuffer>,
    data_type: &DataType,
) -> Result<ArrayRef> {
    let values = match bytes {
        8 => Buffer::from_vec(words.to_vec()),
        4 => Buffer::from_vec(words.iter().map(|&word| word as u32).collect::<Vec<_>>()),
        2 => Buffer::from_vec(words.iter().map(|&word| word as u16).collect::<Vec<_>>()),
        _ => Buffer::from_vec(words.iter().map(|&word| word as u8).collect::<Vec<_>>()),
    };
    let data = ArrayDataBuilder::new(data_type.clone())
        .len(words.len())
        .nulls(nulls)
        .buffers(vec![values])
        .build()?;
    Ok(make_array(data))
}

/// The mark, in the tag of a row or of a group, of a number that is null. A code is under it: a column is told
/// by codes up to [`MOST_CODES`] texts and the rows of a batch more.
const NULL_NUMBER: u32 = 1 << 31;

/// The keys of a batch of a number and the code of a text, as their table tells them apart: the word of each
/// number, zero for a null, and its tag.
fn pairs_of(numbers: &ArrayRef, codes: &ArrayRef, bytes: usize) -> Result<KeyBatch> {
    let data = numbers.to_data();
    let mut words = words_of(&data, bytes)?;
    let codes = codes.as_primitive::<UInt32Type>().values();
    let tags = match data.nulls().filter(|nulls| nulls.null_count() > 0) {
        Some(nulls) => {
            for (word, valid) in words.iter_mut().zip(nulls.iter()) {
                if !valid {
                    *word = 0;
                }
            }
            codes
                .iter()
                .zip(nulls.iter())
                .map(|(&code, valid)| if valid { code } else { code | NULL_NUMBER })
                .collect()
        }
        None => codes.to_vec(),
    };
    Ok(KeyBatch::Pairs { words, tags })
}

#[cfg(test)]
thread_local! {
    /// The keys this thread's aggregations wrote in the row format, of keys of several columns ([`converted`]).
    static CONVERTED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts, in the tests, keys of several columns written in the row format.
#[inline]
fn converted(rows: usize) {
    #[cfg(test)]
    CONVERTED.with(|keys| keys.set(keys.get() + rows as u64));
    #[cfg(not(test))]
    let _ = rows;
}

/// The keys of several columns this thread's aggregations wrote in the row format since the last call.
#[cfg(test)]
pub(crate) fn keys_converted() -> u64 {
    CONVERTED.with(|keys| keys.replace(0))
}

/// The groups of an aggregation by a number and a text told by its code. Its keys do not go through the row
/// format: a key is the word of its number and its tag, the code of its text, hashed and compared as two numbers.
/// With many groups whose numbers are close together, the identifiers of a table each with a few texts, the
/// groups are kept by place: for the number `least + n` and the code `c`, at place `n` times a power of two plus
/// `c` ([`PairPlaces`]), and a row reads its place and hashes nothing. Grouping ten million rows by a user of a
/// million and a device of five, 4.3 million groups, took 29 to 31 ns a row with the keys in the row format, 16.5
/// as one number in a table of hashes and 9.8 by place (example `aggregate_floor`); the table of those groups was
/// 48.8 % of the CPU of the statement that counted them (025 campaign, profiled pass `e5-all`).
#[derive(Debug)]
struct PairGroups {
    /// The bytes of each number.
    bytes: usize,
    /// The word and the tag of each group, in the order of the groups.
    words: Vec<u64>,
    tags: Vec<u32>,
    /// The groups by the hash of their key: all of them, or with the groups at their places those of a null
    /// number alone, which have none.
    table: HashTable<(u64, u32, u32)>,
    keyed: Keyed,
    /// Of the groups whose number is not null: how many they are, the least and the greatest of their words, and
    /// the greatest of their codes.
    numbered: usize,
    least: u64,
    most: u64,
    top: u32,
    places: Option<PairPlaces>,
    /// Whether its keys were found far apart once: it stays a table of hashes.
    apart: bool,
    /// The hashes of the rows of a batch, when their table is of hashes and of many groups.
    hashes: Vec<u64>,
}

/// The groups of pairs by place: `numbers` numbers from `least`, each with the places of `1 << bits` codes; at
/// each place the group plus one, or zero when no group has that number and that code.
#[derive(Debug)]
struct PairPlaces {
    least: u64,
    numbers: u64,
    bits: u32,
    groups: Vec<u32>,
}

impl PairGroups {
    fn new(bytes: usize, keyed: Keyed) -> Self {
        Self {
            bytes,
            words: Vec::new(),
            tags: Vec::new(),
            table: HashTable::new(),
            keyed,
            numbered: 0,
            least: u64::MAX,
            most: 0,
            top: 0,
            places: None,
            apart: false,
            hashes: Vec::new(),
        }
    }

    fn len(&self) -> usize {
        self.words.len()
    }

    fn size(&self) -> usize {
        self.words.capacity() * size_of::<u64>()
            + self.tags.capacity() * size_of::<u32>()
            + self.table.allocated_bytes()
            + self.places.as_ref().map_or(0, |places| places.groups.capacity() * size_of::<u32>())
            + self.hashes.capacity() * size_of::<u64>()
    }

    /// A new group of the key `word` and `tag`, after the others: its number.
    fn push(&mut self, word: u64, tag: u32) -> u32 {
        let group = self.words.len() as u32;
        self.words.push(word);
        self.tags.push(tag);
        if tag & NULL_NUMBER == 0 {
            self.numbered += 1;
            self.least = self.least.min(word);
            self.most = self.most.max(word);
            self.top = self.top.max(tag);
        }
        group
    }

    /// The bits of the codes up to `top`.
    fn bits_of(top: u32) -> u32 {
        u32::BITS - top.leading_zeros()
    }

    /// The most places a table by place of `groups` groups with a number may have.
    fn allowed(groups: usize) -> u64 {
        (groups as u64).saturating_mul(PLACES_A_GROUP).min(MOST_PLACES)
    }

    /// Writes the places of `numbers` numbers from `first`, each with those of `1 << bits` codes, from the groups
    /// there are.
    fn build_places(&mut self, first: u64, numbers: u64, bits: u32) {
        let mut groups = vec![0_u32; (numbers << bits) as usize];
        for (group, (&word, &tag)) in self.words.iter().zip(&self.tags).enumerate() {
            if tag & NULL_NUMBER == 0 {
                groups[(((word - first) << bits) | u64::from(tag)) as usize] = group as u32 + 1;
            }
        }
        self.places = Some(PairPlaces { least: first, numbers, bits, groups });
    }

    /// The table of hashes with every group, or with those of a null number alone.
    fn hash_groups(&mut self, all: bool) {
        let mut table = HashTable::with_capacity(if all { self.len() } else { 0 });
        for (group, (&word, &tag)) in self.words.iter().zip(&self.tags).enumerate() {
            if all || tag & NULL_NUMBER != 0 {
                let hash = self.keyed.pair(word, u64::from(tag));
                table.insert(hash, (word, tag, group as u32));
            }
        }
        self.table = table;
    }

    /// Puts the groups at their places, when they are many and their numbers close together.
    fn place_groups(&mut self) {
        if self.places.is_some() || self.apart || self.numbered < PLACED_FROM {
            return;
        }
        let span = (self.most - self.least).saturating_add(1);
        let bits = Self::bits_of(self.top);
        if span > Self::allowed(self.numbered) >> bits {
            return;
        }
        self.build_places(self.least, span, bits);
        self.hash_groups(false);
    }

    /// Makes room in the places for the key `word` and `tag`, a number before or after them or a code past
    /// theirs: twice the numbers there were on the side they grow to, and the bits of the code, while the groups
    /// allow them. Keys too far apart for it go back to the table of their hashes, for good; whether the places
    /// are still there.
    fn reach(&mut self, word: u64, tag: u32) -> bool {
        let Some(places) = self.places.take() else { return false };
        let before = word < places.least;
        // What the places are to hold: on the side of the lesser numbers only what the groups have.
        let low = if before { self.least.min(word) } else { places.least };
        let most = self.most.max(word);
        let span = (most - low).saturating_add(1);
        let bits = Self::bits_of(self.top.max(tag)).max(places.bits);
        let allowed = Self::allowed(self.numbered + 1) >> bits;
        if span > allowed {
            self.apart = true;
            self.hash_groups(true);
            return false;
        }
        let numbers = span.max(places.numbers.saturating_mul(2)).min(allowed.max(span));
        if !before && bits == places.bits {
            // More numbers after the last: more places after the last, of no group yet.
            let mut groups = places.groups;
            groups.resize((numbers << bits) as usize, 0);
            self.places = Some(PairPlaces { least: places.least, numbers, bits, groups });
            return true;
        }
        let first = if before { most.saturating_sub(numbers - 1) } else { low };
        self.build_places(first, numbers, bits);
        true
    }

    /// The group of the key `word` and `tag`, whose number is not null, by its place: a new one if no group has
    /// it; `None` when the groups are not kept by place, or no longer are after this key.
    #[inline]
    fn placed(&mut self, word: u64, tag: u32) -> Option<usize> {
        loop {
            let places = self.places.as_mut()?;
            let number = word.wrapping_sub(places.least);
            if number < places.numbers && tag >> places.bits == 0 {
                let place = &mut places.groups[((number << places.bits) | u64::from(tag)) as usize];
                if *place != 0 {
                    return Some(*place as usize - 1);
                }
                let group = self.words.len() as u32;
                *place = group + 1;
                self.words.push(word);
                self.tags.push(tag);
                self.numbered += 1;
                self.least = self.least.min(word);
                self.most = self.most.max(word);
                self.top = self.top.max(tag);
                return Some(group as usize);
            }
            if !self.reach(word, tag) {
                return None;
            }
        }
    }

    /// The number of the group of each of the rows `which`, whose numbers are `words` and whose tags `tags`,
    /// adding the groups not seen yet.
    fn intern(&mut self, words: &[u64], tags: &[u32], which: &[usize], out: &mut Vec<usize>) {
        self.place_groups();
        out.reserve(which.len());
        // A table of hashes of many groups is asked for the places of the rows ahead: the hashes are made first.
        let mut hashes = std::mem::take(&mut self.hashes);
        hashes.clear();
        if self.places.is_none() && self.len() >= STAGED_FROM {
            let keyed = self.keyed;
            hashes.extend(which.iter().map(|&row| keyed.pair(words[row], u64::from(tags[row]))));
        }
        // Whether the places are asked ahead: the places of millions of groups do not fit the cache, and a row
        // that waited for its own took 55 % of the time of such an aggregation (sampled run of `aggregate_floor`).
        let asks =
            self.places.as_ref().is_some_and(|places| places.groups.len() >= ASKED_FROM_PLACES);
        for (at, &row) in which.iter().enumerate() {
            let (word, tag) = (words[row], tags[row]);
            if asks
                && let (Some(places), Some(&ahead)) = (&self.places, which.get(at + ASKED_AHEAD))
            {
                let number = words[ahead].wrapping_sub(places.least);
                let place = (number << places.bits) | u64::from(tags[ahead] & !NULL_NUMBER);
                prefetch(places.groups.as_ptr().wrapping_add(place as usize));
            }
            if tag & NULL_NUMBER == 0
                && let Some(group) = self.placed(word, tag)
            {
                out.push(group);
                continue;
            }
            if let Some(&ahead) = hashes.get(at + ASKED_AHEAD) {
                self.table.prefetch(ahead);
            }
            let hash = match hashes.get(at) {
                Some(&hash) => hash,
                None => self.keyed.pair(word, u64::from(tag)),
            };
            let next = self.words.len() as u32;
            let (entry, new) = self.table.find_or_insert_with(
                hash,
                |entry| entry.0 == word && entry.1 == tag,
                || (word, tag, next),
            );
            let group = entry.2;
            if new {
                self.push(word, tag);
            }
            out.push(group as usize);
        }
        self.hashes = hashes;
    }

    /// The numbers of the groups numbered `from..from + count`, as a column of `data_type`.
    fn numbers(&self, data_type: &DataType, from: usize, count: usize) -> Result<ArrayRef> {
        let tags = &self.tags[from..from + count];
        let nulls = tags.iter().any(|tag| tag & NULL_NUMBER != 0).then(|| {
            let mut nulls = NullBufferBuilder::new(count);
            for tag in tags {
                nulls.append(tag & NULL_NUMBER == 0);
            }
            nulls.finish()
        });
        words_column(&self.words[from..from + count], self.bytes, nulls.flatten(), data_type)
    }

    /// The codes of the texts of the groups numbered `from..from + count`.
    fn codes(&self, from: usize, count: usize) -> Vec<u32> {
        self.tags[from..from + count].iter().map(|tag| tag & !NULL_NUMBER).collect()
    }
}

#[cfg(test)]
thread_local! {
    /// The numbers this thread's tables of numbers searched in their table of hashes ([`searched_number`]).
    static NUMBERS_SEARCHED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts, in the tests, a number searched in the table of the hashes of its groups.
#[inline]
fn searched_number() {
    #[cfg(test)]
    NUMBERS_SEARCHED.with(|numbers| numbers.set(numbers.get() + 1));
}

/// A key of at most [`INLINE_BYTES`] bytes, filled with zeros, beside the number of its group.
#[derive(Debug, Clone, Copy)]
struct Inline {
    key: [u8; INLINE_BYTES],
    group: u32,
}

/// The number of no group: what a search by the hash alone gives a row whose hash no group has.
const NO_GROUP: u32 = u32::MAX;

thread_local! {
    /// The rows this thread's aggregations asked their tables of groups for ([`rows_asked`]).
    static ASKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts, in the tests, the rows a table of groups is asked for.
#[inline]
fn asked(rows: usize) {
    #[cfg(test)]
    ASKED.with(|asked| asked.set(asked.get() + rows as u64));
    #[cfg(not(test))]
    let _ = rows;
}

/// The rows the tables of groups of this thread were asked for since the last call, in the tests.
#[cfg(test)]
pub(crate) fn rows_asked() -> u64 {
    ASKED.with(|asked| asked.replace(0))
}

/// The groups from which the rows of a batch are searched in stages: a table of fewer is in the cache, and its
/// rows are searched one after another.
const STAGED_FROM: usize = 8192;

/// How many rows before its search the places of a row in a table of many groups are asked of the processor
/// ([`HashTable::prefetch`]): far enough for the memory to come, near enough for it to stay.
const ASKED_AHEAD: usize = 8;

#[cfg(test)]
thread_local! {
    /// The rows this thread's tables searched with the keys read as the search went ([`chained`]).
    static CHAINED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts, in the tests, a row searched with the keys read as the search goes, each key waited for before the
/// search goes on: every row of a small table, and of a large one the rows whose key no group had when their
/// batch came.
#[inline]
fn chained() {
    #[cfg(test)]
    CHAINED.with(|chained| chained.set(chained.get() + 1));
}

/// The table from the hash of a key to its group.
#[derive(Debug)]
enum Table {
    /// The number of each group, whose key is read from the keys kept to tell it from a row's.
    Kept(HashTable<u32>),
    /// Each key, of `bytes` bytes every one, beside the number of its group: a row's key is told from a group's
    /// where the table finds it, without going to the keys kept.
    Inline { table: HashTable<Inline>, bytes: usize },
}

/// The groups of one partition of an aggregation.
#[derive(Debug)]
pub(crate) struct GroupTable {
    /// The key of every group, in the order of their numbers: what the groups give when they go out.
    values: Rows,
    table: Table,
    /// The groups of a key of one column of texts, in place of the two above.
    texts: Option<TextGroups>,
    /// The groups of a key of one column of numbers, in their place too.
    numbers: Option<NumberGroups>,
    /// The groups of a key of a number and a text told by its code, in their place too.
    pairs: Option<PairGroups>,
    /// The keys read from `values` to tell a row's key from the key of a group ([`GroupTable::key_reads`]).
    reads: u64,
    /// The group each row of the batch being interned would be of, by its hash alone.
    found: Vec<u32>,
}

impl GroupTable {
    /// The number of groups.
    pub(crate) fn len(&self) -> usize {
        match (&self.texts, &self.numbers, &self.pairs) {
            (Some(texts), _, _) => texts.len(),
            (_, Some(numbers), _) => numbers.len(),
            (_, _, Some(pairs)) => pairs.len(),
            _ => self.values.num_rows(),
        }
    }

    /// The bytes the groups hold.
    pub(crate) fn size(&self) -> usize {
        if let Some(texts) = &self.texts {
            return texts.size();
        }
        if let Some(numbers) = &self.numbers {
            return numbers.size();
        }
        if let Some(pairs) = &self.pairs {
            return pairs.size();
        }
        let table = match &self.table {
            Table::Kept(table) => table.allocated_bytes(),
            Table::Inline { table, .. } => table.allocated_bytes(),
        };
        self.values.size() + table
    }

    /// How many keys of groups were read from where they are kept, each at its own place in memory, to tell them
    /// from the key of a row.
    #[cfg(test)]
    fn key_reads(&self) -> u64 {
        self.reads
    }

    /// The number of the group of each of the rows `which` of `rows`, adding the groups not seen yet.
    ///
    /// # Errors
    ///
    /// The keys are not those of this table's aggregation: its key rows gave neither.
    pub(crate) fn intern(
        &mut self,
        rows: &KeyBatch,
        which: &[usize],
        hashes: &[u64],
        out: &mut Vec<usize>,
    ) -> Result<()> {
        out.clear();
        asked(which.len());
        if let (KeyBatch::Pairs { words, tags }, Some(pairs)) = (rows, &mut self.pairs) {
            pairs.intern(words, tags, which, out);
            return Ok(());
        }
        match (rows, &mut self.texts, &mut self.numbers) {
            (KeyBatch::Texts(data), Some(texts), _) => texts.intern(data, which, hashes, out),
            (KeyBatch::Numbers { words, nulls }, _, Some(numbers)) => {
                numbers.intern(words, nulls.as_ref(), which, hashes, out);
            }
            (KeyBatch::Rows(rows), None, None) if self.pairs.is_none() => {
                self.intern_rows(rows, which, hashes, out);
            }
            _ => {
                return Err(error::internal(
                    "the keys of a batch are not written as the table of its groups keeps them",
                ));
            }
        }
        Ok(())
    }

    /// [`GroupTable::intern`] for keys in the row format.
    fn intern_rows(&mut self, rows: &Rows, which: &[usize], hashes: &[u64], out: &mut Vec<usize>) {
        match &mut self.table {
            Table::Kept(table) => {
                // The search of a row with the keys read as it goes: its key against those of the groups of its
                // hash and, if none is it, a new group.
                type Kept = HashTable<u32>;
                let search = |row: usize, table: &mut Kept, values: &mut Rows, reads: &mut u64| {
                    chained();
                    let key = rows.row(row);
                    let hash = hashes[row];
                    let kept = |&group: &u32| {
                        *reads += 1;
                        values.row(group as usize) == key
                    };
                    match table.find(hash, kept) {
                        Some(&group) => group as usize,
                        None => {
                            let group = values.num_rows();
                            values.push(key);
                            table.insert(hash, group as u32);
                            group
                        }
                    }
                };
                if self.values.num_rows() < STAGED_FROM {
                    // A table of few groups is in the cache: its rows are searched one after another, with
                    // nothing else done for each.
                    for &row in which {
                        chained();
                        let key = rows.row(row);
                        let hash = hashes[row];
                        let values = &self.values;
                        let reads = &mut self.reads;
                        let kept = |&group: &u32| {
                            *reads += 1;
                            values.row(group as usize) == key
                        };
                        let group = match table.find(hash, kept) {
                            Some(&group) => group as usize,
                            None => {
                                let group = self.values.num_rows();
                                self.values.push(key);
                                table.insert(hash, group as u32);
                                group
                            }
                        };
                        out.push(group);
                    }
                    return;
                }
                // By the hash alone: the group of the first key of each row's hash, with no key read.
                let found = &mut self.found;
                found.clear();
                found.extend(which.iter().enumerate().map(|(at, &row)| {
                    if let Some(&ahead) = which.get(at + ASKED_AHEAD) {
                        table.prefetch(hashes[ahead]);
                    }
                    table.find(hashes[row], |_| true).map_or(NO_GROUP, |&group| group)
                }));
                // The keys of those groups against the rows': another key of the same hash leaves the row
                // without a group here.
                let mut read = 0;
                for (found, &row) in found.iter_mut().zip(which) {
                    if *found != NO_GROUP {
                        read += 1;
                        if self.values.row(*found as usize) != rows.row(row) {
                            *found = NO_GROUP;
                        }
                    }
                }
                self.reads += read;
                // In the order of the rows, those without a group: a row before it in the batch may have added
                // its key, or its key may be another of its hash; if neither, its group is new.
                for (&found, &row) in found.iter().zip(which) {
                    out.push(match found {
                        NO_GROUP => search(row, table, &mut self.values, &mut self.reads),
                        group => group as usize,
                    });
                }
            }
            Table::Inline { table, bytes } => {
                // A table of many groups is not in the cache: the places of a row are asked for some rows before
                // it is searched.
                let far = self.values.num_rows() >= STAGED_FROM;
                for (at, &row) in which.iter().enumerate() {
                    if far && let Some(&ahead) = which.get(at + ASKED_AHEAD) {
                        table.prefetch(hashes[ahead]);
                    }
                    let key = rows.row(row);
                    let hash = hashes[row];
                    let inline = inline_key(key.data(), *bytes);
                    let group = match table.find(hash, |kept| kept.key == inline) {
                        Some(kept) => kept.group as usize,
                        None => {
                            let group = self.values.num_rows();
                            self.values.push(key);
                            table.insert(hash, Inline { key: inline, group: group as u32 });
                            group
                        }
                    };
                    out.push(group);
                }
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use teseladb_columns::array::{Array, AsArray, Float64Array, ListArray};
    use teseladb_columns::datatypes::Float64Type;

    use super::*;

    fn groups_of(columns: &[ArrayRef]) -> (Vec<usize>, Vec<ArrayRef>) {
        let types: Vec<DataType> = columns.iter().map(|c| c.data_type().clone()).collect();
        let keys = KeyRows::try_new(&types, 7).expect("keys");
        let mut hashes = Vec::new();
        let rows = keys.rows(columns, &mut hashes).expect("rows");
        let mut table = keys.table();
        let mut out = Vec::new();
        let all: Vec<usize> = (0..columns[0].len()).collect();
        table.intern(&rows, &all, &hashes, &mut out).expect("keys of this table");
        let taken = keys.take_columns(&mut table).expect("columns");
        (out, taken)
    }

    /// The groups of `columns`, each row interned, and the keys the table read back from where it keeps them.
    fn reads_of(columns: &[ArrayRef]) -> (usize, u64) {
        let types: Vec<DataType> = columns.iter().map(|c| c.data_type().clone()).collect();
        let keys = KeyRows::try_new(&types, 7).expect("keys");
        let mut hashes = Vec::new();
        let rows = keys.rows(columns, &mut hashes).expect("rows");
        let mut table = keys.table();
        let mut out = Vec::new();
        let all: Vec<usize> = (0..columns[0].len()).collect();
        table.intern(&rows, &all, &hashes, &mut out).expect("keys of this table");
        // The groups are the first rows of each key, in their order, whatever the table keeps.
        let mut first = std::collections::BTreeMap::new();
        for (row, group) in out.iter().enumerate() {
            assert_eq!(*first.entry(rows.key(row)).or_insert(*group), *group, "row {row}");
        }
        assert_eq!(first.len(), table.len());
        // Before the groups are given: giving them leaves the table as new.
        let reads = table.key_reads();
        let taken = keys.take_columns(&mut table).expect("columns");
        assert_eq!(taken[0].len(), first.len());
        (first.len(), reads)
    }

    /// The table told a row's key from a group's by reading the group's key from where the keys are kept, a place
    /// of its own in memory for each row of the input: with a million groups in ten million rows, the table of
    /// groups was 29.5 % of the node's CPU (025 campaign, profiled pass a1-pass). A key of one short fixed length,
    /// as a number or a date or a few of them, is kept in the table beside the number of its group.
    #[test]
    fn keys_of_one_short_length_are_told_apart_without_reading_the_keys_kept() {
        use teseladb_columns::array::{Int32Array, Int64Array, StringArray};
        let numbers: ArrayRef = Rc::new(Int64Array::from_iter((0..10_000).map(|n| {
            // A null among them, which is a key as any other.
            (n % 1_000 != 7).then_some(n % 1_000)
        })));
        let (groups, reads) = reads_of(&[Rc::clone(&numbers)]);
        assert_eq!(groups, 1_000);
        assert_eq!(reads, 0, "keys of nine bytes read back");
        // Two columns of fixed width, fourteen bytes.
        let small: ArrayRef = Rc::new(Int32Array::from_iter_values((0..10_000).map(|n| n % 3)));
        let (groups, reads) = reads_of(&[Rc::clone(&numbers), small]);
        assert_eq!(groups, 3_000);
        assert_eq!(reads, 0, "keys of fourteen bytes read back");
        // A key of one column of texts does not go through the row format: a short text stays beside its group.
        let texts: ArrayRef = Rc::new(StringArray::from_iter_values(
            (0..10_000).map(|n| format!("text {}", n % 1_000)),
        ));
        let (groups, reads) = reads_of(&[Rc::clone(&texts)]);
        assert_eq!(groups, 1_000);
        assert_eq!(reads, 0, "short texts read back");
        // A text beside another text or a number goes into the key as its code: ten bytes for two texts.
        let (groups, reads) = reads_of(&[Rc::clone(&texts), Rc::clone(&texts)]);
        assert_eq!(groups, 1_000);
        assert_eq!(reads, 0, "keys of two texts read back");
        // Beside a column that is neither, the text is written as it is and the key has no one length: such
        // keys stay where they were, and are read from there.
        let flags: ArrayRef = Rc::new(teseladb_columns::array::BooleanArray::from_iter(
            (0..10_000).map(|n| Some(n % 1_000 < 500)),
        ));
        let (groups, reads) = reads_of(&[texts, flags]);
        assert_eq!(groups, 1_000);
        assert!(reads >= 9_000, "{reads} keys of a text and a boolean read back");
        // Three numbers of eight bytes are past what the table keeps beside a group.
        let (groups, reads) = reads_of(&[Rc::clone(&numbers), Rc::clone(&numbers), numbers]);
        assert_eq!(groups, 1_000);
        assert!(reads >= 9_000, "{reads} keys of twenty-seven bytes read back");
    }

    /// The rows of a batch whose keys a large table already has are found in stages, none waiting for the key of
    /// another: only a row whose key no group had when its batch came is searched with the keys read as the
    /// search goes. Searched all that way, 4.3 million groups of a number and a text took 81 ns a row. A table of
    /// a few groups is in the cache, and its rows are searched one after another.
    #[test]
    fn a_row_whose_group_is_in_a_large_table_is_found_without_a_search_that_waits_for_keys() {
        use teseladb_columns::array::StringArray;
        let texts = |rows: std::ops::Range<usize>, of: usize| -> ArrayRef {
            Rc::new(StringArray::from_iter_values(rows.map(|n| format!("text {}", n % of))))
        };
        // A key of two texts written as they are: it is kept apart, in the row format.
        let keys =
            KeyRows::try_new(&[DataType::Utf8, DataType::Utf8], 7).expect("keys").without_codes();
        let twice = |texts: ArrayRef| [Rc::clone(&texts), texts];
        let mut table = keys.table();
        let (mut hashes, mut out) = (Vec::new(), Vec::new());
        CHAINED.with(|chained| chained.set(0));
        // The first batch brings ten thousand keys: each is searched as it is added.
        let rows = keys.rows(&twice(texts(0..10_000, 10_000)), &mut hashes).expect("rows");
        let all: Vec<usize> = (0..10_000).collect();
        table.intern(&rows, &all, &hashes, &mut out).expect("keys of this table");
        assert_eq!((table.len(), CHAINED.with(|chained| chained.replace(0))), (10_000, 10_000));
        let first = out.clone();
        // The second brings them again and ten new ones, each twice.
        let again: Vec<String> = (0..10_000)
            .map(|n| format!("text {n}"))
            .chain((0..20).map(|n| format!("new {}", n % 10)))
            .collect();
        let again: ArrayRef = Rc::new(StringArray::from_iter_values(again));
        let rows = keys.rows(&twice(again), &mut hashes).expect("rows");
        let all: Vec<usize> = (0..10_020).collect();
        table.intern(&rows, &all, &hashes, &mut out).expect("keys of this table");
        assert_eq!(table.len(), 10_010);
        assert_eq!(&out[..10_000], first.as_slice());
        assert_eq!(out[10_000..10_010], out[10_010..]);
        assert_eq!(out[10_000..10_010], (10_000..10_010).collect::<Vec<_>>());
        // Only the twenty rows of the new keys: the second of each finds the key the first added.
        assert_eq!(CHAINED.with(|chained| chained.replace(0)), 20);
        // A table of a thousand groups searches every row as it goes.
        let mut small = keys.table();
        let rows = keys.rows(&twice(texts(0..3_000, 1_000)), &mut hashes).expect("rows");
        let all: Vec<usize> = (0..3_000).collect();
        small.intern(&rows, &all, &hashes, &mut out).expect("keys of this table");
        assert_eq!((small.len(), CHAINED.with(|chained| chained.replace(0))), (1_000, 3_000));
    }

    /// An aggregation by one column of texts, a country or a segment, wrote every row's key in the row format
    /// and read its group's back to compare them: the two were 29 % and 34 % of the CPU of such an aggregation
    /// of ten million rows. Its texts are hashed and compared where the column has them: the groups are the
    /// texts in the order they came, a null among them, and they go out as the column they were.
    #[test]
    fn the_groups_of_one_column_of_texts_are_its_texts_in_the_order_they_came() {
        use teseladb_columns::array::{BinaryArray, StringArray};
        let long = "a text of more bytes than a slot keeps";
        let texts: ArrayRef = Rc::new(StringArray::from(vec![
            Some("ES"),
            Some(""),
            None,
            Some(long),
            Some("ES"),
            None,
            Some("a text of more bytes than a slot keeps"),
            Some("FR"),
            Some(""),
            Some("another text of more bytes than a slot keeps"),
        ]));
        let (groups, keys) = groups_of(&[Rc::clone(&texts)]);
        assert_eq!(groups, vec![0, 1, 2, 3, 0, 2, 3, 4, 1, 5]);
        let expected: ArrayRef = Rc::new(StringArray::from(vec![
            Some("ES"),
            Some(""),
            None,
            Some(long),
            Some("FR"),
            Some("another text of more bytes than a slot keeps"),
        ]));
        assert_eq!(&keys[0], &expected);
        // A slice of the column, and binary values.
        let (groups, keys) = groups_of(&[texts.slice(3, 5)]);
        assert_eq!(groups, vec![0, 1, 2, 0, 3]);
        let expected: ArrayRef =
            Rc::new(StringArray::from(vec![Some(long), Some("ES"), None, Some("FR")]));
        assert_eq!(&keys[0], &expected);
        let bytes: ArrayRef = Rc::new(BinaryArray::from(vec![
            Some(&b"\x00"[..]),
            None,
            Some(&b"\x00\x00"[..]),
            Some(&b"\x00"[..]),
        ]));
        let (groups, keys) = groups_of(&[Rc::clone(&bytes)]);
        assert_eq!(groups, vec![0, 1, 2, 0]);
        assert_eq!(keys[0].data_type(), &DataType::Binary);
        assert_eq!(keys[0].len(), 3);
        // Some of the groups, as an aggregation gives them a stretch at a time.
        let types = [DataType::Utf8];
        let key_rows = KeyRows::try_new(&types, 7).expect("keys");
        let mut hashes = Vec::new();
        let rows = key_rows.rows(&[Rc::clone(&texts)], &mut hashes).expect("rows");
        let mut table = key_rows.table();
        let mut out = Vec::new();
        let all: Vec<usize> = (0..texts.len()).collect();
        table.intern(&rows, &all, &hashes, &mut out).expect("keys of this table");
        let some = key_rows.columns_of(&table, 2, 3).expect("columns");
        let expected: ArrayRef = Rc::new(StringArray::from(vec![None, Some(long), Some("FR")]));
        assert_eq!(&some[0], &expected);
        assert_eq!(key_rows.columns_of(&table, 5, 10).expect("columns")[0].len(), 1);
    }

    /// A key of one column of numbers, dates or times is told apart by its value itself: no key is written in
    /// the row format, hashed as bytes nor kept as bytes beside its group. Grouping ten million rows by a number
    /// of a million values took 32 to 35 ns a row in the node (025 campaign, profiled pass `p2-all`); with the
    /// number as the key of the table, 7 to 10 (example `key_floor`).
    #[test]
    fn the_groups_of_one_column_of_numbers_are_its_numbers_in_the_order_they_came() {
        use teseladb_columns::array::{
            Date32Array, Float32Array, Int8Array, Int64Array, TimestampMillisecondArray,
            UInt16Array,
        };

        let numbers: ArrayRef = Rc::new(Int64Array::from(vec![
            Some(7),
            Some(-1),
            None,
            Some(7),
            Some(0),
            None,
            Some(i64::MIN),
            Some(-1),
            Some(i64::MAX),
        ]));
        let types = [DataType::Int64];
        let key_rows = KeyRows::try_new(&types, 7).expect("keys");
        let mut hashes = Vec::new();
        let rows = key_rows.rows(&[Rc::clone(&numbers)], &mut hashes).expect("rows");
        assert!(!matches!(rows, KeyBatch::Rows(_)), "the numbers were written in the row format");
        let (groups, keys) = groups_of(&[Rc::clone(&numbers)]);
        assert_eq!(groups, vec![0, 1, 2, 0, 3, 2, 4, 1, 5]);
        let expected: ArrayRef = Rc::new(Int64Array::from(vec![
            Some(7),
            Some(-1),
            None,
            Some(0),
            Some(i64::MIN),
            Some(i64::MAX),
        ]));
        assert_eq!(&keys[0], &expected);
        // A slice of the column: its values start past the start of their buffer.
        let (groups, keys) = groups_of(&[numbers.slice(2, 4)]);
        assert_eq!(groups, vec![0, 1, 2, 0]);
        let expected: ArrayRef = Rc::new(Int64Array::from(vec![None, Some(7), Some(0)]));
        assert_eq!(&keys[0], &expected);
        // Values of one, two and four bytes, and a type with more than its width to it.
        let small: ArrayRef = Rc::new(Int8Array::from(vec![Some(-1), Some(1), Some(-1), None]));
        let (groups, keys) = groups_of(&[Rc::clone(&small)]);
        assert_eq!(groups, vec![0, 1, 0, 2]);
        let expected: ArrayRef = Rc::new(Int8Array::from(vec![Some(-1), Some(1), None]));
        assert_eq!(&keys[0], &expected);
        let words: ArrayRef = Rc::new(UInt16Array::from(vec![65_535, 0, 65_535, 256]));
        let (groups, keys) = groups_of(&[Rc::clone(&words)]);
        assert_eq!(groups, vec![0, 1, 0, 2]);
        let expected: ArrayRef = Rc::new(UInt16Array::from(vec![65_535, 0, 256]));
        assert_eq!(&keys[0], &expected);
        let days: ArrayRef =
            Rc::new(Date32Array::from(vec![Some(20_000), None, Some(-3), Some(20_000)]));
        let (groups, keys) = groups_of(&[Rc::clone(&days)]);
        assert_eq!(groups, vec![0, 1, 2, 0]);
        let expected: ArrayRef = Rc::new(Date32Array::from(vec![Some(20_000), None, Some(-3)]));
        assert_eq!(&keys[0], &expected);
        let instants: ArrayRef =
            Rc::new(TimestampMillisecondArray::from(vec![5, 9, 5]).with_timezone("Europe/Madrid"));
        let (groups, keys) = groups_of(&[Rc::clone(&instants)]);
        assert_eq!(groups, vec![0, 1, 0]);
        assert_eq!(keys[0].data_type(), instants.data_type());
        assert_eq!(keys[0].len(), 2);
        // The two zeros are one key, kept as the positive one; a value that is not a number is a key of its own.
        let floats: ArrayRef =
            Rc::new(Float32Array::from(vec![0.0, -0.0, f32::NAN, 1.5, f32::NAN]));
        let (groups, keys) = groups_of(&[floats]);
        assert_eq!(groups, vec![0, 0, 1, 2, 1]);
        assert_eq!(keys[0].len(), 3);
        // Many keys, which share blocks of the table, and some of the groups as an aggregation gives them.
        let many: ArrayRef =
            Rc::new(Int64Array::from_iter_values((0..50_000).map(|n| (n * 7_919) % 20_000)));
        let (groups, _) = reads_of(&[Rc::clone(&many)]);
        assert_eq!(groups, 20_000);
        let rows = key_rows.rows(&[Rc::clone(&many)], &mut hashes).expect("rows");
        let mut table = key_rows.table();
        let mut out = Vec::new();
        let all: Vec<usize> = (0..many.len()).collect();
        table.intern(&rows, &all, &hashes, &mut out).expect("keys of this table");
        let some = key_rows.columns_of(&table, 2, 3).expect("columns");
        let expected: ArrayRef = Rc::new(Int64Array::from(vec![15_838, 3_757, 11_676]));
        assert_eq!(&some[0], &expected);
        assert_eq!(key_rows.columns_of(&table, 19_999, 10).expect("columns")[0].len(), 1);
    }

    /// A key of a number and a text is the word of its number and the code of its text, twelve bytes that its
    /// table keeps beside its group. Its hash is that of its columns, so it does not change when the aggregation
    /// stops telling the texts by codes and writes the keys in the row format with their texts.
    #[test]
    fn the_texts_of_a_key_of_several_columns_are_told_by_their_codes_and_its_hash_does_not_depend_on_them()
     {
        use teseladb_columns::array::{Int64Array, StringArray};

        let long = "a text of more bytes than a slot keeps";
        let numbers: ArrayRef = Rc::new(Int64Array::from(vec![
            Some(1),
            Some(1),
            None,
            Some(2),
            Some(1),
            None,
            Some(2),
            Some(1),
        ]));
        let texts: ArrayRef = Rc::new(StringArray::from(vec![
            Some("ES"),
            None,
            Some("ES"),
            Some(long),
            Some("ES"),
            Some("ES"),
            Some(long),
            Some("FR"),
        ]));
        let columns = [Rc::clone(&numbers), Rc::clone(&texts)];
        let types = [DataType::Int64, DataType::Utf8];
        let mut key_rows = KeyRows::try_new(&types, 7).expect("keys");
        let mut hashes = Vec::new();
        let rows = key_rows.rows(&columns, &mut hashes).expect("rows");
        // Eight bytes of the number and four of the code, whatever the text.
        assert!((0..8).all(|row| rows.key(row).len() == 12), "keys written with their texts");
        let mut table = key_rows.table();
        let mut groups = Vec::new();
        let all: Vec<usize> = (0..8).collect();
        table.intern(&rows, &all, &hashes, &mut groups).expect("keys of this table");
        assert_eq!(groups, vec![0, 1, 2, 3, 0, 2, 3, 4]);
        assert_eq!(table.key_reads(), 0, "keys of twelve bytes read back");
        let expected: [ArrayRef; 2] = [
            Rc::new(Int64Array::from(vec![Some(1), Some(1), None, Some(2), Some(1)])),
            Rc::new(StringArray::from(vec![Some("ES"), None, Some("ES"), Some(long), Some("FR")])),
        ];
        let some = key_rows.columns_of(&table, 1, 3).expect("columns");
        assert_eq!(&some[0], &expected[0].slice(1, 3));
        assert_eq!(&some[1], &expected[1].slice(1, 3));
        let keys = key_rows.take_columns(&mut table).expect("columns");
        assert_eq!(&keys[..], &expected[..]);
        // Without codes the keys are written with their texts, and each has the hash it had.
        assert!(!key_rows.outgrew());
        key_rows.stop_coding();
        let mut after = Vec::new();
        let rows = key_rows.rows(&columns, &mut after).expect("rows");
        assert_eq!(after, hashes);
        assert!((0..8).any(|row| rows.key(row).len() != 12));
        let mut table = key_rows.table();
        table.intern(&rows, &all, &after, &mut groups).expect("keys of this table");
        assert_eq!(groups, vec![0, 1, 2, 3, 0, 2, 3, 4]);
        let keys = key_rows.take_columns(&mut table).expect("columns");
        assert_eq!(&keys[..], &expected[..]);
        // A column with more texts than its codes are for says so.
        let many: ArrayRef =
            Rc::new(StringArray::from_iter_values((0..=MOST_CODES).map(|n| n.to_string())));
        let ones: ArrayRef = Rc::new(Int64Array::from_iter_values((0..=MOST_CODES).map(|_| 1)));
        let key_rows = KeyRows::try_new(&types, 7).expect("keys");
        key_rows.rows(&[ones, many], &mut hashes).expect("rows");
        assert!(key_rows.outgrew());
        assert!(!KeyRows::try_new(&types, 7).expect("keys").without_codes().outgrew());
    }

    /// A key of more columns than a number and a text is written in the row format with the code of each text in
    /// its place: a key of one short length, which the table keeps beside its group.
    #[test]
    fn the_texts_of_a_key_of_three_columns_are_told_by_their_codes_in_the_row_format() {
        use teseladb_columns::array::{Int32Array, StringArray};
        use teseladb_columns::compute::select::concat::concat;

        let long = "a text of more bytes than a slot keeps";
        let numbers: ArrayRef = Rc::new(Int32Array::from(vec![Some(1), Some(1), None, Some(2)]));
        let texts: ArrayRef =
            Rc::new(StringArray::from(vec![Some("ES"), None, Some("ES"), Some(long)]));
        let more: ArrayRef = Rc::new(Int32Array::from(vec![Some(7), Some(7), Some(7), None]));
        let columns = [Rc::clone(&numbers), Rc::clone(&texts), Rc::clone(&more)];
        let types = [DataType::Int32, DataType::Utf8, DataType::Int32];
        let key_rows = KeyRows::try_new(&types, 7).expect("keys");
        let mut hashes = Vec::new();
        let twice: Vec<ArrayRef> = columns
            .iter()
            .map(|column| concat(&[column.as_ref(), column.as_ref()]).expect("the column twice"))
            .collect();
        let rows = key_rows.rows(&twice, &mut hashes).expect("rows");
        // Five bytes of each number and five of the code, whatever the text.
        assert!((0..8).all(|row| rows.key(row).len() == 15), "keys written with their texts");
        let mut table = key_rows.table();
        let mut groups = Vec::new();
        let all: Vec<usize> = (0..8).collect();
        table.intern(&rows, &all, &hashes, &mut groups).expect("keys of this table");
        assert_eq!(groups, vec![0, 1, 2, 3, 0, 1, 2, 3]);
        assert_eq!(table.key_reads(), 0, "keys of fifteen bytes read back");
        let keys = key_rows.take_columns(&mut table).expect("columns");
        assert_eq!(&keys[..], &columns[..]);
    }

    /// The rows of a column of a few short texts find their group among the texts seen last, and only a text
    /// that was not there, or whose place another took, is searched in the table.
    #[test]
    fn the_rows_of_a_text_of_a_few_values_do_not_search_their_table() {
        use teseladb_columns::array::StringArray;

        let countries = ["ES", "FR", "PT", "IT", "DE"];
        let texts: ArrayRef =
            Rc::new(StringArray::from_iter_values((0..10_000).map(|n| countries[(n * 7) % 5])));
        SEARCHED.with(|texts| texts.set(0));
        let (groups, keys) = groups_of(&[Rc::clone(&texts)]);
        let searched = SEARCHED.with(std::cell::Cell::get);
        assert_eq!(keys[0].len(), 5);
        assert!((0..10_000).all(|row| groups[row] == groups[row % 5]), "a text in two groups");
        assert!(searched <= 100, "{searched} of 10,000 rows searched in the table of five texts");
        // Many texts take the places of one another: each is in its group all the same.
        let many: ArrayRef =
            Rc::new(StringArray::from_iter_values((0..30_000).map(|n| format!("t{}", n % 3_000))));
        let (groups, keys) = groups_of(&[many]);
        assert_eq!(keys[0].len(), 3_000);
        assert!((0..30_000).all(|row| groups[row] == row % 3_000));
    }

    /// The texts of a batch that are all of one length of one or two bytes, as the codes of countries, find
    /// their group at the place of the text itself: none asks the texts seen last, which took 2.0 ns a row. Each
    /// row is in the group of the first row of its text all the same, across batches of one length, of
    /// several, with nulls and cut from a longer column.
    #[test]
    fn the_texts_of_a_batch_of_one_tiny_length_find_their_group_at_the_place_of_the_text() {
        use teseladb_columns::array::StringArray;

        let code = |n: usize| {
            let n = (n * 7) % 200;
            String::from_utf8(vec![b'A' + (n / 26) as u8, b'A' + (n % 26) as u8])
                .expect("two letters")
        };
        let codes: ArrayRef = Rc::new(StringArray::from_iter_values((0..10_000).map(code)));
        let letters: ArrayRef = Rc::new(StringArray::from_iter_values(
            (0..1_000).map(|n| ["a", "b", "c", "A"][(n * 3) % 4]),
        ));
        let empty: ArrayRef = Rc::new(StringArray::from_iter_values((0..50).map(|_| "")));
        // Codes again among longer texts and nulls, and the rows 5 to 104 of a column of codes.
        let mixed: ArrayRef = Rc::new(StringArray::from_iter((0..2_000).map(|n| match n % 4 {
            0 => Some(code(n)),
            1 => Some(format!("a longer text {}", n % 13)),
            2 => None,
            _ => Some("a".to_owned()),
        })));
        let cut: ArrayRef =
            Rc::new(StringArray::from_iter_values((0..400).map(|n| code(n * 3))).slice(5, 100));
        let batches = [codes, letters, empty, mixed, cut];
        // The group of each row as the first row of its text says, and the texts in the order they came.
        let mut texts: Vec<Option<String>> = Vec::new();
        let mut wanted = Vec::new();
        for batch in &batches {
            let batch = batch.as_string::<i32>();
            for row in 0..batch.len() {
                let text = batch.is_valid(row).then(|| batch.value(row).to_owned());
                let group = texts.iter().position(|kept| *kept == text).unwrap_or_else(|| {
                    texts.push(text);
                    texts.len() - 1
                });
                wanted.push(group);
            }
        }
        SEEN_ASKED.with(|asked| asked.set(0));
        let (groups, keys) = groups_of_batches(&batches);
        let asked = SEEN_ASKED.with(std::cell::Cell::get);
        assert_eq!(groups, wanted);
        let keys = keys.as_string::<i32>();
        let kept: Vec<Option<String>> = (0..keys.len())
            .map(|row| keys.is_valid(row).then(|| keys.value(row).to_owned()))
            .collect();
        assert_eq!(kept, texts);
        // Only the short texts of the batch of several lengths asked the texts seen last: 500 codes and 500
        // letters among its 2,000 rows.
        assert_eq!(asked, 1_000, "texts that asked the texts seen last");
    }

    /// The places of the texts of one tiny length take a few kilobytes, for every fragment of a statement has
    /// its own table of groups: 263 KiB of places made an aggregation by a code of two letters over 53 fragments
    /// 5 % slower in the node. Two texts of two bytes may then have one place, which the first that came keeps:
    /// each row is in the group of its text all the same.
    #[test]
    fn the_places_of_tiny_texts_take_a_few_kilobytes_and_two_texts_of_one_place_keep_their_groups()
    {
        use teseladb_columns::array::StringArray;

        // Six bits of each byte: "aA" and "!A" have one place, and so have "p0" and "00".
        let names = ["aA", "ES", "!A", "FR", "p0", "00", "ES", "aA"];
        assert_eq!(tiny_place(short_word(b"aA"), 2), tiny_place(short_word(b"!A"), 2));
        assert_eq!(tiny_place(short_word(b"p0"), 2), tiny_place(short_word(b"00"), 2));
        let codes: ArrayRef =
            Rc::new(StringArray::from_iter_values((0..4_000).map(|n| names[n % names.len()])));
        let types = [DataType::Utf8];
        let keys = KeyRows::try_new(&types, 7).expect("keys");
        let mut table = keys.table();
        let (mut hashes, mut groups) = (Vec::new(), Vec::new());
        let columns = [codes];
        let rows = keys.rows_of_one_table(&columns, &table, &mut hashes).expect("rows");
        let which: Vec<usize> = (0..4_000).collect();
        table.intern(&rows, &which, &hashes, &mut groups).expect("keys of this table");
        // The groups in the order their texts came: aA, ES, !A, FR, p0 and 00.
        let wanted: Vec<usize> = (0..4_000).map(|n| [0, 1, 2, 3, 4, 5, 1, 0][n % 8]).collect();
        assert_eq!(groups, wanted);
        assert_eq!(table.len(), 6);
        let texts = table.texts.as_ref().expect("a table of texts");
        let room = size_of_val(texts.tiny.as_slice());
        assert!(room > 0, "no places were made for a batch of codes");
        assert!(room <= 32 << 10, "{room} bytes of places for the tiny texts of one table");
    }

    /// The word of a text read at once, eight bytes where its column has them, is the word put together by its
    /// length: at every place of the column, its end too, and whatever bytes come after the text.
    #[test]
    fn the_word_of_a_text_read_at_once_is_that_of_its_bytes() {
        let values: Vec<u8> = (0..40_u8).map(|n| n.wrapping_mul(37).wrapping_add(201)).collect();
        for start in 0..=values.len() {
            for len in 0..=WORD_TEXT.min(values.len() - start) {
                let text = &values[start..start + len];
                assert_eq!(
                    word_at(&values, start, len),
                    short_word(text),
                    "{len} bytes at {start}"
                );
            }
        }
        let keyed = Keyed::new(7);
        assert_eq!(word_hash(&keyed, short_word(b"tv"), 2), text_hash(&keyed, b"tv"));
    }

    /// A table of texts whose rows are not hashed beforehand gives each text the group it gives when they are,
    /// with nulls, texts of one word, short ones and long ones, and texts that take the place of one another
    /// among those seen last.
    #[test]
    fn texts_not_hashed_beforehand_are_in_the_groups_of_those_that_are() {
        use teseladb_columns::array::StringArray;

        let text = |n: usize| match n % 7 {
            0 => None,
            1 => Some(String::new()),
            2 => Some(format!("{}", n % 1_500)),
            3 => Some(format!("a text of some length {}", n % 300)),
            4 => Some(format!("short {}", n % 90)),
            _ => Some(["tv", "watch", "mobile", "desktop"][n % 4].to_owned()),
        };
        let column: ArrayRef = Rc::new(StringArray::from_iter((0..20_000).map(text)));
        let keys = KeyRows::try_new(&[DataType::Utf8], 7).expect("keys");
        let all: Vec<usize> = (0..column.len()).collect();
        let (mut hashed, mut unhashed) = (keys.table(), keys.table());
        let (mut hashes, mut none) = (Vec::new(), Vec::new());
        let rows = keys.rows(&[Rc::clone(&column)], &mut hashes).expect("rows");
        let same = keys.rows_of_one_table(&[column], &unhashed, &mut none).expect("rows");
        assert!(none.is_empty(), "a table of few groups hashes the texts it searches for");
        let (mut expected, mut groups) = (Vec::new(), Vec::new());
        hashed.intern(&rows, &all, &hashes, &mut expected).expect("keys of this table");
        unhashed.intern(&same, &all, &none, &mut groups).expect("keys of this table");
        assert_eq!(groups, expected);
        assert_eq!(unhashed.len(), hashed.len());
        // The table that hashed its own texts finds them with the hashes of the other, and the other way round.
        let (mut again, mut back) = (Vec::new(), Vec::new());
        unhashed.intern(&rows, &all, &hashes, &mut again).expect("keys of this table");
        hashed.intern(&same, &all, &none, &mut back).expect("keys of this table");
        assert_eq!((again, back), (expected.clone(), expected));
    }

    /// The groups of the batches `batches` of one key column, each row interned as an aggregation whose groups
    /// are kept together interns it, and the keys of the groups.
    fn groups_of_batches(batches: &[ArrayRef]) -> (Vec<usize>, ArrayRef) {
        let batches: Vec<Vec<ArrayRef>> =
            batches.iter().map(|batch| vec![Rc::clone(batch)]).collect();
        let (groups, keys) = groups_of_key_batches(&batches);
        (groups, Rc::clone(&keys[0]))
    }

    /// The groups of the batches `batches` of the columns of a key, each row interned as an aggregation whose
    /// groups are kept together interns it, and the key columns of the groups.
    fn groups_of_key_batches(batches: &[Vec<ArrayRef>]) -> (Vec<usize>, Vec<ArrayRef>) {
        let types: Vec<DataType> = batches[0].iter().map(|c| c.data_type().clone()).collect();
        let keys = KeyRows::try_new(&types, 7).expect("keys");
        let mut table = keys.table();
        let (mut hashes, mut groups, mut all) = (Vec::new(), Vec::new(), Vec::new());
        for batch in batches {
            let rows = keys.rows_of_one_table(batch, &table, &mut hashes).expect("rows");
            let which: Vec<usize> = (0..batch[0].len()).collect();
            table.intern(&rows, &which, &hashes, &mut groups).expect("keys of this table");
            all.extend(groups.iter().copied());
        }
        (all, keys.take_columns(&mut table).expect("columns"))
    }

    /// Whatever its keys, a table of a number and a text puts each row in the group of the first row of its key
    /// and gives the keys of the groups in the order they came: numbers close together with a few texts, with
    /// nulls in the two columns, numbers that come before the first after many, keys far apart after many close
    /// together, texts that keep coming, and the text before the number.
    #[test]
    fn a_table_of_a_number_and_a_text_gives_the_groups_of_the_first_row_of_each_key() {
        use teseladb_columns::array::{Int64Array, StringArray};
        use teseladb_columns::datatypes::Int64Type;

        type Key = (Option<i64>, Option<String>);
        const DEVICES: [&str; 5] = ["mobile", "desktop", "tablet", "tv", "watch"];
        let device = |n: i64| Some(DEVICES[(n * 31 % 5) as usize].to_owned());
        let close = |n: i64| ((n * 7_919) % 6_000, n);
        let cases: Vec<(&str, Vec<Key>)> = vec![
            ("close together", (0..40_000).map(|n| (Some(close(n).0), device(n))).collect()),
            (
                "with nulls",
                (0..40_000)
                    .map(|n| {
                        let number = (n % 13 != 0).then_some(close(n).0);
                        (number, if n % 17 == 0 { None } else { device(n) })
                    })
                    .collect(),
            ),
            (
                "before the first",
                (0..40_000)
                    .map(|n| {
                        (
                            Some(if n < 20_000 { 9_000 + n % 3_000 } else { 9_000 - n % 5_000 }),
                            device(n),
                        )
                    })
                    .collect(),
            ),
            (
                "far apart after many",
                (0..40_000)
                    .map(|n| {
                        (
                            Some(if n > 30_000 && n % 97 == 0 {
                                n * 1_000_003
                            } else {
                                close(n).0
                            }),
                            device(n),
                        )
                    })
                    .collect(),
            ),
            (
                "texts that keep coming",
                (0..40_000)
                    .map(|n| (Some(n % 3_000), Some(format!("text {}", (n / 2_000) * 7 + n % 3))))
                    .collect(),
            ),
            ("below zero", (0..40_000).map(|n| (Some(-close(n).0 - 1), device(n))).collect()),
        ];
        let first_rows = |keys: &[Key]| -> (Vec<usize>, Vec<Key>) {
            let mut first = std::collections::BTreeMap::new();
            let mut order = Vec::new();
            let groups = keys
                .iter()
                .map(|key| {
                    *first.entry(key.clone()).or_insert_with(|| {
                        order.push(key.clone());
                        order.len() - 1
                    })
                })
                .collect();
            (groups, order)
        };
        for (name, keys) in &cases {
            for text_first in [false, true] {
                let batches: Vec<Vec<ArrayRef>> = keys
                    .chunks(8_192)
                    .map(|chunk| {
                        let numbers: ArrayRef =
                            Rc::new(Int64Array::from_iter(chunk.iter().map(|key| key.0)));
                        let texts: ArrayRef =
                            Rc::new(StringArray::from_iter(chunk.iter().map(|key| key.1.clone())));
                        if text_first { vec![texts, numbers] } else { vec![numbers, texts] }
                    })
                    .collect();
                let (groups, columns) = groups_of_key_batches(&batches);
                let (expected, order) = first_rows(keys);
                assert_eq!(groups, expected, "{name}, the text first: {text_first}");
                let (numbers, texts) = if text_first { (1, 0) } else { (0, 1) };
                let numbers = columns[numbers].as_primitive::<Int64Type>();
                let texts = columns[texts].as_string::<i32>();
                let given: Vec<Key> = (0..order.len())
                    .map(|group| {
                        let number = numbers.is_valid(group).then(|| numbers.value(group));
                        let text = texts.is_valid(group).then(|| texts.value(group).to_owned());
                        (number, text)
                    })
                    .collect();
                assert_eq!(given, order, "{name}, the text first: {text_first}");
            }
        }
    }

    /// The rows of a key of whole numbers close together, the identifiers of a table, find their group at the
    /// place of their number once the groups are many: none is hashed, and the table of the hashes of the groups
    /// is not searched. Searched there, a table of a million groups was 34 % of the CPU of a statement that
    /// grouped ten million rows by their user (025 campaign, profiled pass `d7-all`).
    #[test]
    fn whole_numbers_close_together_find_their_group_at_the_place_of_the_number() {
        use teseladb_columns::array::Int64Array;

        let key = |n: i64| 1_000 + (n * 7_919) % 20_000;
        let batches: Vec<ArrayRef> = (0..65_536)
            .step_by(8_192)
            .map(|from| -> ArrayRef {
                Rc::new(Int64Array::from_iter_values((from..from + 8_192).map(key)))
            })
            .collect();
        NUMBERS_SEARCHED.with(|numbers| numbers.set(0));
        let (groups, keys) = groups_of_batches(&batches);
        let searched = NUMBERS_SEARCHED.with(std::cell::Cell::get);
        // Each number in the group of its first row, in the order the numbers came.
        let mut first = std::collections::BTreeMap::new();
        let expected: Vec<usize> = (0..65_536)
            .map(|n| {
                let next = first.len();
                *first.entry(key(n)).or_insert(next)
            })
            .collect();
        assert_eq!(groups, expected);
        let keys = keys.as_primitive::<teseladb_columns::datatypes::Int64Type>();
        assert!(first.iter().all(|(&number, &group)| keys.value(group) == number));
        // The first batch, whose groups were still few, went to the table of hashes.
        assert!(searched <= 8_192, "{searched} of 65,536 rows searched in the table of hashes");
    }

    /// Whatever its numbers, a table of numbers puts each row in the group of the first row of its number, and
    /// gives the numbers of the groups in the order they came: numbers that rise, that fall, that come before the
    /// first after many, far apart after many close together, with nulls, below zero and on both sides of it,
    /// of four bytes, and floats, which are never close together.
    #[test]
    fn a_table_of_numbers_by_place_gives_the_groups_of_the_first_row_of_each_number() {
        use teseladb_columns::array::{Float64Array, Int32Array, Int64Array};
        use teseladb_columns::datatypes::{Int32Type, Int64Type};

        fn first_rows<T: Ord + Copy>(values: &[Option<T>]) -> (Vec<usize>, Vec<Option<T>>) {
            let mut first = std::collections::BTreeMap::new();
            let mut keys = Vec::new();
            let groups = values
                .iter()
                .map(|value| {
                    *first.entry(*value).or_insert_with(|| {
                        keys.push(*value);
                        keys.len() - 1
                    })
                })
                .collect();
            (groups, keys)
        }
        let far = |n: i64| match n {
            15_000 => Some(i64::MAX / 3),
            n if n > 20_000 && n % 97 == 0 => Some(n * 1_000_003),
            n => Some(n % 6_000),
        };
        let before =
            |n: i64| Some(if n < 10_000 { 20_000 + n % 5_000 } else { 20_000 - n % 7_000 });
        let cases: Vec<(&str, Vec<Option<i64>>)> = vec![
            ("rising", (0..30_000).map(|n| Some(n % 9_000)).collect()),
            ("falling", (0..30_000).map(|n| Some(50_000 - n % 9_000)).collect()),
            ("before the first", (0..30_000).map(before).collect()),
            ("far apart after many", (0..30_000).map(far).collect()),
            (
                "with nulls",
                (0..30_000).map(|n| (n % 13 != 0).then_some((n * 7_919) % 8_000)).collect(),
            ),
            ("below zero", (0..30_000).map(|n| Some(-((n * 7_919) % 8_000) - 1)).collect()),
            ("around zero", (0..30_000).map(|n| Some((n * 7_919) % 8_000 - 4_000)).collect()),
        ];
        for (name, values) in &cases {
            for per_batch in [1_000, 8_192] {
                let batches: Vec<ArrayRef> = values
                    .chunks(per_batch)
                    .map(|chunk| Rc::new(Int64Array::from(chunk.to_vec())) as ArrayRef)
                    .collect();
                let (groups, keys) = groups_of_batches(&batches);
                let (expected, numbers) = first_rows(values);
                assert_eq!(groups, expected, "{name}, batches of {per_batch}");
                let keys: Vec<Option<i64>> = keys.as_primitive::<Int64Type>().iter().collect();
                assert_eq!(keys, numbers, "{name}, batches of {per_batch}");
            }
        }
        let narrow: Vec<Option<i32>> =
            (0..30_000).map(|n| Some((n * 7_919) % 8_000 - 4_000)).collect();
        let batches: Vec<ArrayRef> = narrow
            .chunks(8_192)
            .map(|chunk| Rc::new(Int32Array::from(chunk.to_vec())) as ArrayRef)
            .collect();
        let (groups, keys) = groups_of_batches(&batches);
        let (expected, numbers) = first_rows(&narrow);
        assert_eq!(groups, expected);
        assert_eq!(keys.as_primitive::<Int32Type>().iter().collect::<Vec<_>>(), numbers);
        let floats: Vec<Option<i64>> = (0..30_000).map(|n| Some((n * 7_919) % 8_000)).collect();
        let batches: Vec<ArrayRef> = floats
            .chunks(8_192)
            .map(|chunk| -> ArrayRef {
                Rc::new(Float64Array::from_iter(chunk.iter().map(|value| value.map(|v| v as f64))))
            })
            .collect();
        let (groups, _) = groups_of_batches(&batches);
        assert_eq!(groups, first_rows(&floats).0);
    }

    #[test]
    fn a_short_text_is_one_word_of_its_bytes_and_zeros() {
        let text = b"abcdefgh";
        for bytes in 0..=WORD_TEXT {
            let mut expected = [0_u8; 8];
            expected[..bytes].copy_from_slice(&text[..bytes]);
            assert_eq!(short_word(&text[..bytes]).to_le_bytes(), expected, "{bytes} bytes");
        }
        // Texts that differ only in zeros at their end are told apart by their length, in their hash too.
        let keyed = Keyed::new(7);
        assert_eq!(short_word(b"a"), short_word(b"a\0"));
        assert_ne!(text_hash(&keyed, b"a"), text_hash(&keyed, b"a\0"));
        let texts: ArrayRef = Rc::new(teseladb_columns::array::BinaryArray::from(vec![
            Some(&b"a"[..]),
            Some(&b"a\0"[..]),
            Some(&b""[..]),
            Some(&b"a"[..]),
            Some(&b"\0"[..]),
            Some(&b"abcdefgh"[..]),
            Some(&b"abcdefghi"[..]),
            Some(&b"abcdefgh"[..]),
        ]));
        let (groups, keys) = groups_of(&[Rc::clone(&texts)]);
        assert_eq!(groups, vec![0, 1, 2, 0, 3, 4, 5, 4]);
        assert_eq!(keys[0].len(), 6);
    }

    #[test]
    fn a_key_of_any_length_is_copied_whole_and_filled_with_zeros() {
        let key: Vec<u8> = (1..=40).collect();
        for bytes in 0..=INLINE_BYTES {
            let inline = inline_key(&key, bytes);
            assert_eq!(&inline[..bytes], &key[..bytes], "{bytes} bytes");
            assert!(inline[bytes..].iter().all(|byte| *byte == 0), "{bytes} bytes");
        }
    }

    #[test]
    fn positive_and_negative_zero_fall_into_one_group_kept_as_positive_zero() {
        let zeros: ArrayRef = Rc::new(Float64Array::from(vec![0.0, -0.0, 0.0, 1.0]));
        let (groups, keys) = groups_of(&[zeros]);
        assert_eq!(groups, vec![0, 0, 0, 1]);
        let first = keys[0].as_primitive::<Float64Type>().value(0);
        assert!(first == 0.0 && first.is_sign_positive());
    }

    #[test]
    fn lists_that_differ_only_in_the_sign_of_a_zero_fall_into_one_group() {
        let lists: ArrayRef = Rc::new(ListArray::from_iter_primitive::<Float64Type, _, _>(vec![
            Some(vec![Some(0.0)]),
            Some(vec![Some(-0.0)]),
        ]));
        let (groups, _) = groups_of(&[lists]);
        assert_eq!(groups, vec![0, 0]);
    }
}
