//! Aggregates with plans made by hand. The expected rows, and the order of the groups of a hash, are those the reference
//! gave.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::fmgr::AggState;
use teseladb_rel_core::ids::{pg_aggregate, pg_type as t};
use teseladb_rel_core::window::RowSort;
use teseladb_rel_core::{
    Datum, FnCall, Oid, PgFn, Row, Services, SqlResult, functions as f, states,
};
use teseladb_rel_nodes::instrument::Detail;
use teseladb_rel_nodes::pipeline::Collect;
use teseladb_rel_nodes::{
    Agg, AggSplit, AggStrategy, Aggref, Const, GroupingFunc, Node, Plan, PlannedStmt,
    SortGroupClause, TargetEntry, Var,
};
use teseladb_rel_testkit::Kit;

use crate::execute;
use crate::instrument::tests::{COUNTS, counts, measured};
use crate::node::sort_tests::{OUTER, over, read, sides, some, sort, statement, table};
use crate::node::tests::{EQ, FUNCTIONS, GT, LT, boolean, int, op, plan, targets, var};

/// The hash of an integer, as the reference has it.
fn hash_int4(k: u32) -> u32 {
    let mut a = 0x9e37_79b9_u32.wrapping_add(4).wrapping_add(3_923_095);
    let (mut b, mut c) = (a, a);
    a = a.wrapping_add(k);
    c = (c ^ b).wrapping_sub(b.rotate_left(14));
    a = (a ^ c).wrapping_sub(c.rotate_left(11));
    b = (b ^ a).wrapping_sub(a.rotate_left(25));
    c = (c ^ b).wrapping_sub(b.rotate_left(16));
    a = (a ^ c).wrapping_sub(c.rotate_left(4));
    b = (b ^ a).wrapping_sub(a.rotate_left(14));
    (c ^ b).wrapping_sub(b.rotate_left(24))
}

type Values = Vec<Option<Datum>>;

fn aggregate<'a>(call: &'a mut FnCall<'_>) -> &'a mut AggState {
    call.state.agg.as_mut().expect("a call of an aggregate")
}

fn list<'a>(call: &'a mut FnCall<'_>) -> &'a mut Values {
    let state = &mut aggregate(call).internal;
    state.get_or_insert_with(|| Box::new(Values::new())).downcast_mut().expect("a list")
}

fn to_array(call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let layout = teseladb_rel_core::relation::ElementLayout::builtin(t::INT4OID).unwrap();
    let values = list(call).clone();
    Array::vector(t::INT4OID, values).to_datum(layout).map(Some)
}

const AGGREGATES: &[(&str, PgFn)] = &[
    ("hashint4", |_, call| Ok(Some((hash_int4(call.arg_i32(0)? as u32) as i32).into()))),
    ("int8inc", |_, call| Ok(Some((call.arg_i64(0)? + 1).into()))),
    ("int8inc_any", |_, call| Ok(Some((call.arg_i64(0)? + 1).into()))),
    ("int8pl", |_, call| Ok(Some((call.arg_i64(0)? + call.arg_i64(1)?).into()))),
    ("int4larger", |_, call| Ok(Some(call.arg_i32(0)?.max(call.arg_i32(1)?).into()))),
    ("int4_sum", |_, call| {
        let state = call.args[0].as_ref().map(|v| v.as_i64()).transpose()?;
        let Some(value) = &call.args[1] else { return Ok(state.map(Into::into)) };
        Ok(Some((state.unwrap_or(0) + i64::from(value.as_i32()?)).into()))
    }),
    ("int8in", |_, call| Ok(Some(call.arg_str(0)?.parse::<i64>().unwrap().into()))),
    ("array_agg_transfn", |_, call| {
        let value = call.args[1].clone();
        list(call).push(value);
        Ok(None)
    }),
    ("array_agg_finalfn", |_, call| {
        assert_eq!(aggregate(call).input_types, [t::INT4OID]);
        if call.args[0].is_none() { Ok(None) } else { to_array(call) }
    }),
    ("array_agg_serialize", |_, call| to_array(call)),
    ("array_agg_deserialize", |_, call| {
        let layout = teseladb_rel_core::relation::ElementLayout::builtin(t::INT4OID).unwrap();
        let array = Array::from_datum(call.arg(0)?, layout)?;
        aggregate(call).internal = Some(Box::new(array.values));
        Ok(None)
    }),
    ("array_agg_combine", |_, call| {
        let other = call.state.extra.take().and_then(|o| o.downcast::<Values>().ok());
        list(call).extend(other.into_iter().flat_map(|o| *o));
        Ok(None)
    }),
    ("ordered_set_transition", |s, call| {
        let set = call.ordered_set()?;
        assert_eq!((set.kind, set.shared, &set.types[..]), (b'o', false, &[t::INT4OID][..]));
        let value = call.args[1].clone();
        if aggregate(call).internal.is_none() {
            let sort: (Box<dyn RowSort>, i64) = ((set.sort)(s, &set.order)?, 0);
            aggregate(call).internal = Some(Box::new(sort));
        }
        let state = aggregate(call).internal.as_mut().unwrap();
        let (sort, count) = state.downcast_mut::<(Box<dyn RowSort>, i64)>().unwrap();
        *count += 1;
        sort.push(s, Row(vec![value]))?;
        Ok(None)
    }),
    ("percentile_disc_final", |s, call| {
        assert_eq!(call.args.len(), 3);
        let part = call.args[1].as_ref().unwrap().as_f64()?;
        let Some(state) = aggregate(call).internal.as_mut() else { return Ok(None) };
        let (sort, count) = state.downcast_mut::<(Box<dyn RowSort>, i64)>().unwrap();
        sort.finish(s)?;
        let mut row = None;
        for _ in 0..(part * *count as f64).ceil().max(1.0) as i64 {
            row = sort.next(s)?;
        }
        Ok(row.and_then(|r| r.0[0].clone()))
    }),
];

