//! Function signatures (025 T043, T212): how many arguments each form takes, how it reads in an error with and
//! without the parameters' names, which names it accepts, the types it offers as examples and how a class of
//! types matches and casts an argument — as the original's signatures answer.

use std::rc::Rc;

use teseladb_columns::datatypes::{
    DataType, Decimal128Type, DecimalType, Field, IntervalUnit, TimeUnit,
};
use teseladb_sqlplan::common::types::{
    LogicalTypeRef, NativeType, logical_binary, logical_date, logical_int64, logical_string,
};
use teseladb_sqlplan::common::utils::ListCoercion;
use teseladb_sqlplan::expr_common::signature::{
    Arity, ArrayFunctionArgument, ArrayFunctionSignature, Coercion, EncodingPreservation,
    Signature, TIMEZONE_WILDCARD, TypeSignature, TypeSignatureClass, Volatility,
};

fn array_of(arguments: Vec<ArrayFunctionArgument>) -> TypeSignature {
    TypeSignature::ArraySignature(ArrayFunctionSignature::Array {
        arguments,
        array_coercion: Some(ListCoercion::FixedSizedListToList),
    })
}

/// A string argument that also takes bytes, and a timestamp of any unit and zone.
fn coercions() -> Vec<Coercion> {
    vec![
        Coercion::new_exact(TypeSignatureClass::Timestamp),
        Coercion::new_implicit_native(
            logical_string(),
            vec![TypeSignatureClass::Native(logical_binary())],
        ),
    ]
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|n| n.to_string()).collect()
}

#[test]
fn each_form_takes_a_fixed_number_of_arguments_or_any_number() {
    use TypeSignature as T;
    let fixed = [
        (T::Exact(vec![DataType::Int32, DataType::Utf8]), 2),
        (T::Uniform(3, vec![DataType::Int64]), 3),
        (T::Numeric(1), 1),
        (T::String(2), 2),
        (T::Comparable(2), 2),
        (T::Any(4), 4),
        (T::Coercible(coercions()), 2),
        (T::Nullary, 0),
        (array_of(vec![ArrayFunctionArgument::Array, ArrayFunctionArgument::Index]), 2),
        (T::ArraySignature(ArrayFunctionSignature::RecursiveArray), 1),
        (T::ArraySignature(ArrayFunctionSignature::MapArray), 1),
        (T::OneOf(vec![T::Exact(vec![DataType::Int8]), T::Any(3), T::Nullary]), 3),
    ];
    for (signature, n) in fixed {
        assert_eq!(signature.arity(), Arity::Fixed(n), "{signature}");
    }
    for signature in [
        T::Variadic(vec![DataType::Int32]),
        T::VariadicAny,
        T::UserDefined,
        T::OneOf(vec![T::Exact(vec![DataType::Int8]), T::VariadicAny]),
        T::OneOf(vec![]),
    ] {
        assert_eq!(signature.arity(), Arity::Variable, "{signature}");
    }
    assert!(T::OneOf(vec![]).is_one_of());
    assert!(!T::Nullary.is_one_of());
}

#[test]
fn each_form_displays_its_kind_and_types() {
    use TypeSignature as T;
    let cases = [
        (T::Variadic(vec![DataType::Int32, DataType::Utf8]), "Variadic(Int32, Utf8)"),
        (T::UserDefined, "UserDefined"),
        (T::VariadicAny, "VariadicAny"),
        (T::Uniform(2, vec![DataType::Int32, DataType::Int64]), "Uniform(2, [Int32, Int64])"),
        (T::Exact(vec![DataType::Int32]), "Exact(Int32)"),
        (T::Coercible(coercions()), "Coercible(Timestamp, String)"),
        (T::Comparable(2), "Comparable(2)"),
        (T::Any(1), "Any(1)"),
        (T::OneOf(vec![T::Nullary, T::Numeric(1)]), "OneOf(Nullary, Numeric(1))"),
        (
            array_of(vec![
                ArrayFunctionArgument::Array,
                ArrayFunctionArgument::Element,
                ArrayFunctionArgument::Index,
                ArrayFunctionArgument::String,
            ]),
            "ArraySignature(array, element, index, string)",
        ),
        (
            T::ArraySignature(ArrayFunctionSignature::RecursiveArray),
            "ArraySignature(recursive_array)",
        ),
        (T::ArraySignature(ArrayFunctionSignature::MapArray), "ArraySignature(map_array)"),
        (T::Numeric(3), "Numeric(3)"),
        (T::String(2), "String(2)"),
        (T::Nullary, "Nullary"),
    ];
    for (signature, text) in cases {
        assert_eq!(signature.to_string(), text);
    }
}

