//! The text of values (025 T043, T212): format options are equal only when every setting is, durations print their
//! hours, and a value past the calendar prints an error, or fails when errors are not displayed.

use teseladb_columns::array::{DurationSecondArray, TimestampSecondArray};
use teseladb_columns::compute::cast::display::{ArrayFormatter, DurationFormat, FormatOptions};

#[test]
fn format_options_are_equal_only_when_every_setting_is() {
    assert_eq!(FormatOptions::new(), FormatOptions::new());
    let others = [
        FormatOptions::new().with_display_error(false),
        FormatOptions::new().with_null("-"),
        FormatOptions::new().with_date_format(Some("%Y")),
        FormatOptions::new().with_datetime_format(Some("%Y")),
        FormatOptions::new().with_timestamp_format(Some("%Y")),
        FormatOptions::new().with_timestamp_tz_format(Some("%Y")),
        FormatOptions::new().with_time_format(Some("%H")),
        FormatOptions::new().with_duration_format(DurationFormat::Pretty),
        FormatOptions::new().with_types_info(true),
        FormatOptions::new().with_quoted_strings(true),
    ];
    for other in others {
        assert_ne!(FormatOptions::new(), other, "{other:?}");
    }
}

#[test]
fn a_pretty_duration_prints_its_hours() {
    let durations = DurationSecondArray::from(vec![3 * 3600 + 5]);
    let options = FormatOptions::new().with_duration_format(DurationFormat::Pretty);
    let formatter = ArrayFormatter::try_new(&durations, &options).expect("a duration has a text");
    let text = formatter.value(0).try_to_string().expect("a text");
    assert!(text.contains("3 hours"), "{text}");
}

#[test]
fn a_time_past_the_calendar_prints_an_error_or_fails_without_displayed_errors() {
    let far = TimestampSecondArray::from(vec![i64::MAX]);
    let shown = FormatOptions::new();
    let formatter = ArrayFormatter::try_new(&far, &shown).expect("a formatter");
    assert!(formatter.value(0).to_string().starts_with("ERROR: "));
    let strict = FormatOptions::new().with_display_error(false);
    let formatter = ArrayFormatter::try_new(&far, &strict).expect("a formatter");
    let error = formatter.value(0).try_to_string().expect_err("no date that far");
    assert!(error.to_string().contains("Failed to convert"), "{error}");
    // Written through `Display`, the error is the formatter's error.
    let mut out = String::new();
    assert!(std::fmt::Write::write_fmt(&mut out, format_args!("{}", formatter.value(0))).is_err());
}

#[test]
fn a_struct_without_fields_prints_as_empty_braces() {
    let empty = teseladb_columns::array::StructArray::new_empty_fields(2, None);
    let formatter = ArrayFormatter::try_new(&empty, &FormatOptions::new()).expect("a formatter");
    assert_eq!(formatter.value(1).to_string(), "{}");
}
