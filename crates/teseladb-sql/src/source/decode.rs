//! The batches of a scan: a column block cell by cell, a document against the schema.
//!
//! A subdocument is a `Struct` built field by field, from the document or from the columns of its nested paths. In
//! both it is NULL when none of the schema's fields below it holds a value, so a batch is the same whichever way its
//! rows came: a column block does not say whether a document held a subdocument with none of those fields.

use std::fmt;
use std::rc::Rc;

use teseladb_bson::{Decimal, RawDoc, RawValue, types};
use teseladb_columns::array::{
    ArrayRef, BinaryBuilder, BooleanArray, Decimal128Array, FixedSizeBinaryArray, Float64Array,
    Int64Array, ListArray, RecordBatch, RecordBatchOptions, StringArray, StructArray,
    TimestampMillisecondArray,
};
use teseladb_columns::buffer::{NullBuffer, NullBufferBuilder, OffsetBuffer, ScalarBuffer};
use teseladb_columns::datatypes::{DataType, Field, FieldRef, Fields, Schema, SchemaRef};
use teseladb_keys::columns::{ColumnsView, FixedCells, TextCells};

use super::vector::Vectors;
use super::{Marks, leaf_paths};
use crate::schema::DOC_COLUMN;

/// Why a piece of a scan cannot become a batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceError {
    /// A column block was given for a projection with `_doc`: the scan should have read documents.
    WholeDocument,
    /// A column block keeps no column for this field or nested path: the scan should have read documents.
    NoColumn(String),
    /// A document's bytes are not BSON.
    BadDocument,
    /// The arrays do not make a batch of the schema.
    Batch(String),
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WholeDocument => write!(f, "a column block has no whole document"),
            Self::NoColumn(name) => write!(f, "a column block has no column for {name:?}"),
            Self::BadDocument => write!(f, "a stored document is not BSON"),
            Self::Batch(why) => write!(f, "the rows do not make a batch: {why}"),
        }
    }
}

impl std::error::Error for SourceError {}

/// The numbers of a column gathered for a batch, as its array keeps them: the value of each row, a zero for a row
/// without one, and which rows have none. A block whose rows all have a value adds them one after another, and marks
/// nothing.
#[derive(Debug)]
struct Numbers<T> {
    values: Vec<T>,
    nulls: NullBufferBuilder,
}

impl<T: Copy + Default> Numbers<T> {
    fn new() -> Self {
        Self { values: Vec::new(), nulls: NullBufferBuilder::new(0) }
    }

    /// Adds the value of a row, or its lack of one.
    fn add(&mut self, value: Option<T>) {
        match value {
            Some(value) => {
                self.values.push(value);
                self.nulls.append_non_null();
            }
            None => {
                self.values.push(T::default());
                self.nulls.append_null();
            }
        }
    }

    /// Records a converted value.
    fn record(&mut self, converted: Option<T>, present: bool) -> Pushed {
        self.add(converted);
        Pushed::of(converted.is_some(), present)
    }

    /// The values and the rows without one, as an array takes them.
    fn finish(mut self) -> (ScalarBuffer<T>, Option<NullBuffer>)
    where
        T: teseladb_columns::buffer::ArrowNativeType,
    {
        let nulls = self.nulls.finish();
        (ScalarBuffer::from(self.values), nulls)
    }
}

/// The values of one column gathered for a batch.
#[derive(Debug)]
enum Values {
    Int64(Numbers<i64>),
    Float64(Numbers<f64>),
    /// Texts, appended to one buffer.
    /// The bytes of each text, one after another: their UTF-8 is checked once, when they become an array.
    Utf8(BinaryBuilder),
    Boolean(Vec<Option<bool>>),
    Timestamp(Numbers<i64>),
    ObjectId(Vec<Option<[u8; 12]>>),
    /// Binaries, appended to one buffer.
    Binary(BinaryBuilder),
    /// Decimals at the column's precision and scale.
    Decimal {
        values: Vec<Option<i128>>,
        precision: u8,
        scale: i8,
    },
    /// A subdocument: its fields, the values of each and whether each row holds one.
    Struct {
        fields: Fields,
        children: Vec<Values>,
        valid: Vec<bool>,
    },
    /// An array of `element`s, kept as the bytes BSON stores it in until the batch is made.
    List {
        element: FieldRef,
        arrays: Vec<Option<Vec<u8>>>,
    },
    /// The whole document, its bytes appended to one buffer.
    Doc(BinaryBuilder),
    /// A vector column, `VECTOR(n)` or `VECTOR` (026 FR-050).
    Vector(Vectors),
}

/// What adding one value did: the values that did not fit, and whether it gave a value that is not NULL.
#[derive(Debug, Clone, Copy, Default)]
struct Pushed {
    mismatches: u64,
    some: bool,
}

impl Pushed {
    const NULL: Pushed = Pushed { mismatches: 0, some: false };

    /// A value converted, or one present that did not convert.
    fn of(converted: bool, present: bool) -> Self {
        Pushed { mismatches: u64::from(present && !converted), some: converted }
    }
}

