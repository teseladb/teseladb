//! The specification of a leaf fragment (025 FR-044): it is read as it was written, an unknown function refuses it
//! with `CommandNotSupported`, and bytes that are not a specification give an error.

use teseladb_sqlexec::error::{COMMAND_NOT_SUPPORTED, code_of};
use teseladb_sqlexec::fragment::{
    AggregateSpec, ExprSpec, FragmentSpec, Literal, OrderSpec, OutKind, OutSpec, PartialSpec,
    PartialTop, ScanSpec,
};

fn call(name: &str, args: Vec<ExprSpec>) -> ExprSpec {
    ExprSpec::Call { name: name.to_owned(), args }
}

fn column(name: &str) -> ExprSpec {
    ExprSpec::Column(name.to_owned())
}

/// A specification with a filter, a projection of every kind of literal, `partial` and an exchange by hash.
fn sample(partial: Option<PartialSpec>) -> FragmentSpec {
    FragmentSpec {
        statement: teseladb_sqlexec::fragment::StatementSpec {
            now_micros: 1_700_000_000_000_000,
            seed: u64::MAX - 3,
            zone: Some("Europe/Madrid".to_owned()),
            replica: None,
            analyze: false,
        },
        scan: ScanSpec {
            collection: "shop.orders".to_owned(),
            schema_version: 7,
            start: vec![0, 1, 2],
            end: vec![9, 9],
            columns: vec!["user".to_owned(), "total".to_owned(), "at".to_owned()],
            types: vec!["Utf8".to_owned(), "Decimal128(12, 2)".to_owned(), "Date32".to_owned()],
            limit: Some(1000),
        },
        filter: Some(call(
            "and",
            vec![
                call(">", vec![column("total"), ExprSpec::Literal(Literal::Float64(10.5))]),
                call("not", vec![call("is_null", vec![column("user")])]),
            ],
        )),
        project: vec![
            ("user".to_owned(), column("user")),
            (
                "half".to_owned(),
                call("/", vec![column("total"), ExprSpec::Literal(Literal::Int64(2))]),
            ),
            ("tag".to_owned(), ExprSpec::Literal(Literal::Utf8("x".to_owned()))),
            ("none".to_owned(), ExprSpec::Literal(Literal::Null)),
            ("raw".to_owned(), ExprSpec::Literal(Literal::Binary(vec![1, 2]))),
            ("flag".to_owned(), ExprSpec::Literal(Literal::Boolean(true))),
        ],
        partial,
        archive: true,
        out: OutSpec {
            kind: OutKind::Hash,
            keys: vec![column("user")],
            destinations: vec![(0, 0), (0, 1), (2, 3)],
        },
        batch_rows: 1024,
        client_batch_rows: None,
        statistics: false,
        vector: None,
    }
}

fn aggregate() -> PartialSpec {
    PartialSpec::Aggregate {
        group_by: vec![("user".to_owned(), column("user"))],
        aggregates: vec![
            AggregateSpec {
                function: "sum".to_owned(),
                args: vec![column("total")],
                name: "total".to_owned(),
                distinct: false,
                ignore_nulls: false,
                order: Vec::new(),
                filter: Some(column("kept")),
            },
            AggregateSpec {
                function: "count".to_owned(),
                args: Vec::new(),
                name: "rows".to_owned(),
                distinct: true,
                ignore_nulls: true,
                order: vec![OrderSpec {
                    expr: column("total"),
                    descending: true,
                    nulls_first: false,
                }],
                filter: None,
            },
        ],
        top: None,
    }
}

#[test]
fn a_specification_is_read_as_it_was_written() {
    for partial in [
        None,
        Some(aggregate()),
        Some(match aggregate() {
            PartialSpec::Aggregate { group_by, aggregates, .. } => PartialSpec::Aggregate {
                group_by,
                aggregates,
                top: Some(PartialTop { limit: 7, descending: true, nulls_first: false }),
            },
            other => other,
        }),
        Some(PartialSpec::TopK {
            order: vec![OrderSpec { expr: column("at"), descending: true, nulls_first: false }],
            limit: 10,
        }),
    ] {
        let spec = sample(partial);
        let bytes = spec.encode().expect("encodes");
        assert_eq!(FragmentSpec::decode(&bytes).expect("decodes"), spec);
    }
    let mut gather = sample(None);
    gather.out = OutSpec { kind: OutKind::Gather, keys: Vec::new(), destinations: vec![(1, 0)] };
    gather.scan.limit = None;
    gather.filter = None;
    assert_eq!(FragmentSpec::decode(&gather.encode().expect("encodes")).expect("decodes"), gather);
    let mut broadcast = gather.clone();
    broadcast.out.kind = OutKind::Broadcast;
    assert_eq!(
        FragmentSpec::decode(&broadcast.encode().expect("encodes")).expect("decodes"),
        broadcast
    );
}

#[test]
fn a_statement_on_replicas_tells_its_fragments_and_the_specification_of_any_other_is_unchanged() {
    // 025 T074b: only a statement whose read preference reads replicas writes `replica`.
    let leaders = sample(None);
    let plain = leaders.to_document();
    let statement = match plain.get("statement") {
        Some(teseladb_bson::Value::Document(statement)) => statement.clone(),
        other => panic!("{other:?}"),
    };
    assert!(statement.get("replica").is_none(), "{statement:?}");
    for leader_ok in [false, true] {
        let mut replicas = sample(None);
        replicas.statement.replica = Some(leader_ok);
        let back = FragmentSpec::decode(&replicas.encode().expect("encodes")).expect("decodes");
        assert_eq!(back.statement.replica, Some(leader_ok));
        assert_eq!(back, replicas);
    }
}

