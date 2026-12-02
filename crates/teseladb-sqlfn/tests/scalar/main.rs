//! The scalar functions (025 FR-012, FR-040): the clock, the seed and the zone of a statement come from outside,
//! regular expressions run on the node's engine, digests come from the node's cryptography, and text encodings are
//! the node's own.

use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, AsArray, BinaryArray, Float64Array, StringArray};
use teseladb_columns::datatypes::{DataType, Field};
use teseladb_columns::time::{DateTime, TimeZone, Utc};
use teseladb_sqlfn::env::{Generator, StatementEnv};
use teseladb_sqlfn::scalar;
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::{ColumnarValue, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF};

/// Calls `function` on `args` over `rows` rows with the options `config`.
fn call_with(
    function: &ScalarUDF,
    args: Vec<ColumnarValue>,
    rows: usize,
    config: ConfigOptions,
) -> Result<ArrayRef> {
    let arg_fields: Vec<_> = args
        .iter()
        .enumerate()
        .map(|(index, arg)| Rc::new(Field::new(format!("a{index}"), arg.data_type(), true)))
        .collect();
    let scalars: Vec<Option<&ScalarValue>> = args
        .iter()
        .map(|arg| match arg {
            ColumnarValue::Scalar(value) => Some(value),
            ColumnarValue::Array(_) => None,
        })
        .collect();
    let return_field = function.return_field_from_args(ReturnFieldArgs {
        arg_fields: &arg_fields,
        scalar_arguments: &scalars,
    })?;
    function
        .invoke_with_args(ScalarFunctionArgs {
            args,
            arg_fields,
            number_rows: rows,
            return_field,
            config_options: Rc::new(config),
        })?
        .into_array(rows)
}

/// Calls `function` on `args` over `rows` rows with the default options.
fn call(function: &ScalarUDF, args: Vec<ColumnarValue>, rows: usize) -> Result<ArrayRef> {
    call_with(function, args, rows, ConfigOptions::default())
}

fn text(value: &str) -> ColumnarValue {
    ColumnarValue::Scalar(ScalarValue::Utf8(Some(value.to_string())))
}

fn texts(values: &[&str]) -> ColumnarValue {
    ColumnarValue::Array(Rc::new(StringArray::from(values.to_vec())))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn instant() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 30, 12, 34, 56).single().expect("a date of the calendar")
}

#[test]
fn the_same_seed_gives_the_same_random_values_and_another_seed_others() -> Result<()> {
    let first = StatementEnv::new(instant(), 7, None);
    let again = StatementEnv::new(instant(), 7, None);
    let other = StatementEnv::new(instant(), 8, None);
    let draw = |env: &StatementEnv| -> Result<Vec<f64>> {
        let random = Rc::clone(&env.seeded_functions()[0]);
        assert_eq!(random.name(), "random");
        let values = call(&random, vec![], 1_000)?;
        Ok(values.as_primitive::<teseladb_columns::datatypes::Float64Type>().values().to_vec())
    };
    let (a, b, c) = (draw(&first)?, draw(&again)?, draw(&other)?);
    assert_eq!(a, b, "a statement replayed with its seed draws the same values");
    assert_ne!(a, c);
    assert!(a.iter().all(|value| (0.0..1.0).contains(value)));
    let mean = a.iter().sum::<f64>() / a.len() as f64;
    assert!((0.45..0.55).contains(&mean), "the values spread over [0, 1): mean {mean}");
    Ok(())
}

#[test]
fn random_draws_new_values_on_each_batch_of_a_statement() -> Result<()> {
    let env = StatementEnv::new(instant(), 1, None);
    let random = Rc::clone(&env.seeded_functions()[0]);
    let first = call(&random, vec![], 4)?;
    let second = call(&random, vec![], 4)?;
    assert_ne!(
        first.as_any().downcast_ref::<Float64Array>().map(|a| a.values().to_vec()),
        second.as_any().downcast_ref::<Float64Array>().map(|a| a.values().to_vec())
    );
    Ok(())
}