/// Turns the pieces of a scan into a batch of the projected columns.
#[derive(Debug)]
pub struct BatchDecoder {
    schema: SchemaRef,
    columns: Vec<Values>,
    /// For each column, the keys of the nested paths of its leaves in a column block, in their order; `None` for a
    /// column a block cannot give (the whole document, an array, a subdocument too deep).
    paths: Vec<Option<Vec<String>>>,
    rows: usize,
    mismatches: u64,
}

impl BatchDecoder {
    /// A decoder of the columns `projection` (indexes into `schema`; none is all of them).
    pub fn new(schema: SchemaRef, projection: Option<&[usize]>) -> Self {
        let schema = match projection {
            Some(indexes) => Rc::new(Schema::new(
                indexes.iter().map(|&i| schema.field(i).clone()).collect::<Vec<_>>(),
            )),
            None => schema,
        };
        let columns = schema.fields().iter().map(column_values).collect();
        let paths = schema
            .fields()
            .iter()
            .map(|field| {
                let mut paths = Vec::new();
                let served = field.name() != DOC_COLUMN
                    && leaf_paths(field, &mut vec![field.name().as_str()], &mut paths);
                served.then_some(paths)
            })
            .collect();
        Self { schema, columns, paths, rows: 0, mismatches: 0 }
    }

    /// The values that did not fit their column so far.
    pub fn mismatches(&self) -> u64 {
        self.mismatches
    }

    /// The rows gathered so far.
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Adds a document, validated whole first and then read against the schema: the way of any document the node did
    /// not store itself (an archive's file, a row another node sent).
    ///
    /// # Errors
    ///
    /// [`SourceError::BadDocument`] for bytes that are not a document.
    pub fn push_row(&mut self, document: &[u8]) -> Result<(), SourceError> {
        let doc = RawDoc::from_bytes(document).map_err(|_| SourceError::BadDocument)?;
        self.push_doc(&doc, document);
        Ok(())
    }

    /// Adds a document the node stored itself (the BSON of a stored value: validated when it was written and kept
    /// since under the storage's checksums), read against the schema with only its frame checked, as
    /// [`RawDoc::from_stored`] does. The walk that validates every field before any is read took over 80 % of a
    /// scan's CPU (025 campaign, cycle 1: `read::element`, `from_utf8` of each field name and `read::cstring`).
    /// Bytes that are not BSON may panic when read, so any other document goes through [`BatchDecoder::push_row`].
    ///
    /// # Errors
    ///
    /// [`SourceError::BadDocument`] when the frame does not hold.
    pub fn push_stored_row(&mut self, document: &[u8]) -> Result<(), SourceError> {
        let doc = RawDoc::from_stored(document).map_err(|_| SourceError::BadDocument)?;
        self.push_doc(&doc, document);
        Ok(())
    }

    fn push_doc(&mut self, doc: &RawDoc<'_>, document: &[u8]) {
        for (field, values) in self.schema.fields().iter().zip(self.columns.iter_mut()) {
            if let Values::Doc(docs) = values {
                docs.append_value(document);
                continue;
            }
            self.mismatches += push(values, field_of(doc, field.name())).mismatches;
        }
        self.rows += 1;
    }

    /// Adds the documents of a column block, cell by cell, without reading the documents. A subdocument comes from
    /// the columns of its nested paths.
    pub fn push_columns(&mut self, view: &ColumnsView<'_>) -> Result<(), SourceError> {
        // Every column is checked before any is added, so a refused block leaves the decoder as it was.
        for (field, paths) in self.schema.fields().iter().zip(&self.paths) {
            let Some(paths) = paths else {
                return Err(match field.name() == DOC_COLUMN {
                    true => SourceError::WholeDocument,
                    false => SourceError::NoColumn(field.name().clone()),
                });
            };
            if let Some(path) = paths.iter().find(|path| view.cells(path).is_none()) {
                return Err(SourceError::NoColumn(path.replace('\0', ".")));
            }
        }
        let columns = self.schema.fields().iter().zip(self.columns.iter_mut()).zip(&self.paths);
        for ((field, values), paths) in columns {
            let mut keys = paths.iter().flatten();
            push_cells(values, field, &mut keys, view, &mut self.mismatches, None);
        }
        self.rows += view.docs();
        Ok(())
    }

    /// Whether every column the decoder fills is read in `view` at the place of each document, without a walk
    /// over the values before it: numbers of one fixed width, and texts kept as plain buffers. Of such a block
    /// [`BatchDecoder::push_columns_where`] costs what the documents kept cost; of another it walks a whole column
    /// for one value, which costs more than the arrays of the whole block (`scan_floor`: 20.6 ns a row against
    /// 5.3 ns), and a scan gives it whole.
    #[must_use]
    pub fn reads_at_place(&self, view: &ColumnsView<'_>) -> bool {
        let text = |field: &FieldRef| matches!(field.data_type(), DataType::Utf8);
        let columns = || {
            let keys =
                self.paths.iter().map(|paths| paths.as_ref().and_then(|paths| paths.first()));
            self.schema.fields().iter().zip(keys)
        };
        // The texts first: how the block keeps them is known without a look at them, and whether the numbers of
        // a column are all of one width takes a look at each.
        columns()
            .filter(|(field, _)| text(field))
            .all(|(_, key)| key.is_some_and(|key| view.places_texts(key)))
            && columns()
                .filter(|(field, _)| !text(field))
                .all(|(_, key)| key.is_some_and(|key| view.fixed(key).is_some()))
    }

