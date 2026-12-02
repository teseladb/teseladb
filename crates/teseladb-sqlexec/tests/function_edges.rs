//! Edges of the scalar functions written in SQL (025 T043, T212): null arguments, columns with null rows, types
//! that take another path of a function, and argument values at the limits, each with the value or the error the
//! original gives.

mod sql;

use sql::Catalogue;

/// `sql` with `{cast}` replaced by the name of the function that casts to a type named by a text.
fn typed(sql: &str) -> String {
    sql.replace("{cast}", teseladb_names::SQL_FN_CAST_BY_TYPE_NAME)
}

fn rows(sql: &str) -> Vec<String> {
    Catalogue::new().rows(&typed(sql))
}

fn error(sql: &str) -> String {
    match Catalogue::new().run_with(&typed(sql), None) {
        Ok(_) => panic!("{sql} gave rows"),
        Err(error) => error.to_string(),
    }
}

#[test]
fn power_of_a_null_is_null_and_to_the_first_is_its_base() {
    assert_eq!(rows("SELECT power(2, NULL), power(NULL, 2)"), ["NULL|NULL"]);
    // an integer base is cast to the double the power gives, a double is the power itself
    assert_eq!(rows("SELECT power(x, 1) FROM (VALUES (3), (4)) AS t(x)"), ["3.0000", "4.0000"]);
    assert_eq!(rows("SELECT power(x, 1) FROM (VALUES (3.5)) AS t(x)"), ["3.5000"]);
    assert_eq!(rows("SELECT power(x, 0) FROM (VALUES (3.5)) AS t(x)"), ["1.0000"]);
}

#[test]
fn signum_of_a_single_precision_zero_is_zero() {
    assert_eq!(
        rows("SELECT signum({cast}(0, 'Float32')), signum({cast}(-2.5, 'Float32'))"),
        ["0.0000|-1.0000"]
    );
}

#[test]
fn ceil_and_floor_of_decimals_keep_a_scale_of_zero_or_drop_their_scale() {
    assert_eq!(rows("SELECT ceil(f) FROM (VALUES (1.25), (-1.5)) AS t(f)"), ["2.0000", "-1.0000"]);
    assert_eq!(
        rows(
            "SELECT ceil({cast}(7, 'Decimal32(5, 0)')), ceil({cast}(1.25, 'Decimal64(5, 2)')), \
             floor({cast}(7, 'Decimal256(40, 0)'))"
        ),
        ["7|2|7"]
    );
}

#[test]
fn round_of_decimals_at_their_greatest_precision_keeps_it() {
    assert_eq!(
        rows(
            "SELECT round({cast}(1.25, 'Decimal32(9, 2)'), 1), round({cast}(1.25, 'Decimal64(18, 2)'), 1), \
             round({cast}(1.25, 'Decimal128(38, 2)'), 1), round({cast}(1.25, 'Decimal256(76, 2)'), 1)"
        ),
        ["1.3|1.3|1.3|1.3"]
    );
    assert_eq!(rows("SELECT round({cast}(5, 'Decimal128(3, 0)'), -5)"), ["0"]);
}

#[test]
fn encode_decode_and_md5_of_nulls_are_null() {
    assert_eq!(rows("SELECT encode(NULL, 'hex'), decode(NULL, 'hex')"), ["NULL|NULL"]);
    assert_eq!(
        rows(
            "SELECT encode(s, 'hex'), decode(h, 'hex') FROM (VALUES ('ab', '6162'), (NULL, NULL)) AS t(s, h)"
        ),
        ["6162|6162", "NULL|NULL"]
    );
    assert_eq!(
        rows("SELECT md5({cast}(s, 'Binary')) FROM (VALUES ('a'), (NULL)) AS t(s)"),
        ["0cc175b9c0f1b6a831c399e269772661", "NULL"]
    );
}

#[test]
fn from_unixtime_leaves_an_unknown_zone_or_a_second_past_every_instant_to_the_cast() {
    // The zone only names the type; the cast of the seconds keeps the value as it is.
    let types = |sql: &str| {
        let (batches, _) = Catalogue::new().run_with(sql, None).expect("rows");
        sql::schema_of(&batches).field(0).data_type().to_string()
    };
    assert_eq!(
        types("SELECT from_unixtime(9223372036854775807, 'Not/AZone')"),
        "Timestamp(s, \"Not/AZone\")"
    );
    assert_eq!(types("SELECT from_unixtime(9223372036854775807, 'UTC')"), "Timestamp(s, \"UTC\")");
}

#[test]
fn to_char_of_a_null_value_or_format_is_null() {
    assert_eq!(
        rows(
            "SELECT to_char(d, f) FROM (VALUES (DATE '2020-01-02', '%Y'), (NULL, '%Y'), (DATE '2020-01-02', NULL)) \
             AS t(d, f)"
        ),
        ["2020", "NULL", "NULL"]
    );
}

