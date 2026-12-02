//! Edges of the kernels (025 T043, T212), as the original's kernels answer them: operands of other lengths are
//! refused, ranks of arrays with no valid value or a single one, texts of RFC 3339 that are not instants, dates
//! whose fields disagree, and how sort options and metadata are written.

use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_columns::array::{
    Array, BooleanArray, Int32Array, ListArray, StringArray, StringViewArray,
};
use teseladb_columns::compute::ord::comparison::{in_list, in_list_utf8};
use teseladb_columns::compute::ord::rank::rank;
use teseladb_columns::compute::string::concat_elements::concat_elements_utf8_many;
use teseladb_columns::compute::{and, and_kleene, interleave, nullif, or_kleene};
use teseladb_columns::datatypes::Int32Type;
use teseladb_columns::schema::{Metadata, SortOptions};
use teseladb_columns::time::{DateTime, NaiveDate, NaiveTime, ParseError};

const LONG: &str = "a value longer than twelve bytes";

#[test]
fn boolean_operators_refuse_operands_of_other_lengths() {
    let one = BooleanArray::from(vec![true]);
    let two = BooleanArray::from(vec![true, false]);
    for result in [and_kleene(&one, &two), or_kleene(&one, &two), and(&one, &two)] {
        let error = result.expect_err("other lengths");
        assert!(error.to_string().contains("different length"), "{error}");
    }
}

#[test]
fn membership_in_lists_refuses_operands_of_other_lengths_and_skips_null_elements() {
    let lists = ListArray::from_iter_primitive::<Int32Type, _, _>(vec![Some(vec![None, Some(1)])]);
    assert!(in_list(&Int32Array::from(vec![1, 2]), &lists).is_err());
    assert_eq!(
        in_list(&Int32Array::from(vec![1]), &lists).expect("one row"),
        BooleanArray::from(vec![true])
    );
    let texts = StringArray::from(vec![None, Some("b")]);
    let text_lists = ListArray::new(
        Rc::new(teseladb_columns::datatypes::Field::new_list_field(
            teseladb_columns::datatypes::DataType::Utf8,
            true,
        )),
        teseladb_columns::buffer::OffsetBuffer::from_lengths([2]),
        Rc::new(texts),
        None,
    );
    assert!(in_list_utf8(&StringArray::from(vec!["b", "c"]), &text_lists).is_err());
    assert_eq!(
        in_list_utf8(&StringArray::from(vec!["b"]), &text_lists).expect("one row"),
        BooleanArray::from(vec![true])
    );
}

#[test]
fn nullif_concat_and_interleave_refuse_what_does_not_fit() {
    let error = nullif(&Int32Array::from(vec![1, 2]), &BooleanArray::from(vec![true]))
        .expect_err("other lengths");
    assert!(error.to_string().contains("different length"), "{error}");
    let one = StringArray::from(vec!["a"]);
    let two = StringArray::from(vec!["a", "b"]);
    let error = concat_elements_utf8_many(&[&one, &two]).expect_err("other lengths");
    assert!(error.to_string().contains("same length of 1"), "{error}");
    let error = interleave(&[], &[]).expect_err("no arrays");
    assert!(error.to_string().contains("at least one array"), "{error}");
    let ints = Int32Array::from(vec![1]);
    let error = interleave(&[&ints as &dyn Array, &one], &[(0, 0)]).expect_err("other types");
    assert!(error.to_string().contains("different data types"), "{error}");
}

#[test]
fn ranks_of_arrays_without_valid_values_or_with_one_are_those_of_nulls() {
    let nulls = Int32Array::from(vec![None, None]);
    assert_eq!(rank(&nulls, None).expect("ranks"), vec![2, 2]);
    // stored views: a single valid value, then nothing valid at all
    let views = StringViewArray::from(vec![Some(LONG), None, None]);
    assert_eq!(rank(&views, None).expect("ranks"), vec![3, 2, 2]);
    assert_eq!(rank(&views.slice(0, 1), None).expect("ranks"), vec![1]);
    assert_eq!(rank(&views.slice(1, 2), None).expect("ranks"), vec![2, 2]);
}

#[test]
fn rfc_3339_refuses_a_non_digit_tens_and_an_offset_of_one_digit() {
    assert_eq!(
        DateTime::parse_from_rfc3339("1x70-01-01T00:00:00Z").err(),
        Some(ParseError::Invalid)
    );
    assert_eq!(
        DateTime::parse_from_rfc3339("1970-01-01T00:00:00+2").err(),
        Some(ParseError::TooShort)
    );
}

