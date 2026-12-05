//! The expressions of a leaf fragment (025 FR-044, `contracts/exchange-frames.md`): every physical expression the
//! planner emits travels as its specification in postfix order and comes back, on the node that runs the fragment,
//! as the same physical expression, giving the same values; an expression a fragment cannot carry is refused with
//! `CommandNotSupported`, so its operator stays at the coordinator.

mod sql;

use std::collections::BTreeSet;
use std::rc::Rc;

use sql::{Catalogue, tables};
use teseladb_columns::array::{Array, RecordBatch};
use teseladb_columns::datatypes::{Schema, SchemaRef};
use teseladb_sqlexec::fragment::{ExprSpec, FragmentSpec, OutKind, OutSpec, ScanSpec};
use teseladb_sqlexec::fragment_expr::{is_structural, node_functions, physical_of, spec_of};
use teseladb_sqlexec::physical_expr::PhysicalExpr;
use teseladb_sqlexec::physical_planner::{OperatorSpec, PhysicalPlan};
use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::common::config::ConfigOptions;

/// Statements whose plans hold, among them, every kind of expression the planner emits over a table.
const STATEMENTS: &[&str] = &[
    "SELECT amount * qty + 1, amount / 3, qty % 7, qty - 2, -amount FROM events WHERE qty > 2 AND (amount < 500 OR country = 'ES')",
    "SELECT country || '-' || device, upper(device), abs(qty - 5), length(country) FROM events WHERE country <> 'FR' AND qty <= 9",
    "SELECT CAST(qty AS DOUBLE), TRY_CAST(country AS BIGINT), CAST(amount AS DECIMAL(12, 2)) FROM events WHERE NOT (qty >= 3)",
    "SELECT country IS NULL, device IS NOT NULL, (qty > 3) IS TRUE, qty IS DISTINCT FROM 4 FROM events",
    "SELECT _id FROM events WHERE country LIKE 'E%' OR device ILIKE '%PHONE%' OR device NOT LIKE 'tab%' OR country NOT ILIKE 'f_'",
    "SELECT _id FROM events WHERE country SIMILAR TO '(ES|FR)' OR device NOT SIMILAR TO 'p%'",
    "SELECT CASE WHEN qty > 5 THEN 'big' WHEN qty > 2 THEN 'mid' ELSE 'small' END, CASE country WHEN 'ES' THEN 1 WHEN 'FR' THEN 2 END FROM events",
    "SELECT _id FROM events WHERE qty IN (1, 3, 5) OR country NOT IN ('ES', 'DE') OR amount BETWEEN 10 AND 20",
    "SELECT _id FROM events WHERE ts > 0 AND qty NOT BETWEEN 4 AND 6",
    "SELECT NOT CAST(qty AS BOOLEAN), TRY_CAST(device AS BIGINT) IS NULL, TRY_CAST(country AS INT) IS NOT NULL FROM events",
    "SELECT _id FROM events WHERE qty NOT IN (1, 3, 5, 7, 9, 11, 13) AND country IN ('ES', 'DE', 'FR', 'IT', 'PT', 'NL')",
    "SELECT DATE '2024-03-01', TIMESTAMP '2024-03-01 10:00:00', INTERVAL '3 days', 1.25::DECIMAL(5, 2), CAST(NULL AS BIGINT), qty & 3, qty | 8, qty << 1 FROM events",
    // The cast by a type's name takes its name from `teseladb_names` (D-170).
    "SELECT NULLIF(${name:SQL_FN_CAST_BY_TYPE_NAME}(country, 'Dictionary(Int32, Utf8)'), 'ES'), NULLIF(${name:SQL_FN_CAST_BY_TYPE_NAME}(device, 'Dictionary(Int32, Utf8)'), ${name:SQL_FN_CAST_BY_TYPE_NAME}('tablet', 'Dictionary(Int32, Utf8)')) FROM events",
];