#[test]
fn regexp_functions_over_one_row_of_columns_broadcast_it() {
    assert_eq!(
        rows(
            "SELECT regexp_count(s, p, st, fl) FROM (VALUES ('aAa', 'a', 1, 'i')) AS t(s, p, st, fl)"
        ),
        ["3"]
    );
    assert_eq!(
        rows("SELECT regexp_instr(s, 'b') FROM (VALUES ('abc'), ('xb')) AS t(s)"),
        ["2", "2"]
    );
    assert_eq!(rows("SELECT regexp_like(s, '', 'i') FROM (VALUES ('abc')) AS t(s)"), ["true"]);
}

#[test]
fn regexp_match_takes_the_general_path_for_a_null_pattern_other_types_or_flags() {
    assert_eq!(rows("SELECT regexp_match(s, NULL) FROM (VALUES ('abc')) AS t(s)"), ["NULL"]);
    assert_eq!(
        rows("SELECT regexp_match({cast}(s, 'LargeUtf8'), 'b') FROM (VALUES ('abc')) AS t(s)"),
        ["[b]"]
    );
    assert_eq!(
        rows("SELECT regexp_match(s, 'B', {cast}('i', 'LargeUtf8')) FROM (VALUES ('abc')) AS t(s)"),
        ["[b]"]
    );
    let global = error("SELECT regexp_match(s, 'b', 'g') FROM (VALUES ('abc')) AS t(s)");
    assert!(global.contains("global"), "{global}");
}

#[test]
fn distances_of_lists_with_null_elements_or_of_zero_length_are_null() {
    assert_eq!(
        rows(
            "SELECT cosine_distance(a, b), inner_product(a, b), array_distance(a, b) \
             FROM (VALUES ([1.0, NULL], [1.0, 2.0])) AS t(a, b)"
        ),
        ["NULL|NULL|NULL"]
    );
    assert_eq!(rows("SELECT cosine_distance([0.0, 0.0], [1.0, 2.0])"), ["NULL"]);
    assert_eq!(
        rows(
            "SELECT cosine_distance({cast}([1.0], 'LargeList(Float64)'), NULL), \
             inner_product({cast}([1.0], 'LargeList(Float64)'), NULL)"
        ),
        ["NULL|NULL"]
    );
}

#[test]
fn list_functions_skip_null_rows_and_empty_lists() {
    assert_eq!(
        rows(
            "SELECT array_reverse(l), array_replace(l, 1, 9), array_remove(l, 1), array_element(l, 1) \
             FROM (VALUES ([1, 2]), (NULL), ([])) AS t(l)"
        ),
        ["[2, 1]|[9, 2]|[2]|1", "NULL|NULL|NULL|NULL", "[]|[]|[]|NULL"]
    );
    assert_eq!(rows("SELECT array_replace_n([1, 1], 1, 9, 0)"), ["[1, 1]"]);
    assert_eq!(rows("SELECT array_length([1, 2], 0)"), ["NULL"]);
    assert_eq!(rows("SELECT array_union([1, 2], [])"), ["[1, 2]"]);
    assert_eq!(rows("SELECT array_concat([1], NULL)"), ["[1]"]);
    assert_eq!(
        rows("SELECT range(a, b, c) FROM (VALUES (1, 3, 1), (NULL, 3, 1)) AS t(a, b, c)"),
        ["[1, 2]", "NULL"]
    );
}

#[test]
fn array_min_and_max_of_long_lists_use_the_column_kernel() {
    assert_eq!(rows("SELECT array_min(range(1000)), array_max(range(1000))"), ["0|999"]);
}

