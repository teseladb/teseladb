//! Windows with plans made by hand. The expected rows are those the reference gave for the same rows in the same order.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::window::Seek;
use teseladb_rel_core::{Datum, FnCall, Oid, PgFn, SqlResult, functions as f, states};
use teseladb_rel_nodes::{
    Const, FRAMEOPTION_END_CURRENT_ROW as TO_CURRENT, FRAMEOPTION_END_OFFSET_FOLLOWING as TO_AFTER,
    FRAMEOPTION_END_UNBOUNDED_FOLLOWING as TO_END, FRAMEOPTION_EXCLUDE_CURRENT_ROW,
    FRAMEOPTION_EXCLUDE_GROUP, FRAMEOPTION_EXCLUDE_TIES, FRAMEOPTION_GROUPS as GROUPS,
    FRAMEOPTION_RANGE as RANGE, FRAMEOPTION_ROWS as ROWS,
    FRAMEOPTION_START_CURRENT_ROW as FROM_CURRENT,
    FRAMEOPTION_START_OFFSET_FOLLOWING as FROM_AFTER,
    FRAMEOPTION_START_OFFSET_PRECEDING as FROM_BEFORE,
    FRAMEOPTION_START_UNBOUNDED_PRECEDING as FROM_START, Join, JoinType, NestLoop, Node, OpExpr,
    PARSER_IGNORE_NULLS, Plan, Scan, SeqScan, WindowAgg, WindowFunc,
};
use teseladb_rel_testkit::Kit;

use crate::node::sort_tests::{INNER, OUTER, statement};
use crate::node::tests::{EQ, FUNCTIONS, LT, int, plan, rows, var};

type Rows = Vec<Vec<Option<i32>>>;

fn offset(call: &FnCall<'_>, s: &mut teseladb_rel_core::Session) -> SqlResult<i32> {
    call.window()?.arg_current(s, 1)?.expect("an offset").as_i32()
}

fn near(
    call: &FnCall<'_>,
    s: &mut teseladb_rel_core::Session,
    by: i32,
) -> SqlResult<Option<Datum>> {
    let window = call.window()?;
    window.check_null_treatment(true, "lag")?;
    Ok(window.arg_in_partition(s, 0, by, Seek::Current, true)?.flatten())
}

fn of_frame(
    call: &FnCall<'_>,
    s: &mut teseladb_rel_core::Session,
    by: i32,
    from: Seek,
) -> SqlResult<Option<Datum>> {
    let window = call.window()?;
    window.check_null_treatment(true, "value")?;
    Ok(window.arg_in_frame(s, 0, by, from, true)?.flatten())
}

/// Adds a value to a count and a sum, or takes it out.
fn accumulate(call: &FnCall<'_>, by: i64) -> SqlResult<Option<Datum>> {
    let layout = ElementLayout::builtin(t::INT8OID).unwrap();
    let state = Array::from_datum(call.arg(0)?, layout)?;
    let part = |n: usize| state.values[n].as_ref().unwrap().as_i64();
    let value = i64::from(call.arg_i32(1)?);
    let values = vec![Some((part(0)? + by).into()), Some((part(1)? + by * value).into())];
    Array::vector(t::INT8OID, values).to_datum(layout).map(Some)
}