#[test]
fn each_form_reads_in_an_error_as_its_argument_types() {
    use TypeSignature as T;
    let cases: Vec<(T, Vec<&str>)> = vec![
        (T::Nullary, vec!["NullAry()"]),
        (T::Variadic(vec![DataType::Int32, DataType::Utf8]), vec!["Int32/Utf8, .."]),
        (T::Uniform(2, vec![DataType::Int32, DataType::Int64]), vec!["Int32/Int64, Int32/Int64"]),
        (T::String(1), vec!["String(1)"]),
        (T::Numeric(2), vec!["Numeric(2)"]),
        (T::Comparable(3), vec!["Comparable(3)"]),
        (T::Coercible(coercions()), vec!["Timestamp, String"]),
        (T::Exact(vec![DataType::Int32, DataType::Utf8]), vec!["Int32, Utf8"]),
        (T::Any(2), vec!["Any, Any"]),
        (T::UserDefined, vec!["UserDefined"]),
        (T::VariadicAny, vec!["Any, .., Any"]),
        (T::OneOf(vec![T::Exact(vec![DataType::Int32]), T::Any(1)]), vec!["Int32", "Any"]),
        (T::ArraySignature(ArrayFunctionSignature::MapArray), vec!["map_array"]),
    ];
    for (signature, text) in cases {
        assert_eq!(signature.to_string_repr(), text, "{signature}");
        // Without names, the form with names reads the same.
        assert_eq!(signature.to_string_repr_with_names(None), text, "{signature}");
    }
}

#[test]
fn with_the_parameters_names_each_argument_reads_as_its_name_and_type() {
    use TypeSignature as T;
    let two = names(&["a", "b"]);
    let cases: Vec<(T, Vec<&str>)> = vec![
        (T::Exact(vec![DataType::Int32, DataType::Utf8]), vec!["a: Int32, b: Utf8"]),
        (T::Any(2), vec!["a: Any, b: Any"]),
        (
            T::Uniform(2, vec![DataType::Int32, DataType::Int64]),
            vec!["a: Int32/Int64, b: Int32/Int64"],
        ),
        (T::Coercible(coercions()), vec!["a: Timestamp, b: String"]),
        (T::Comparable(2), vec!["a: Comparable, b: Comparable"]),
        (T::Numeric(2), vec!["a: Numeric, b: Numeric"]),
        (T::String(2), vec!["a: String, b: String"]),
        (T::Nullary, vec!["NullAry()"]),
        (
            array_of(vec![ArrayFunctionArgument::Array, ArrayFunctionArgument::Element]),
            vec!["a: array, b: element"],
        ),
        (T::ArraySignature(ArrayFunctionSignature::RecursiveArray), vec!["a: recursive_array"]),
        (T::ArraySignature(ArrayFunctionSignature::MapArray), vec!["a: map_array"]),
        (
            T::OneOf(vec![T::Exact(vec![DataType::Int32, DataType::Utf8]), T::Any(2)]),
            vec!["a: Int32, b: Utf8", "a: Any, b: Any"],
        ),
        (T::UserDefined, vec!["a, b"]),
        (T::Variadic(vec![DataType::Int32]), vec!["Int32, .."]),
        (T::VariadicAny, vec!["Any, .., Any"]),
    ];
    for (signature, text) in cases {
        assert_eq!(signature.to_string_repr_with_names(Some(&two)), text, "{signature}");
    }
    // Forms that read the same with or without names when none are given.
    for (signature, text) in [
        (T::Comparable(2), "Comparable(2)"),
        (T::Numeric(1), "Numeric(1)"),
        (T::String(1), "String(1)"),
        (array_of(vec![ArrayFunctionArgument::Array]), "array"),
    ] {
        assert_eq!(signature.to_string_repr_with_names(None), vec![text]);
    }
}

