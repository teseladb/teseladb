//! isnan, to_hex and ascii over every kind they take (025 T043, T212): as a column and as a constant, with nulls,
//! and the kinds they do not take refused — each value as a Rust oracle of the original's rule gives it.

use std::rc::Rc;

use teseladb_columns::array::{ArrayRef, DictionaryArray, NullArray};
use teseladb_columns::datatypes::{DataType, Int16Type};
use teseladb_sqlfn::scalar::{math, string};
use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::expr::ColumnarValue;

use crate::{TEXT_KINDS, array, assert_error, call, rows, scalar, texts};

fn booleans(values: &[Option<bool>]) -> Vec<ScalarValue> {
    values.iter().map(|v| ScalarValue::Boolean(*v)).collect()
}

#[test]
fn isnan_is_true_only_for_a_float_that_is_not_a_number() {
    let isnan = math::isnan();
    let columns: Vec<(Vec<ScalarValue>, [Option<bool>; 3])> = vec![
        (
            vec![
                ScalarValue::Float64(Some(f64::NAN)),
                ScalarValue::Float64(Some(1.0)),
                ScalarValue::Float64(None),
            ],
            [Some(true), Some(false), None],
        ),
        (
            vec![
                ScalarValue::Float32(Some(-f32::NAN)),
                ScalarValue::Float32(Some(0.0)),
                ScalarValue::Float32(None),
            ],
            [Some(true), Some(false), None],
        ),
        (
            vec![ScalarValue::Int8(Some(1)), ScalarValue::Int8(None), ScalarValue::Int8(Some(-1))],
            [Some(false), None, Some(false)],
        ),
        (
            vec![
                ScalarValue::Int16(Some(1)),
                ScalarValue::Int16(None),
                ScalarValue::Int16(Some(2)),
            ],
            [Some(false), None, Some(false)],
        ),
        (
            vec![
                ScalarValue::Int32(Some(1)),
                ScalarValue::Int32(None),
                ScalarValue::Int32(Some(2)),
            ],
            [Some(false), None, Some(false)],
        ),
        (
            vec![
                ScalarValue::Int64(Some(1)),
                ScalarValue::Int64(None),
                ScalarValue::Int64(Some(2)),
            ],
            [Some(false), None, Some(false)],
        ),
        (
            vec![
                ScalarValue::UInt8(Some(1)),
                ScalarValue::UInt8(None),
                ScalarValue::UInt8(Some(2)),
            ],
            [Some(false), None, Some(false)],
        ),
        (
            vec![
                ScalarValue::UInt16(Some(1)),
                ScalarValue::UInt16(None),
                ScalarValue::UInt16(Some(2)),
            ],
            [Some(false), None, Some(false)],
        ),
        (
            vec![
                ScalarValue::UInt32(Some(1)),
                ScalarValue::UInt32(None),
                ScalarValue::UInt32(Some(2)),
            ],
            [Some(false), None, Some(false)],
        ),
        (
            vec![
                ScalarValue::UInt64(Some(1)),
                ScalarValue::UInt64(None),
                ScalarValue::UInt64(Some(2)),
            ],
            [Some(false), None, Some(false)],
        ),
        (
            vec![
                ScalarValue::Decimal32(Some(1), 5, 2),
                ScalarValue::Decimal32(None, 5, 2),
                ScalarValue::Decimal32(Some(3), 5, 2),
            ],
            [Some(false), None, Some(false)],
        ),
        (
            vec![
                ScalarValue::Decimal64(Some(1), 12, 2),
                ScalarValue::Decimal64(None, 12, 2),
                ScalarValue::Decimal64(Some(3), 12, 2),
            ],
            [Some(false), None, Some(false)],
        ),
        (
            vec![
                ScalarValue::Decimal128(Some(1), 20, 2),
                ScalarValue::Decimal128(None, 20, 2),
                ScalarValue::Decimal128(Some(3), 20, 2),
            ],
            [Some(false), None, Some(false)],
        ),
        (
            vec![
                ScalarValue::Decimal256(Some(1.into()), 40, 2),
                ScalarValue::Decimal256(None, 40, 2),
                ScalarValue::Decimal256(Some(3.into()), 40, 2),
            ],
            [Some(false), None, Some(false)],
        ),
    ];
    for (values, expected) in columns {
        let kind = values[0].data_type();
        let got = rows(&call(&isnan, vec![array(values.clone())], 3).expect("a column"));
        assert_eq!(got, booleans(&expected), "{kind}");
        for (value, want) in values.into_iter().zip(expected) {
            let got = rows(&call(&isnan, vec![scalar(value)], 1).expect("a constant"));
            assert_eq!(got, booleans(&[want]), "{kind}");
        }
    }
    let nulls: ArrayRef = Rc::new(NullArray::new(2));
    let got = rows(&call(&isnan, vec![ColumnarValue::Array(nulls)], 2).expect("nulls"));
    assert_eq!(got, booleans(&[None, None]));
    assert_error(call(&isnan, vec![scalar(ScalarValue::from("x"))], 1), "Unsupported data type");
    assert_error(
        call(&isnan, vec![array(vec![ScalarValue::from("x")])], 1),
        "Unsupported data type",
    );
}