const WINDOWS: &[(&str, PgFn)] = &[
    ("window_row_number", |s, call| {
        let window = call.window()?;
        window.check_null_treatment(false, "row_number")?;
        window.set_mark(s, window.position())?;
        Ok(Some((window.position() + 1).into()))
    }),
    ("window_rank", |s, call| {
        let window = call.window()?;
        let at = window.position();
        let last = call.state.extra.take().and_then(|r| r.downcast::<i64>().ok());
        let rank = match last {
            None => {
                assert_eq!(at, 0);
                1
            }
            Some(rank) if window.are_peers(s, at - 1, at)? => *rank,
            Some(_) => at + 1,
        };
        window.set_mark(s, at)?;
        call.state.extra = Some(Box::new(rank));
        Ok(Some(rank.into()))
    }),
    ("window_lag", |s, call| near(call, s, -1)),
    ("window_lead", |s, call| near(call, s, 1)),
    ("window_lead_with_offset", |s, call| {
        let by = offset(call, s)?;
        near(call, s, by)
    }),
    ("window_first_value", |s, call| of_frame(call, s, 0, Seek::Head)),
    ("window_last_value", |s, call| of_frame(call, s, 0, Seek::Tail)),
    ("window_nth_value", |s, call| {
        let by = offset(call, s)? - 1;
        of_frame(call, s, by, Seek::Head)
    }),
    ("int8inc", |_, call| Ok(Some((call.arg_i64(0)? + 1).into()))),
    ("int8dec", |_, call| Ok(Some((call.arg_i64(0)? - 1).into()))),
    ("int8inc_any", |_, call| Ok(Some((call.arg_i64(0)? + 1).into()))),
    ("int8dec_any", |_, call| Ok(Some((call.arg_i64(0)? - 1).into()))),
    ("int8in", |_, call| Ok(Some(call.arg_str(0)?.parse::<i64>().unwrap().into()))),
    ("int4larger", |_, call| Ok(Some(call.arg_i32(0)?.max(call.arg_i32(1)?).into()))),
    ("int4_sum", |_, call| {
        let state = call.args[0].as_ref().map(|v| v.as_i64()).transpose()?;
        let Some(value) = &call.args[1] else { return Ok(state.map(Into::into)) };
        Ok(Some((state.unwrap_or(0) + i64::from(value.as_i32()?)).into()))
    }),
    ("array_in", |_, call| {
        assert_eq!(call.arg_str(0)?, "{0,0}");
        let zero = || Some(Datum::from(0_i64));
        let layout = ElementLayout::builtin(t::INT8OID).unwrap();
        Array::vector(t::INT8OID, vec![zero(), zero()]).to_datum(layout).map(Some)
    }),
    ("int4_avg_accum", |_, call| accumulate(call, 1)),
    ("int4_avg_accum_inv", |_, call| accumulate(call, -1)),
    ("int2int4_sum", |_, call| {
        let layout = ElementLayout::builtin(t::INT8OID).unwrap();
        let state = Array::from_datum(call.arg(0)?, layout)?;
        let empty = state.values[0].as_ref().unwrap().as_i64()? == 0;
        Ok(if empty { None } else { state.values[1].clone() })
    }),
    ("in_range_int4_int4", |_, call| {
        let (value, base, offset) = (call.arg_i32(0)?, call.arg_i32(1)?, call.arg_i32(2)?);
        let sum = if call.arg(3)?.as_bool()? { base - offset } else { base + offset };
        Ok(Some((if call.arg(4)?.as_bool()? { value <= sum } else { value >= sum }).into()))
    }),
    ("regprocedureout", |_, call| {
        assert_eq!(call.arg(0)?.as_oid()?, f::F_PERCENTILE_DISC_FLOAT8_ANYELEMENT);
        Ok(Some(Datum::text("percentile_disc(double precision,anyelement)")))
    }),
];

fn kit() -> Kit {
    let all: Vec<_> = FUNCTIONS.iter().chain(WINDOWS).copied().collect();
    Kit::new(&all)
}

/// Rows as the reference writes them, with `_` for a null.
fn parse(text: &str) -> Rows {
    let cell = |c: &str| (c != "_").then(|| c.parse().unwrap());
    text.split_whitespace().map(|line| line.split('|').map(cell).collect()).collect()
}

/// Reads the three columns of the table.
fn read() -> Node {
    let list = (1..=3).map(|c| var(1, c)).collect();
    SeqScan { scan: Scan { plan: plan(list), scanrelid: 1 } }.into()
}

fn table(kit: &mut Kit, list: &Rows) -> Oid {
    let columns = [("p", t::INT4OID), ("o", t::INT4OID), ("v", t::INT4OID)];
    let table = kit.table("t", &columns, &[]);
    let row = |r: &Vec<Option<i32>>| r[..3].iter().map(|v| v.map(Into::into)).collect();
    kit.rows(table, list.iter().map(row).collect());
    table
}

/// A call of a function over the window.
fn call(function: Oid, args: Vec<Node>) -> WindowFunc {
    let winagg = matches!(
        function,
        f::F_SUM_INT4
            | f::F_COUNT_
            | f::F_COUNT_ANY
            | f::F_MAX_INT4
            | f::F_PERCENTILE_DISC_FLOAT8_ANYELEMENT
    );
    let wintype = match function {
        f::F_SUM_INT4 | f::F_COUNT_ | f::F_COUNT_ANY | f::F_ROW_NUMBER | f::F_RANK_ => t::INT8OID,
        _ => t::INT4OID,
    };
    WindowFunc { winfnoid: function, wintype, args, winagg, winref: 1, ..Default::default() }
}

