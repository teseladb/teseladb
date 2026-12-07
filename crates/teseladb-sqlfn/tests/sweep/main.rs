//! The contract every scalar function keeps over every kind of value its signature takes (025 FR-012): given
//! arguments its signature accepts (after the planner's coercion), as columns, as constants or both, a function either
//! refuses them with an error or gives one value per row, of the type it declared for those arguments. It never
//! panics. The arguments hold nulls, empty values and repeated ones.

use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, Int64Array, StructArray};
use teseladb_columns::compute::{SortOptions, cast};
use teseladb_columns::datatypes::{DataType, Field, FieldRef, IntervalUnit, Schema, TimeUnit};
use teseladb_columns::time::{DateTime, Utc};
use teseladb_sqlfn::scalar;
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{DFSchema, Result, ScalarValue};
use teseladb_sqlplan::expr::simplify::{ExprSimplifyResult, SimplifyContext};
use teseladb_sqlplan::expr::type_coercion::functions::fields_with_udf;
use teseladb_sqlplan::expr::{
    ColumnarValue, Expr, ExprSchemable, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF, col, lit,
};
use teseladb_sqlplan::expr_common::interval_arithmetic::Interval;
use teseladb_sqlplan::expr_common::sort_properties::{ExprProperties, SortProperties};

mod aggregates;
mod lambdas;
mod windows;