/// Every expression of `plan` with the schema of the batches it is evaluated over.
fn expressions(plan: &PhysicalPlan, out: &mut Vec<(Rc<dyn PhysicalExpr>, SchemaRef)>) {
    let input = plan.inputs.first().map(|input| Rc::clone(&input.schema));
    match (&plan.op, input) {
        (OperatorSpec::Filter { predicate }, Some(schema)) => {
            out.push((Rc::clone(predicate), schema));
        }
        (OperatorSpec::Projection { exprs }, Some(schema)) => {
            out.extend(exprs.iter().map(|(expr, _)| (Rc::clone(expr), Rc::clone(&schema))));
        }
        (OperatorSpec::Scan(scan), _) => {
            out.extend(scan.filters.iter().map(|expr| (Rc::clone(expr), Rc::clone(&scan.schema))));
        }
        _ => {}
    }
    for input in &plan.inputs {
        expressions(input, out);
    }
}

/// `spec` after a trip through the bytes of a fragment, as the node that runs it reads it.
fn through_bytes(spec: ExprSpec) -> ExprSpec {
    let fragment = FragmentSpec {
        statement: Default::default(),
        scan: ScanSpec {
            collection: "db.events".into(),
            schema_version: 1,
            start: Vec::new(),
            end: Vec::new(),
            columns: Vec::new(),
            types: Vec::new(),
            limit: None,
        },
        filter: Some(spec),
        project: Vec::new(),
        partial: None,
        archive: false,
        out: OutSpec { kind: OutKind::Gather, keys: Vec::new(), destinations: vec![(0, 0)] },
        batch_rows: 1024,
        client_batch_rows: None,
        statistics: false,
        vector: None,
    };
    let bytes = fragment.encode().expect("encoded");
    FragmentSpec::decode(&bytes).expect("decoded").filter.expect("a filter")
}

/// The rows of the events table with the columns of `schema`, when the table has them all.
fn events_batch(schema: &SchemaRef) -> Option<RecordBatch> {
    let (_, batches) = tables::all().into_iter().find(|(name, _)| *name == "events")?;
    let batch = batches.first()?;
    let columns = schema
        .fields()
        .iter()
        .map(|field| batch.column_by_name(field.name()).cloned())
        .collect::<Option<Vec<_>>>()?;
    RecordBatch::try_new(Rc::clone(schema), columns).ok()
}

fn values(expr: &Rc<dyn PhysicalExpr>, batch: &RecordBatch) -> Vec<ScalarValue> {
    let array =
        expr.evaluate(batch).expect("evaluated").into_array(batch.num_rows()).expect("rows");
    (0..array.len()).map(|row| ScalarValue::try_from_array(&array, row).expect("a value")).collect()
}

fn names(spec: &ExprSpec, out: &mut BTreeSet<String>) {
    if let ExprSpec::Call { name, args } = spec {
        out.insert(name.clone());
        args.iter().for_each(|arg| names(arg, out));
    }
}