#[test]
fn parameter_names_must_match_the_arity_and_be_distinct() {
    let exact = || Signature::exact(vec![DataType::Int32, DataType::Utf8], Volatility::Immutable);
    let named = exact().with_parameter_names(vec!["count", "name"]).expect("two names");
    assert_eq!(named.parameter_names, Some(names(&["count", "name"])));

    let short = exact().with_parameter_names(vec!["count"]).expect_err("one name for two");
    assert!(
        short.to_string().contains("Parameter names count (1) does not match signature arity (2)"),
        "{short}"
    );
    let repeated = exact().with_parameter_names(vec!["a", "a"]).expect_err("a repeated name");
    assert!(repeated.to_string().contains("Duplicate parameter name: 'a'"), "{repeated}");
    let variadic = Signature::variadic_any(Volatility::Volatile)
        .with_parameter_names(vec!["x"])
        .expect_err("names of a variable arity");
    assert!(
        variadic.to_string().contains("Cannot specify parameter names for variable arity"),
        "{variadic}"
    );
    // A function with its own coercion names whatever arguments it says.
    let user = Signature::user_defined(Volatility::Stable)
        .with_parameter_names(vec!["x", "y", "z"])
        .expect("names of a user-defined signature");
    assert_eq!(user.parameter_names.map(|n| n.len()), Some(3));
}

#[test]
fn the_constructors_build_the_form_they_name() {
    use TypeSignature as T;
    let v = Volatility::Immutable;
    let fixed = Some(ListCoercion::FixedSizedListToList);
    let cases = [
        (Signature::variadic(vec![DataType::Int8], v), T::Variadic(vec![DataType::Int8])),
        (Signature::numeric(2, v), T::Numeric(2)),
        (Signature::string(1, v), T::String(1)),
        (Signature::uniform(2, vec![DataType::Utf8], v), T::Uniform(2, vec![DataType::Utf8])),
        (Signature::coercible(coercions(), v), T::Coercible(coercions())),
        (Signature::comparable(2, v), T::Comparable(2)),
        (Signature::nullary(v), T::Nullary),
        (Signature::any(3, v), T::Any(3)),
        (Signature::one_of(vec![T::Nullary], v), T::OneOf(vec![T::Nullary])),
        (
            Signature::array_and_element(v),
            array_of(vec![ArrayFunctionArgument::Array, ArrayFunctionArgument::Element]),
        ),
        (
            Signature::element_and_array(v),
            array_of(vec![ArrayFunctionArgument::Element, ArrayFunctionArgument::Array]),
        ),
        (
            Signature::array_and_index(v),
            array_of(vec![ArrayFunctionArgument::Array, ArrayFunctionArgument::Index]),
        ),
        (Signature::array(v), array_of(vec![ArrayFunctionArgument::Array])),
        (
            Signature::arrays(2, None, v),
            T::ArraySignature(ArrayFunctionSignature::Array {
                arguments: vec![ArrayFunctionArgument::Array; 2],
                array_coercion: None,
            }),
        ),
        (
            Signature::array_and_element_and_optional_index(v),
            T::OneOf(vec![
                array_of(vec![ArrayFunctionArgument::Array, ArrayFunctionArgument::Element]),
                T::ArraySignature(ArrayFunctionSignature::Array {
                    arguments: vec![
                        ArrayFunctionArgument::Array,
                        ArrayFunctionArgument::Element,
                        ArrayFunctionArgument::Index,
                    ],
                    array_coercion: fixed,
                }),
            ]),
        ),
    ];
    for (signature, form) in cases {
        assert_eq!(signature.type_signature, form);
        assert_eq!(signature.volatility, v);
        assert_eq!(signature.parameter_names, None);
    }
}

#[test]
fn zero_arguments_are_taken_by_empty_exact_nullary_and_formerly_any_of_zero() {
    use TypeSignature as T;
    assert!(T::Exact(vec![]).used_to_support_zero_arguments());
    assert!(T::Any(0).used_to_support_zero_arguments());
    assert!(!T::Any(0).supports_zero_argument());
    assert!(!T::Any(1).used_to_support_zero_arguments());
    assert!(T::OneOf(vec![T::Any(1), T::Nullary]).supports_zero_argument());
}

