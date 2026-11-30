//! The check of rows that come from outside this process (another node's exchange frames, a literal of a fragment's
//! specification) before [`RowConverter::convert_rows`] reads them. The decoders of the row format take their rows
//! as well formed and index them without a bound check of their own: a row too short, a block length past its bytes or
//! a union's type id it does not have would stop the process. [`RowConverter::check_row`] walks the bytes each field
//! takes, with every index checked, into every nested type (lists of any kind, maps, structs, dictionaries, run-end
//! encoded arrays, unions), and says whether the row is exactly the fields of the converter.

use super::variable::{
    BLOCK_CONTINUATION, BLOCK_SIZE, MINI_BLOCK_COUNT, MINI_BLOCK_SIZE, NON_EMPTY_SENTINEL,
};
use super::{Codec, RowConverter, SortField};
use crate::schema::{ArrowError, DataType, SortOptions};

impl RowConverter {
    /// Checks that `row` holds exactly one row of this converter's fields, every one of them well formed, before
    /// [`RowConverter::convert_rows`] reads it through a [`super::RowParser`].
    ///
    /// # Errors
    ///
    /// A row shorter or longer than its fields, or a field whose bytes are not one of its values.
    pub fn check_row(&self, row: &[u8]) -> Result<(), ArrowError> {
        if self.exact(row) {
            Ok(())
        } else {
            Err(ArrowError::InvalidArgumentError(format!(
                "a row of {} bytes is not one of the row format's rows for its fields",
                row.len()
            )))
        }
    }

    /// Whether `row` is exactly one row of the fields.
    fn exact(&self, row: &[u8]) -> bool {
        self.walk(row) == Some(row.len())
    }

    /// The bytes the fields take from the start of `row`; `None` when they are not well formed.
    fn walk(&self, row: &[u8]) -> Option<usize> {
        let mut at = 0_usize;
        for (field, codec) in self.fields.iter().zip(&self.codecs) {
            at = at.checked_add(field_len(field, codec, row.get(at..)?)?)?;
        }
        Some(at)
    }
}

/// The bytes one field takes from the start of `row`.
fn field_len(field: &SortField, codec: &Codec, row: &[u8]) -> Option<usize> {
    let options = field.options;
    match codec {
        Codec::Stateless => stateless_len(&field.data_type, options, row),
        // The values' converter, one field.
        Codec::Dictionary(values, _) => values.walk(row),
        // A byte of validity, then the children's rows (also for a null struct: the null row of its children).
        Codec::Struct(children, _) => {
            row.first()?;
            children.walk(&row[1..])?.checked_add(1)
        }
        Codec::List(children) => match &field.data_type {
            DataType::FixedSizeList(_, size) => {
                fixed_size_list_len(children, usize::try_from(*size).ok()?, row)
            }
            _ => items_len(children, options, row),
        },
        // A map is a list of its entries, each a row of the key and the value.
        Codec::Map(entries) => items_len(entries, options, row),
        // One value of the variable encoding that holds a row of the values.
        Codec::RunEndEncoded(values) => {
            let (len, value) = variable_item(row, options)?;
            values.exact(&value?).then_some(len)
        }
        // The type id, then a row of that type's converter.
        Codec::Union(converters, type_ids, _) => {
            let id = *row.first()?;
            let id = i8::from_ne_bytes([if options.descending { !id } else { id }]);
            let index = type_ids.iter().position(|&known| known == id)?;
            converters.get(index)?.walk(&row[1..])?.checked_add(1)
        }
    }
}

/// The bytes of a list (of any kind but fixed size) or a map: each item a value of the variable encoding that holds a
/// row of the children, then a value without bytes (empty or null) that ends the list. A null or empty list is that
/// value alone.
fn items_len(children: &RowConverter, options: SortOptions, row: &[u8]) -> Option<usize> {
    let mut at = 0_usize;
    loop {
        let (len, item) = variable_item(row.get(at..)?, options)?;
        at = at.checked_add(len)?;
        match item {
            None => return Some(at),
            Some(child) if children.exact(&child) => {}
            Some(_) => return None,
        }
    }
}

