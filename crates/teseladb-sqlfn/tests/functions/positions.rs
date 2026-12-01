//! find_in_set, strpos, translate and initcap over every kind of text and every shape of argument (025 T043, T212):
//! each row gives what a plain Rust oracle of the original's rule gives, a null argument gives a null, and the type
//! of a position follows the kind of the text.

use teseladb_columns::datatypes::DataType;
use teseladb_sqlfn::scalar::unicode;
use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::expr::{ColumnarValue, ScalarUDF};

use crate::{TEXT_KINDS, array, call, rows, scalar, texts};

const WORDS: [Option<&str>; 6] =
    [Some("b"), Some("zz"), None, Some("é"), Some(""), Some("ab cd,ef-gh ÉMILE zola")];
const LISTS: [Option<&str>; 6] =
    [Some("a,b,c"), Some("a,b"), Some("x"), None, Some("x,,y"), Some("ab cd,ef-gh ÉMILE zola")];

/// The four shapes of two arguments: each a column or a constant.
#[derive(Clone, Copy, Debug)]
enum Shape {
    Columns,
    ColumnAndConstant,
    ConstantAndColumn,
    Constants,
}

const SHAPES: [Shape; 4] =
    [Shape::Columns, Shape::ColumnAndConstant, Shape::ConstantAndColumn, Shape::Constants];

/// Calls `function` on rows of two arguments in a shape: a constant argument holds the value of row `row`.
fn two(
    function: &ScalarUDF,
    kind: &DataType,
    first: &[Option<&str>],
    second: &[Option<&str>],
    shape: Shape,
    row: usize,
) -> Vec<ScalarValue> {
    let column = |values: &[Option<&str>]| array(texts(kind, values));
    let constant = |values: &[Option<&str>]| scalar(texts(kind, &[values[row]]).remove(0));
    let (a, b, n): (ColumnarValue, ColumnarValue, usize) = match shape {
        Shape::Columns => (column(first), column(second), first.len()),
        Shape::ColumnAndConstant => (column(first), constant(second), first.len()),
        Shape::ConstantAndColumn => (constant(first), column(second), second.len()),
        Shape::Constants => (constant(first), constant(second), 1),
    };
    rows(&call(function, vec![a, b], n).unwrap_or_else(|e| panic!("{kind} {shape:?}: {e}")))
}

/// The rows the oracle gives for the same shape.
fn expected<T>(
    first: &[Option<&str>],
    second: &[Option<&str>],
    shape: Shape,
    row: usize,
    oracle: impl Fn(&str, &str) -> T,
) -> Vec<Option<T>> {
    let pairs: Vec<(Option<&str>, Option<&str>)> = match shape {
        Shape::Columns => first.iter().copied().zip(second.iter().copied()).collect(),
        Shape::ColumnAndConstant => first.iter().map(|a| (*a, second[row])).collect(),
        Shape::ConstantAndColumn => second.iter().map(|b| (first[row], *b)).collect(),
        Shape::Constants => vec![(first[row], second[row])],
    };
    pairs.into_iter().map(|(a, b)| Some(oracle(a?, b?))).collect()
}

fn position(kind: &DataType, value: Option<usize>) -> ScalarValue {
    match kind {
        DataType::LargeUtf8 => ScalarValue::Int64(value.map(|v| v as i64)),
        _ => ScalarValue::Int32(value.map(|v| v as i32)),
    }
}

fn in_set(word: &str, list: &str) -> usize {
    list.split(',').position(|s| s == word).map_or(0, |i| i + 1)
}

fn char_position(haystack: &str, needle: &str) -> usize {
    haystack.find(needle).map_or(0, |byte| haystack[..byte].chars().count() + 1)
}

#[test]
fn find_in_set_gives_the_place_of_a_word_in_a_list_in_every_shape() {
    let function = unicode::find_in_set();
    for kind in &TEXT_KINDS {
        for shape in SHAPES {
            for row in [0, 2, 3] {
                let got = two(&function, kind, &WORDS, &LISTS, shape, row);
                let want: Vec<ScalarValue> = expected(&WORDS, &LISTS, shape, row, in_set)
                    .into_iter()
                    .map(|p| position(kind, p))
                    .collect();
                assert_eq!(got, want, "{kind} {shape:?} row {row}");
            }
        }
    }
}

#[test]
fn find_in_set_over_a_long_constant_list_finds_the_first_place() {
    let function = unicode::find_in_set();
    let list: String = (0..40).map(|i| format!("w{}", i % 30)).collect::<Vec<_>>().join(",");
    let words = [Some("w0"), Some("w29"), Some("w40"), None];
    for kind in &TEXT_KINDS {
        let got = rows(
            &call(
                &function,
                vec![
                    array(texts(kind, &words)),
                    scalar(texts(kind, &[Some(list.as_str())]).remove(0)),
                ],
                words.len(),
            )
            .expect("found"),
        );
        let want: Vec<ScalarValue> =
            [Some(1), Some(30), Some(0), None].into_iter().map(|p| position(kind, p)).collect();
        assert_eq!(got, want, "{kind}");
    }
}