fn decimal_default() -> NativeType {
    NativeType::from(Decimal128Type::DEFAULT_TYPE)
}

#[test]
fn the_representative_types_list_one_choice_per_argument() {
    use TypeSignature as T;
    let s = NativeType::String;
    assert_eq!(
        T::Exact(vec![DataType::Int32, DataType::Utf8]).get_representative_types(),
        vec![vec![NativeType::Int32, s.clone()]]
    );
    assert_eq!(
        T::Uniform(2, vec![DataType::Int32, DataType::Utf8]).get_representative_types(),
        vec![vec![NativeType::Int32; 2], vec![s.clone(); 2]]
    );
    assert_eq!(
        T::Variadic(vec![DataType::Int64]).get_representative_types(),
        vec![vec![NativeType::Int64]]
    );
    assert_eq!(
        T::Numeric(1).get_representative_types(),
        vec![vec![NativeType::Float64], vec![NativeType::Int64], vec![decimal_default()]]
    );
    assert_eq!(T::String(2).get_representative_types(), vec![vec![s.clone(); 2]]);
    assert_eq!(
        T::Coercible(vec![
            Coercion::new_implicit_native(
                logical_string(),
                vec![TypeSignatureClass::Native(logical_binary())]
            ),
            Coercion::new_exact(TypeSignatureClass::Integer),
        ])
        .get_representative_types(),
        vec![vec![s.clone(), NativeType::Int64], vec![NativeType::Binary, NativeType::Int64]]
    );
    assert_eq!(
        T::OneOf(vec![T::Exact(vec![DataType::Int32]), T::Nullary]).get_representative_types(),
        vec![vec![NativeType::Int32]]
    );
    for none in [
        T::Any(1),
        T::Comparable(2),
        T::Nullary,
        T::VariadicAny,
        T::UserDefined,
        T::ArraySignature(ArrayFunctionSignature::MapArray),
    ] {
        assert!(none.get_representative_types().is_empty(), "{none}");
    }
}

#[test]
fn each_class_offers_its_representative_types() {
    use TypeSignatureClass as C;
    let tz = Some(Rc::from(TIMEZONE_WILDCARD));
    let cases = [
        (
            C::Timestamp,
            vec![
                NativeType::Timestamp(TimeUnit::Nanosecond, None),
                NativeType::Timestamp(TimeUnit::Nanosecond, tz),
            ],
        ),
        (C::Time, vec![NativeType::Time(TimeUnit::Nanosecond)]),
        (C::Interval, vec![NativeType::Interval(IntervalUnit::DayTime)]),
        (C::Duration, vec![NativeType::Duration(TimeUnit::Nanosecond)]),
        (C::Integer, vec![NativeType::Int64]),
        (C::Binary, vec![NativeType::Binary]),
        (C::Decimal, vec![decimal_default()]),
        (C::Float, vec![NativeType::Float64]),
        (C::Native(logical_date()), vec![NativeType::Date]),
    ];
    for (class, types) in cases {
        let signature = TypeSignature::Coercible(vec![Coercion::new_exact(class.clone())]);
        let expected: Vec<Vec<NativeType>> = types.into_iter().map(|t| vec![t]).collect();
        assert_eq!(signature.get_representative_types(), expected, "{class}");
    }
    // Any offers no example, so a signature of it has none.
    let any = TypeSignature::Coercible(vec![Coercion::new_exact(C::Any)]);
    assert!(any.get_representative_types().is_empty());
}

fn native(t: NativeType) -> LogicalTypeRef {
    Rc::new(t)
}