    /// Adds the documents of a column block that `keep` marks, in their order, cell by cell: what a scan gives of a
    /// block when the statement's filter, asked of its cells, ruled most of its documents out
    /// ([`super::CellFilter`]). With a column of subdocuments it adds every document, as
    /// [`BatchDecoder::push_columns`] does: the plan's filter rules the others out.
    ///
    /// # Errors
    ///
    /// Those of [`BatchDecoder::push_columns`].
    pub fn push_columns_where(
        &mut self,
        view: &ColumnsView<'_>,
        keep: &Marks,
    ) -> Result<(), SourceError> {
        let nested = |field: &FieldRef| matches!(field.data_type(), DataType::Struct(_));
        if self.schema.fields().iter().any(nested) {
            return self.push_columns(view);
        }
        // Every column is checked before any is added, so a refused block leaves the decoder as it was.
        let mut keys = Vec::with_capacity(self.paths.len());
        for (field, paths) in self.schema.fields().iter().zip(&self.paths) {
            let Some(key) = paths.as_ref().and_then(|paths| paths.first()) else {
                return Err(match field.name() == DOC_COLUMN {
                    true => SourceError::WholeDocument,
                    false => SourceError::NoColumn(field.name().clone()),
                });
            };
            if view.cells(key).is_none() {
                return Err(SourceError::NoColumn(key.replace('\0', ".")));
            }
            keys.push(key);
        }
        for (values, key) in self.columns.iter_mut().zip(keys) {
            // Each value kept is read at its place, without a look at the others, where the block keeps the
            // column so; a column kept another way is walked whole.
            if let Some(fixed) = view.fixed(key) {
                for row in keep.rows() {
                    self.mismatches += push(values, fixed.cell(row)).mismatches;
                }
                continue;
            }
            if let Some(texts) = view.texts(key).filter(|texts| texts.buffers().is_some()) {
                for row in keep.rows() {
                    let text = texts.cell(row).and_then(|text| std::str::from_utf8(text).ok());
                    self.mismatches += push(values, text.map(RawValue::String)).mismatches;
                }
                continue;
            }
            let cells = view.cells(key).into_iter().flatten();
            for (cell, _) in cells.zip(0..).filter(|(_, row)| keep.keeps(*row)) {
                self.mismatches += push(values, cell).mismatches;
            }
        }
        self.rows += keep.kept();
        Ok(())
    }

    /// The batch of the rows gathered; the decoder starts again empty.
    pub fn finish(&mut self) -> Result<RecordBatch, SourceError> {
        let fields: Vec<FieldRef> = self.schema.fields().iter().cloned().collect();
        let mut arrays = Vec::with_capacity(fields.len());
        for (field, values) in fields.iter().zip(self.columns.iter_mut()) {
            // The batch after this one starts with the room this one took: a scan gives batches of as many
            // documents one after another, and each grew its buffers from nothing, a copy at every doubling.
            let next = with_room(column_values(field), self.rows, text_bytes(values));
            let taken = std::mem::replace(values, next);
            arrays.push(array_of(field.data_type(), taken, &mut self.mismatches)?);
        }
        let options = RecordBatchOptions::new().with_row_count(Some(self.rows));
        self.rows = 0;
        RecordBatch::try_new_with_options(Rc::clone(&self.schema), arrays, &options)
            .map_err(|e| SourceError::Batch(e.to_string()))
    }
}

/// The bytes of the texts, the binaries or the documents `values` holds; none for the other columns.
fn text_bytes(values: &Values) -> usize {
    match values {
        Values::Utf8(bytes) | Values::Binary(bytes) | Values::Doc(bytes) => {
            bytes.values_slice().len()
        }
        _ => 0,
    }
}

/// The empty column `values` with room for `rows` values, and `bytes` bytes when it is of texts, binaries or
/// documents: the columns of numbers and of bytes, which a scan fills block after block.
fn with_room(mut values: Values, rows: usize, bytes: usize) -> Values {
    match &mut values {
        Values::Int64(numbers) | Values::Timestamp(numbers) => numbers.values.reserve(rows),
        Values::Float64(numbers) => numbers.values.reserve(rows),
        Values::Utf8(builder) | Values::Binary(builder) | Values::Doc(builder) => {
            *builder = BinaryBuilder::with_capacity(rows, bytes);
        }
        _ => {}
    }
    values
}

/// Marks in `some`, when a column above asks, that document `row` got a value that is not NULL.
fn mark(some: &mut Option<&mut [bool]>, row: usize) {
    if let Some(some) = some {
        some[row] = true;
    }
}