#[test]
fn strpos_gives_the_place_of_a_text_in_characters_in_every_shape() {
    let function = unicode::strpos();
    let haystacks =
        [Some("abcabc"), Some("héllo wörld"), None, Some("x"), Some(""), Some("ÉMILE zola")];
    let needles = [Some("ca"), Some("wö"), Some("a"), None, Some(""), Some("zo")];
    for kind in &TEXT_KINDS {
        for shape in SHAPES {
            for row in [0, 1, 3] {
                let got = two(&function, kind, &haystacks, &needles, shape, row);
                let want: Vec<ScalarValue> =
                    expected(&haystacks, &needles, shape, row, char_position)
                        .into_iter()
                        .map(|p| position(kind, p))
                        .collect();
                assert_eq!(got, want, "{kind} {shape:?} row {row}");
            }
        }
    }
}

fn translated(text: &str, from: &str, to: &str) -> String {
    let to: Vec<char> = to.chars().collect();
    text.chars()
        .filter_map(|c| match from.chars().position(|f| f == c) {
            Some(i) => to.get(i).copied(),
            None => Some(c),
        })
        .collect()
}

#[test]
fn translate_replaces_and_deletes_characters_with_constant_or_column_sets() {
    let function = unicode::translate();
    let strings = [Some("12345"), Some("héllo"), None, Some("abcabc")];
    let froms = [Some("143"), Some("é"), Some("x"), Some("cb")];
    let tos = [Some("ax"), Some("e"), Some("y"), Some("Ć")];
    for kind in &TEXT_KINDS {
        let text_column = array(texts(kind, &strings));
        // Sets as columns of plain texts, with and without a null among the texts.
        let got = rows(
            &call(
                &function,
                vec![
                    text_column.clone(),
                    array(texts(&DataType::Utf8, &froms)),
                    array(texts(&DataType::Utf8, &tos)),
                ],
                4,
            )
            .expect("translated"),
        );
        let want: Vec<Option<String>> =
            (0..4).map(|i| Some(translated(strings[i]?, froms[i]?, tos[i]?))).collect();
        let want_refs: Vec<Option<&str>> = want.iter().map(Option::as_deref).collect();
        assert_eq!(got, texts(kind, &want_refs), "{kind}");
        let full = [Some("abc"), Some("ééé")];
        let got = rows(
            &call(
                &function,
                vec![
                    array(texts(kind, &full)),
                    array(texts(&DataType::Utf8, &[Some("a"), Some("é")])),
                    array(texts(&DataType::Utf8, &[Some("ä"), Some("")])),
                ],
                2,
            )
            .expect("translated"),
        );
        assert_eq!(got, texts(kind, &[Some("äbc"), Some("")]), "{kind}");
        // Constant sets.
        for (from, to) in [("143", "ax"), ("éh", "E")] {
            let got = rows(
                &call(
                    &function,
                    vec![
                        text_column.clone(),
                        scalar(ScalarValue::from(from)),
                        scalar(ScalarValue::from(to)),
                    ],
                    4,
                )
                .expect("translated"),
            );
            let want: Vec<Option<String>> =
                strings.iter().map(|s| s.map(|s| translated(s, from, to))).collect();
            let want_refs: Vec<Option<&str>> = want.iter().map(Option::as_deref).collect();
            assert_eq!(got, texts(kind, &want_refs), "{kind} {from} {to}");
        }
    }
}

fn capitalised(text: &str) -> String {
    let mut previous_is_word = false;
    text.chars()
        .flat_map(|c| {
            let out: Vec<char> = if previous_is_word {
                c.to_lowercase().collect()
            } else {
                c.to_uppercase().collect()
            };
            previous_is_word = c.is_alphanumeric();
            out
        })
        .collect()
}

#[test]
fn initcap_capitalises_each_word_of_ascii_and_other_texts() {
    let function = unicode::initcap();
    let ascii = [Some("hello WORLD"), None, Some("a-b c_d 1st"), Some("")];
    let other = [Some("émile ZOLA"), Some("ÀBC déf"), None, Some("x")];
    for kind in &TEXT_KINDS {
        for values in [&ascii, &other] {
            let got =
                rows(&call(&function, vec![array(texts(kind, values))], 4).expect("capitalised"));
            let want: Vec<Option<String>> = values.iter().map(|s| s.map(capitalised)).collect();
            let want_refs: Vec<Option<&str>> = want.iter().map(Option::as_deref).collect();
            assert_eq!(got, texts(kind, &want_refs), "{kind} {values:?}");
        }
        let one = rows(
            &call(&function, vec![scalar(texts(kind, &[Some("ñandú grande")]).remove(0))], 1)
                .expect("capitalised"),
        );
        assert_eq!(one, texts(kind, &[Some("Ñandú Grande")]), "{kind}");
    }
}