const P: i16 = 1;
const O: i16 = 2;
const V: i16 = 3;

fn of(function: Oid, column: i16) -> WindowFunc {
    call(function, vec![var(OUTER, column)])
}

fn ignoring(function: WindowFunc) -> WindowFunc {
    WindowFunc { ignore_nulls: PARSER_IGNORE_NULLS, ..function }
}

/// A window by the first column, in the order of others.
fn window(options: i32, order: &[i16], calls: Vec<WindowFunc>) -> WindowAgg {
    let columns = (1..=3).map(|c| var(OUTER, c));
    let list = columns.chain(calls.into_iter().map(Into::into)).collect();
    WindowAgg {
        plan: Plan { lefttree: Some(read()), ..plan(list) },
        winref: 1,
        part_num_cols: 1,
        part_col_idx: vec![P],
        part_operators: vec![Oid(EQ)],
        part_collations: vec![Oid::INVALID],
        ord_num_cols: order.len() as i32,
        ord_col_idx: order.to_vec(),
        ord_operators: vec![Oid(EQ); order.len()],
        ord_collations: vec![Oid::INVALID; order.len()],
        frame_options: options,
        in_range_asc: true,
        top_window: true,
        ..Default::default()
    }
}

fn whole(n: WindowAgg) -> WindowAgg {
    WindowAgg {
        part_num_cols: 0,
        part_col_idx: vec![],
        part_operators: vec![],
        part_collations: vec![],
        ..n
    }
}

fn int8(value: Option<i64>) -> Node {
    let constvalue = value.map(Datum::from);
    Const { consttype: t::INT8OID, consttypmod: -1, constvalue, ..Const::default() }.into()
}

/// The same with the ends of the frame at a distance.
fn within(n: WindowAgg, start: i32, end: i32) -> WindowAgg {
    let range = n.frame_options & RANGE != 0;
    let offset = |v: i32| if range { int(v) } else { int8(Some(i64::from(v))) };
    let function = if range { f::F_IN_RANGE_INT4_INT4_INT4_BOOL_BOOL } else { Oid::INVALID };
    WindowAgg {
        start_offset: Some(offset(start)),
        end_offset: Some(offset(end)),
        start_in_range_func: function,
        end_in_range_func: function,
        ..n
    }
}

fn run(n: WindowAgg, input: &Rows) -> SqlResult<Rows> {
    let mut kit = kit();
    let table = table(&mut kit, input);
    rows(&mut kit, statement(&[table], n.into(), 0))
}

/// The first three columns of the rows expected are the ones of the table.
fn check(n: WindowAgg, expected: &str) {
    let expected = parse(expected);
    assert_eq!(run(n, &expected).unwrap(), expected);
}

const ALL: &str = "1|1|10 1|2|_ 1|2|30 1|4|40 1|7|_ 1|7|70 2|3|5 2|3|6 2|9|_";

#[test]
fn the_default_frame_ends_in_the_last_peer() {
    let calls = vec![
        of(f::F_SUM_INT4, V),
        of(f::F_COUNT_ANY, V),
        call(f::F_ROW_NUMBER, vec![]),
        of(f::F_FIRST_VALUE, V),
        of(f::F_LAST_VALUE, V),
    ];
    check(
        window(RANGE | FROM_START | TO_CURRENT, &[O], calls),
        "1|1|10|10|1|1|10|10 1|2|_|40|2|2|10|30 1|2|30|40|2|3|10|30 1|4|40|80|3|4|10|40
         1|7|_|150|4|5|10|70 1|7|70|150|4|6|10|70 2|3|5|11|2|1|5|6 2|3|6|11|2|2|5|6
         2|9|_|11|2|3|5|_",
    );
    // Without an order all the rows are peers.
    let calls = vec![of(f::F_SUM_INT4, V), of(f::F_LAST_VALUE, O)];
    check(
        window(RANGE | FROM_START | TO_CURRENT, &[], calls),
        "1|1|10|150|7 1|2|_|150|7 1|2|30|150|7 1|4|40|150|7 1|7|_|150|7 1|7|70|150|7 2|3|5|11|9
         2|3|6|11|9 2|9|_|11|9",
    );
}