#[test]
fn uuid_gives_version_four_values_from_the_seed_of_the_statement() -> Result<()> {
    let env = StatementEnv::new(instant(), 99, None);
    let uuid = Rc::clone(&env.seeded_functions()[1]);
    assert_eq!(uuid.name(), "uuid");
    let values = call(&uuid, vec![], 3)?;
    let values = values.as_string::<i32>();
    for value in values.iter().flatten() {
        assert_eq!(value.len(), 36);
        assert_eq!(&value[14..15], "4", "the version digit of {value}");
        assert!(matches!(&value[19..20], "8" | "9" | "a" | "b"), "the variant of {value}");
        assert_eq!(value.matches('-').count(), 4);
    }
    let replay = call(&StatementEnv::new(instant(), 99, None).seeded_functions()[1], vec![], 3)?;
    assert_eq!(values, replay.as_string::<i32>());
    Ok(())
}

#[test]
fn a_generator_with_the_same_seed_repeats_its_values() {
    let (a, b) = (Generator::new(5), Generator::new(5));
    assert_eq!(
        (0..8).map(|_| a.next_u64()).collect::<Vec<_>>(),
        (0..8).map(|_| b.next_u64()).collect::<Vec<_>>()
    );
}

#[test]
fn the_statement_gives_its_instant_to_the_planning_and_its_zone_to_the_options() -> Result<()> {
    let env = StatementEnv::new(instant(), 0, Some("Europe/Madrid".to_string()));
    let props = env.execution_props(Rc::new(ConfigOptions::default()));
    assert_eq!(props.query_execution_start_time, Some(instant()));
    let mut config = ConfigOptions::default();
    env.configure(&mut config)?;
    assert_eq!(
        config.execution.time_zone.as_ref().map(|zone| zone.as_str()),
        Some("Europe/Madrid")
    );
    assert!(
        StatementEnv::new(instant(), 0, Some("Mars/Olympus".to_string()))
            .configure(&mut config)
            .is_err()
    );
    Ok(())
}