/// The bytes of a fixed size list: a byte that says it is valid (1), then `size` rows of the children; a null list is
/// its byte alone.
fn fixed_size_list_len(children: &RowConverter, size: usize, row: &[u8]) -> Option<usize> {
    if *row.first()? != 1 {
        return Some(1);
    }
    let mut at = 1_usize;
    for _ in 0..size {
        at = at.checked_add(children.walk(row.get(at..)?)?)?;
    }
    Some(at)
}

/// The bytes a field of a type without codec state takes, as its decoder reads them.
fn stateless_len(data_type: &DataType, options: SortOptions, row: &[u8]) -> Option<usize> {
    let len = match data_type {
        // Two sentinels.
        DataType::Null => 2,
        // Validity and the value.
        DataType::Boolean => 2,
        DataType::FixedSizeBinary(size) => 1 + usize::try_from(*size).ok()?,
        DataType::Binary | DataType::LargeBinary | DataType::BinaryView => {
            variable_item(row, options)?.0
        }
        // The decoder of a text refuses one that is not UTF-8 by stopping the process: it is refused here first.
        DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View => {
            let (len, held) = variable_item(row, options)?;
            if let Some(held) = held {
                std::str::from_utf8(&held).ok()?;
            }
            len
        }
        other => 1 + other.primitive_width()?,
    };
    (row.len() >= len).then_some(len)
}

