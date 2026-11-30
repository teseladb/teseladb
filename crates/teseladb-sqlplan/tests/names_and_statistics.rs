//! The names a plan refers to things by and the statistics it plans with (025 T043): a column read from its text
//! with the case kept, the places of the statement a name came from, schemas and tables named in full, and the
//! precision of a statistic, shown, converted and relaxed.

use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_sqlplan::common::stats::Precision;
use teseladb_sqlplan::common::{
    Column, ColumnStatistics, Location, ResolvedTableReference, ScalarValue, SchemaReference, Span,
    Spans, Statistics, TableReference,
};

fn span(from: u64, to: u64) -> Span {
    Span::new(Location { line: 1, column: from }, Location { line: 1, column: to })
}

#[test]
fn a_qualified_name_keeps_its_case_when_asked() {
    let column = Column::from_qualified_name_ignore_case("Tab.ColA");
    assert_eq!(column.name(), "ColA");
    assert_eq!(column.relation, Some(TableReference::bare("Tab")));
    let bare = Column::from_qualified_name_ignore_case("Solo");
    assert_eq!(bare.name(), "Solo");
    assert_eq!(bare.relation, None);
}

#[test]
fn a_column_is_read_from_its_text_and_carries_its_places() {
    let column: Column = "t.a".parse().expect("reading a column never fails");
    assert_eq!(column, Column::new(Some("t"), "a"));
    let placed = column.with_spans(Spans(vec![span(1, 4), span(7, 9)]));
    assert_eq!(placed.spans().get_spans(), &[span(1, 4), span(7, 9)]);
    assert_eq!(placed.spans().first(), Some(span(1, 4)));
}

#[test]
fn places_are_shown_and_joined() {
    assert_eq!(format!("{:?}", Location { line: 3, column: 7 }), "Location(3,7)");
    assert_eq!(format!("{:?}", span(1, 4)), "Span(Location(1,1)..Location(1,4))");
    let first = span(5, 8);
    assert_eq!(first.union_opt(&None), first);
    assert_eq!(first.union_opt(&Some(span(2, 6))), span(2, 8));
    assert_eq!(Span::union_iter([span(4, 5), span(1, 2), span(9, 10)]), Some(span(1, 10)));
    assert_eq!(Span::union_iter(Vec::new()), None);
}

#[test]
fn schemas_and_tables_are_named_bare_or_in_full() {
    let bare = SchemaReference::Bare { schema: "s".into() };
    let full = SchemaReference::Full { schema: "s".into(), catalog: "c".into() };
    assert_eq!((bare.schema_name(), full.schema_name()), ("s", "s"));
    assert_eq!((bare.to_string(), full.to_string()), ("s".to_owned(), "c.s".to_owned()));

    let resolved =
        ResolvedTableReference { catalog: "c".into(), schema: "s".into(), table: "t".into() };
    assert_eq!(resolved.to_string(), "c.s.t");
    assert_eq!(TableReference::from(resolved), TableReference::full("c", "s", "t"));
    let text = String::from("s.t");
    assert_eq!(TableReference::from(&text), TableReference::partial("s", "t"));
}

#[test]
fn a_precision_is_shown_and_converted() {
    assert_eq!(Precision::from(Some(3_usize)), Precision::Exact(3));
    assert_eq!(Precision::<usize>::from(None), Precision::Absent);
    let shown = [Precision::Exact(3_usize), Precision::Inexact(4), Precision::Absent]
        .map(|p| (p.to_string(), format!("{p:?}")));
    assert_eq!(shown[0], ("Exact(3)".to_owned(), "Exact(3)".to_owned()));
    assert_eq!(shown[1], ("Inexact(4)".to_owned(), "Inexact(4)".to_owned()));
    assert_eq!(shown[2], ("Absent".to_owned(), "Absent".to_owned()));
    let as_values = [Precision::Exact(3_usize), Precision::Inexact(4), Precision::Absent]
        .map(Precision::<ScalarValue>::from);
    assert_eq!(
        as_values,
        [
            Precision::Exact(ScalarValue::UInt64(Some(3))),
            Precision::Inexact(ScalarValue::UInt64(Some(4))),
            Precision::Absent
        ]
    );
}

fn exact(value: i32) -> Precision<ScalarValue> {
    Precision::Exact(ScalarValue::Int32(Some(value)))
}

#[test]
fn a_column_with_one_value_is_a_singleton() {
    let column = |min: Precision<ScalarValue>, max: Precision<ScalarValue>| ColumnStatistics {
        min_value: min,
        max_value: max,
        ..ColumnStatistics::new_unknown()
    };
    assert!(column(exact(1), exact(1)).is_singleton());
    assert!(!column(exact(1), exact(2)).is_singleton());
    assert!(
        !column(
            Precision::Exact(ScalarValue::Int32(None)),
            Precision::Exact(ScalarValue::Int32(None))
        )
        .is_singleton()
    );
    assert!(!column(Precision::Inexact(ScalarValue::Int32(Some(1))), exact(1)).is_singleton());
    assert!(!ColumnStatistics::new_unknown().is_singleton());
}

#[test]
fn statistics_are_relaxed_and_shown() {
    let schema = Schema::new(vec![Field::new("a", DataType::Int32, true)]);
    let mut statistics = Statistics::new_unknown(&schema);
    statistics.num_rows = Precision::Exact(3);
    statistics.column_statistics[0].min_value = exact(1);
    statistics.column_statistics[0].max_value = exact(9);
    statistics.column_statistics[0].null_count = Precision::Exact(0);
    let shown = statistics.to_string();
    assert!(shown.starts_with("Rows=Exact(3), Bytes=Absent, [(Col[0]:"), "{shown}");
    assert!(
        shown.contains(" Min=Exact(")
            && shown.contains(" Max=Exact(")
            && shown.contains(" Null=Exact(0)")
    );

    let relaxed = statistics.to_inexact();
    assert_eq!(relaxed.num_rows, Precision::Inexact(3));
    assert_eq!(relaxed.total_byte_size, Precision::Absent, "what is absent stays absent");
    let column = &relaxed.column_statistics[0];
    assert_eq!(column.min_value, Precision::Inexact(ScalarValue::Int32(Some(1))));
    assert_eq!(column.null_count, Precision::Inexact(0));
}