#[test]
#[expect(deprecated, reason = "the example types are still offered by the original's signatures")]
fn the_example_types_list_the_data_types_of_each_choice() {
    use TypeSignature as T;
    use TypeSignatureClass as C;
    let example = |class: C| -> Vec<Vec<DataType>> {
        T::Coercible(vec![Coercion::new_exact(class)]).get_example_types()
    };
    let one = |types: Vec<DataType>| -> Vec<Vec<DataType>> {
        types.into_iter().map(|t| vec![t]).collect()
    };
    let tz = Some(Rc::from(TIMEZONE_WILDCARD));
    assert_eq!(
        example(C::Timestamp),
        one(vec![
            DataType::Timestamp(TimeUnit::Nanosecond, None),
            DataType::Timestamp(TimeUnit::Nanosecond, tz),
        ])
    );
    assert_eq!(example(C::Time), one(vec![DataType::Time64(TimeUnit::Nanosecond)]));
    assert_eq!(example(C::Interval), one(vec![DataType::Interval(IntervalUnit::DayTime)]));
    assert_eq!(example(C::Duration), one(vec![DataType::Duration(TimeUnit::Nanosecond)]));
    assert_eq!(example(C::Integer), one(vec![DataType::Int64]));
    assert_eq!(example(C::Binary), one(vec![DataType::Binary]));
    assert_eq!(example(C::Decimal), one(vec![Decimal128Type::DEFAULT_TYPE]));
    assert_eq!(example(C::Float), one(vec![DataType::Float64]));
    assert_eq!(
        example(C::Numeric),
        one(vec![DataType::Float64, DataType::Int64, Decimal128Type::DEFAULT_TYPE])
    );
    assert!(example(C::Any).is_empty());

    // A native class lists every data type of its native type.
    let natives = [
        (NativeType::Null, vec![DataType::Null]),
        (NativeType::Boolean, vec![DataType::Boolean]),
        (NativeType::Int8, vec![DataType::Int8]),
        (NativeType::Int16, vec![DataType::Int16]),
        (NativeType::Int32, vec![DataType::Int32]),
        (NativeType::Int64, vec![DataType::Int64]),
        (NativeType::UInt8, vec![DataType::UInt8]),
        (NativeType::UInt16, vec![DataType::UInt16]),
        (NativeType::UInt32, vec![DataType::UInt32]),
        (NativeType::UInt64, vec![DataType::UInt64]),
        (NativeType::Float32, vec![DataType::Float32]),
        (NativeType::Float64, vec![DataType::Float64]),
        (NativeType::Date, vec![DataType::Date32, DataType::Date64]),
        (NativeType::Binary, vec![DataType::Binary, DataType::LargeBinary, DataType::BinaryView]),
        (NativeType::String, vec![DataType::Utf8, DataType::LargeUtf8, DataType::Utf8View]),
        (
            NativeType::Decimal(5, 2),
            vec![
                DataType::Decimal256(5, 2),
                DataType::Decimal32(5, 2),
                DataType::Decimal64(5, 2),
                DataType::Decimal128(5, 2),
            ],
        ),
        (NativeType::Decimal(60, 2), vec![DataType::Decimal256(60, 2)]),
        (
            NativeType::Timestamp(TimeUnit::Millisecond, None),
            vec![DataType::Timestamp(TimeUnit::Millisecond, None)],
        ),
        (NativeType::Time(TimeUnit::Second), vec![DataType::Time32(TimeUnit::Second)]),
        (NativeType::Time(TimeUnit::Millisecond), vec![DataType::Time32(TimeUnit::Millisecond)]),
        (NativeType::Time(TimeUnit::Microsecond), vec![DataType::Time64(TimeUnit::Microsecond)]),
        (NativeType::Time(TimeUnit::Nanosecond), vec![DataType::Time64(TimeUnit::Nanosecond)]),
        (NativeType::Duration(TimeUnit::Second), vec![DataType::Duration(TimeUnit::Second)]),
        (
            NativeType::Interval(IntervalUnit::YearMonth),
            vec![DataType::Interval(IntervalUnit::YearMonth)],
        ),
        (NativeType::FixedSizeBinary(4), vec![DataType::FixedSizeBinary(4)]),
        (
            NativeType::from(DataType::FixedSizeList(
                Rc::new(Field::new("item", DataType::Int32, true)),
                3,
            )),
            vec![DataType::FixedSizeList(Rc::new(Field::new("item", DataType::Int32, true)), 3)],
        ),
        (
            NativeType::from(DataType::List(Rc::new(Field::new("item", DataType::Int32, true)))),
            vec![],
        ),
    ];
    for (t, types) in natives {
        assert_eq!(example(C::Native(native(t.clone()))), one(types), "{t}");
    }

    // The other forms.
    assert_eq!(T::Exact(vec![DataType::Int8]).get_example_types(), vec![vec![DataType::Int8]]);
    assert_eq!(
        T::OneOf(vec![T::Exact(vec![DataType::Int8]), T::Any(1)]).get_example_types(),
        vec![vec![DataType::Int8]]
    );
    assert_eq!(
        T::Uniform(2, vec![DataType::Int8]).get_example_types(),
        vec![vec![DataType::Int8; 2]]
    );
    assert_eq!(T::Variadic(vec![DataType::Utf8]).get_example_types(), vec![vec![DataType::Utf8]]);
    assert_eq!(T::Numeric(1).get_example_types().len(), 10);
    assert_eq!(
        T::String(1).get_example_types(),
        one(vec![DataType::Utf8, DataType::LargeUtf8, DataType::Utf8View])
    );
    // An implicit coercion adds the types it casts from.
    assert_eq!(
        T::Coercible(vec![Coercion::new_implicit_native(
            logical_int64(),
            vec![TypeSignatureClass::Native(logical_string())]
        )])
        .get_example_types(),
        one(vec![DataType::Int64, DataType::Utf8, DataType::LargeUtf8, DataType::Utf8View])
    );
    for none in [T::Any(1), T::Comparable(1), T::Nullary, T::VariadicAny, T::UserDefined] {
        assert!(none.get_example_types().is_empty(), "{none}");
    }
}