#[test]
fn a_frame_of_rows_moves() {
    let calls = vec![
        of(f::F_SUM_INT4, V),
        call(f::F_COUNT_, vec![]),
        of(f::F_MAX_INT4, V),
        call(f::F_NTH_VALUE, vec![var(OUTER, V), int(2)]),
    ];
    check(
        within(window(ROWS | FROM_BEFORE | TO_AFTER, &[O, V], calls), 1, 1),
        "1|1|10|40|2|30|30 1|2|30|40|3|30|30 1|2|_|70|3|40|_ 1|4|40|110|3|70|40 1|7|70|110|3|70|70
         1|7|_|70|2|70|_ 2|3|5|11|2|6|6 2|3|6|11|3|6|6 2|9|_|6|2|6|_",
    );
    let calls = vec![of(f::F_SUM_INT4, V), of(f::F_FIRST_VALUE, V)];
    check(
        within(window(ROWS | FROM_AFTER | TO_AFTER, &[O, V], calls), 1, 2),
        "1|1|10|30|30 1|2|30|40|_ 1|2|_|110|40 1|4|40|70|70 1|7|70|_|_ 1|7|_|_|_ 2|3|5|6|6
         2|3|6|_|_ 2|9|_|_|_",
    );
    // An offset that does not fit in a position is the end.
    let n = window(ROWS | FROM_CURRENT | TO_AFTER, &[O], vec![call(f::F_COUNT_, vec![])]);
    let n = WindowAgg { end_offset: Some(int8(Some(i64::MAX))), ..n };
    check(n, "1|1|1|3 1|1|2|2 1|1|3|1 2|1|1|1");
}

#[test]
fn a_frame_by_distance() {
    let calls = |last: Oid| {
        vec![
            of(last, V),
            call(f::F_COUNT_, vec![]),
            of(f::F_FIRST_VALUE, O),
            of(f::F_LAST_VALUE, O),
        ]
    };
    let options = RANGE | FROM_BEFORE | TO_AFTER;
    check(
        within(window(options, &[O], calls(f::F_SUM_INT4)), 2, 2),
        "1|1|10|40|3|1|2 1|2|_|80|4|1|4 1|2|30|80|4|1|4 1|4|40|70|3|2|4 1|7|_|70|2|7|7
         1|7|70|70|2|7|7 2|3|5|11|2|3|3 2|3|6|11|2|3|3 2|9|_|_|1|9|9",
    );
    // From the greatest to the least.
    let n = within(window(options, &[O], calls(f::F_COUNT_ANY).split_off(1)), 1, 3);
    check(
        WindowAgg { in_range_asc: false, in_range_nulls_first: true, ..n },
        "1|7|70|3|7|4 1|7|_|3|7|4 1|4|40|4|4|1 1|2|_|3|2|1 1|2|30|3|2|1 1|1|10|3|2|1 2|9|_|1|9|9
         2|3|5|2|3|3 2|3|6|2|3|3",
    );
}

#[test]
fn the_nulls_of_a_frame_by_distance_are_near_each_other_only() {
    let calls = || vec![call(f::F_COUNT_, vec![]), of(f::F_FIRST_VALUE, V)];
    let n = || within(whole(window(RANGE | FROM_BEFORE | TO_AFTER, &[V], calls())), 20, 10);
    check(
        n(),
        "0|0|5|3|5 0|0|6|3|5 0|0|10|3|5 0|0|30|3|10 0|0|40|2|30 0|0|70|1|70 0|0|_|3|_ 0|0|_|3|_
         0|0|_|3|_",
    );
    check(
        WindowAgg { in_range_nulls_first: true, ..n() },
        "0|0|_|2|_ 0|0|_|2|_ 0|0|5|3|5 0|0|6|3|5 0|0|10|3|5 0|0|30|3|10 0|0|40|2|30 0|0|70|1|70",
    );
}

#[test]
fn a_frame_of_groups() {
    let calls = vec![call(f::F_COUNT_, vec![]), of(f::F_FIRST_VALUE, O), of(f::F_LAST_VALUE, O)];
    check(
        within(window(GROUPS | FROM_BEFORE | TO_AFTER, &[O], calls), 1, 1),
        "1|1|10|3|1|2 1|2|_|4|1|4 1|2|30|4|1|4 1|4|40|5|2|7 1|7|_|3|4|7 1|7|70|3|4|7 2|3|5|3|3|9
         2|3|6|3|3|9 2|9|_|3|3|9",
    );
}