/// Adds the cells of `field` for each document of `view`; `keys` gives the key of the path of each leaf, in their
/// order. The columns were checked to be there. A subdocument above asks, in `some`, which documents got a value
/// that is not NULL from any of its fields.
fn push_cells<'a>(
    values: &mut Values,
    field: &Field,
    keys: &mut impl Iterator<Item = &'a String>,
    view: &ColumnsView<'_>,
    mismatches: &mut u64,
    mut some: Option<&mut [bool]>,
) {
    if let (Values::Struct { children, valid, .. }, DataType::Struct(fields)) =
        (&mut *values, field.data_type())
    {
        let mut any = vec![false; view.docs()];
        for (child, child_field) in children.iter_mut().zip(fields.iter()) {
            push_cells(child, child_field, keys, view, mismatches, Some(&mut any));
        }
        valid.extend_from_slice(&any);
        if let Some(some) = some {
            some.iter_mut().zip(&any).for_each(|(above, one)| *above |= *one);
        }
        return;
    }
    let Some(key) = keys.next() else { return };
    // A column of one fixed-width type is read at its stride, without reading each element.
    if view.fixed(key).is_some_and(|fixed| push_fixed(values, &fixed, &mut some)) {
        return;
    }
    // A column of texts is copied by its lengths, without reading each text as an element.
    if matches!(values, Values::Utf8(_))
        && view.texts(key).is_some_and(|texts| push_texts(values, &texts, &mut some))
    {
        return;
    }
    for (row, cell) in view.cells(key).into_iter().flatten().enumerate() {
        let pushed = push(values, cell);
        *mismatches += pushed.mismatches;
        if pushed.some {
            mark(&mut some, row);
        }
    }
}

/// Adds a block's column of one fixed-width type to `values`, when its type is one the column takes as it is (a
/// double, an integer, a date; an integer into a double as [`float64_of`] converts it): each value comes from its
/// bytes, at the column's stride, and goes to its place in the column's array. A block whose documents all have a
/// value adds them without looking at each. False when the column's values need the conversion of [`push`], which
/// then reads them one by one.
fn push_fixed(values: &mut Values, fixed: &FixedCells<'_>, some: &mut Option<&mut [bool]>) -> bool {
    /// The value of the `N` bytes `bytes`, which the block's column says each of its values has.
    fn of<T, const N: usize>(bytes: &[u8], read: impl Fn([u8; N]) -> T) -> T {
        read(bytes.try_into().expect("a value of the width of its column"))
    }
    fn fill<T: Copy + Default, const N: usize>(
        out: &mut Numbers<T>,
        fixed: &FixedCells<'_>,
        some: &mut Option<&mut [bool]>,
        read: impl Fn([u8; N]) -> T,
    ) {
        let docs = fixed.docs();
        if fixed.held() == docs {
            // Kept as a plain buffer, the values are `N` bytes after `N` bytes: they go to the array in a loop
            // with nothing for each but its conversion. Taken as slices at the stride the column says, each was
            // cut, checked to be of `N` bytes and pushed: with the columns' growth, 10 % of the CPU of a scan of
            // ten million rows of three columns (025 campaign, profiled pass `o9-all`).
            match fixed.buffer().map(<[u8]>::as_chunks::<N>) {
                Some((values, [])) if values.len() == docs => {
                    out.values.extend(values.iter().map(|bytes| read(*bytes)));
                }
                _ => {
                    read_one_by_one(docs);
                    out.values.extend(fixed.values().map(|bytes| of(bytes, &read)));
                }
            }
            out.nulls.append_n_non_nulls(docs);
            if let Some(some) = some {
                some[..docs].fill(true);
            }
            return;
        }
        read_one_by_one(docs);
        let mut held = fixed.values();
        out.values.reserve(docs);
        for row in 0..docs {
            let value =
                fixed.holds(row).then(|| held.next().map(|bytes| of(bytes, &read))).flatten();
            if value.is_some() {
                mark(some, row);
            }
            out.add(value);
        }
    }
    match (values, fixed.kind()) {
        (Values::Float64(v), types::DOUBLE) => fill(v, fixed, some, f64::from_le_bytes),
        (Values::Float64(v), types::INT64) => {
            fill(v, fixed, some, |b: [u8; 8]| i64::from_le_bytes(b) as f64);
        }
        (Values::Float64(v), types::INT32) => {
            fill(v, fixed, some, |b: [u8; 4]| f64::from(i32::from_le_bytes(b)));
        }
        (Values::Int64(v), types::INT64) => fill(v, fixed, some, i64::from_le_bytes),
        (Values::Int64(v), types::INT32) => {
            fill(v, fixed, some, |b: [u8; 4]| i64::from(i32::from_le_bytes(b)));
        }
        (Values::Timestamp(v), types::DATE_TIME) => fill(v, fixed, some, i64::from_le_bytes),
        _ => return false,
    }
    true
}