#[test]
fn a_class_matches_its_own_native_types_and_null() {
    use TypeSignatureClass as C;
    let matching = [
        (C::Any, NativeType::Boolean),
        (C::Native(logical_string()), NativeType::String),
        (C::Timestamp, NativeType::Timestamp(TimeUnit::Second, None)),
        (C::Time, NativeType::Time(TimeUnit::Second)),
        (C::Interval, NativeType::Interval(IntervalUnit::MonthDayNano)),
        (C::Duration, NativeType::Duration(TimeUnit::Second)),
        (C::Integer, NativeType::UInt16),
        (C::Binary, NativeType::FixedSizeBinary(3)),
        (C::Decimal, NativeType::Decimal(10, 2)),
        (C::Float, NativeType::Float32),
        (C::Numeric, NativeType::Int8),
    ];
    for (class, t) in matching {
        assert!(class.matches_native_type(&t), "{class} {t}");
        assert!(class.matches_native_type(&NativeType::Null), "{class}");
    }
    for class in [
        C::Native(logical_string()),
        C::Timestamp,
        C::Time,
        C::Interval,
        C::Duration,
        C::Integer,
        C::Binary,
        C::Decimal,
        C::Float,
        C::Numeric,
    ] {
        assert!(!class.matches_native_type(&NativeType::Boolean), "{class}");
    }
}

#[test]
fn a_class_keeps_an_argument_of_its_own_kind_and_casts_null_to_its_default() {
    use TypeSignatureClass as C;
    let keeps = [
        (
            C::Timestamp,
            NativeType::Timestamp(TimeUnit::Second, None),
            DataType::Timestamp(TimeUnit::Second, None),
        ),
        (C::Time, NativeType::Time(TimeUnit::Millisecond), DataType::Time32(TimeUnit::Millisecond)),
        (
            C::Interval,
            NativeType::Interval(IntervalUnit::YearMonth),
            DataType::Interval(IntervalUnit::YearMonth),
        ),
        (C::Duration, NativeType::Duration(TimeUnit::Second), DataType::Duration(TimeUnit::Second)),
        (C::Integer, NativeType::Int16, DataType::Int16),
        (C::Binary, NativeType::Binary, DataType::LargeBinary),
        (C::Decimal, NativeType::Decimal(9, 2), DataType::Decimal64(9, 2)),
        (C::Float, NativeType::Float32, DataType::Float32),
        (C::Numeric, NativeType::UInt8, DataType::UInt8),
        (C::Any, NativeType::String, DataType::Utf8View),
    ];
    for (class, t, origin) in keeps {
        assert_eq!(class.default_casted_type(&t, &origin).expect("kept"), origin, "{class}");
    }
    // A native class casts to its own type.
    assert_eq!(
        C::Native(logical_int64())
            .default_casted_type(&NativeType::Int32, &DataType::Int32)
            .expect("cast"),
        DataType::Int64
    );
    // A null becomes bytes for the binary class, and stays null for the others.
    assert_eq!(
        C::Binary.default_casted_type(&NativeType::Null, &DataType::Null).expect("bytes"),
        DataType::Binary
    );
    assert_eq!(
        C::Timestamp.default_casted_type(&NativeType::Null, &DataType::Null).expect("null"),
        DataType::Null
    );
    // A type outside the class is refused.
    let refused = C::Integer
        .default_casted_type(&NativeType::String, &DataType::Utf8)
        .expect_err("a text is not an integer");
    assert!(refused.to_string().contains("matches_native_type"), "{refused}");
}

