//! `array_has`, `array_has_all` and `array_has_any` over lists of every layout.

use std::rc::Rc;

use teseladb_columns::array::{ArrayRef, FixedSizeListArray, Int64Array, ListArray};
use teseladb_columns::buffer::{NullBuffer, OffsetBuffer};
use teseladb_columns::datatypes::{DataType, Field, Int64Type};
use teseladb_sqlfn::scalar::nested::array_has::{
    array_has_all_udf, array_has_any_udf, array_has_udf,
};
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::ColumnarValue;

use crate::{call, invoke, rows, scalar};

/// A column of lists of `item`, a `None` row being a null list.
fn lists(item: &DataType, rows: Vec<Option<Vec<ScalarValue>>>) -> ArrayRef {
    let scalars = rows.into_iter().map(|row| match row {
        Some(values) => ScalarValue::List(ScalarValue::new_list(&values, item, true)),
        None => ScalarValue::List(Rc::new(ListArray::new_null(
            Rc::new(Field::new_list_field(item.clone(), true)),
            1,
        ))),
    });
    ScalarValue::iter_to_array(scalars).expect("lists of one type")
}

fn int(value: i64) -> ScalarValue {
    ScalarValue::Int64(Some(value))
}

fn text(value: &str) -> ScalarValue {
    ScalarValue::Utf8(Some(value.to_string()))
}

fn texts_of(kind: &DataType, values: &[Option<&str>]) -> Vec<ScalarValue> {
    values
        .iter()
        .map(|value| {
            ScalarValue::Utf8(value.map(str::to_string)).cast_to(kind).expect("a text of the type")
        })
        .collect()
}

fn booleans(values: &[Option<bool>]) -> Vec<ScalarValue> {
    values.iter().map(|value| ScalarValue::Boolean(*value)).collect()
}

fn column(array: ArrayRef) -> ColumnarValue {
    ColumnarValue::Array(array)
}

#[test]
fn array_has_finds_a_needle_of_each_row_in_lists_of_numbers() -> Result<()> {
    let has = array_has_udf();
    // Lists with a null element take the path that masks null elements.
    let haystack = lists(
        &DataType::Int64,
        vec![
            Some(vec![int(1), int(2)]),
            Some(vec![int(3), ScalarValue::Int64(None)]),
            None,
            Some(vec![int(5)]),
        ],
    );
    let needles = Rc::new(Int64Array::from(vec![Some(2), Some(4), Some(1), None]));
    let found = call(&has, vec![column(haystack), column(needles)], 4)?;
    assert_eq!(rows(&found), booleans(&[Some(true), Some(false), None, None]));

    // Lists without null elements take the single-pass path.
    let haystack = lists(&DataType::Int64, vec![Some(vec![int(1), int(2)]), Some(vec![int(3)])]);
    let needles = Rc::new(Int64Array::from(vec![Some(2), None]));
    let found = call(&has, vec![column(haystack), column(needles)], 2)?;
    assert_eq!(rows(&found), booleans(&[Some(true), None]));

    // Long lists with null elements go to the comparison of each row.
    let mut long: Vec<ScalarValue> = (0..600).map(int).collect();
    long[3] = ScalarValue::Int64(None);
    let haystack = lists(&DataType::Int64, vec![Some(long)]);
    let needles = Rc::new(Int64Array::from(vec![599]));
    let found = call(&has, vec![column(haystack), column(needles)], 1)?;
    assert_eq!(rows(&found), booleans(&[Some(true)]));
    Ok(())
}

#[test]
fn array_has_finds_a_needle_of_each_row_in_lists_of_texts() -> Result<()> {
    let has = array_has_udf();
    let long = "a value longer than twelve bytes";
    let near = "a value longer than twelve byteZ";
    for kind in [DataType::Utf8, DataType::LargeUtf8, DataType::Utf8View] {
        let haystack = lists(
            &kind,
            vec![
                Some(texts_of(&kind, &[Some("a"), Some(long)])),
                Some(texts_of(&kind, &[Some("c"), None])),
                Some(texts_of(&kind, &[Some(near)])),
                Some(texts_of(&kind, &[None])),
                Some(texts_of(&kind, &[Some("d")])),
            ],
        );
        let needles = ScalarValue::iter_to_array(texts_of(
            &kind,
            &[Some(long), Some("x"), Some(long), Some(""), None],
        ))?;
        let found = call(&has, vec![column(haystack), column(needles)], 5)?;
        assert_eq!(
            rows(&found),
            booleans(&[Some(true), Some(false), Some(false), Some(false), None]),
            "{kind}"
        );
    }
    Ok(())
}

#[test]
fn array_has_compares_nested_elements_row_by_row() -> Result<()> {
    let has = array_has_udf();
    let inner = |values: &[i64]| {
        ScalarValue::List(ScalarValue::new_list(
            &values.iter().map(|v| int(*v)).collect::<Vec<_>>(),
            &DataType::Int64,
            true,
        ))
    };
    let item = inner(&[]).data_type();
    let haystack =
        lists(&item, vec![Some(vec![inner(&[1, 2]), inner(&[3])]), None, Some(vec![inner(&[4])])]);
    let needles = ScalarValue::iter_to_array(vec![inner(&[3]), inner(&[1]), inner(&[5])])?;
    let found = call(&has, vec![column(haystack), column(needles)], 3)?;
    assert_eq!(rows(&found), booleans(&[Some(true), None, Some(false)]));
    Ok(())
}