#[test]
fn a_date_whose_other_fields_disagree_is_impossible_or_out_of_range() {
    let read = |text: &str, format: &str| NaiveDate::parse_from_str(text, format);
    // 2024 has 52 ISO weeks
    assert_eq!(read("2024 53 1", "%G %V %u"), Err(ParseError::OutOfRange));
    // hundreds that are not those of the ISO date
    assert_eq!(read("19 24 2024 10 1", "%C %y %G %V %u"), Err(ParseError::Impossible));
    // the last two digits of the ISO year disagree with the date
    assert_eq!(read("2024-02-29 23", "%Y-%m-%d %g"), Err(ParseError::Impossible));
    // a day of the year, or a week from Sunday, in another ISO week
    assert_eq!(read("2024 060 01", "%Y %j %V"), Err(ParseError::Impossible));
    assert_eq!(read("2024 08 Thu 01", "%Y %U %a %V"), Err(ParseError::Impossible));
    assert_eq!(
        read("2024 060 09", "%Y %j %V"),
        Ok(NaiveDate::from_ymd_opt(2024, 2, 29).expect("a leap day"))
    );
}

#[test]
fn the_half_of_the_day_is_written_after_noon_as_pm() {
    let time = NaiveTime::from_hms_opt(15, 0, 0).expect("a time");
    assert_eq!(time.format("%p %P").to_string(), "PM pm");
}

#[test]
fn signed_years_abbreviated_names_and_unfinished_specifiers_are_read_as_the_original_reads_them() {
    let read = |text: &str, format: &str| NaiveDate::parse_from_str(text, format);
    assert_eq!(
        read("-0044-03-15", "%Y-%m-%d"),
        Ok(NaiveDate::from_ymd_opt(-44, 3, 15).expect("a date"))
    );
    assert_eq!(
        read("+2024-01-02", "%Y-%m-%d"),
        Ok(NaiveDate::from_ymd_opt(2024, 1, 2).expect("a date"))
    );
    assert_eq!(
        read("2024-02-26 Mon", "%Y-%m-%d %A"),
        Ok(NaiveDate::from_ymd_opt(2024, 2, 26).expect("a date"))
    );
    assert_eq!(read("2024", "%Y%-"), Err(ParseError::BadFormat));
    assert_eq!(read("2024", "%Y%.3x"), Err(ParseError::BadFormat));
}

#[test]
fn a_sign_before_a_field_that_takes_none_is_refused() {
    let read = |text: &str| NaiveDate::parse_from_str(text, "%Y-%m-%d");
    assert_eq!(read("2024--3-01"), Err(ParseError::Invalid));
    assert_eq!(read("2024-+3-01"), Err(ParseError::Invalid));
}

#[test]
fn rfc_3339_refuses_a_tens_digit_that_is_not_a_digit() {
    assert_eq!(
        DateTime::parse_from_rfc3339("x970-01-01T00:00:00Z").err(),
        Some(ParseError::Invalid)
    );
}

#[test]
fn booleans_aligned_to_bytes_differ_in_their_first_whole_byte() {
    let all = BooleanArray::from(vec![true; 9]);
    let mut first_false = vec![true; 9];
    first_false[0] = false;
    assert_ne!(all.to_data(), BooleanArray::from(first_false).to_data());
    assert_eq!(all.to_data(), BooleanArray::from(vec![true; 9]).to_data());
}

#[test]
fn no_batches_or_no_columns_draw_an_empty_table() {
    use teseladb_columns::compute::cast::pretty::{pretty_format_batches, pretty_format_columns};
    let batches = pretty_format_batches(&[]).expect("no batches").to_string();
    let columns = pretty_format_columns("a", &[]).expect("no columns").to_string();
    assert_eq!(batches, columns);
    assert!(!batches.contains('a'), "{batches}");
}

#[test]
fn sort_options_are_written_as_sql_orders() {
    let written: Vec<String> =
        [SortOptions::default().asc().nulls_last(), SortOptions::default().desc().nulls_first()]
            .iter()
            .map(ToString::to_string)
            .collect();
    assert_eq!(written, vec!["ASC NULLS LAST", "DESC NULLS FIRST"]);
}

#[test]
fn metadata_from_a_shared_map_keeps_it_or_is_empty() {
    assert!(Metadata::from(Rc::new(BTreeMap::new())).is_empty());
    let map = Rc::new(BTreeMap::from([("k".to_string(), "v".to_string())]));
    assert_eq!(Metadata::from(map).len(), 1);
}