#[test]
fn every_expression_the_planner_emits_comes_back_from_its_specification_the_same() {
    let catalogue = Catalogue::operators();
    let functions = node_functions();
    let config = Rc::new(ConfigOptions::default());
    let mut seen = BTreeSet::new();
    let mut evaluated = 0;
    let mut checked = 0;
    for sql in STATEMENTS {
        let sql = &teseladb_names::expand(sql).expect("the statement's name marks");
        let plan = catalogue.physical(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        let mut exprs = Vec::new();
        expressions(&plan, &mut exprs);
        assert!(!exprs.is_empty(), "{sql}: no expression in\n{plan}");
        for (expr, schema) in exprs {
            let spec = spec_of(&expr, &schema).unwrap_or_else(|e| panic!("{sql}: {expr}: {e}"));
            names(&spec, &mut seen);
            let spec = through_bytes(spec);
            let back = physical_of(&spec, &schema, &functions, &config)
                .unwrap_or_else(|e| panic!("{sql}: {expr}: {e}"));
            assert_eq!(back.to_string(), expr.to_string(), "{sql}");
            assert_eq!(
                back.data_type(&schema).expect("a type"),
                expr.data_type(&schema).expect("a type"),
                "{sql}: {expr}"
            );
            assert!(back.as_ref() == expr.as_ref(), "{sql}: {expr} came back as {back:?}");
            checked += 1;
            if let Some(batch) = events_batch(&schema) {
                assert_eq!(values(&back, &batch), values(&expr, &batch), "{sql}: {expr}");
                evaluated += 1;
            }
        }
    }
    assert!(checked >= 40 && evaluated >= 30, "{checked} expressions, {evaluated} evaluated");
    let structural = [
        "$not",
        "$negative",
        "$is_null",
        "$is_not_null",
        "$cast",
        "$try_cast",
        "$in",
        "$not_in",
        "$like",
        "$ilike",
        "$not_like",
        "$not_ilike",
        "$case",
        "$+",
        "$-",
        "$*",
        "$/",
        "$%",
        "$AND",
        "$OR",
        "$=",
        "$!=",
        "$<",
        "$<=",
        "$>",
        "$>=",
        "$||",
        "$IS DISTINCT FROM",
        "$~",
        "$!~",
        "$&",
        "$|",
        "$<<",
    ];
    for name in structural {
        assert!(seen.contains(name), "no statement made {name}: {seen:?}");
        assert!(is_structural(name), "{name}");
    }
    assert!(seen.iter().any(|name| !is_structural(name)), "no function in {seen:?}");
}

#[test]
fn a_literal_of_every_type_keeps_its_type_and_value() {
    let catalogue = Catalogue::operators();
    let plan = catalogue
        .physical(
            "SELECT DATE '2024-03-01', TIMESTAMP '2024-03-01 10:00:00.123456', INTERVAL '1 month 3 days', \
             1.25::DECIMAL(5, 2), CAST(NULL AS BIGINT), CAST(7 AS SMALLINT), X'00FF', true, 2.5, 'text', \
             _id FROM events",
        )
        .expect("planned");
    let mut exprs = Vec::new();
    expressions(&plan, &mut exprs);
    let functions = node_functions();
    let config = Rc::new(ConfigOptions::default());
    let mut literals = 0;
    for (expr, schema) in exprs {
        let spec = through_bytes(spec_of(&expr, &schema).expect("a specification"));
        let back = physical_of(&spec, &schema, &functions, &config).expect("lowered");
        assert!(back.as_ref() == expr.as_ref(), "{expr} came back as {back}");
        if matches!(spec, ExprSpec::Literal(_)) {
            literals += 1;
        }
    }
    assert!(literals >= 10, "{literals} literals");
}

/// The rows of a typed literal decode a dictionary as its values; the node that runs the fragment gets the dictionary
/// back, so that a function the planner gave dictionary arguments (`nullif` over the cast by a type's name to
/// `'Dictionary(…)'`, sqllogictest `nullif.slt`) is not refused as taking them only after a cast.
#[test]
fn a_dictionary_literal_comes_back_as_a_dictionary() {
    use teseladb_columns::datatypes::DataType;
    use teseladb_sqlexec::fragment_expr::{literal_of_value, scalar_of};
    for value in [
        ScalarValue::Dictionary(
            Box::new(DataType::Int32),
            Box::new(ScalarValue::Utf8(Some("bar".into()))),
        ),
        ScalarValue::Dictionary(Box::new(DataType::Int8), Box::new(ScalarValue::Int64(Some(7)))),
    ] {
        let literal = literal_of_value(&value).expect("a literal");
        assert_eq!(scalar_of(&literal).expect("a value"), value);
    }
}

#[test]
fn an_expression_a_fragment_cannot_carry_is_refused_as_not_supported() {
    let catalogue = Catalogue::operators();
    // `random()` is volatile: a fragment on each range would draw other values than the statement.
    let plan = catalogue.physical("SELECT _id FROM events WHERE random() < 2").expect("planned");
    let mut exprs = Vec::new();
    expressions(&plan, &mut exprs);
    let refused = exprs
        .iter()
        .filter(|(expr, schema)| {
            spec_of(expr, schema).is_err_and(|e| {
                teseladb_sqlexec::error::code_of(&e)
                    == Some(teseladb_sqlexec::error::COMMAND_NOT_SUPPORTED)
            })
        })
        .count();
    assert!(refused >= 1, "{plan}");
}

#[test]
fn metadata_own_cast_options_and_unknown_kinds_are_refused_and_a_similar_pattern_travels() {
    use std::collections::BTreeMap;
    use teseladb_columns::compute::CastOptions;
    use teseladb_columns::datatypes::{DataType, Field};
    use teseladb_sqlexec::physical_expr::expressions::{
        CastExpr, LambdaVariable, Literal, SqlSimilarToPattern, col,
    };
    use teseladb_sqlplan::common::metadata::FieldMetadata;

    let schema = Schema::new(vec![Field::new("s", DataType::Utf8, true)]);
    let s = col("s", &schema).expect("s");
    let not_supported = |expr: Rc<dyn PhysicalExpr>| {
        spec_of(&expr, &schema).is_err_and(|e| {
            teseladb_sqlexec::error::code_of(&e)
                == Some(teseladb_sqlexec::error::COMMAND_NOT_SUPPORTED)
        })
    };
    let metadata = FieldMetadata::new(BTreeMap::from([("k".to_string(), "v".to_string())]));
    let marked = Literal::new_with_metadata(ScalarValue::Int64(Some(1)), Some(metadata));
    assert!(not_supported(Rc::new(marked)));
    let strict = CastOptions { safe: false, ..Default::default() };
    assert!(not_supported(Rc::new(CastExpr::new(Rc::clone(&s), DataType::Int64, Some(strict)))));
    let target = Rc::new(
        Field::new("t", DataType::Int64, true).with_metadata([("k".to_string(), "v".to_string())]),
    );
    assert!(not_supported(Rc::new(CastExpr::new_with_target_field(Rc::clone(&s), target, None))));
    let variable = Field::new("x", DataType::Int64, true);
    assert!(not_supported(Rc::new(LambdaVariable::new(0, Rc::new(variable)))));

    let similar: Rc<dyn PhysicalExpr> = Rc::new(SqlSimilarToPattern::new(s));
    let spec = spec_of(&similar, &schema).expect("a pattern over a column travels");
    assert!(matches!(spec, ExprSpec::Call { ref name, .. } if name == "$similar"), "{spec:?}");
}

#[test]
fn a_function_of_another_node_takes_the_statements_zone_as_the_coordinator_planned_it() {
    // The original's clickbench.slt: the coordinator plans `to_timestamp_seconds` in the session's zone, so its
    // timestamps carry that zone; a partition that lowers the same call has to give the same type, or the chain of a
    // keyed stage planned over the coordinator's types does not match what the partition gives.
    use teseladb_columns::datatypes::{DataType, Field, TimeUnit};
    let schema: SchemaRef = Rc::new(Schema::new(vec![Field::new("t", DataType::Int64, false)]));
    let functions = node_functions();
    let mut zoned = ConfigOptions::default();
    zoned.execution.time_zone = Some("UTC".parse().expect("a zone"));
    let call = ExprSpec::Call {
        name: "to_timestamp_seconds".into(),
        args: vec![ExprSpec::Column("t".into())],
    };
    let expr = physical_of(&call, &schema, &functions, &Rc::new(zoned)).expect("lowered");
    assert_eq!(
        expr.data_type(&schema).expect("a type"),
        DataType::Timestamp(TimeUnit::Second, Some("UTC".into()))
    );
    // Without a zone, none.
    let plain = Rc::new(ConfigOptions::default());
    let expr = physical_of(&call, &schema, &functions, &plain).expect("lowered");
    assert_eq!(
        expr.data_type(&schema).expect("a type"),
        DataType::Timestamp(TimeUnit::Second, None)
    );
}

#[test]
fn a_specification_with_an_unknown_function_or_column_gives_an_error() {
    let schema: SchemaRef = Rc::new(Schema::new(vec![teseladb_columns::datatypes::Field::new(
        "n",
        teseladb_columns::datatypes::DataType::Int64,
        false,
    )]));
    let functions = node_functions();
    let config = Rc::new(ConfigOptions::default());
    let unknown = ExprSpec::Call {
        name: "no_such_function".into(),
        args: vec![ExprSpec::Column("n".into())],
    };
    let e = physical_of(&unknown, &schema, &functions, &config).expect_err("unknown");
    assert_eq!(
        teseladb_sqlexec::error::code_of(&e),
        Some(teseladb_sqlexec::error::COMMAND_NOT_SUPPORTED),
        "{e}"
    );
    assert!(physical_of(&ExprSpec::Column("m".into()), &schema, &functions, &config).is_err());
    let wrong = ExprSpec::Call { name: "$not".into(), args: Vec::new() };
    assert!(physical_of(&wrong, &schema, &functions, &config).is_err());
    let cast = ExprSpec::Call {
        name: "$cast".into(),
        args: vec![
            ExprSpec::Column("n".into()),
            ExprSpec::Literal(teseladb_sqlexec::fragment::Literal::Utf8("NoSuchType".into())),
        ],
    };
    assert!(physical_of(&cast, &schema, &functions, &config).is_err());
}

#[test]
fn a_malformed_specification_from_another_node_is_refused_with_what_is_wrong() {
    use teseladb_columns::datatypes::{DataType, Field};
    use teseladb_sqlexec::fragment::Literal;
    use teseladb_sqlplan::common::SqlError;
    let schema: SchemaRef = Rc::new(Schema::new(vec![
        Field::new("n", DataType::Int64, false),
        Field::new("b", DataType::Boolean, false),
    ]));
    let functions = node_functions();
    let config = Rc::new(ConfigOptions::default());
    let column = |name: &str| ExprSpec::Column(name.into());
    let literal = ExprSpec::Literal;
    let call = |name: &str, args: Vec<ExprSpec>| ExprSpec::Call { name: name.into(), args };
    let cast = |target: Vec<ExprSpec>| {
        let mut args = vec![column("n")];
        args.extend(target);
        call("$cast", args)
    };
    let cases = [
        (
            cast(vec![
                column("n"),
                literal(Literal::Boolean(true)),
                literal(Literal::Utf8("x".into())),
            ]),
            "a type that is not a literal",
        ),
        (
            cast(vec![
                literal(Literal::Int64(1)),
                literal(Literal::Boolean(true)),
                literal(Literal::Utf8("x".into())),
            ]),
            "a cast with a target of other kinds",
        ),
        (call("$in", Vec::new()), "a list without its expression"),
        (call("$case", Vec::new()), "a case without its form"),
        (
            call("$case", vec![literal(Literal::Utf8("1".into()))]),
            "a case whose form is not a number",
        ),
        (call("$case", vec![column("n")]), "a form of a case that is not a literal"),
        (
            call("$case", vec![literal(Literal::Int64(1)), column("n"), column("b")]),
            "a case with its arguments out of pairs",
        ),
        (call("$like", vec![column("n")]), "$like of 1 arguments"),
        (call("$+", vec![column("n")]), "$+ of 1 arguments"),
    ];
    for (spec, message) in cases {
        let error = physical_of(&spec, &schema, &functions, &config).expect_err(message);
        assert!(
            matches!(&error, SqlError::Plan(m) if m == &format!("an expression of a fragment with {message}")),
            "{spec:?}: {error}"
        );
    }
    let unknown = call("$no_such_operator", vec![column("n"), column("n")]);
    let error = physical_of(&unknown, &schema, &functions, &config).expect_err("unknown operator");
    assert_eq!(
        teseladb_sqlexec::error::code_of(&error),
        Some(teseladb_sqlexec::error::COMMAND_NOT_SUPPORTED),
        "{error}"
    );
    // A case with its base, its pairs and its else lowers to the case the planner builds.
    let full = call(
        "$case",
        vec![
            literal(Literal::Int64(3)),
            column("n"),
            literal(Literal::Int64(1)),
            literal(Literal::Int64(10)),
            literal(Literal::Int64(0)),
        ],
    );
    let expr = physical_of(&full, &schema, &functions, &config).expect("a case");
    assert_eq!(spec_of(&expr, &schema).expect("its specification"), full);
}

#[test]
fn the_functions_of_a_node_know_kinds_of_expression_aggregates_and_the_statement_s_own() {
    let functions = node_functions();
    assert!(functions.knows("$case"));
    assert!(functions.knows("upper"));
    assert!(functions.knows("sum") && functions.aggregate("sum").is_some());
    assert!(!functions.knows("no_such_function"));
    let upper = Rc::clone(functions.get("upper").expect("upper"));
    // The statement's function takes the place of the node's of its name and its aliases.
    let replaced = teseladb_sqlexec::fragment_expr::NodeFunctions::default()
        .with_functions(vec![Rc::clone(&upper)]);
    assert!(Rc::ptr_eq(replaced.get("upper").expect("upper"), &upper));
    assert!(replaced.get("lower").is_none() && replaced.aggregate("sum").is_none());
}

#[test]
fn a_typed_literal_whose_row_is_not_one_of_its_type_is_refused_without_a_fault() {
    use teseladb_sqlexec::fragment::Literal;
    use teseladb_sqlexec::fragment_expr::scalar_of;
    // Before, the row went to the row decoders as it came: one byte for a decimal stopped the node.
    for (data_type, row) in [
        ("Decimal128(5, 2)", vec![1]),
        ("Date32", vec![]),
        ("Utf8View", vec![2, b'a']),
        ("Interval(MonthDayNano)", vec![1; 40]),
    ] {
        let literal = Literal::Typed { data_type: data_type.into(), row: row.clone() };
        assert!(scalar_of(&literal).is_err(), "{data_type} {row:?}");
    }
}

#[test]
fn an_expression_from_another_node_with_operands_of_types_its_operator_does_not_take_is_refused() {
    use teseladb_columns::datatypes::{DataType, Field};
    use teseladb_sqlexec::fragment::Literal;
    let schema: SchemaRef = Rc::new(Schema::new(vec![
        Field::new("n", DataType::Int64, false),
        Field::new("s", DataType::Utf8, false),
        Field::new("b", DataType::Boolean, false),
    ]));
    let functions = node_functions();
    let config = Rc::new(ConfigOptions::default());
    let column = |name: &str| ExprSpec::Column(name.into());
    let call = |name: &str, args: Vec<ExprSpec>| ExprSpec::Call { name: name.into(), args };
    let lowers = |spec: &ExprSpec| physical_of(spec, &schema, &functions, &config);
    // What the planner gives lowers.
    for good in [
        call("$+", vec![column("n"), column("n")]),
        call("$AND", vec![column("b"), column("b")]),
        call("$not", vec![column("b")]),
        call("upper", vec![column("s")]),
        call(
            "sqrt",
            vec![call(
                "$cast",
                vec![
                    column("n"),
                    ExprSpec::Literal(Literal::Utf8("Float64".into())),
                    ExprSpec::Literal(Literal::Boolean(false)),
                    ExprSpec::Literal(Literal::Utf8("n".into())),
                ],
            )],
        ),
    ] {
        lowers(&good).unwrap_or_else(|e| panic!("{good:?}: {e}"));
    }
    // Before, these were built and only their evaluation, row by row, met the types: a kernel that assumes the types
    // its signature names could fault on them.
    for bad in [
        // A function whose signature takes the integer only after a cast the planner always adds.
        call("sqrt", vec![column("n")]),
        call("$+", vec![column("n"), column("s")]),
        call("$AND", vec![column("n"), column("n")]),
        call("$not", vec![column("n")]),
        call("$case", vec![ExprSpec::Literal(Literal::Int64(4)), column("b"), column("n")]),
    ] {
        assert!(lowers(&bad).is_err(), "{bad:?} lowered");
    }
}