#[cfg(test)]
thread_local! {
    /// The values of columns of one width this thread's decoders read one by one ([`read_one_by_one`]).
    static READ_ONE_BY_ONE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts, in the tests, the values of a column of one width read one by one, each cut at the column's stride.
#[inline]
fn read_one_by_one(_values: usize) {
    #[cfg(test)]
    READ_ONE_BY_ONE.with(|values| values.set(values.get() + _values as u64));
}

/// The values of columns of one width this thread's decoders read one by one, since it was last asked.
#[cfg(test)]
pub(crate) fn values_read_one_by_one() -> u64 {
    READ_ONE_BY_ONE.with(|values| values.replace(0))
}

/// Adds a block's column of texts to a column of text: the bytes of each text copied one after another, as the
/// block keeps them. False when the column is not of text.
fn push_texts(values: &mut Values, texts: &TextCells<'_>, some: &mut Option<&mut [bool]>) -> bool {
    let Values::Utf8(out) = values else { return false };
    // Plain buffers of a column every document holds: its bytes and its ends go to the array as they are.
    if let Some((ends, start, bytes)) = texts.buffers()
        && ends.len() == texts.docs() * 4
    {
        out.append_values_ending(bytes, ends, start);
        if let Some(some) = some {
            some[..texts.docs()].fill(true);
        }
        return true;
    }
    let mut held = texts.values();
    for row in 0..texts.docs() {
        match texts.holds(row).then(|| held.next()).flatten() {
            Some(text) => {
                out.append_value(text);
                mark(some, row);
            }
            None => out.append_null(),
        }
    }
    true
}

/// The values of a top-level column.
fn column_values(field: &FieldRef) -> Values {
    if field.name() == DOC_COLUMN {
        return Values::Doc(BinaryBuilder::new());
    }
    values_for(field.data_type())
}

fn values_for(data_type: &DataType) -> Values {
    if let Some(vectors) = Vectors::of(data_type) {
        return Values::Vector(vectors);
    }
    match data_type {
        DataType::Int64 => Values::Int64(Numbers::new()),
        DataType::Float64 => Values::Float64(Numbers::new()),
        DataType::Boolean => Values::Boolean(Vec::new()),
        DataType::Timestamp(_, _) => Values::Timestamp(Numbers::new()),
        DataType::FixedSizeBinary(_) => Values::ObjectId(Vec::new()),
        DataType::Binary => Values::Binary(BinaryBuilder::new()),
        DataType::Decimal128(precision, scale) => {
            Values::Decimal { values: Vec::new(), precision: *precision, scale: *scale }
        }
        DataType::Struct(fields) => Values::Struct {
            fields: fields.clone(),
            children: fields.iter().map(|f| values_for(f.data_type())).collect(),
            valid: Vec::new(),
        },
        DataType::List(element) => Values::List { element: Rc::clone(element), arrays: Vec::new() },
        _ => Values::Utf8(BinaryBuilder::new()),
    }
}

/// Adds a value to its column. A missing field and a null are NULL and fit.
fn push(values: &mut Values, value: Option<RawValue<'_>>) -> Pushed {
    let value = match value {
        None | Some(RawValue::Null | RawValue::Undefined) => None,
        Some(value) => Some(value),
    };
    let present = value.is_some();
    match (values, value) {
        (Values::Doc(_), _) => Pushed::NULL,
        (Values::Vector(vectors), value) => Pushed::of(vectors.push(value), present),
        (Values::Struct { fields, children, valid }, value) => {
            let doc = match value {
                Some(RawValue::Document(doc)) => Some(doc),
                _ => None,
            };
            let mut pushed =
                Pushed { mismatches: u64::from(present && doc.is_none()), some: false };
            for (child, field) in children.iter_mut().zip(fields.iter()) {
                let one = push(child, doc.and_then(|d| field_of(&d, field.name())));
                pushed.mismatches += one.mismatches;
                pushed.some |= one.some;
            }
            valid.push(pushed.some);
            pushed
        }
        (Values::List { arrays, .. }, value) => {
            let array = match value {
                Some(RawValue::Array(array)) => Some(array.as_doc().as_bytes().to_vec()),
                _ => None,
            };
            let pushed = Pushed::of(array.is_some(), present);
            arrays.push(array);
            pushed
        }
        (Values::Int64(v), value) => v.record(value.and_then(int64_of), present),
        (Values::Float64(v), value) => v.record(value.and_then(float64_of), present),
        (Values::Utf8(v), value) => push_text(v, value),
        (Values::Boolean(v), value) => record(v, value.and_then(|x| bool_of(&x)), present),
        (Values::Timestamp(v), value) => v.record(value.and_then(|x| date_of(&x)), present),
        (Values::ObjectId(v), value) => record(v, value.and_then(|x| object_id_of(&x)), present),
        (Values::Binary(v), value) => match value {
            Some(RawValue::Binary { bytes, .. }) => {
                v.append_value(bytes);
                Pushed::of(true, true)
            }
            _ => {
                v.append_null();
                Pushed::of(false, present)
            }
        },
        (Values::Decimal { values, scale, .. }, value) => {
            record(values, value.and_then(|x| decimal_of(&x, *scale)), present)
        }
    }
}

/// The first field of `doc` named `name`. A name with a dot is a name, as the column block keeps it, never a path into
/// a subdocument: `{"a.b": 1, a: {b: 2}}` gives 1 for the column `a.b` whichever way its rows come.
fn field_of<'a>(doc: &RawDoc<'a>, name: &str) -> Option<RawValue<'a>> {
    doc.field_at(name).map(|(_, value)| value)
}