thread_local! {
    /// Whether a panic on this thread is one a sweep catches and reports itself.
    static QUIET: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f`, catching a panic without printing it: the sweep reports it as a broken call. Panics elsewhere print as
/// usual.
fn quietly<T>(f: impl FnOnce() -> T) -> std::thread::Result<T> {
    static HOOK: std::sync::Once = std::sync::Once::new();
    HOOK.call_once(|| {
        let usual = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if !QUIET.with(std::cell::Cell::get) {
                usual(info);
            }
        }));
    });
    QUIET.with(|q| q.set(true));
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    QUIET.with(|q| q.set(false));
    outcome
}

/// Rows of every sample column.
const ROWS: usize = 5;

fn column(values: Vec<ScalarValue>) -> ArrayRef {
    ScalarValue::iter_to_array(values).expect("values of one type")
}

fn ints(values: [Option<i64>; ROWS]) -> ArrayRef {
    Rc::new(Int64Array::from(values.to_vec()))
}

fn texts(values: [Option<&str>; ROWS]) -> ArrayRef {
    column(values.iter().map(|v| ScalarValue::Utf8(v.map(str::to_owned))).collect())
}

fn floats(values: [Option<f64>; ROWS]) -> ArrayRef {
    column(values.iter().map(|v| ScalarValue::Float64(*v)).collect())
}

fn to(array: &ArrayRef, kind: DataType) -> ArrayRef {
    cast(array, &kind).unwrap_or_else(|e| panic!("{kind}: {e}"))
}

/// A column of lists of `item`, `None` being a null list.
fn lists(item: &DataType, rows: Vec<Option<Vec<ScalarValue>>>) -> ArrayRef {
    column(
        rows.into_iter()
            .map(|row| match row {
                Some(values) => ScalarValue::List(ScalarValue::new_list(&values, item, true)),
                None => ScalarValue::try_from(DataType::List(Rc::new(Field::new_list_field(
                    item.clone(),
                    true,
                ))))
                .expect("a null list"),
            })
            .collect(),
    )
}

fn i(v: i64) -> ScalarValue {
    ScalarValue::Int64(Some(v))
}

fn f(v: f64) -> ScalarValue {
    ScalarValue::Float64(Some(v))
}

fn s(v: &str) -> ScalarValue {
    ScalarValue::Utf8(Some(v.to_owned()))
}

/// The sample columns: the wide pool, and the narrow one the calls of three and four arguments draw from.
fn samples() -> (Vec<ArrayRef>, Vec<ArrayRef>) {
    let int = ints([Some(3), None, Some(-2), Some(0), Some(7)]);
    let float = floats([Some(1.5), None, Some(-0.25), Some(0.5), Some(2.0)]);
    let text = texts([Some("abc"), None, Some("Hello World"), Some(""), Some("1")]);
    let dates = texts([
        Some("2024-01-02"),
        None,
        Some("1999-12-31"),
        Some("2000-02-29"),
        Some("2024-03-10"),
    ]);
    let stamps = texts([
        Some("2024-01-02T03:04:05"),
        None,
        Some("1999-12-31T23:59:59.123456"),
        Some("2000-02-29T00:00:00"),
        Some("2024-03-10T12:30:00"),
    ]);
    let times =
        texts([Some("03:04:05"), None, Some("23:59:59.5"), Some("00:00:00"), Some("12:30:00")]);
    let spans =
        texts([Some("1 day"), None, Some("2 months 3 hours"), Some("0 seconds"), Some("1 year")]);
    let bools = column(vec![
        ScalarValue::Boolean(Some(true)),
        ScalarValue::Boolean(None),
        ScalarValue::Boolean(Some(false)),
        ScalarValue::Boolean(Some(true)),
        ScalarValue::Boolean(Some(false)),
    ]);
    let int_lists = lists(
        &DataType::Int64,
        vec![
            Some(vec![i(1), i(2), i(2)]),
            None,
            Some(vec![]),
            Some(vec![i(3), ScalarValue::Int64(None), i(-1)]),
            Some(vec![i(7)]),
        ],
    );
    let float_lists = lists(
        &DataType::Float64,
        vec![
            Some(vec![f(1.0), f(2.0)]),
            None,
            Some(vec![f(0.0), f(0.0)]),
            Some(vec![f(3.0), ScalarValue::Float64(None)]),
            Some(vec![f(-1.5), f(4.0)]),
        ],
    );
    let text_lists = lists(
        &DataType::Utf8,
        vec![
            Some(vec![s("a"), s("b")]),
            None,
            Some(vec![]),
            Some(vec![s("c"), ScalarValue::Utf8(None)]),
            Some(vec![s("a")]),
        ],
    );
    let nested_lists = lists(
        &int_lists.data_type().clone(),
        vec![
            Some(vec![ScalarValue::try_from_array(&int_lists, 0).unwrap()]),
            None,
            Some(vec![]),
            Some(vec![ScalarValue::try_from_array(&int_lists, 3).unwrap()]),
            Some(vec![
                ScalarValue::try_from_array(&int_lists, 4).unwrap(),
                ScalarValue::try_from_array(&int_lists, 1).unwrap(),
            ]),
        ],
    );
    let fixed = DataType::FixedSizeList(Rc::new(Field::new_list_field(DataType::Float64, true)), 2);
    let structs: ArrayRef = Rc::new(StructArray::from(vec![
        (Rc::new(Field::new("a", DataType::Int64, true)) as FieldRef, int.clone()),
        (Rc::new(Field::new("b", DataType::Utf8, true)) as FieldRef, text.clone()),
    ]));
    let utc: Option<Rc<str>> = Some(Rc::from("+00:00"));
    let narrow = vec![
        int.clone(),
        float.clone(),
        text.clone(),
        bools.clone(),
        int_lists.clone(),
        to(&stamps, DataType::Timestamp(TimeUnit::Nanosecond, None)),
        to(&dates, DataType::Date32),
        Rc::new(teseladb_columns::array::NullArray::new(ROWS)) as ArrayRef,
        // Later or earlier instants than `stamps`, and steps of either sign, for the series between two instants.
        to(
            &texts([
                Some("2024-01-05T00:00:00"),
                None,
                Some("1999-12-25T00:00:00"),
                Some("2000-03-02T00:00:00"),
                Some("2024-03-01T00:00:00"),
            ]),
            DataType::Timestamp(TimeUnit::Nanosecond, None),
        ),
        to(
            &texts([
                Some("1 day"),
                None,
                Some("-1 day"),
                Some("1 month -1 day"),
                Some("-2 months"),
            ]),
            DataType::Interval(IntervalUnit::MonthDayNano),
        ),
    ];
    let mut wide = narrow.clone();
    wide.extend([
        to(&int, DataType::Int32),
        to(&int, DataType::Int8),
        to(&int.clone(), DataType::UInt64),
        to(&float, DataType::Float32),
        to(&float, DataType::Decimal128(10, 2)),
        to(&text, DataType::LargeUtf8),
        to(&text, DataType::Utf8View),
        to(&text, DataType::Binary),
        to(&stamps, DataType::Timestamp(TimeUnit::Millisecond, utc)),
        to(&stamps, DataType::Timestamp(TimeUnit::Second, None)),
        to(&times, DataType::Time64(TimeUnit::Microsecond)),
        to(&spans, DataType::Interval(IntervalUnit::MonthDayNano)),
        to(&int, DataType::Duration(TimeUnit::Microsecond)),
        float_lists.clone(),
        text_lists,
        nested_lists,
        to(
            &float_lists,
            DataType::LargeList(Rc::new(Field::new_list_field(DataType::Float64, true))),
        ),
        to(&float_lists, fixed).clone(),
        structs,
        // The words some functions take as a constant: parts of a date, encodings, digests, type names, formats.
        texts([Some("year"), Some("day"), Some("hour"), Some("epoch"), Some("dow")]),
        texts([Some("hex"), Some("base64"), Some("base64pad"), Some("escape"), Some("HEX")]),
        texts([Some("sha256"), Some("md5"), Some("sha512"), Some("blake3"), Some("sha224")]),
        texts([Some("Int64"), Some("Utf8"), Some("Float64"), Some("Date32"), Some("Boolean")]),
        texts([Some("%Y-%m-%d"), Some("%H:%M"), Some("%Y"), Some("%d/%m/%Y %H"), Some("%s")]),
        texts([
            Some("'year'"),
            Some("\"day\""),
            Some("second"),
            Some("nanosecond"),
            Some("minute"),
        ]),
        // The other temporal kinds.
        to(&stamps, DataType::Date64),
        to(&times, DataType::Time32(TimeUnit::Second)),
        to(&times, DataType::Time32(TimeUnit::Millisecond)),
        to(&times, DataType::Time64(TimeUnit::Nanosecond)),
        to(&spans, DataType::Interval(IntervalUnit::YearMonth)),
        to(&spans, DataType::Interval(IntervalUnit::DayTime)),
        to(&int, DataType::Duration(TimeUnit::Second)),
        to(&int, DataType::Duration(TimeUnit::Millisecond)),
        to(&int, DataType::Duration(TimeUnit::Nanosecond)),
    ]);
    let keys = lists(
        &DataType::Utf8,
        vec![
            Some(vec![s("a"), s("b")]),
            Some(vec![s("x")]),
            Some(vec![]),
            Some(vec![s("c")]),
            Some(vec![s("d"), s("e")]),
        ],
    );
    let entries = lists(
        &DataType::Int64,
        vec![
            Some(vec![i(1), i(2)]),
            Some(vec![i(5)]),
            Some(vec![]),
            Some(vec![i(3)]),
            Some(vec![i(4), i(6)]),
        ],
    );
    wide.push(values_of(&named("map"), vec![keys, entries]));
    (wide, narrow)
}

/// The column `function` gives on columns `args`.
fn values_of(function: &ScalarUDF, args: Vec<ArrayRef>) -> ArrayRef {
    let arg_fields: Vec<FieldRef> = args
        .iter()
        .enumerate()
        .map(|(index, a)| Rc::new(Field::new(format!("a{index}"), a.data_type().clone(), true)))
        .collect();
    let rows = args[0].len();
    let nones = vec![None; args.len()];
    let return_field = function
        .return_field_from_args(ReturnFieldArgs {
            arg_fields: &arg_fields,
            scalar_arguments: &nones,
        })
        .expect("a return type");
    function
        .invoke_with_args(ScalarFunctionArgs {
            args: args.into_iter().map(ColumnarValue::Array).collect(),
            arg_fields,
            number_rows: rows,
            return_field,
            config_options: Rc::new(ConfigOptions::default()),
        })
        .expect("a value")
        .into_array(rows)
        .expect("an array")
}

/// What went wrong with one call.
fn check(function: &ScalarUDF, args: &[ArrayRef], how: Shape) -> Call {
    let arg_fields: Vec<FieldRef> = args
        .iter()
        .enumerate()
        .map(|(index, a)| Rc::new(Field::new(format!("a{index}"), a.data_type().clone(), true)))
        .collect();
    let values: Vec<ColumnarValue> = args
        .iter()
        .enumerate()
        .map(|(index, a)| match how {
            Shape::Columns => ColumnarValue::Array(a.clone()),
            Shape::Constants(row) => {
                ColumnarValue::Scalar(ScalarValue::try_from_array(a, row).unwrap())
            }
            Shape::FirstColumn(row) if index > 0 => {
                ColumnarValue::Scalar(ScalarValue::try_from_array(a, row).unwrap())
            }
            Shape::FirstColumn(_) => ColumnarValue::Array(a.clone()),
        })
        .collect();
    let rows = match how {
        Shape::Constants(_) => 1,
        _ => ROWS,
    };
    let scalars: Vec<Option<ScalarValue>> = values
        .iter()
        .map(|v| match v {
            ColumnarValue::Scalar(s) => Some(s.clone()),
            ColumnarValue::Array(_) => None,
        })
        .collect();
    let scalar_refs: Vec<Option<&ScalarValue>> = scalars.iter().map(Option::as_ref).collect();
    let what = || {
        format!(
            "{}({:?}) {how:?}",
            function.name(),
            arg_fields.iter().map(|f| f.data_type()).collect::<Vec<_>>()
        )
    };
    let outcome = quietly(|| -> Result<Option<String>> {
        let return_field = function.return_field_from_args(ReturnFieldArgs {
            arg_fields: &arg_fields,
            scalar_arguments: &scalar_refs,
        })?;
        let value = function.invoke_with_args(ScalarFunctionArgs {
            args: values.clone(),
            arg_fields: arg_fields.clone(),
            number_rows: rows,
            return_field: return_field.clone(),
            config_options: Rc::new(ConfigOptions::default()),
        })?;
        let out = value.into_array(rows)?;
        if out.len() != rows {
            return Ok(Some(format!("{}: {} rows for {rows}", what(), out.len())));
        }
        if out.data_type() != return_field.data_type() {
            return Ok(Some(format!(
                "{}: gave {} for the declared {}",
                what(),
                out.data_type(),
                return_field.data_type()
            )));
        }
        Ok(None)
    });
    match outcome {
        Ok(Ok(None)) => Call::Answered,
        Ok(Ok(Some(broken))) => Call::Broken(broken),
        // A refusal is part of the contract.
        Ok(Err(_)) => Call::Refused,
        Err(_) => Call::Broken(format!("{}: panicked", what())),
    }
}

/// What went wrong when the planner simplifies a call of `function` on `args`, as constants of their first row
/// (`constants`) or as columns: a simplified call has the type the function declared; the call names itself.
fn simplified(function: &ScalarUDF, args: &[ArrayRef], constants: bool) -> Call {
    let fields: Vec<Field> = args
        .iter()
        .enumerate()
        .map(|(index, a)| Field::new(format!("a{index}"), a.data_type().clone(), true))
        .collect();
    let what = || format!("simplify {}({:?}) constants {constants}", function.name(), fields);
    let outcome = quietly(|| -> Result<Option<String>> {
        let schema = Rc::new(DFSchema::try_from(Schema::new(fields.clone()))?);
        let firsts: Vec<ScalarValue> =
            args.iter().map(|a| ScalarValue::try_from_array(a, 0)).collect::<Result<_>>()?;
        let exprs: Vec<Expr> = match constants {
            true => firsts.iter().cloned().map(lit).collect(),
            false => fields.iter().map(|f| col(f.name())).collect(),
        };
        let call = function.call(exprs.clone());
        if call.to_string().is_empty() || function.schema_name(&exprs)?.is_empty() {
            return Ok(Some(format!("{}: a call with no name", what())));
        }
        let arg_fields: Vec<FieldRef> = fields.iter().cloned().map(Rc::new).collect();
        let scalars: Vec<Option<&ScalarValue>> =
            firsts.iter().map(|v| constants.then_some(v)).collect();
        let declared = function.return_field_from_args(ReturnFieldArgs {
            arg_fields: &arg_fields,
            scalar_arguments: &scalars,
        })?;
        let context = SimplifyContext::builder()
            .with_schema(schema.clone())
            .with_query_execution_start_time(Some(chrono_instant()))
            .build();
        match function.simplify(exprs, &context)? {
            ExprSimplifyResult::Simplified(expr) => {
                let got = expr.get_type(&schema)?;
                if &got != declared.data_type() {
                    let want = declared.data_type();
                    return Ok(Some(format!(
                        "{}: simplified to {got} for the declared {want}",
                        what()
                    )));
                }
                Ok(None)
            }
            ExprSimplifyResult::Original(_) => Ok(None),
        }
    });
    match outcome {
        Ok(Ok(None)) => Call::Answered,
        Ok(Ok(Some(broken))) => Call::Broken(broken),
        Ok(Err(_)) => Call::Refused,
        Err(_) => Call::Broken(format!("{}: panicked", what())),
    }
}

/// What the planner learns of the order and bounds of a call of `function` on `args` from those of its arguments
/// (each in ascending order with no bound, then each a single value): an answer or a refusal, never a panic.
fn ordered(function: &ScalarUDF, args: &[ArrayRef]) -> Call {
    let outcome = quietly(|| -> Result<()> {
        let ranges: Vec<Interval> =
            args.iter().map(|a| Interval::make_unbounded(a.data_type())).collect::<Result<_>>()?;
        for order in [SortProperties::Ordered(SortOptions::default()), SortProperties::Singleton] {
            let props: Vec<ExprProperties> = ranges
                .iter()
                .map(|r| ExprProperties::new_unknown().with_order(order).with_range(r.clone()))
                .collect();
            function.output_ordering(&props)?;
            function.preserves_lex_ordering(&props)?;
        }
        function.evaluate_bounds(&ranges.iter().collect::<Vec<_>>())?;
        Ok(())
    });
    match outcome {
        Ok(Ok(())) => Call::Answered,
        Ok(Err(_)) => Call::Refused,
        Err(_) => Call::Broken(format!("ordering of {}: panicked", function.name())),
    }
}

/// The instant a statement started, for the functions of the clock.
fn chrono_instant() -> DateTime<Utc> {
    DateTime::from_timestamp(1_700_000_000, 0).expect("an instant")
}

/// How a call went.
enum Call {
    Answered,
    Refused,
    Broken(String),
}

/// The calls of one function: how many it answered, and those that broke the contract.
#[derive(Default)]
struct Tally {
    answered: usize,
    broken: Vec<String>,
}

impl Tally {
    fn add(&mut self, call: Call) {
        match call {
            Call::Answered => self.answered += 1,
            Call::Refused => {}
            Call::Broken(why) => self.broken.push(why),
        }
    }
}

/// How the arguments of a call are given.
#[derive(Clone, Copy, Debug)]
enum Shape {
    Columns,
    Constants(usize),
    FirstColumn(usize),
}

/// The calls of `function` over every tuple of `pool` of `arity` columns its signature accepts.
fn sweep(function: &ScalarUDF, pool: &[ArrayRef], arity: usize, tally: &mut Tally) {
    let mut index = vec![0usize; arity];
    loop {
        let args: Vec<ArrayRef> = index.iter().map(|&k| pool[k].clone()).collect();
        let fields: Vec<FieldRef> = args
            .iter()
            .enumerate()
            .map(|(n, a)| Rc::new(Field::new(format!("a{n}"), a.data_type().clone(), true)))
            .collect();
        if let Ok(coerced) = fields_with_udf(&fields, function) {
            let cast_args: Option<Vec<ArrayRef>> =
                args.iter().zip(&coerced).map(|(a, f)| cast(a, f.data_type()).ok()).collect();
            if let Some(cast_args) = cast_args {
                let shapes = [
                    Shape::Columns,
                    Shape::Constants(0),
                    Shape::Constants(1),
                    Shape::FirstColumn(0),
                ];
                for how in shapes {
                    tally.add(check(function, &cast_args, how));
                }
                for row in 2..ROWS {
                    tally.add(check(function, &cast_args, Shape::Constants(row)));
                }
                tally.add(ordered(function, &cast_args));
                tally.add(simplified(function, &cast_args, true));
                tally.add(simplified(function, &cast_args, false));
            }
        }
        // The next tuple.
        let mut at = arity;
        loop {
            if at == 0 {
                return;
            }
            at -= 1;
            index[at] += 1;
            if index[at] < pool.len() {
                break;
            }
            index[at] = 0;
        }
    }
}

fn every_scalar_function() -> Vec<Rc<ScalarUDF>> {
    let mut all = scalar::all_default_functions();
    all.extend(scalar::nested::all_default_nested_functions());
    all
}

fn named(name: &str) -> Rc<ScalarUDF> {
    every_scalar_function().into_iter().find(|f| f.name() == name).expect("a function of that name")
}

/// The value of `function` on columns `args`, row by row.
fn values(function: &ScalarUDF, args: Vec<ArrayRef>) -> Vec<ScalarValue> {
    let out = values_of(function, args);
    (0..out.len()).map(|r| ScalarValue::try_from_array(&out, r).expect("a row")).collect()
}

/// A negative length pads a text to nothing, also when the lengths come as a column.
#[test]
fn a_negative_length_pads_to_nothing_from_a_column_of_lengths() {
    let text = texts([Some("abc"), Some("abc"), None, Some("x"), Some("")]);
    let lengths = ints([Some(-2), Some(5), Some(3), Some(i64::MIN), Some(0)]);
    for (name, padded) in [("lpad", "  abc"), ("rpad", "abc  ")] {
        let got = values(&named(name), vec![text.clone(), lengths.clone()]);
        let want: Vec<ScalarValue> = [Some(""), Some(padded), None, Some(""), Some("")]
            .iter()
            .map(|v| ScalarValue::Utf8(v.map(str::to_owned)))
            .collect();
        assert_eq!(got, want, "{name}");
    }
}

/// An empty array has no deeper dimension: its length there is null, as for a dimension past the array's.
#[test]
fn the_length_below_an_empty_array_is_null() {
    let inner = lists(&DataType::Int64, vec![Some(vec![i(1), i(2)])]);
    let row = ScalarValue::try_from_array(&inner, 0).unwrap();
    let outer = lists(inner.data_type(), vec![Some(vec![]), Some(vec![row]), Some(vec![])]);
    let dims = Rc::new(Int64Array::from(vec![2, 2, 1])) as ArrayRef;
    let got = values(&named("array_length"), vec![outer, dims]);
    let want = [None, Some(2), Some(0)].map(ScalarValue::UInt64).to_vec();
    assert_eq!(got, want);
}

#[test]
fn every_scalar_function_refuses_or_gives_a_value_of_its_type_for_each_row() {
    let (wide, narrow) = samples();
    let four: Vec<ArrayRef> =
        vec![narrow[4].clone(), narrow[0].clone(), narrow[2].clone(), narrow[1].clone()];
    let mut found = Vec::new();
    let mut silent = Vec::new();
    for function in every_scalar_function() {
        if function.documentation().is_none() {
            found.push(format!("{} has no documentation", function.name()));
        }
        let mut tally = Tally::default();
        sweep(&function, &[], 0, &mut tally);
        sweep(&function, &wide, 1, &mut tally);
        sweep(&function, &wide, 2, &mut tally);
        sweep(&function, &narrow, 3, &mut tally);
        sweep(&function, &four, 4, &mut tally);
        found.extend(tally.broken);
        if tally.answered == 0 {
            silent.push(function.name().to_owned());
        }
    }
    // Every function answers some call of the pool but those that need a model loaded (026) or a union column.
    silent.retain(|name| !["embed", "rerank", "union_extract"].contains(&name.as_str()));
    assert!(silent.is_empty(), "functions that answered no call: {silent:?}");
    assert!(found.is_empty(), "{} calls broke the contract:\n{}", found.len(), found.join("\n"));
}