#[test]
fn a_frame_leaves_out_rows_around_the_current_one() {
    let ends = FROM_START | TO_END;
    let calls = |column| {
        vec![call(f::F_COUNT_, vec![]), of(f::F_FIRST_VALUE, column), of(f::F_LAST_VALUE, column)]
    };
    check(
        window(GROUPS | ends | FRAMEOPTION_EXCLUDE_CURRENT_ROW, &[O, V], calls(V)),
        "1|1|10|5|30|_ 1|2|30|5|10|_ 1|2|_|5|10|_ 1|4|40|5|10|_ 1|7|70|5|10|_ 1|7|_|5|10|70
         2|3|5|2|6|_ 2|3|6|2|5|_ 2|9|_|2|5|6",
    );
    check(
        window(ROWS | ends | FRAMEOPTION_EXCLUDE_GROUP, &[O], calls(O)),
        "1|1|0|5|2|7 1|2|0|4|1|7 1|2|0|4|1|7 1|4|0|5|1|7 1|7|0|4|1|4 1|7|0|4|1|4 2|3|0|1|9|9
         2|3|0|1|9|9 2|9|0|2|3|3",
    );
    check(
        window(ROWS | ends | FRAMEOPTION_EXCLUDE_TIES, &[O], calls(O)),
        "1|1|0|6|1|7 1|2|0|5|1|7 1|2|0|5|1|7 1|4|0|6|1|7 1|7|0|5|1|7 1|7|0|5|1|7 2|3|0|2|3|9
         2|3|0|2|3|9 2|9|0|3|3|9",
    );
}

#[test]
fn the_functions_that_look_at_other_rows() {
    let lead = call(f::F_LEAD_ANYELEMENT_INT4, vec![var(OUTER, V), int(2)]);
    let calls = vec![
        of(f::F_LAG_ANYELEMENT, V),
        lead,
        ignoring(of(f::F_LAG_ANYELEMENT, V)),
        ignoring(of(f::F_LEAD_ANYELEMENT, V)),
    ];
    check(
        window(RANGE | FROM_START | TO_CURRENT, &[O, V], calls),
        "1|1|10|_|_|_|30 1|2|30|10|40|10|40 1|2|_|30|70|30|40 1|4|40|_|_|30|70 1|7|70|40|_|40|_
         1|7|_|70|_|70|_ 2|3|5|_|_|_|6 2|3|6|5|_|5|_ 2|9|_|6|_|6|_",
    );
    let calls = vec![
        ignoring(of(f::F_FIRST_VALUE, V)),
        ignoring(of(f::F_LAST_VALUE, V)),
        ignoring(call(f::F_NTH_VALUE, vec![var(OUTER, V), int(2)])),
    ];
    check(
        within(window(ROWS | FROM_BEFORE | TO_AFTER, &[O, V], calls), 2, 2),
        "1|1|10|10|30|30 1|2|30|10|40|30 1|2|_|10|70|30 1|4|40|30|70|40 1|7|70|40|70|70
         1|7|_|40|70|70 2|3|5|5|6|6 2|3|6|5|6|6 2|9|_|5|6|6",
    );
    // What a function keeps is of the partition, and equal calls are made once.
    let rank = || call(f::F_RANK_, vec![]);
    check(
        window(RANGE | FROM_START | TO_CURRENT, &[O], vec![rank(), rank()]),
        "1|1|0|1|1 1|2|0|2|2 1|2|0|2|2 1|4|0|4|4 1|7|0|5|5 1|7|0|5|5 2|3|0|1|1 2|3|0|1|1 2|9|0|3|3",
    );
}

/// The fourth column is less than a number.
fn below(limit: i64) -> Node {
    let number = teseladb_rel_nodes::Var {
        varno: teseladb_rel_nodes::INDEX_VAR,
        varattno: 4,
        vartype: t::INT8OID,
        vartypmod: -1,
        ..Default::default()
    };
    OpExpr {
        opno: Oid(37),
        opfuncid: f::F_INT84LT,
        opresulttype: t::BOOLOID,
        args: vec![number.into(), int(limit as i32)],
        ..Default::default()
    }
    .into()
}

