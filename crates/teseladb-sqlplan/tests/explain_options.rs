//! The options of an EXPLAIN and the kinds of join (025 T043, T212): each option read from the statement, each
//! wrong argument refused with what is wrong, the texts of the formats, levels and categories of metrics, and what
//! a join keeps when its sides swap — as the original reads and names them.

use std::str::FromStr;

use teseladb_sqlparse::ast::{Expr, Ident, UtilityOption, Value};
use teseladb_sqlplan::common::format::{
    ExplainAnalyzeCategories, ExplainFormat, ExplainStatementOptions, MetricCategory, MetricType,
};
use teseladb_sqlplan::common::{JoinSide, JoinType};

fn option(name: &str, arg: Option<Expr>) -> UtilityOption {
    UtilityOption { name: Ident::new(name), arg }
}

fn ident(text: &str) -> Option<Expr> {
    Some(Expr::Identifier(Ident::new(text)))
}

fn number(text: &str) -> Option<Expr> {
    Some(Expr::value(Value::Number(text.to_string(), false).with_empty_span()))
}

fn quoted(text: &str) -> Option<Expr> {
    Some(Expr::value(Value::SingleQuotedString(text.to_string()).with_empty_span()))
}

fn boolean(value: bool) -> Option<Expr> {
    Some(Expr::value(Value::Boolean(value).with_empty_span()))
}

fn read(options: &[UtilityOption]) -> ExplainStatementOptions {
    ExplainStatementOptions::from_utility_options(options).expect("options read")
}

fn refused(options: &[UtilityOption]) -> String {
    ExplainStatementOptions::from_utility_options(options).expect_err("refused").to_string()
}

#[test]
fn boolean_options_take_words_numbers_texts_and_nothing() {
    let all = read(&[
        option("ANALYZE", None),
        option("verbose", ident("on")),
        option("costs", number("0")),
    ]);
    assert!(all.analyze && all.verbose);
    assert_eq!(all.show_statistics, Some(false));

    let texts = read(&[
        option("analyze", quoted("off")),
        option("verbose", quoted("1")),
        option("costs", boolean(true)),
    ]);
    assert!(!texts.analyze && texts.verbose);
    assert_eq!(texts.show_statistics, Some(true));
    assert!(read(&[option("analyze", number("1"))]).analyze);
    assert!(!read(&[option("analyze", ident("FALSE"))]).analyze);
}

#[test]
fn a_wrong_boolean_is_refused_with_the_option_and_the_value() {
    assert!(refused(&[option("analyze", ident("maybe"))]).contains("got 'maybe'"));
    assert!(refused(&[option("analyze", number("2"))]).contains("(0 or 1)"));
    assert!(refused(&[option("verbose", quoted("perhaps"))]).contains("got 'perhaps'"));
    let null = Some(Expr::value(Value::Null.with_empty_span()));
    assert!(
        refused(&[option("costs", null)]).contains("expected boolean for EXPLAIN option costs")
    );
    let nested = Some(Expr::Nested(Box::new(Expr::Identifier(Ident::new("x")))));
    assert!(refused(&[option("analyze", nested)]).contains("expected boolean"));
}

#[test]
fn format_level_and_metrics_take_a_name_or_a_text() {
    let read_all = read(&[
        option("format", ident("TREE")),
        option("level", quoted("dev")),
        option("metrics", quoted("rows, bytes")),
    ]);
    assert_eq!(read_all.format, Some(ExplainFormat::Tree));
    assert_eq!(read_all.analyze_level, Some(MetricType::Dev));
    assert_eq!(
        read_all.analyze_categories,
        Some(ExplainAnalyzeCategories::Only(vec![MetricCategory::Rows, MetricCategory::Bytes]))
    );
    assert_eq!(read(&[option("summary", None)]).analyze_level, Some(MetricType::Summary));
    assert_eq!(read(&[option("summary", ident("off"))]).analyze_level, Some(MetricType::Dev));

    assert!(
        refused(&[option("format", None)]).contains("EXPLAIN option FORMAT requires an argument")
    );
    assert!(refused(&[option("level", number("3"))]).contains("expected identifier or string"));
    let nested = Some(Expr::Nested(Box::new(Expr::Identifier(Ident::new("x")))));
    assert!(refused(&[option("metrics", nested)]).contains("expected identifier or string"));
    assert!(refused(&[option("format", ident("yaml"))]).contains("Invalid explain format"));
}