#[test]
fn digests_are_those_of_the_standard_vectors() -> Result<()> {
    let digest = scalar::crypto::digest();
    let cases = [
        ("md5", "900150983cd24fb0d6963f7d28e17f72"),
        ("sha224", "23097d223405d8228642a477bda255b32aadbce4bda0b3f7e36c9da7"),
        ("sha256", "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
        (
            "sha384",
            "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7",
        ),
        (
            "sha512",
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f",
        ),
        // RFC 7693, appendices A and B.
        (
            "blake2b",
            "ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d17d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923",
        ),
        ("blake2s", "508c5e8c327c14e2e1a72ba34eeb452f37458b209ed63a294d999b4c86675982"),
        ("blake3", "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85"),
    ];
    for (algorithm, expected) in cases {
        let result = call(&digest, vec![texts(&["abc"]), text(algorithm)], 1)?;
        assert_eq!(hex(result.as_binary::<i32>().value(0)), expected, "{algorithm}");
    }
    Ok(())
}

#[test]
fn base64_and_hex_go_and_come_back_and_refuse_text_that_is_not_theirs() -> Result<()> {
    let encode = scalar::encoding::encode();
    let decode = scalar::encoding::decode();
    // The planner gives both functions their input as bytes.
    let bytes = |values: Vec<&[u8]>| ColumnarValue::Array(Rc::new(BinaryArray::from(values)));
    for format in ["base64", "base64pad", "hex"] {
        let input: Vec<&[u8]> = vec![b"", b"f", b"fo", b"foo", b"foob", "ñandú".as_bytes()];
        let encoded = call(&encode, vec![bytes(input), text(format)], 6)?;
        let encoded: Vec<String> =
            encoded.as_string::<i32>().iter().map(|v| v.unwrap_or_default().to_string()).collect();
        let back = call(
            &decode,
            vec![bytes(encoded.iter().map(|v| v.as_bytes()).collect()), text(format)],
            6,
        )?;
        let back: Vec<&[u8]> =
            back.as_binary::<i32>().iter().map(|v| v.unwrap_or_default()).collect();
        assert_eq!(
            back,
            vec![&b""[..], b"f", b"fo", b"foo", b"foob", "ñandú".as_bytes()],
            "{format}"
        );
        if format == "base64pad" {
            assert_eq!(encoded[1], "Zg==");
        }
        if format == "base64" {
            assert_eq!(encoded[1], "Zg");
        }
    }
    for format in ["base64", "base64pad", "hex"] {
        let error = call(&decode, vec![bytes(vec![b"invalid"]), text(format)], 1)
            .expect_err("not that encoding");
        // An array is decoded into one buffer, whose error names the encoding as the original's does.
        let named = if format == "hex" { "hex" } else { "base64" };
        assert!(error.to_string().contains(&format!("Failed to decode from {named}")), "{error}");
        let one = ColumnarValue::Scalar(ScalarValue::Binary(Some(b"invalid".to_vec())));
        let error = call(&decode, vec![one, text(format)], 1).expect_err("not that encoding");
        assert!(
            error.to_string().contains(&format!("Failed to decode value using {format}")),
            "{error}"
        );
    }
    Ok(())
}

#[test]
fn malformed_base64_and_hex_are_refused_and_uppercase_hex_is_read() -> Result<()> {
    let decode = scalar::encoding::decode();
    let one = |value: &[u8]| ColumnarValue::Scalar(ScalarValue::Binary(Some(value.to_vec())));
    for (value, format) in [
        (&b"Zg==="[..], "base64pad"),
        (b"Zg=", "base64pad"),
        (b"Z", "base64"),
        (b"Zm9v*A", "base64"),
        (b"abc", "hex"),
        (b"zz", "hex"),
    ] {
        let error = call(&decode, vec![one(value), text(format)], 1);
        assert!(error.is_err(), "{format}: {:?}", String::from_utf8_lossy(value));
    }
    let upper = call(&decode, vec![one(b"ABCDEF"), text("hex")], 1)?;
    assert_eq!(upper.as_binary::<i32>().value(0), [0xAB, 0xCD, 0xEF]);
    Ok(())
}

#[test]
fn regular_expressions_run_on_the_nodes_engine() -> Result<()> {
    let like = scalar::regex::regexp_like();
    let result = call(&like, vec![texts(&["Abc", "xyz"]), text("^a"), text("i")], 2)?;
    let result = result.as_boolean();
    assert!(result.value(0) && !result.value(1));

    let replace = scalar::regex::regexp_replace();
    let result = call(
        &replace,
        vec![texts(&["2026-11-30"]), text(r"(\d+)-(\d+)-(\d+)"), text(r"\3/\2/\1")],
        1,
    )?;
    assert_eq!(result.as_string::<i32>().value(0), "30/11/2026");

    let count = scalar::regex::regexp_count();
    let result = call(&count, vec![texts(&["a1b22c333"]), text(r"\d+")], 1)?;
    assert_eq!(result.as_primitive::<teseladb_columns::datatypes::Int64Type>().value(0), 3);

    let error = call(&like, vec![texts(&["a"]), text("(")], 1)
        .expect_err("a pattern that does not compile");
    assert!(error.to_string().contains("Regular expression did not compile"), "{error}");
    Ok(())
}

#[test]
fn a_replacement_takes_the_groups_of_each_match_as_the_search_found_them() {
    use teseladb_sqlfn::scalar::kernels::engine::Regex;
    let cases = [
        // pattern, text, replacement, limit, expected
        (r"(\w+)@(\w+)", "ana@uno, eva@dos", "$2:$1", 0, "uno:ana, dos:eva"),
        (r"(?<user>\w+)@(?<host>\w+)", "ana@uno", "${host}/${user}", 0, "uno/ana"),
        (r"(a)|(b)", "abab", "[$1$2]", 0, "[a][b][a][b]"),
        (r"(a)|(b)", "abab", "<$2>", 2, "<><b>ab"),
        // Empty matches: one at each place, none right after a match.
        (r"x*", "abc", "-", 0, "-a-b-c-"),
        (r"b*", "abbc", "-", 0, "-a-c-"),
        (r"", "ñu", "|", 0, "|ñ|u|"),
        // A look behind the start of each search sees the text before it.
        (r"(?<=a)b", "abab", "X", 0, "aXaX"),
        (r"^a", "aaa", "X", 0, "Xaa"),
        (r"\d+", "no digits", "#", 0, "no digits"),
        (r"(\d)(\d)", "1234", "$2$1$$", 1, "21$34"),
    ];
    for (pattern, text, replacement, limit, expected) in cases {
        let regex = Regex::new(pattern).expect("a pattern that compiles");
        let replaced = regex.replacen(text, limit, replacement).expect("a search that ends");
        assert_eq!(replaced, expected, "{pattern} on {text}");
        // The groups each match gives are those of a search from its start.
        for captures in regex.captures_iter(text) {
            let captures = captures.expect("a search that ends");
            let whole = captures.get(0).expect("the whole match");
            let again =
                regex.captures_at(text, whole.start()).expect("a search").expect("the same match");
            assert_eq!(
                captures.iter().map(|g| g.map(|g| g.range())).collect::<Vec<_>>(),
                again.iter().map(|g| g.map(|g| g.range())).collect::<Vec<_>>(),
                "{pattern} on {text}"
            );
        }
    }
}

#[test]
fn a_general_category_is_named_by_its_long_name_as_well_as_by_its_short_one() {
    use teseladb_sqlfn::scalar::kernels::engine::Regex;
    let cases = [
        // pattern, text, whether it matches
        (r"^[\p{Letter}-]+$", "Düsseldorf-Nord", true),
        (r"^[\p{Letter}-]+$", "Düsseldorf 2", false),
        (r"^\p{Uppercase_Letter}", "Москва", true),
        (r"^\p{uppercase letter}", "москва", false),
        (r"^\P{Decimal_Number}+$", "abc", true),
        (r"^\p{^Number}+$", "abc", true),
        (r"\p{Currency_Symbol}", "5 €", true),
        (r"^\p{Arabic}+$", "إسرائيل", true),
        (r"^\p{L}+$", "ñu", true),
        // An escaped backslash before `p` is a backslash, not a property.
        (r"\\p{Letter}", r"\p{Letter}", true),
    ];
    for (pattern, text, expected) in cases {
        let regex = Regex::new(pattern).expect("a pattern that compiles");
        assert_eq!(
            regex.is_match(text).expect("a search that ends"),
            expected,
            "{pattern} on {text}"
        );
        assert_eq!(regex.as_str(), pattern, "the pattern is the one written");
    }
    assert!(Regex::new(r"\p{Not_A_Category}").is_err(), "an unknown property");
}

#[test]
fn a_named_zone_at_the_end_of_a_timestamp_is_read_from_the_zone_database() -> Result<()> {
    let to_timestamp = scalar::datetime::to_timestamp_seconds(&ConfigOptions::default());
    let result = call(
        &to_timestamp,
        vec![texts(&["2026-07-01 12:00:00 Europe/Madrid"]), text("%Y-%m-%d %H:%M:%S %Z")],
        1,
    )?;
    let seconds =
        result.as_primitive::<teseladb_columns::datatypes::TimestampSecondType>().value(0);
    // Madrid is two hours ahead of UTC in summer.
    assert_eq!(
        seconds,
        Utc.with_ymd_and_hms(2026, 7, 1, 10, 0, 0).single().expect("a date").timestamp()
    );
    let error = call(
        &to_timestamp,
        vec![texts(&["2026-07-01 12:00:00 Nowhere/Land"]), text("%Y-%m-%d %H:%M:%S %Z")],
        1,
    )
    .expect_err("a zone that is not in the database");
    assert!(error.to_string().contains("Nowhere/Land"), "{error}");
    Ok(())
}

#[test]
fn every_function_has_a_name_of_its_own_and_its_documentation() {
    let mut names = std::collections::BTreeSet::new();
    for function in scalar::all_default_functions()
        .iter()
        .chain(scalar::nested::all_default_nested_functions().iter())
    {
        assert!(names.insert(function.name().to_lowercase()), "{} twice", function.name());
        assert!(function.documentation().is_some(), "{} has no documentation", function.name());
    }
    assert!(names.len() >= 183, "{} functions", names.len());
}

#[test]
fn a_value_of_the_columns_flows_through_a_string_function() -> Result<()> {
    let upper = scalar::string::upper();
    let result = call(&upper, vec![texts(&["teselas", "ñu"])], 2)?;
    assert_eq!(
        result.as_string::<i32>().iter().collect::<Vec<_>>(),
        vec![Some("TESELAS"), Some("ÑU")]
    );
    assert_eq!(result.data_type(), &DataType::Utf8);
    Ok(())
}