fn kit() -> Kit {
    kit_with(&[])
}

/// A kit with the aggregates and with these functions in place of its own.
pub(in crate::node) fn kit_with(functions: &[(&'static str, PgFn)]) -> Kit {
    kit_over(functions, |services| services)
}

/// The same with some of its services changed.
pub(in crate::node) fn kit_over(
    functions: &[(&'static str, PgFn)],
    change: impl FnOnce(Services) -> Services,
) -> Kit {
    let rest = FUNCTIONS.iter().filter(|(name, _)| *name != "hashint4");
    let all: Vec<_> = rest.chain(AGGREGATES).chain(functions).copied().collect();
    Kit::with(&all, change)
}

pub(in crate::node) fn call(function: Oid, args: Vec<Node>, number: i32) -> Aggref {
    let (aggtype, aggtranstype) = match function {
        f::F_MAX_INT4 | f::F_PERCENTILE_DISC_FLOAT8_ANYELEMENT => (t::INT4OID, t::INT4OID),
        f::F_ARRAY_AGG_ANYNONARRAY => (t::INT4ARRAYOID, t::INTERNALOID),
        _ => (t::INT8OID, t::INT8OID),
    };
    Aggref {
        aggfnoid: function,
        aggtype,
        aggtranstype,
        aggargtypes: args.iter().map(|_| Node::OidItem(t::INT4OID)).collect(),
        args: targets(args),
        aggkind: pg_aggregate::AGGKIND_NORMAL,
        aggno: number,
        aggtransno: number,
        ..Default::default()
    }
}

/// `count(*)` and `sum(column)`.
pub(in crate::node) fn count_and_sum(column: i16) -> Vec<Node> {
    let count = Aggref { aggstar: true, ..call(f::F_COUNT_, vec![], 0) };
    vec![count.into(), call(f::F_SUM_INT4, vec![var(OUTER, column)], 1).into()]
}

fn grouping(columns: &[i16]) -> Node {
    let cols = columns.iter().map(|c| Node::IntItem(i32::from(*c))).collect();
    GroupingFunc { cols, ..Default::default() }.into()
}

pub(in crate::node) fn group(
    child: Node,
    strategy: AggStrategy,
    columns: &[i16],
    list: Vec<Node>,
) -> Agg {
    let all_param = child.plan().unwrap().all_param.clone();
    Agg {
        plan: Plan { lefttree: Some(child), all_param, ..plan(list) },
        aggstrategy: strategy,
        num_cols: columns.len() as i32,
        grp_col_idx: columns.to_vec(),
        grp_operators: vec![Oid(EQ); columns.len()],
        grp_collations: vec![Oid::INVALID; columns.len()],
        num_groups: 10.0,
        ..Default::default()
    }
}

/// The sets of an aggregation, each one by how many of its columns it has.
fn with_sets(agg: Agg, lengths: &[usize]) -> Agg {
    let columns = agg.grp_col_idx.clone();
    let set = |l: &usize| Node::List(columns[..*l].iter().map(|_| Node::IntItem(0)).collect());
    Agg { grouping_sets: lengths.iter().map(set).collect(), ..agg }
}

/// The rows as the reference writes them.
pub(in crate::node) fn text(kit: &mut Kit, stmt: PlannedStmt) -> SqlResult<Vec<String>> {
    let s = &mut kit.session;
    let mut running = execute(s, stmt.into(), std::rc::Rc::new([]))?;
    let mut dest = Collect::default();
    running.run(s, true, 0, &mut dest)?;
    running.finish(s)?;
    let layout = s.type_info(t::INT4OID)?.layout;
    let cell = |v: &Option<Datum>| match v {
        None => String::new(),
        Some(Datum::Int4(v)) => v.to_string(),
        Some(Datum::Int8(v)) => v.to_string(),
        Some(v) => {
            let array = Array::from_datum(v, layout).unwrap();
            let values =
                array.values.iter().map(|v| v.as_ref().map_or(-1, |v| v.as_i32().unwrap()));
            format!("{{{}}}", values.map(|v| v.to_string()).collect::<Vec<_>>().join(" "))
        }
    };
    Ok(dest.rows.iter().map(|r| r.0.iter().map(cell).collect::<Vec<_>>().join(",")).collect())
}

#[test]
fn the_groups_of_a_hash_come_in_the_order_of_the_reference() {
    let mut kit = kit();
    let list: Vec<[i32; 2]> = (1..=200).map(|g| [(g * 37) % 23, g]).collect();
    let h = table(&mut kit, "h", &some(&list));
    let list: Vec<[i32; 2]> = (1..=40).map(|g| [g, g]).collect();
    let h3 = table(&mut kit, "h3", &some(&list));
    let list = [vec![var(OUTER, 1)], count_and_sum(2)].concat();
    let tree =
        Agg { num_groups: 23.0, ..group(read(1, vec![]), AggStrategy::AggHashed, &[1], list) };
    let all = text(&mut kit, statement(&[h], tree.into(), 0)).unwrap();
    assert_eq!(
        all.join(" "),
        "8,8,780 11,9,909 19,9,855 4,8,804 0,8,828 21,9,945 14,9,837 3,9,963 17,9,972 22,8,788 \
         20,9,900 9,8,820 13,8,796 7,9,936 10,9,864 1,9,873 5,9,846 18,8,812 2,9,918 16,9,927 \
         15,9,882 6,9,891 12,9,954"
    );
    let tree = Agg {
        num_groups: 200.0,
        ..group(read(1, vec![]), AggStrategy::AggHashed, &[1], vec![var(OUTER, 1)])
    };
    let all = text(&mut kit, statement(&[h3], tree.into(), 0)).unwrap();
    assert_eq!(
        all.join(" "),
        "22 11 40 9 15 26 19 30 21 3 17 37 28 5 29 4 34 10 35 6 39 36 31 14 13 2 16 32 7 38 12 24 25 \
         20 33 1 18 27 23 8"
    );
}

#[test]
fn a_rollup_in_one_pass() {
    let mut kit = kit();
    let sides = sides(&mut kit);
    let list = [vec![var(OUTER, 2), var(OUTER, 1)], count_and_sum(1), vec![grouping(&[2, 1])]];
    let child = sort(read(1, vec![]), &[(2, LT), (1, LT)]);
    let tree = group(child.into(), AggStrategy::AggSorted, &[2, 1], list.concat());
    let tree = with_sets(tree, &[2, 1, 0]);
    let all = text(&mut kit, statement(&sides, tree.into(), 0)).unwrap();
    assert_eq!(
        all,
        [
            "0,4,1,4,0",
            "0,8,1,8,0",
            "0,,2,12,1",
            "1,1,1,1,0",
            "1,5,1,5,0",
            "1,,2,6,1",
            "2,2,1,2,0",
            "2,6,1,6,0",
            "2,,2,8,1",
            "3,3,1,3,0",
            "3,7,1,7,0",
            "3,,2,10,1",
            ",,8,36,3",
        ]
    );
}

/// A table with the remainder by 4 and by 3 of the numbers from 1 to 8.
fn remainders(kit: &mut Kit) -> Oid {
    let list: Vec<[i32; 2]> = (1..=8).map(|x| [x % 4, x % 3]).collect();
    table(kit, "m", &some(&list))
}

fn cube_list() -> Vec<Node> {
    let count = Aggref { aggstar: true, ..call(f::F_COUNT_, vec![], 0) };
    vec![var(OUTER, 1), var(OUTER, 2), count.into(), grouping(&[1, 2])]
}

#[test]
fn a_cube_in_two_orders() {
    let mut kit = kit();
    let m = remainders(&mut kit);
    let child = sort(read(1, vec![]), &[(1, LT), (2, LT)]);
    let first = group(child.into(), AggStrategy::AggSorted, &[1, 2], cube_list());
    let second = sort(read(1, vec![]), &[(2, LT)]);
    let second = group(second.into(), AggStrategy::AggSorted, &[2], cube_list());
    let mut tree = with_sets(first, &[2, 1, 0]);
    tree.chain = vec![with_sets(second, &[1]).into()];
    let all = text(&mut kit, statement(&[m], tree.into(), 0)).unwrap();
    assert_eq!(
        all,
        [
            "0,1,1,0", "0,2,1,0", "0,,2,1", "1,1,1,0", "1,2,1,0", "1,,2,1", "2,0,1,0", "2,2,1,0",
            "2,,2,1", "3,0,1,0", "3,1,1,0", "3,,2,1", ",,8,3", ",0,2,2", ",1,3,2", ",2,3,2",
        ]
    );
}

#[test]
fn a_cube_by_hash_with_the_whole_in_order() {
    let mut kit = kit();
    let m = remainders(&mut kit);
    let part = |strategy, columns: &[i16], num_groups| {
        let part = group(read(1, vec![]), strategy, columns, cube_list());
        with_sets(Agg { num_groups, ..part }, &[columns.len()])
    };
    let mut tree = part(AggStrategy::AggMixed, &[1, 2], 8.0);
    tree.chain = vec![
        part(AggStrategy::AggHashed, &[1], 4.0).into(),
        part(AggStrategy::AggHashed, &[2], 8.0).into(),
        part(AggStrategy::AggPlain, &[], 1.0).into(),
    ];
    let all = text(&mut kit, statement(&[m], tree.into(), 0)).unwrap();
    assert_eq!(
        all,
        [
            ",,8,3", "2,0,1,0", "0,1,1,0", "2,2,1,0", "3,1,1,0", "0,2,1,0", "1,2,1,0", "1,1,1,0",
            "3,0,1,0", "0,,2,1", "1,,2,1", "3,,2,1", "2,,2,1", ",0,2,2", ",1,3,2", ",2,3,2",
        ]
    );
}

#[test]
fn without_rows() {
    let mut kit = kit();
    let sides = sides(&mut kit);
    let none = || read(1, vec![op(GT, var(1, 1), int(100))]);
    let mut list = count_and_sum(1);
    list.push(call(f::F_MAX_INT4, vec![var(OUTER, 1)], 2).into());
    let tree = group(none(), AggStrategy::AggPlain, &[], list);
    assert_eq!(text(&mut kit, statement(&sides, tree.into(), 0)).unwrap(), ["0,,"]);
    let by =
        |strategy| group(none(), strategy, &[2], [vec![var(OUTER, 2)], count_and_sum(1)].concat());
    for strategy in [AggStrategy::AggSorted, AggStrategy::AggHashed] {
        assert_eq!(text(&mut kit, statement(&sides, by(strategy).into(), 0)).unwrap().len(), 0);
    }
    let tree = with_sets(by(AggStrategy::AggSorted), &[1, 0, 0]);
    let all = text(&mut kit, statement(&sides, tree.into(), 0)).unwrap();
    assert_eq!(all, [",0,", ",0,"]);
}

fn clause(reference: u32, operator: u32) -> Node {
    SortGroupClause {
        tle_sort_group_ref: reference,
        eqop: Oid(EQ),
        sortop: Oid(operator),
        nulls_first: operator == GT,
        ..Default::default()
    }
    .into()
}

fn entry(expr: Node, resno: i16, resjunk: bool) -> Node {
    let ressortgroupref = resno as u32;
    TargetEntry { expr: Some(expr), resno, ressortgroupref, resjunk, ..Default::default() }.into()
}

#[test]
fn sorted_distinct_and_filtered_arguments() {
    let mut kit = kit();
    let sides = sides(&mut kit);
    let (x, y) = (|| var(OUTER, 1), || var(OUTER, 2));
    let array = |number| call(f::F_ARRAY_AGG_ANYNONARRAY, vec![x()], number);
    let ordered = Aggref {
        args: vec![entry(x(), 1, false), entry(y(), 2, true)],
        aggorder: vec![clause(2, GT), clause(1, LT)],
        ..array(0)
    };
    let distinct = |of: Aggref| Aggref {
        args: vec![entry(y(), 1, false)],
        aggdistinct: vec![clause(1, LT)],
        ..of
    };
    let filtered = |of: Aggref| Aggref { aggfilter: Some(op(GT, x(), int(6))), ..of };
    let list = vec![
        ordered.into(),
        distinct(array(1)).into(),
        distinct(call(f::F_COUNT_ANY, vec![y()], 2)).into(),
        filtered(array(3)).into(),
        filtered(call(f::F_COUNT_ANY, vec![x()], 4)).into(),
    ];
    let tree = group(read(1, vec![]), AggStrategy::AggPlain, &[], list);
    let all = text(&mut kit, statement(&sides, tree.into(), 0)).unwrap();
    assert_eq!(all, ["{3 7 2 6 1 5 4 8},{0 1 2 3},4,{7 8},2"]);
    // The same when the rows come sorted.
    let presorted = Aggref { aggpresorted: true, ..distinct(array(0)) };
    let child = sort(read(1, vec![]), &[(2, LT)]).into();
    let tree = group(child, AggStrategy::AggPlain, &[], vec![presorted.into()]);
    let all = text(&mut kit, statement(&sides, tree.into(), 0)).unwrap();
    assert_eq!(all, ["{0 1 2 3}"]);
}

#[test]
fn an_ordered_set() {
    let mut kit = kit();
    let sides = sides(&mut kit);
    let part = |part: f64| {
        let constvalue = Some(Datum::Float8(part));
        Const { consttype: t::FLOAT8OID, constvalue, ..Default::default() }.into()
    };
    let mut run = |at| {
        let set = Aggref {
            aggtranstype: t::INTERNALOID,
            aggkind: pg_aggregate::AGGKIND_ORDERED_SET,
            aggargtypes: vec![Node::OidItem(t::FLOAT8OID), Node::OidItem(t::INT4OID)],
            aggdirectargs: vec![part(at)],
            args: vec![entry(var(OUTER, 1), 1, false)],
            aggorder: vec![clause(1, GT)],
            ..call(f::F_PERCENTILE_DISC_FLOAT8_ANYELEMENT, vec![], 0)
        };
        let tree = group(read(1, vec![]), AggStrategy::AggPlain, &[], vec![set.into()]);
        text(&mut kit, statement(&sides, tree.into(), 0)).unwrap().remove(0)
    };
    assert_eq!([run(0.5), run(0.25), run(1.0), run(0.0)], ["5", "7", "1", "8"]);
}

#[test]
fn an_aggregation_in_two_parts() {
    let mut kit = kit();
    let sides = sides(&mut kit);
    let part = |split, aggtype, of: Aggref| Node::from(Aggref { aggsplit: split, aggtype, ..of });
    let array = |arg| call(f::F_ARRAY_AGG_ANYNONARRAY, vec![arg], 1);
    let sum = |arg| call(f::F_SUM_INT4, vec![arg], 0);
    let (first, last) = (AggSplit::AggsplitInitialSerial, AggSplit::AggsplitFinalDeserial);
    let list = vec![
        var(OUTER, 2),
        part(first, t::INT8OID, sum(var(OUTER, 1))),
        part(first, t::BYTEAOID, array(var(OUTER, 1))),
    ];
    // The parts are the groups by both columns, one for each row.
    let child = sort(read(1, vec![]), &[(2, LT), (1, LT)]);
    let lower = group(child.into(), AggStrategy::AggSorted, &[2, 1], list);
    let lower = Agg { aggsplit: first, ..lower };
    let of = |number, vartype| {
        Var { varno: OUTER, varattno: number, vartype, vartypmod: -1, ..Default::default() }.into()
    };
    let list = vec![
        var(OUTER, 1),
        part(last, t::INT8OID, sum(of(2, t::INT8OID))),
        part(last, t::INT4ARRAYOID, array(of(3, t::BYTEAOID))),
    ];
    let tree = Agg { aggsplit: last, ..group(lower.into(), AggStrategy::AggSorted, &[1], list) };
    let all = text(&mut kit, statement(&sides, tree.into(), 0)).unwrap();
    assert_eq!(all, ["0,12,{4 8}", "1,6,{1 5}", "2,8,{2 6}", "3,10,{3 7}"]);
}

#[test]
fn groups_that_do_not_fit_go_to_files() {
    let mut kit = kit();
    kit.session.guc.set("work_mem", "64");
    let count = 30_000;
    let list: Vec<[i32; 2]> = (0..count * 2).map(|i| [i % count, i]).collect();
    let r = table(&mut kit, "r", &some(&list));
    for groups in [10.0, 1e5] {
        let list = [vec![var(OUTER, 1)], count_and_sum(2)].concat();
        let tree = Agg {
            num_groups: groups,
            ..group(read(1, vec![]), AggStrategy::AggHashed, &[1], list)
        };
        let before = kit.temp_bytes();
        let mut all = text(&mut kit, statement(&[r], tree.into(), 0)).unwrap();
        assert!(kit.temp_bytes() > before);
        all.sort_unstable();
        let mut wanted: Vec<_> = (0..count).map(|i| format!("{i},2,{}", 2 * i + count)).collect();
        wanted.sort_unstable();
        assert!(all == wanted);
    }
}

#[test]
fn an_aggregate_inside_another() {
    let mut kit = kit();
    let sides = sides(&mut kit);
    let inner = call(f::F_MAX_INT4, vec![var(OUTER, 1)], 1);
    let outer = call(f::F_MAX_INT4, vec![inner.into()], 0);
    let tree = group(read(1, vec![]), AggStrategy::AggPlain, &[], vec![outer.into()]);
    let error = text(&mut kit, statement(&sides, tree.into(), 0)).unwrap_err();
    assert_eq!(error.code, states::GROUPING_ERROR);
    assert_eq!(error.message, "aggregate function calls cannot be nested");
}

#[test]
fn a_condition_over_the_groups() {
    let mut kit = kit();
    let sides = sides(&mut kit);
    let list = [vec![var(OUTER, 2)], count_and_sum(1)].concat();
    let child = sort(read(1, vec![]), &[(2, LT)]).into();
    let mut tree = group(child, AggStrategy::AggSorted, &[2], list);
    let max = || call(f::F_MAX_INT4, vec![var(OUTER, 1)], 2).into();
    tree.plan.qual = vec![boolean(true), op(GT, max(), int(6))];
    let all = text(&mut kit, statement(&sides, tree.into(), 0)).unwrap();
    assert_eq!(all, ["0,2,12", "3,2,10"]);
    // Nothing but a scan under it, to see a node that is not sorted at all.
    let tree = group(over_read(), AggStrategy::AggPlain, &[], count_and_sum(1));
    assert_eq!(text(&mut kit, statement(&sides, tree.into(), 0)).unwrap(), ["8,36"]);
}

fn over_read() -> Node {
    teseladb_rel_nodes::Material { plan: over(read(1, vec![])) }.into()
}

#[test]
fn what_an_aggregation_did() {
    let mut kit = kit();
    let ten: Vec<_> = (1..=10).map(|a| [a, a % 3]).collect();
    let xt = table(&mut kit, "xt", &some(&ten));
    let max = || call(f::F_MAX_INT4, vec![var(OUTER, 1)], 0).into();
    let mut tree = group(read(1, vec![]), AggStrategy::AggHashed, &[2], vec![max()]);
    tree.plan.qual = vec![op(GT, max(), int(9))];
    let report = measured(&mut kit, statement(&[xt], tree.into(), 0), COUNTS);
    let node = &report.nodes[&0];
    assert_eq!((counts(node), node.facts.filtered), ((1, 1), [2, 0]));
    let Detail::Agg(table) = node.facts.detail.clone() else { panic!("no table") };
    assert_eq!((table.planned, table.batches, table.disk), (0, 1, 0));
    assert!(table.peak > 0);

    let many: Vec<_> = (0..20_000).map(|a| [a, a]).collect();
    let many = crate::node::sort_tests::table(&mut kit, "many", &some(&many));
    kit.session.guc.set("work_mem", "64");
    let mut tree = group(read(1, vec![]), AggStrategy::AggHashed, &[1], count_and_sum(2));
    tree.num_groups = 20_000.0;
    let report = measured(&mut kit, statement(&[many], tree.into(), 0), COUNTS);
    let node = &report.nodes[&0];
    assert_eq!(counts(node), (20_000, 1));
    let Detail::Agg(table) = node.facts.detail.clone() else { panic!("no table") };
    assert!(table.planned >= 4 && table.batches > 4 && table.disk > 0, "{table:?}");
}