/// Records a converted value.
fn record<T>(values: &mut Vec<Option<T>>, converted: Option<T>, present: bool) -> Pushed {
    let pushed = Pushed::of(converted.is_some(), present);
    values.push(converted);
    pushed
}

/// Appends a text, or the text of a number, to a text column.
fn push_text(texts: &mut BinaryBuilder, value: Option<RawValue<'_>>) -> Pushed {
    match value {
        Some(RawValue::String(v)) => texts.append_value(v),
        Some(RawValue::Int32(v)) => texts.append_value(v.to_string()),
        Some(RawValue::Int64(v)) => texts.append_value(v.to_string()),
        Some(RawValue::Double(v)) => texts.append_value(v.to_string()),
        Some(RawValue::Decimal128(v)) => texts.append_value(v.to_string()),
        other => {
            texts.append_null();
            return Pushed::of(false, other.is_some());
        }
    }
    Pushed::of(true, true)
}

fn int64_of(value: RawValue<'_>) -> Option<i64> {
    match value {
        RawValue::Int32(v) => Some(i64::from(v)),
        RawValue::Int64(v) => Some(v),
        _ => None,
    }
}

fn float64_of(value: RawValue<'_>) -> Option<f64> {
    match value {
        RawValue::Double(v) => Some(v),
        RawValue::Int32(v) => Some(f64::from(v)),
        RawValue::Int64(v) => Some(v as f64),
        // A column of numbers of several types is a double (contracts/schema-catalog.md), a decimal among them:
        // the nearest double to its value.
        RawValue::Decimal128(v) => v.to_string().parse::<f64>().ok(),
        _ => None,
    }
}

fn bool_of(value: &RawValue<'_>) -> Option<bool> {
    match value {
        RawValue::Boolean(v) => Some(*v),
        _ => None,
    }
}

fn date_of(value: &RawValue<'_>) -> Option<i64> {
    match value {
        RawValue::DateTime(v) => Some(*v),
        _ => None,
    }
}

fn object_id_of(value: &RawValue<'_>) -> Option<[u8; 12]> {
    match value {
        RawValue::ObjectId(v) => Some(*v),
        _ => None,
    }
}

fn decimal_of(value: &RawValue<'_>, scale: i8) -> Option<i128> {
    match value {
        // A decimal is its coefficient by a power of ten, read from its bits: no text of it is written and
        // read back, which took some hundreds of nanoseconds a value.
        RawValue::Decimal128(v) => match v.classify() {
            Decimal::Finite { negative, coefficient, exponent } => {
                let digits = at_scale(i128::try_from(coefficient).ok()?, exponent, scale)?;
                Some(if negative { -digits } else { digits })
            }
            Decimal::NaN | Decimal::Infinity { .. } => None,
        },
        RawValue::Int32(v) => at_scale(i128::from(*v), 0, scale),
        RawValue::Int64(v) => at_scale(i128::from(*v), 0, scale),
        _ => None,
    }
}

/// `digits · 10^exponent` as the digits of a decimal at `scale`, those the text of the number gives: `None` when
/// it has more decimal places than the scale or is too large.
fn at_scale(digits: i128, exponent: i32, scale: i8) -> Option<i128> {
    let shift = i32::from(scale) + exponent;
    if shift >= 0 {
        digits.checked_mul(10_i128.checked_pow(u32::try_from(shift).ok()?)?)
    } else {
        let divisor = 10_i128.checked_pow(u32::try_from(-shift).ok()?)?;
        (digits % divisor == 0).then_some(digits / divisor)
    }
}

/// The digits of a decimal text at `scale`: `None` when it has more decimal places than the scale (a value that
/// does not fit), is not finite or is too large. What a decimal read from its bits is checked against.
#[cfg(test)]
fn scaled(text: &str, scale: i8) -> Option<i128> {
    let (mantissa, exponent) = match text.find(['E', 'e']) {
        Some(at) => (&text[..at], text[at + 1..].parse::<i32>().ok()?),
        None => (text, 0),
    };
    let (negative, digits) = match mantissa.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, mantissa.strip_prefix('+').unwrap_or(mantissa)),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    if whole.is_empty() && fraction.is_empty()
        || !(whole.chars().chain(fraction.chars()).all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    let mut value: i128 = 0;
    for c in whole.chars().chain(fraction.chars()) {
        value = value.checked_mul(10)?.checked_add(i128::from(c as u8 - b'0'))?;
    }
    // The value is `value · 10^(exponent − fraction digits)`; at the scale, `· 10^shift`.
    let shift = i32::from(scale) + exponent - i32::try_from(fraction.len()).ok()?;
    let value = if shift >= 0 {
        value.checked_mul(10_i128.checked_pow(u32::try_from(shift).ok()?)?)?
    } else {
        let divisor = 10_i128.checked_pow(u32::try_from(-shift).ok()?)?;
        (value % divisor == 0).then_some(value / divisor)?
    };
    Some(if negative { -value } else { value })
}

