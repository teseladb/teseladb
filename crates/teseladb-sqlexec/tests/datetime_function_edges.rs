//! Edges of the date and time functions written in SQL (025 T043, T212): strides a time cannot take, times made
//! from null or impossible parts, texts that do not fix a time, an empty zone, and a date part compared with a
//! column, each with the value or the error the original gives.

mod sql;

use sql::Catalogue;

fn rows(sql: &str) -> Vec<String> {
    Catalogue::new().rows(sql)
}

fn error(sql: &str) -> String {
    match Catalogue::new().run_with(sql, None) {
        Ok(_) => panic!("{sql} gave rows"),
        Err(error) => error.to_string(),
    }
}

#[test]
fn a_time_is_not_binned_by_months() {
    let refused = error("SELECT date_bin(INTERVAL '1 month', TIME '10:00:00')");
    assert!(refused.contains("less than 1 day"), "{refused}");
}

#[test]
fn a_time_of_null_parts_is_null_and_of_impossible_ones_is_refused() {
    assert_eq!(
        rows("SELECT make_time(h, m, s) FROM (VALUES (1, 2, 3), (NULL, 2, 3)) AS t(h, m, s)"),
        // 01:02:03 as the seconds of the day the value holds
        ["3723", "NULL"]
    );
    let refused = error("SELECT make_time(h, m, s) FROM (VALUES (25, 0, 0)) AS t(h, m, s)");
    assert!(!refused.is_empty());
}

#[test]
fn a_text_whose_format_fixes_no_time_is_refused() {
    let refused = error("SELECT to_time('2020', '%Y')");
    assert!(!refused.is_empty());
}

#[test]
fn an_empty_zone_a_fractional_tile_count_and_a_null_base_are_refused_or_null() {
    let zone = error("SELECT TIMESTAMP '2020-01-01 00:00:00' AT TIME ZONE ''");
    assert!(!zone.is_empty());
    let tiles = error("SELECT ntile(1.5) OVER () FROM (VALUES (1)) AS t(x)");
    assert!(!tiles.is_empty());
    assert_eq!(rows("SELECT log(NULL, x) FROM (VALUES (2.0)) AS t(x)"), ["NULL"]);
}

#[test]
fn a_date_part_compared_with_a_column_is_not_rewritten_into_a_range() {
    assert_eq!(
        rows(
            "SELECT count(*) FROM (VALUES (DATE '2020-05-01', 2020), (DATE '2021-01-01', 2020)) AS t(d, y) \
             WHERE date_part('year', d) = y"
        ),
        ["1"]
    );
}