#[test]
fn text_functions_over_columns_of_other_text_types_or_other_characters() {
    let text = "FROM (VALUES ('é'), (NULL), (''), ('ab')) AS t(s)";
    assert_eq!(rows(&format!("SELECT character_length(s) {text}")), ["1", "NULL", "0", "2"]);
    assert_eq!(
        rows(
            "SELECT repeat(s, n) FROM (VALUES ('ab', -1), ('', 3), ('c', 2), ('d', 0)) AS t(s, n)"
        ),
        ["", "", "cc", ""]
    );
    assert_eq!(rows("SELECT strpos(s, 'ab') FROM (VALUES ('xxa'), ('xab')) AS t(s)"), ["0", "2"]);
    assert_eq!(
        rows("SELECT initcap(s), initcap({cast}(s, 'Utf8View')) FROM (VALUES ('ab cd')) AS t(s)"),
        ["Ab Cd|Ab Cd"]
    );
    assert_eq!(rows("SELECT lpad(s, 4, 'é') FROM (VALUES ('ab')) AS t(s)"), ["ééab"]);
    assert_eq!(
        rows(
            "SELECT contains({cast}(s, 'LargeUtf8'), 'b'), ends_with({cast}(s, 'LargeUtf8'), 'c'), \
             starts_with({cast}(s, 'LargeUtf8'), 'a') FROM (VALUES ('abc')) AS t(s)"
        ),
        ["true|true|true"]
    );
    assert_eq!(rows("SELECT levenshtein(s, 'hallo') FROM (VALUES ('héllo')) AS t(s)"), ["1"]);
    assert_eq!(
        rows(
            "SELECT left({cast}(s, 'Utf8View'), 15) FROM (VALUES ('a text of more than twelve')) AS t(s)"
        ),
        ["a text of more "]
    );
    assert_eq!(
        rows(
            "SELECT substr({cast}(s, 'Dictionary(Int8, Utf8)'), 1, 2) FROM (VALUES ('abc'), ('xyz')) AS t(s)"
        ),
        ["ab", "xy"]
    );
    assert_eq!(rows("SELECT concat_ws(',', 'a', NULL, 'b'), concat_ws(NULL, 'a')"), ["a,b|NULL"]);
}

#[test]
fn chr_refuses_codes_that_are_not_characters() {
    for code in ["-1", "55296"] {
        let refused = error(&format!("SELECT chr(x) FROM (VALUES ({code})) AS t(x)"));
        assert!(refused.contains(&format!("invalid Unicode scalar value: {code}")), "{refused}");
    }
}

#[test]
fn arrays_zip_pads_lists_of_other_lengths_and_null_rows() {
    assert_eq!(
        rows("SELECT arrays_zip(a, b) FROM (VALUES ([1, 2], [3]), (NULL, [4])) AS t(a, b)"),
        ["[{1: 1, 2: 3}, {1: 2, 2: }]", "[{1: , 2: 4}]"]
    );
}

#[test]
fn distances_with_nulls_or_zeros_on_their_second_side_are_null() {
    assert_eq!(
        rows(
            "SELECT cosine_distance(a, b), inner_product(a, b), array_distance(a, b) \
             FROM (VALUES ([1.0, 2.0], [1.0, NULL])) AS t(a, b)"
        ),
        ["NULL|NULL|NULL"]
    );
    assert_eq!(rows("SELECT cosine_distance([1.0, 2.0], [0.0, 0.0])"), ["NULL"]);
    assert_eq!(
        rows("SELECT range(a, b, c) FROM (VALUES (1, NULL, 1), (1, 2, NULL)) AS t(a, b, c)"),
        ["NULL", "NULL"]
    );
}

#[test]
fn greatest_and_least_of_rows_with_nulls_or_of_lists_compare_row_by_row() {
    assert_eq!(
        rows("SELECT greatest(a, b), least(a, b) FROM (VALUES (1, NULL), (3, 2)) AS t(a, b)"),
        ["1|1", "3|2"]
    );
    assert_eq!(
        rows("SELECT greatest(a, b), least(a, b) FROM (VALUES ([1, 2], [1, 3])) AS t(a, b)"),
        ["[1, 3]|[1, 2]"]
    );
}

#[test]
fn casts_to_the_type_a_value_already_has_keep_it() {
    assert_eq!(
        rows("SELECT cast_to_type(x, 0), try_cast_to_type(x, 0) FROM (VALUES (5)) AS t(x)"),
        ["5|5"]
    );
}

#[test]
fn concat_joins_adjacent_literals_and_dictionaries_take_their_values_path() {
    assert_eq!(rows("SELECT concat('a', x, 'b', 'c') FROM (VALUES ('x')) AS t(x)"), ["axbc"]);
    assert_eq!(
        rows(
            "SELECT substr({cast}(s, 'Dictionary(Int32, Utf8)'), p), \
             regexp_replace({cast}(s, 'Dictionary(Int32, Utf8)'), 'b', 'z') \
             FROM (VALUES ('abc', 2), ('abd', 1)) AS t(s, p)"
        ),
        ["bc|azc", "abd|azd"]
    );
}

#[test]
fn regexp_count_over_one_row_of_columns_broadcasts_every_argument() {
    assert_eq!(
        Catalogue::operators().rows(
            "SELECT regexp_count(country, country, qty * 0 + 1, CASE WHEN qty > 0 THEN 'i' END) \
             FROM events WHERE _id = 1"
        ),
        ["1"]
    );
}

#[test]
fn bool_and_of_a_false_batch_stays_false() {
    assert_eq!(
        Catalogue::operators().rows("SELECT bool_and(qty > 1), bool_or(qty > 8) FROM events"),
        ["false|true"]
    );
}