/// The array of a column's values.
fn array_of(
    data_type: &DataType,
    values: Values,
    mismatches: &mut u64,
) -> Result<ArrayRef, SourceError> {
    let batch = |e: teseladb_columns::error::ArrowError| SourceError::Batch(e.to_string());
    Ok(match values {
        Values::Int64(v) => {
            let (values, nulls) = v.finish();
            Rc::new(Int64Array::new(values, nulls))
        }
        Values::Float64(v) => {
            let (values, nulls) = v.finish();
            Rc::new(Float64Array::new(values, nulls))
        }
        // The texts came as bytes, a block's without a check each: all of them are checked here, at once.
        Values::Utf8(mut v) => Rc::new(StringArray::try_from_binary(v.finish()).map_err(batch)?),
        Values::Boolean(v) => Rc::new(BooleanArray::from(v)),
        Values::Timestamp(v) => {
            let (values, nulls) = v.finish();
            let array = TimestampMillisecondArray::new(values, nulls);
            Rc::new(match data_type {
                DataType::Timestamp(_, Some(zone)) => array.with_timezone(zone.clone()),
                _ => array,
            })
        }
        Values::ObjectId(v) => {
            let size = match data_type {
                DataType::FixedSizeBinary(size) => *size,
                _ => 12,
            };
            let array = FixedSizeBinaryArray::try_from_sparse_iter_with_size(v.into_iter(), size);
            Rc::new(array.map_err(batch)?)
        }
        Values::Binary(mut v) | Values::Doc(mut v) => Rc::new(v.finish()),
        Values::Decimal { values, precision, scale } => Rc::new(
            Decimal128Array::from(values)
                .with_precision_and_scale(precision, scale)
                .map_err(batch)?,
        ),
        Values::Struct { fields, children, valid } => {
            let mut arrays = Vec::with_capacity(fields.len());
            for (child, field) in children.into_iter().zip(fields.iter()) {
                arrays.push(array_of(field.data_type(), child, mismatches)?);
            }
            // The length is given: a subdocument whose fields have no column has no child to take it from.
            let len = valid.len();
            let nulls = Some(NullBuffer::from(valid));
            let array =
                StructArray::try_new_with_length(fields, arrays, nulls, len).map_err(batch)?;
            Rc::new(array)
        }
        Values::List { element, arrays } => list_array(&element, &arrays, mismatches)?,
        Values::Vector(mut vectors) => vectors.finish(),
    })
}