/// A value of the variable encoding at the start of `row`: the bytes it takes and, unless it is empty or null (one
/// byte), the bytes it holds as its decoder gives them (inverted back for a descending order). Its sentinel, then mini
/// blocks and blocks, each followed by the continuation token or the length it holds, which is never past its block.
fn variable_item(row: &[u8], options: SortOptions) -> Option<(usize, Option<Vec<u8>>)> {
    let (non_empty, continuation) = if options.descending {
        (!NON_EMPTY_SENTINEL, !BLOCK_CONTINUATION)
    } else {
        (NON_EMPTY_SENTINEL, BLOCK_CONTINUATION)
    };
    if *row.first()? != non_empty {
        return Some((1, None));
    }
    let block_len =
        |sentinel: u8| usize::from(if options.descending { !sentinel } else { sentinel });
    let mut held = Vec::new();
    let mut at = 1_usize;
    let mut blocks = 0_usize;
    loop {
        let size = if blocks < MINI_BLOCK_COUNT { MINI_BLOCK_SIZE } else { BLOCK_SIZE };
        let block = row.get(at..at.checked_add(size)?)?;
        let sentinel = *row.get(at + size)?;
        at += size + 1;
        blocks += 1;
        if sentinel == continuation {
            held.extend_from_slice(block);
            continue;
        }
        let len = block_len(sentinel);
        held.extend_from_slice(block.get(..len)?);
        if options.descending {
            held.iter_mut().for_each(|byte| *byte = !*byte);
        }
        return Some((at, Some(held)));
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use super::*;
    use crate::array::{
        ArrayRef, BooleanArray, FixedSizeListArray, Int32Array, Int64Array, ListArray, RunArray,
        StringArray, StructArray, UnionArray,
    };
    use crate::buffer::ScalarBuffer;
    use crate::row::{RowConverter, SortField};
    use crate::schema::{Field, UnionFields};

    fn flat() -> RowConverter {
        RowConverter::new(vec![
            SortField::new(DataType::Int64),
            SortField::new(DataType::Utf8),
            SortField::new_with_options(
                DataType::Boolean,
                SortOptions { descending: true, nulls_first: false },
            ),
        ])
        .expect("a converter")
    }

    fn rows_of(converter: &RowConverter, columns: &[ArrayRef]) -> Vec<Vec<u8>> {
        let rows = converter.convert_columns(columns).expect("rows");
        rows.iter().map(|row| row.data().to_vec()).collect()
    }

    fn flat_rows(converter: &RowConverter) -> Vec<Vec<u8>> {
        let long = "x".repeat(200);
        rows_of(
            converter,
            &[
                Rc::new(Int64Array::from(vec![Some(1), None, Some(-7)])),
                Rc::new(StringArray::from(vec![Some(""), Some(long.as_str()), None])),
                Rc::new(BooleanArray::from(vec![Some(true), None, Some(false)])),
            ],
        )
    }

    /// Every row passes; every row cut short or with a byte more is refused.
    fn whole_rows_pass_and_cut_ones_do_not(converter: &RowConverter, rows: &[Vec<u8>]) {
        assert!(!rows.is_empty());
        for row in rows {
            converter.check_row(row).unwrap_or_else(|e| panic!("{row:?}: {e}"));
            for cut in 0..row.len() {
                assert!(converter.check_row(&row[..cut]).is_err(), "cut at {cut} of {row:?}");
            }
            let mut longer = row.clone();
            longer.push(0);
            assert!(converter.check_row(&longer).is_err(), "{longer:?}");
        }
    }

    #[test]
    fn every_row_the_converter_writes_passes_its_check() {
        let converter = flat();
        for row in flat_rows(&converter) {
            converter.check_row(&row).expect("a row it wrote");
        }
    }

    #[test]
    fn a_row_cut_short_lengthened_or_with_a_block_past_its_bytes_is_refused() {
        let converter = flat();
        whole_rows_pass_and_cut_ones_do_not(&converter, &flat_rows(&converter));
        // A text whose last mini block says it holds more than a mini block.
        let mut row = flat_rows(&converter)[0].clone();
        row[9] = 2;
        row.truncate(10);
        row.extend_from_slice(&[0; MINI_BLOCK_SIZE]);
        row.push(u8::try_from(MINI_BLOCK_SIZE + 1).expect("small"));
        row.extend_from_slice(&[1, 1]);
        assert!(converter.check_row(&row).is_err());
        assert!(converter.check_row(&[]).is_err());
    }

    #[test]
    fn a_text_whose_bytes_are_not_utf8_is_refused_in_either_order() {
        for descending in [false, true] {
            let options = SortOptions { descending, nulls_first: descending };
            let bytes =
                RowConverter::new(vec![SortField::new_with_options(DataType::Binary, options)])
                    .expect("a converter");
            let rows = rows_of(
                &bytes,
                &[Rc::new(crate::array::BinaryArray::from_iter_values([
                    &[0xC3_u8][..],
                    &[b'a'; 40][..],
                ]))],
            );
            for data_type in [DataType::Utf8, DataType::LargeUtf8, DataType::Utf8View] {
                let text = RowConverter::new(vec![SortField::new_with_options(data_type, options)])
                    .expect("a converter");
                assert!(text.check_row(&rows[0]).is_err(), "{rows:?}");
                text.check_row(&rows[1]).expect("bytes that are UTF-8");
            }
        }
    }

    fn texts_list() -> ArrayRef {
        // The state of a partial `array_agg` of texts: a list per group, one null, one empty.
        let values = StringArray::from(vec![
            "a",
            "bb",
            "a long text of more than thirty-two bytes, here",
            "d",
        ]);
        let field = Rc::new(Field::new("item", DataType::Utf8, true));
        let offsets = crate::buffer::OffsetBuffer::new(ScalarBuffer::from(vec![0, 3, 3, 3, 4]));
        let nulls = crate::buffer::NullBuffer::from(vec![true, true, false, true]);
        Rc::new(ListArray::new(field, offsets, Rc::new(values), Some(nulls)))
    }

    #[test]
    fn lists_of_any_order_pass_and_a_malformed_item_or_end_is_refused() {
        for descending in [false, true] {
            let options = SortOptions { descending, nulls_first: descending };
            let list = texts_list();
            let converter = RowConverter::new(vec![SortField::new_with_options(
                list.data_type().clone(),
                options,
            )])
            .expect("a converter");
            let rows = rows_of(&converter, &[list]);
            whole_rows_pass_and_cut_ones_do_not(&converter, &rows);
            // The first item holds a text whose length says more than its mini block.
            let mut bad = rows[0].clone();
            let flip = |byte: u8| if descending { !byte } else { byte };
            let item_sentinel = MINI_BLOCK_SIZE + 1;
            bad[item_sentinel] = flip(u8::try_from(MINI_BLOCK_SIZE + 1).expect("small"));
            assert!(converter.check_row(&bad).is_err(), "{bad:?}");
            // An item whose bytes are not a row of texts (a lone non-empty sentinel inside it).
            let mut inner = vec![flip(NON_EMPTY_SENTINEL)];
            inner.resize(1 + MINI_BLOCK_SIZE, flip(0));
            inner.push(flip(2));
            let mut list_row = inner;
            list_row.push(flip(1));
            assert!(converter.check_row(&list_row).is_err(), "{list_row:?}");
        }
    }

    #[test]
    fn large_and_fixed_size_lists_structs_inside_them_and_maps_are_walked() {
        let ints = Int64Array::from(vec![Some(1), None, Some(3), Some(4), Some(5), Some(6)]);
        let item = Rc::new(Field::new("item", DataType::Int64, true));
        let fixed = FixedSizeListArray::new(
            Rc::clone(&item),
            2,
            Rc::new(ints.clone()),
            Some(crate::buffer::NullBuffer::from(vec![true, false, true])),
        );
        let large = crate::array::LargeListArray::new(
            Rc::clone(&item),
            crate::buffer::OffsetBuffer::new(ScalarBuffer::from(vec![0_i64, 2, 2, 6])),
            Rc::new(ints),
            None,
        );
        let strukt = StructArray::from(vec![
            (
                Rc::new(Field::new("k", DataType::Int64, true)),
                Rc::new(Int64Array::from(vec![1, 2, 3])) as ArrayRef,
            ),
            (Rc::new(Field::new("l", texts_list().data_type().clone(), true)), {
                let list = texts_list();
                list.slice(0, 3)
            }),
        ]);
        let columns: Vec<ArrayRef> = vec![Rc::new(fixed), Rc::new(large), Rc::new(strukt)];
        let converter = RowConverter::new(
            columns.iter().map(|column| SortField::new(column.data_type().clone())).collect(),
        )
        .expect("a converter");
        let rows = rows_of(&converter, &columns);
        whole_rows_pass_and_cut_ones_do_not(&converter, &rows);
        // A fixed size list that says it is valid and holds one value of its two.
        let one = RowConverter::new(vec![SortField::new(columns[0].data_type().clone())])
            .expect("a converter");
        let fixed_rows = rows_of(&one, &columns[..1]);
        let short = &fixed_rows[0][..1 + 9];
        assert!(one.check_row(short).is_err());
        one.check_row(&fixed_rows[1]).expect("a null list is its byte");
        // A map is a list of its entries.
        let mut builder = crate::array::builder::MapBuilder::new(
            None,
            crate::array::builder::StringBuilder::new(),
            crate::array::builder::Int64Builder::new(),
        );
        builder.keys().append_value("a");
        builder.values().append_value(1);
        builder.append(true).expect("a map");
        builder.append(false).expect("a null map");
        let map: ArrayRef = Rc::new(builder.finish());
        let maps =
            RowConverter::new(vec![SortField::new(map.data_type().clone())]).expect("a converter");
        whole_rows_pass_and_cut_ones_do_not(&maps, &rows_of(&maps, &[map]));
    }

    #[test]
    fn run_end_encoded_values_and_unions_are_walked_and_an_unknown_type_id_is_refused() {
        let run_ends = Int32Array::from(vec![2, 3]);
        let values = StringArray::from(vec!["run", "other"]);
        let runs: ArrayRef = Rc::new(RunArray::try_new(&run_ends, &values).expect("runs"));
        let converter =
            RowConverter::new(vec![SortField::new(runs.data_type().clone())]).expect("a converter");
        whole_rows_pass_and_cut_ones_do_not(&converter, &rows_of(&converter, &[runs]));
        let fields = UnionFields::try_new(
            vec![0, 5],
            vec![Field::new("i", DataType::Int64, true), Field::new("s", DataType::Utf8, true)],
        )
        .expect("union fields");
        let union: ArrayRef = Rc::new(
            UnionArray::try_new(
                fields,
                ScalarBuffer::from(vec![0_i8, 5, 0]),
                Some(ScalarBuffer::from(vec![0, 0, 1])),
                vec![
                    Rc::new(Int64Array::from(vec![7, 8])) as ArrayRef,
                    Rc::new(StringArray::from(vec!["s"])) as ArrayRef,
                ],
            )
            .expect("a union"),
        );
        let converter = RowConverter::new(vec![SortField::new(union.data_type().clone())])
            .expect("a converter");
        let rows = rows_of(&converter, &[union]);
        whole_rows_pass_and_cut_ones_do_not(&converter, &rows);
        for id in [1_u8, 4, 0x80, 0xff] {
            let mut unknown = rows[0].clone();
            unknown[0] = id;
            assert!(converter.check_row(&unknown).is_err(), "type id {id}");
        }
    }
}