#[test]
fn the_rows_after_the_run_condition() {
    let input = parse(ALL);
    let n = |calls| {
        let n = window(ROWS | FROM_START | TO_CURRENT, &[O, V], calls);
        WindowAgg { run_condition: vec![below(3)], ..n }
    };
    let number = || vec![call(f::F_ROW_NUMBER, vec![])];
    let run = |n: WindowAgg| {
        let less: (&str, PgFn) =
            ("int84lt", |_, call| Ok(Some((call.arg_i64(0)? < call.arg_i32(1)?.into()).into())));
        let all: Vec<_> = FUNCTIONS.iter().chain(WINDOWS).copied().chain([less]).collect();
        let mut kit = Kit::new(&all);
        let table = table(&mut kit, &input);
        rows(&mut kit, statement(&[table], n.into(), 0)).unwrap()
    };
    // Each partition starts again.
    assert_eq!(run(n(number())), parse("1|1|10|1 1|2|_|2 2|3|5|1 2|3|6|2"));
    assert_eq!(run(whole(n(number()))), parse("1|1|10|1 1|2|_|2"));
    // The window above needs the rows, without what the functions give.
    let lower = WindowAgg { top_window: false, ..n(number()) };
    let expected = "1|1|10|1 1|2|_|2 1|2|30|3 1|4|40|_ 1|7|_|_ 1|7|70|_ 2|3|5|1 2|3|6|2 2|9|_|3";
    assert_eq!(run(lower), parse(expected));
}

#[test]
fn a_window_starts_again_for_each_row_of_a_join() {
    let input = parse("1|1|10 1|2|20");
    let mut kit = kit();
    let table = table(&mut kit, &input);
    let sum = window(ROWS | FROM_START | TO_CURRENT, &[O], vec![of(f::F_SUM_INT4, V)]);
    let mut total = var(INNER, 4);
    if let Node::Var(total) = &mut total {
        total.vartype = t::INT8OID;
    }
    let list = vec![var(OUTER, 2), total];
    let plan = Plan { lefttree: Some(read()), righttree: Some(sum.into()), ..plan(list) };
    let join = Join { plan, jointype: JoinType::JoinInner, ..Default::default() };
    let stmt = statement(&[table], NestLoop { join, ..Default::default() }.into(), 0);
    assert_eq!(rows(&mut kit, stmt).unwrap(), parse("1|10 1|30 2|10 2|30"));
}

#[test]
fn a_filter_and_an_empty_input() {
    let few = crate::node::tests::op(LT, var(OUTER, V), int(35));
    let sum = WindowFunc { aggfilter: Some(few), ..of(f::F_SUM_INT4, V) };
    let n = within(window(ROWS | FROM_BEFORE | TO_CURRENT, &[O], vec![sum]), 1, 0);
    check(n.clone(), "1|1|10|10 1|2|30|40 1|4|40|30 1|7|70|_ 1|8|5|5");
    assert_eq!(run(n, &vec![]).unwrap(), parse(""));
}

#[test]
fn the_errors_of_a_window() {
    let input = parse(ALL);
    let fails = |n: WindowAgg, code, message: &str| {
        let error = run(n, &input).unwrap_err();
        assert_eq!((error.code, &error.message[..]), (code, message));
    };
    let sum = |options| window(options, &[O], vec![of(f::F_SUM_INT4, V)]);
    fails(
        within(sum(ROWS | FROM_BEFORE | TO_CURRENT), -1, 0),
        states::INVALID_PRECEDING_OR_FOLLOWING_SIZE,
        "frame starting offset must not be negative",
    );
    fails(
        WindowAgg { end_offset: Some(int8(None)), ..sum(ROWS | FROM_CURRENT | TO_AFTER) },
        states::NULL_VALUE_NOT_ALLOWED,
        "frame ending offset must not be null",
    );
    let one = |call| window(RANGE | FROM_START | TO_CURRENT, &[O], vec![call]);
    fails(
        one(ignoring(call(f::F_ROW_NUMBER, vec![]))),
        states::FEATURE_NOT_SUPPORTED,
        "function row_number does not allow RESPECT/IGNORE NULLS",
    );
    fails(
        one(of(f::F_PERCENTILE_DISC_FLOAT8_ANYELEMENT, V)),
        states::FEATURE_NOT_SUPPORTED,
        "aggregate function percentile_disc(double precision,anyelement) does not support use as a \
         window function",
    );
    let nested = call(f::F_ROW_NUMBER, vec![]).into();
    fails(
        one(call(f::F_SUM_INT4, vec![nested])),
        states::WINDOWING_ERROR,
        "window function calls cannot be nested",
    );
    fails(
        one(WindowFunc { winref: 2, ..call(f::F_ROW_NUMBER, vec![]) }),
        states::INTERNAL_ERROR,
        "WindowFunc with winref 2 assigned to WindowAgg with winref 1",
    );
}