/// The array of arrays (a `List` of `element`s), each given as the document BSON stores it in.
fn list_array(
    element: &FieldRef,
    arrays: &[Option<Vec<u8>>],
    mismatches: &mut u64,
) -> Result<ArrayRef, SourceError> {
    let mut values = values_for(element.data_type());
    let mut offsets = Vec::with_capacity(arrays.len() + 1);
    offsets.push(0_i32);
    let mut count = 0_i32;
    for bytes in arrays {
        let doc = bytes.as_deref().and_then(|b| RawDoc::from_bytes(b).ok());
        for (_, value) in doc.iter().flat_map(|d| d.iter()) {
            *mismatches += push(&mut values, Some(value)).mismatches;
            count += 1;
        }
        offsets.push(count);
    }
    let child = array_of(element.data_type(), values, mismatches)?;
    let nulls = NullBuffer::from(arrays.iter().map(Option::is_some).collect::<Vec<_>>());
    let offsets = OffsetBuffer::new(ScalarBuffer::from(offsets));
    let array = ListArray::try_new(Rc::clone(element), offsets, child, Some(nulls))
        .map_err(|e| SourceError::Batch(e.to_string()))?;
    Ok(Rc::new(array))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    /// The numbers of a column kept as a plain buffer go to their array without a cut for each: whole numbers of
    /// 64 bits and of 32, doubles, whole numbers read as doubles and instants, of a whole block and of a part of
    /// one. The arrays are those of the same documents kept as elements, whose values are read one by one, as
    /// are those of a column that not every document holds.
    #[test]
    fn the_numbers_of_a_plain_buffer_are_not_read_one_by_one() {
        use teseladb_bson::{Document, RawDoc, Value};
        use teseladb_columns::array::{Float64Array, Int64Array};
        use teseladb_columns::datatypes::TimeUnit;
        use teseladb_keys::columns::{ColumnsBuilder, Pieces};

        const DOCS: usize = 300;
        let schema: SchemaRef = Rc::new(Schema::new(vec![
            Field::new("n", DataType::Int64, true),
            Field::new("small", DataType::Int64, true),
            Field::new("amount", DataType::Float64, true),
            Field::new("whole", DataType::Float64, true),
            Field::new("at", DataType::Timestamp(TimeUnit::Millisecond, Some("UTC".into())), true),
        ]));
        // The block of the documents, each with its five values, or without an amount for one in five.
        let block = |pieces: Pieces, sparse: bool| {
            let mut builder = ColumnsBuilder::with_pieces(pieces);
            for n in 0..DOCS as i64 {
                let mut document = Document::new()
                    .with("n", n - 100)
                    .with("small", Value::Int32(7 - n as i32))
                    .with("whole", n * 3)
                    .with("at", Value::DateTime(1_700_000_000_000 + n));
                if !sparse || n % 5 != 0 {
                    document = document.with("amount", n as f64 / 4.0);
                }
                let bytes = document.to_bytes().expect("a document");
                builder.add(RawDoc::from_bytes(&bytes).expect("a document that reads"));
            }
            builder.finish().expect("a column block")
        };
        // The batch of the documents `rows` of a block, and the values read one by one to make it.
        let decoded = |payload: &[u8], rows: std::ops::Range<usize>| {
            let view = ColumnsView::parse(payload).expect("a block").rows(rows);
            let mut decoder = BatchDecoder::new(Rc::clone(&schema), None);
            values_read_one_by_one();
            decoder.push_columns(&view).expect("columns for every field");
            let read = values_read_one_by_one();
            (decoder.finish().expect("a batch"), read)
        };
        let plain = Pieces { typed: true, ..Pieces::NONE };
        let (whole, read) = decoded(&block(plain, false), 0..DOCS);
        assert_eq!(read, 0, "values of plain buffers read one by one");
        let (elements, read) = decoded(&block(Pieces::NONE, false), 0..DOCS);
        assert_eq!(read, 5 * DOCS as u64, "values kept as elements are read one by one");
        assert_eq!(whole, elements);
        let ints = |column: usize| {
            whole
                .column(column)
                .as_any()
                .downcast_ref::<Int64Array>()
                .expect("whole numbers")
                .value(3)
        };
        let doubles = |column: usize| {
            whole.column(column).as_any().downcast_ref::<Float64Array>().expect("doubles").value(3)
        };
        assert_eq!((ints(0), ints(1), doubles(2), doubles(3)), (-97, 4, 0.75, 9.0));
        // A part of a block: its values are those of its documents.
        let (part, read) = decoded(&block(plain, false), 37..200);
        assert_eq!(read, 0);
        assert_eq!(part, elements.slice(37, 163));
        // A column that not every document holds is read by the documents that do.
        let (sparse, read) = decoded(&block(plain, true), 0..DOCS);
        assert_eq!(read, DOCS as u64, "the values of the column some documents lack");
        assert_eq!(sparse, decoded(&block(Pieces::NONE, true), 0..DOCS).0);
        assert_eq!(sparse.column(2).null_count(), DOCS / 5);
    }

    /// A decimal read from its bits gives the digits its text gives, at every scale: with digits past the scale,
    /// with exponents that write it with an `E`, zeros of either sign and of any exponent, the largest
    /// coefficient, and what is not a number; and a whole number gives those of its text too.
    #[test]
    fn a_decimal_read_from_its_bits_gives_the_digits_of_its_text() {
        use teseladb_bson::Decimal128;

        let coefficients: [u128; 9] = [
            0,
            1,
            5,
            120,
            999,
            1_234_567,
            100_000_000_000_000_000_000,
            9_999_999_999_999_999_999_999_999_999_999_999,
            1_000_000_000_000_000_000_000_000_000_000_000,
        ];
        let exponents = [-6176, -40, -34, -7, -6, -3, -2, -1, 0, 1, 2, 5, 20, 38, 39, 6111];
        let mut checked = 0;
        for coefficient in coefficients {
            for exponent in exponents {
                for negative in [false, true] {
                    let decimal =
                        Decimal128::from_parts(negative, coefficient, exponent).expect("a decimal");
                    for scale in [-3_i8, 0, 2, 6, 18, 38] {
                        let from_bits = decimal_of(&RawValue::Decimal128(decimal), scale);
                        let from_text = scaled(&decimal.to_string(), scale);
                        assert_eq!(from_bits, from_text, "{decimal} at scale {scale}");
                        checked += usize::from(from_bits.is_some());
                    }
                }
            }
        }
        assert!(checked > 200, "{checked} decimals fit their scale");
        for scale in [0_i8, 2] {
            for other in
                [Decimal128::nan(), Decimal128::infinity(false), Decimal128::infinity(true)]
            {
                assert_eq!(decimal_of(&RawValue::Decimal128(other), scale), None, "{other}");
            }
            for whole in [0_i64, 7, -7, i64::MAX, i64::MIN] {
                let from_text = scaled(&whole.to_string(), scale);
                assert_eq!(decimal_of(&RawValue::Int64(whole), scale), from_text, "{whole}");
            }
            for whole in [0_i32, 12, -12, i32::MAX, i32::MIN] {
                let from_text = scaled(&whole.to_string(), scale);
                assert_eq!(decimal_of(&RawValue::Int32(whole), scale), from_text, "{whole}");
            }
        }
    }

    #[test]
    fn a_decimal_text_is_scaled_or_refused_when_it_does_not_fit() {
        assert_eq!(scaled("12.5", 2), Some(1250));
        assert_eq!(scaled("-12.5", 1), Some(-125));
        assert_eq!(scaled("+3E+2", 0), Some(300));
        assert_eq!(scaled("1.25E-1", 3), Some(125));
        // More places than the scale, no digits, a character that is not a digit, an exponent that is not one.
        assert_eq!(scaled("1.25", 1), None);
        assert_eq!(scaled(".", 2), None);
        assert_eq!(scaled("", 2), None);
        assert_eq!(scaled("NaN", 2), None);
        assert_eq!(scaled("1Ex", 2), None);
    }
}