#[test]
fn timing_adds_or_removes_its_category_from_the_metrics() {
    let no_timing = ExplainAnalyzeCategories::Only(vec![
        MetricCategory::Rows,
        MetricCategory::Bytes,
        MetricCategory::Uncategorized,
    ]);
    // Without METRICS, timing on keeps everything and off keeps everything else.
    assert_eq!(
        read(&[option("timing", None)]).analyze_categories,
        Some(ExplainAnalyzeCategories::All)
    );
    assert_eq!(read(&[option("timing", ident("off"))]).analyze_categories, Some(no_timing.clone()));
    // After METRICS, timing changes only its own category.
    let all_then_off = read(&[option("metrics", ident("all")), option("timing", ident("off"))]);
    assert_eq!(all_then_off.analyze_categories, Some(no_timing));
    let all_then_on = read(&[option("metrics", ident("all")), option("timing", None)]);
    assert_eq!(all_then_on.analyze_categories, Some(ExplainAnalyzeCategories::All));
    let rows_then_on = read(&[option("metrics", ident("rows")), option("timing", None)]);
    assert_eq!(
        rows_then_on.analyze_categories,
        Some(ExplainAnalyzeCategories::Only(vec![MetricCategory::Rows, MetricCategory::Timing]))
    );
    let timing_then_off =
        read(&[option("metrics", quoted("rows,timing")), option("timing", number("0"))]);
    assert_eq!(
        timing_then_off.analyze_categories,
        Some(ExplainAnalyzeCategories::Only(vec![MetricCategory::Rows]))
    );
}

#[test]
fn options_the_engine_does_not_have_are_refused() {
    for name in ["buffers", "WAL", "settings", "generic_plan", "memory"] {
        let message = refused(&[option(name, None)]);
        assert!(
            message.contains(&format!("EXPLAIN option {} is not supported", name.to_uppercase())),
            "{message}"
        );
    }
    assert!(refused(&[option("colour", None)]).contains("unknown EXPLAIN option: colour"));
}

#[test]
fn formats_levels_and_categories_read_back_their_own_text() {
    for format in [
        ExplainFormat::Indent,
        ExplainFormat::Tree,
        ExplainFormat::NestedJSON,
        ExplainFormat::Graphviz,
    ] {
        assert_eq!(ExplainFormat::from_str(&format.to_string()).expect("a format"), format);
    }
    assert_eq!(ExplainFormat::NestedJSON.to_string(), "pgjson");
    for level in [MetricType::Summary, MetricType::Dev] {
        assert_eq!(MetricType::from_str(&level.to_string()).expect("a level"), level);
    }
    assert!(
        MetricType::from_str("all")
            .expect_err("no level")
            .to_string()
            .contains("'summary' or 'dev'")
    );
    for category in [
        MetricCategory::Rows,
        MetricCategory::Bytes,
        MetricCategory::Timing,
        MetricCategory::Uncategorized,
    ] {
        assert_eq!(MetricCategory::from_str(&category.to_string()).expect("a category"), category);
    }
    assert!(
        MetricCategory::from_str("speed").expect_err("no category").to_string().contains("'speed'")
    );
    let categories = [
        (ExplainAnalyzeCategories::All, "all"),
        (ExplainAnalyzeCategories::Only(vec![]), "none"),
        (
            ExplainAnalyzeCategories::Only(vec![
                MetricCategory::Timing,
                MetricCategory::Uncategorized,
            ]),
            "timing,uncategorized",
        ),
    ];
    for (value, text) in categories {
        assert_eq!(value.to_string(), text);
        assert_eq!(ExplainAnalyzeCategories::from_str(text).expect("categories"), value);
    }
}

#[test]
fn a_join_swaps_its_sides_and_keeps_the_sides_it_preserves() {
    use JoinType::*;
    let all =
        [Inner, Left, Right, Full, LeftSemi, RightSemi, LeftAnti, RightAnti, LeftMark, RightMark];
    let swapped =
        [Inner, Right, Left, Full, RightSemi, LeftSemi, RightAnti, LeftAnti, RightMark, LeftMark];
    for (join, other) in all.iter().zip(swapped) {
        assert_eq!(join.swap(), other, "{join}");
        assert_eq!(other.swap(), *join);
        assert!(join.supports_swap());
        // The name reads back in any case.
        assert_eq!(JoinType::from_str(&join.to_string().to_lowercase()).expect("a join"), *join);
    }
    assert!(JoinType::from_str("cross").expect_err("no cross").to_string().contains("CROSS"));
    let preserved: Vec<(bool, bool)> = all.iter().map(JoinType::on_lr_is_preserved).collect();
    assert_eq!(
        preserved,
        [
            (true, true),
            (false, true),
            (true, false),
            (false, false),
            (true, true),
            (true, true),
            (false, true),
            (true, false),
            (false, true),
            (true, false),
        ]
    );
    let empty_when_build_empty: Vec<JoinType> =
        all.into_iter().filter(|j| j.empty_build_side_produces_empty_result()).collect();
    assert_eq!(empty_when_build_empty, [Inner, Left, LeftSemi, RightSemi, LeftAnti, LeftMark]);
    assert_eq!(all.into_iter().filter(|j| j.is_outer()).collect::<Vec<_>>(), [Left, Right, Full]);
}

#[test]
fn a_side_of_a_join_negates_to_the_other() {
    assert_eq!(JoinSide::Left.negate(), JoinSide::Right);
    assert_eq!(JoinSide::Right.negate(), JoinSide::Left);
    assert_eq!(JoinSide::None.negate(), JoinSide::None);
    let names: Vec<String> =
        [JoinSide::Left, JoinSide::Right, JoinSide::None].iter().map(ToString::to_string).collect();
    assert_eq!(names, ["left", "right", "none"]);
}