#[test]
fn array_has_with_one_needle_for_every_row() -> Result<()> {
    let has = array_has_udf();
    // A null list keeps its elements out of the answer.
    let field = Rc::new(Field::new_list_field(DataType::Int64, true));
    let values: ArrayRef = Rc::new(Int64Array::from(vec![1, 1]));
    let with_null_row = ListArray::new(
        field,
        OffsetBuffer::new(vec![0_i32, 1, 2].into()),
        values,
        Some(NullBuffer::from(vec![true, false])),
    );
    let found = call(&has, vec![column(Rc::new(with_null_row)), scalar(int(1))], 2)?;
    assert_eq!(rows(&found), booleans(&[Some(true), None]));

    // A column of no rows gives no rows.
    let empty =
        ListArray::from_iter_primitive::<Int64Type, _, _>(Vec::<Option<Vec<Option<i64>>>>::new());
    let found = call(&has, vec![column(Rc::new(empty)), scalar(int(1))], 0)?;
    assert_eq!(rows(&found), booleans(&[]));

    // Fixed-size lists.
    let fixed = FixedSizeListArray::from_iter_primitive::<Int64Type, _, _>(
        vec![Some(vec![Some(1), Some(2)]), Some(vec![Some(3), None])],
        2,
    );
    let found = call(&has, vec![column(Rc::new(fixed)), scalar(int(3))], 2)?;
    assert_eq!(rows(&found), booleans(&[Some(false), Some(true)]));

    // A null haystack or a null needle give null.
    let null_haystack = invoke(&has, vec![scalar(ScalarValue::Null), scalar(int(1))], 1)?;
    let ColumnarValue::Scalar(null_haystack) = null_haystack else { panic!("a scalar") };
    assert_eq!(null_haystack, ScalarValue::Boolean(None));
    Ok(())
}

#[test]
fn array_has_all_and_any_compare_lists_of_texts_and_numbers() -> Result<()> {
    let all = array_has_all_udf();
    let any = array_has_any_udf();
    for kind in [DataType::Utf8, DataType::LargeUtf8, DataType::Utf8View] {
        let haystack = lists(
            &kind,
            vec![
                Some(texts_of(&kind, &[Some("a"), Some("b"), Some("b")])),
                None,
                Some(texts_of(&kind, &[Some("c")])),
            ],
        );
        let needle = lists(
            &kind,
            vec![
                Some(texts_of(&kind, &[Some("b"), Some("b"), Some("a")])),
                Some(texts_of(&kind, &[Some("a")])),
                Some(texts_of(&kind, &[Some("c"), Some("d")])),
            ],
        );
        let found = call(&all, vec![column(Rc::clone(&haystack)), column(Rc::clone(&needle))], 3)?;
        assert_eq!(rows(&found), booleans(&[Some(true), None, Some(false)]), "all {kind}");
        let found = call(&any, vec![column(haystack), column(needle)], 3)?;
        assert_eq!(rows(&found), booleans(&[Some(true), None, Some(true)]), "any {kind}");
    }
    let haystack = lists(&DataType::Int64, vec![Some(vec![int(1), int(2)]), None]);
    let needle = lists(&DataType::Int64, vec![Some(vec![int(2)]), Some(vec![int(1)])]);
    let found = call(&all, vec![column(Rc::clone(&haystack)), column(Rc::clone(&needle))], 2)?;
    assert_eq!(rows(&found), booleans(&[Some(true), None]));
    let found = call(&any, vec![column(haystack), column(needle)], 2)?;
    assert_eq!(rows(&found), booleans(&[Some(true), None]));
    Ok(())
}

#[test]
fn array_has_any_with_a_constant_list_looks_each_row_up() -> Result<()> {
    let any = array_has_any_udf();
    let many: Vec<ScalarValue> = (0..10).map(|n| text(&format!("w{n}"))).collect();
    let few = vec![text("w1"), text("zz")];
    let haystack = lists(
        &DataType::Utf8,
        vec![Some(vec![text("w3"), ScalarValue::Utf8(None)]), None, Some(vec![text("other")])],
    );
    // A long constant list is looked up in a set, a short one by scanning.
    for (constant, first) in [(many, true), (few, false)] {
        let constant = ScalarValue::List(ScalarValue::new_list(&constant, &DataType::Utf8, true));
        let found = call(&any, vec![column(Rc::clone(&haystack)), scalar(constant)], 3)?;
        assert_eq!(rows(&found), booleans(&[Some(first), None, Some(false)]));
    }
    let numbers =
        lists(&DataType::Int64, vec![Some(vec![int(7), int(8)]), None, Some(vec![int(1)])]);
    for (constant, last) in [((0..10).map(int).collect::<Vec<_>>(), true), (vec![int(8)], false)] {
        let constant = ScalarValue::List(ScalarValue::new_list(&constant, &DataType::Int64, true));
        let found = call(&any, vec![column(Rc::clone(&numbers)), scalar(constant)], 3)?;
        assert_eq!(rows(&found), booleans(&[Some(true), None, Some(last)]));
    }
    Ok(())
}