#[test]
fn a_fragment_allowed_to_answer_from_statistics_says_so_and_the_specification_of_any_other_is_unchanged()
 {
    // Only a fragment the coordinator lets answer from its range's statistics writes `statistics`: a node of the
    // version before reads the same bytes as before for every other fragment.
    let plain = sample(Some(aggregate()));
    assert!(plain.to_document().get("statistics").is_none());
    assert!(!FragmentSpec::decode(&plain.encode().expect("encodes")).expect("decodes").statistics);
    let mut allowed = plain.clone();
    allowed.statistics = true;
    let back = FragmentSpec::decode(&allowed.encode().expect("encodes")).expect("decodes");
    assert!(back.statistics);
    assert_eq!(back, allowed);
}

#[test]
fn only_an_explain_analyze_tells_its_fragments_to_count_and_without_the_key_they_do_not() {
    // FR-039: `analyze` is written only when true; a specification without it (any other statement, or one from a
    // node that does not know it) reads as false.
    let plain = sample(None).to_document();
    let statement = match plain.get("statement") {
        Some(teseladb_bson::Value::Document(statement)) => statement.clone(),
        other => panic!("{other:?}"),
    };
    assert!(statement.get("analyze").is_none(), "{statement:?}");
    let back = FragmentSpec::decode(&sample(None).encode().expect("encodes")).expect("decodes");
    assert!(!back.statement.analyze);
    let mut analyzed = sample(None);
    analyzed.statement.analyze = true;
    let back = FragmentSpec::decode(&analyzed.encode().expect("encodes")).expect("decodes");
    assert!(back.statement.analyze);
    assert_eq!(back, analyzed);
}

#[test]
fn the_batch_rows_the_client_set_travel_as_given_and_none_stays_none() {
    // FR-029: a fold thread takes 8,192 rows only when the client set no `sqlBatchRows`; a 1,024 it set is kept.
    for rows in [None, Some(1024), Some(500), Some(8192)] {
        let mut spec = sample(None);
        spec.client_batch_rows = rows;
        let read = FragmentSpec::decode(&spec.encode().expect("encodes")).expect("decodes");
        assert_eq!(read.client_batch_rows, rows);
        assert_eq!(read, spec);
    }
    // A specification of a node that does not write it reads as none.
    assert_eq!(
        FragmentSpec::decode(&sample(None).encode().expect("encodes"))
            .expect("decodes")
            .client_batch_rows,
        None
    );
}

#[test]
fn batch_rows_past_what_sql_batch_rows_takes_refuse_the_specification() {
    use teseladb_sqlexec::fragment::MAX_BATCH_ROWS;
    // Before, any u32 was taken: a fragment then read up to four billion documents of its range in one step.
    let mut spec = sample(None);
    spec.batch_rows = MAX_BATCH_ROWS;
    spec.client_batch_rows = Some(MAX_BATCH_ROWS);
    FragmentSpec::decode(&spec.encode().expect("encodes")).expect("the most is taken");
    for (rows, client) in [
        (MAX_BATCH_ROWS + 1, None),
        (u32::MAX, None),
        (0, None),
        (1024, Some(MAX_BATCH_ROWS + 1)),
        (1024, Some(u32::MAX)),
        (1024, Some(0)),
    ] {
        let mut spec = sample(None);
        spec.batch_rows = rows;
        spec.client_batch_rows = client;
        FragmentSpec::decode(&spec.encode().expect("encodes")).expect_err("refused");
    }
}

#[test]
fn a_function_the_node_does_not_know_refuses_the_fragment_with_command_not_supported() {
    let spec = sample(Some(aggregate()));
    let known = ["and", ">", "not", "is_null", "/", "sum", "count"];
    spec.check_functions(|name| known.contains(&name)).expect("all known");
    let error = spec.check_functions(|name| name != "sum").expect_err("sum is unknown");
    assert_eq!(code_of(&error), Some(COMMAND_NOT_SUPPORTED), "{error}");
    let mut names = spec.functions();
    names.sort_unstable();
    assert_eq!(names, vec!["/", ">", "and", "count", "is_null", "not", "sum"]);
}

#[test]
fn bytes_that_are_not_a_specification_give_an_error() {
    assert!(FragmentSpec::decode(&[]).is_err());
    assert!(FragmentSpec::decode(&[5, 0, 0, 0, 0]).is_err(), "an empty document has no scan");
    let bytes = sample(None).encode().expect("encodes");
    assert!(FragmentSpec::decode(&bytes[..bytes.len() - 1]).is_err());
}

fn tower(height: usize) -> ExprSpec {
    let mut expr = column("x");
    for _ in 1..height {
        expr = call("not", vec![expr]);
    }
    expr
}

#[test]
fn an_expression_as_tall_as_the_planner_allows_travels_and_a_taller_one_is_refused() {
    let mut spec = sample(None);
    spec.filter = Some(tower(1024));
    let bytes = spec.encode().expect("a tall expression stays within the nesting BSON admits");
    assert_eq!(FragmentSpec::decode(&bytes).expect("decodes"), spec);
    spec.filter = Some(tower(1025));
    let bytes = spec.encode().expect("encodes");
    assert!(FragmentSpec::decode(&bytes).is_err());
}