#[test]
fn to_hex_writes_each_integer_with_a_negative_one_as_sixty_four_bits() {
    let to_hex = string::to_hex();
    // A negative integer of any width is written as the 64-bit two's complement, as the original writes it.
    let cases: Vec<(ScalarValue, String)> = vec![
        (ScalarValue::Int8(Some(-1)), format!("{:x}", -1i64)),
        (ScalarValue::Int8(Some(100)), format!("{:x}", 100)),
        (ScalarValue::UInt8(Some(200)), format!("{:x}", 200u8)),
        (ScalarValue::Int16(Some(-300)), format!("{:x}", -300i64)),
        (ScalarValue::UInt16(Some(60_000)), format!("{:x}", 60_000u16)),
        (ScalarValue::Int32(Some(-70_000)), format!("{:x}", -70_000i64)),
        (ScalarValue::UInt32(Some(4_000_000_000)), format!("{:x}", 4_000_000_000u32)),
        (ScalarValue::Int64(Some(-5)), format!("{:x}", -5i64)),
        (ScalarValue::UInt64(Some(u64::MAX)), format!("{:x}", u64::MAX)),
    ];
    for (value, hex) in cases {
        let kind = value.data_type();
        let null = ScalarValue::try_from(&kind).expect("a null");
        let got = rows(&call(&to_hex, vec![scalar(value.clone())], 1).expect("a constant"));
        assert_eq!(got, [ScalarValue::Utf8(Some(hex.clone()))], "{kind}");
        let got =
            rows(&call(&to_hex, vec![array(vec![value, null.clone()])], 2).expect("a column"));
        assert_eq!(got, [ScalarValue::Utf8(Some(hex)), ScalarValue::Utf8(None)], "{kind}");
        let got = rows(&call(&to_hex, vec![scalar(null)], 1).expect("a null"));
        assert_eq!(got, [ScalarValue::Utf8(None)], "{kind}");
    }
    assert_error(
        call(&to_hex, vec![array(vec![ScalarValue::Float64(Some(1.0))])], 1),
        "Unsupported data type",
    );
    assert_error(
        call(&to_hex, vec![scalar(ScalarValue::Float64(Some(1.0)))], 1),
        "Unexpected argument type",
    );
}

#[test]
fn ascii_gives_the_code_of_the_first_character() {
    let ascii = string::ascii();
    let values = [Some("abc"), Some(""), None, Some("été"), Some("€uro")];
    let codes: Vec<ScalarValue> = [Some(97), Some(0), None, Some('é' as i32), Some('€' as i32)]
        .into_iter()
        .map(ScalarValue::Int32)
        .collect();
    for kind in &TEXT_KINDS {
        let got = rows(&call(&ascii, vec![array(texts(kind, &values))], 5).expect("a column"));
        assert_eq!(got, codes, "{kind}");
        let no_nulls = [Some("A"), Some("ñ")];
        let got = rows(&call(&ascii, vec![array(texts(kind, &no_nulls))], 2).expect("a column"));
        assert_eq!(
            got,
            [ScalarValue::Int32(Some(65)), ScalarValue::Int32(Some('ñ' as i32))],
            "{kind}"
        );
        for (value, code) in values.iter().zip(&codes) {
            let got = rows(
                &call(&ascii, vec![scalar(texts(kind, &[*value]).remove(0))], 1)
                    .expect("a constant"),
            );
            assert_eq!(got.as_slice(), std::slice::from_ref(code), "{kind}");
        }
    }
    // A dictionary gives a dictionary of codes.
    let dictionary: DictionaryArray<Int16Type> =
        vec![Some("x"), None, Some("y"), Some("x")].into_iter().collect();
    let got =
        call(&ascii, vec![ColumnarValue::Array(Rc::new(dictionary))], 4).expect("a dictionary");
    assert!(matches!(got.data_type(), DataType::Dictionary(_, _)), "{}", got.data_type());
    let codes: Vec<Option<i32>> = rows(&got)
        .into_iter()
        .map(|v| match v {
            ScalarValue::Dictionary(_, inner) => match *inner {
                ScalarValue::Int32(c) => c,
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(codes, [Some(120), None, Some(121), Some(120)]);
    let constant =
        ScalarValue::Dictionary(Box::new(DataType::Int8), Box::new(ScalarValue::from("z")));
    let got = rows(&call(&ascii, vec![scalar(constant)], 1).expect("a dictionary constant"));
    assert_eq!(
        got,
        [ScalarValue::Dictionary(
            Box::new(DataType::Int8),
            Box::new(ScalarValue::Int32(Some(122)))
        )]
    );
}