#[test]
fn an_exact_coercion_allows_no_other_type_and_an_implicit_one_names_its_sources() {
    let exact = Coercion::new_exact(TypeSignatureClass::Float);
    assert!(exact.allowed_source_types().is_empty());
    assert_eq!(exact.default_casted_type(), None);
    assert!(exact.implicit_coercion().is_none());
    assert_eq!(exact.desired_type(), &TypeSignatureClass::Float);
    assert!(!exact.encoding_preservation().preserve_dictionary());

    let implicit = Coercion::new_implicit(
        TypeSignatureClass::Timestamp,
        vec![TypeSignatureClass::Native(logical_string()), TypeSignatureClass::Integer],
        NativeType::Timestamp(TimeUnit::Second, None),
    );
    assert_eq!(implicit.allowed_source_types().len(), 2);
    assert_eq!(
        implicit.default_casted_type(),
        Some(&NativeType::Timestamp(TimeUnit::Second, None))
    );
    assert_eq!(implicit.to_string(), "Timestamp");
    let rule = implicit.implicit_coercion().expect("an implicit rule");
    // The original writes the rule without a closing parenthesis.
    assert_eq!(rule.to_string(), "ImplicitCoercion(String, Integer; default=Timestamp(s)");

    // Keeping dictionaries is part of what the coercion is.
    let kept = implicit.clone().with_encoding_preservation(EncodingPreservation::dictionary());
    assert!(kept.encoding_preservation().preserve_dictionary());
    assert_ne!(kept, implicit);
    assert_eq!(implicit.clone(), implicit);
    let exact_kept = exact.clone().with_encoding_preservation(EncodingPreservation::dictionary());
    assert!(exact_kept.encoding_preservation().preserve_dictionary());
    assert_ne!(exact_kept, exact);

    // Equal coercions hash equally.
    let hash = |c: &Coercion| {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        c.hash(&mut hasher);
        hasher.finish()
    };
    assert_eq!(hash(&implicit), hash(&implicit.clone()));
    assert_ne!(hash(&kept), hash(&implicit));
    assert_ne!(Coercion::new_exact(TypeSignatureClass::Float), implicit);
}

#[test]
fn an_aggregate_takes_the_number_of_arguments_its_form_allows() {
    use teseladb_sqlplan::expr_common::type_coercion::aggregates::check_arg_count;
    let fields = |count: usize| -> Vec<Rc<Field>> {
        (0..count).map(|i| Rc::new(Field::new(format!("a{i}"), DataType::Int32, true))).collect()
    };
    let refused = |signature: TypeSignature, count: usize, text: &str| {
        let error = check_arg_count("f", &fields(count), &signature).expect_err(text).to_string();
        assert!(error.contains(text), "{error}");
    };
    refused(TypeSignature::Any(2), 1, "expects 2 arguments");
    refused(TypeSignature::Exact(vec![DataType::Int32]), 2, "expects 1 arguments");
    refused(
        TypeSignature::OneOf(vec![TypeSignature::Any(1), TypeSignature::Any(3)]),
        2,
        "does not accept 2",
    );
    refused(TypeSignature::VariadicAny, 0, "at least one argument");
    refused(TypeSignature::Nullary, 0, "do not support");
    assert!(check_arg_count("f", &fields(5), &TypeSignature::UserDefined).is_ok());
    assert!(check_arg_count("f", &fields(2), &TypeSignature::Any(2)).is_ok());
    assert!(
        check_arg_count(
            "f",
            &fields(3),
            &TypeSignature::OneOf(vec![TypeSignature::Any(1), TypeSignature::Any(3)])
        )
        .is_ok()
    );
}
