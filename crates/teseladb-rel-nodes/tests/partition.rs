//! Partitioned tables: what goes to each partition, what a condition leaves out and the constraints. The expected results
//! are those the reference gave for the same tables.

use teseladb_rel_core::ids::{pg_inherits, pg_type as t};
use teseladb_rel_core::{Datum, FnTable, Oid, Session, TupleDesc, functions as f};
use teseladb_rel_nodes::partition::{
    PARTITION_STRATEGY_HASH, PARTITION_STRATEGY_LIST, PARTITION_STRATEGY_RANGE, bound_qual,
    map_by_name, map_by_name_if_needed, matching_partitions, need_partition_key,
    partition_ancestors, partition_desc, partition_key, partition_parent, partition_qual,
};
use teseladb_rel_nodes::{
    Bitmapset, BoolExprType, Const, Node, NullTestType, PartitionBoundSpec,
    PartitionPruneCombineOp, PartitionPruneStep, PartitionPruneStepCombine, PartitionPruneStepOp,
    PartitionRangeDatum, PartitionRangeDatumKind as Kind,
};
use teseladb_rel_testkit::Kit;

const LT: u16 = 1;
const LE: u16 = 2;
const EQ: u16 = 3;
const GE: u16 = 4;
const GT: u16 = 5;
const NE: u16 = 0;
const COLUMNS: [(&str, Oid); 2] = [("a", t::INT4OID), ("b", t::INT4OID)];
const WITH_TEXT: [(&str, Oid); 2] = [("a", t::INT4OID), ("b", t::TEXTOID)];

fn kit() -> Kit {
    let mut table = FnTable::default();
    teseladb_rel_types::register(&mut table);
    let mut kit = Kit::with_table(table);
    teseladb_rel_types::prepare(&mut kit.session);
    kit
}

fn int(value: Option<i32>) -> Node {
    Node::Const(Box::new(Const {
        consttype: t::INT4OID,
        consttypmod: -1,
        constlen: 4,
        constvalue: value.map(Datum::from),
        constbyval: true,
        location: -1,
        ..Const::default()
    }))
}

fn text(value: &str) -> Node {
    Node::Const(Box::new(Const {
        consttype: t::TEXTOID,
        consttypmod: -1,
        constcollid: Oid(100),
        constlen: -1,
        constvalue: Some(value.into()),
        location: -1,
        ..Const::default()
    }))
}

const MIN: i32 = i32::MIN;
const MAX: i32 = i32::MAX;

fn bound(values: &[i32]) -> Vec<Node> {
    let each = values.iter().map(|v| {
        let kind = match *v {
            MIN => Kind::PartitionRangeDatumMinvalue,
            MAX => Kind::PartitionRangeDatumMaxvalue,
            _ => Kind::PartitionRangeDatumValue,
        };
        let value = (kind == Kind::PartitionRangeDatumValue).then(|| int(Some(*v)));
        Node::PartitionRangeDatum(Box::new(PartitionRangeDatum { kind, value, location: -1 }))
    });
    each.collect()
}

fn from_to(lower: &[i32], upper: &[i32]) -> PartitionBoundSpec {
    PartitionBoundSpec {
        strategy: PARTITION_STRATEGY_RANGE,
        lowerdatums: bound(lower),
        upperdatums: bound(upper),
        ..PartitionBoundSpec::default()
    }
}

fn values_in(values: &[Option<i32>]) -> PartitionBoundSpec {
    PartitionBoundSpec {
        strategy: PARTITION_STRATEGY_LIST,
        listdatums: values.iter().map(|v| int(*v)).collect(),
        ..PartitionBoundSpec::default()
    }
}

fn default_of(strategy: u8) -> PartitionBoundSpec {
    PartitionBoundSpec { strategy, is_default: true, ..PartitionBoundSpec::default() }
}

fn range_table(kit: &mut Kit) -> Oid {
    let table = kit.partitioned("r", &COLUMNS, PARTITION_STRATEGY_RANGE, &[1, 2]);
    kit.partition(table, "rd", &COLUMNS, default_of(PARTITION_STRATEGY_RANGE));
    kit.partition(table, "r3", &COLUMNS, from_to(&[1, 10], &[1, MAX]));
    kit.partition(table, "r1", &COLUMNS, from_to(&[MIN, MIN], &[1, MIN]));
    kit.partition(table, "r2", &COLUMNS, from_to(&[1, MIN], &[1, 10]));
    kit.partition(table, "r6", &COLUMNS, from_to(&[7, 3], &[MAX, MAX]));
    kit.partition(table, "r4", &COLUMNS, from_to(&[2, 1], &[2, 10]));
    kit.partition(table, "r5", &COLUMNS, from_to(&[2, 10], &[5, 3]));
    table
}

fn list_table(kit: &mut Kit) -> Oid {
    let table = kit.partitioned("l", &WITH_TEXT, PARTITION_STRATEGY_LIST, &[1]);
    kit.partition(table, "l3", &WITH_TEXT, values_in(&[Some(7), None]));
    kit.partition(table, "ld", &WITH_TEXT, default_of(PARTITION_STRATEGY_LIST));
    kit.partition(table, "l2", &WITH_TEXT, values_in(&[Some(2), Some(3)]));
    kit.partition(table, "l1", &WITH_TEXT, values_in(&[Some(1), Some(4)]));
    table
}

fn hash_table(kit: &mut Kit) -> Oid {
    let table = kit.partitioned("h", &WITH_TEXT, PARTITION_STRATEGY_HASH, &[1, 2]);
    for (name, modulus, remainder) in
        [("h1", 4, 0), ("h2", 8, 1), ("h3", 8, 5), ("h4", 8, 2), ("h5", 8, 6), ("h6", 4, 3)]
    {
        let strategy = PARTITION_STRATEGY_HASH;
        let spec =
            PartitionBoundSpec { strategy, modulus, remainder, ..PartitionBoundSpec::default() };
        kit.partition(table, name, &WITH_TEXT, spec);
    }
    table
}

fn name(s: &mut Session, oid: Oid) -> String {
    s.relation(oid).unwrap().name.clone()
}

/// The partition of a row, without the letter of its table; `-` without one.
fn place(s: &mut Session, table: Oid, values: &[Option<Datum>]) -> String {
    let key = need_partition_key(s, table).unwrap();
    let desc = partition_desc(s, table, true).unwrap();
    match desc.find(s, &key, values).unwrap() {
        Some(at) => name(s, desc.oids[at])[1..].to_owned(),
        None => "-".to_owned(),
    }
}

#[test]
fn a_row_goes_to_the_range_that_holds_it() {
    let mut kit = kit();
    let table = range_table(&mut kit);
    let s = &mut kit.session;
    let expected = [
        "ddddddddddddd",
        "d111111111111",
        "d222222222233",
        "dd44444444455",
        "d555555555555",
        "d555555555555",
        "d555ddddddddd",
        "ddddddddddddd",
        "dddd666666666",
        "d666666666666",
    ];
    // Many rows of one partition take the short way, which has to give the same.
    for repeated in [1, 20] {
        for (a, expected) in expected.iter().enumerate() {
            for (b, expected) in expected.chars().enumerate() {
                let value = |v: usize| v.checked_sub(1).map(|v| Datum::from(v as i32));
                for _ in 0..repeated {
                    let found = place(s, table, &[value(a), value(b)]);
                    assert_eq!(found, expected.to_string(), "{a} {b}");
                }
            }
        }
    }
}

#[test]
fn a_row_goes_to_the_list_with_its_value() {
    let mut kit = kit();
    let table = list_table(&mut kit);
    for repeated in [1, 20] {
        for (a, expected) in "3d1221dd3d".chars().enumerate() {
            let value = a.checked_sub(1).map(|v| Datum::from(v as i32));
            for _ in 0..repeated {
                let found = place(&mut kit.session, table, std::slice::from_ref(&value));
                assert_eq!(found, expected.to_string());
            }
        }
    }
}

#[test]
fn a_row_goes_to_the_partition_of_its_hash() {
    let mut kit = kit();
    let table = hash_table(&mut kit);
    let expected = [
        (None, "1114263663"),
        (Some("one"), "1661126636"),
        (Some("two"), "2112614414"),
        (Some(""), "5234562362"),
    ];
    for (b, expected) in expected {
        for (a, expected) in expected.chars().enumerate() {
            let a = a.checked_sub(1).map(|v| Datum::from(v as i32));
            let found = place(&mut kit.session, table, &[a, b.map(Datum::from)]);
            assert_eq!(found, expected.to_string());
        }
    }
}

#[test]
fn a_table_without_partitions_takes_no_row() {
    let mut kit = kit();
    let table = kit.partitioned("r", &COLUMNS, PARTITION_STRATEGY_RANGE, &[1]);
    assert_eq!(place(&mut kit.session, table, &[Some(1.into())]), "-");
    let plain = kit.table("t", &COLUMNS, &[]);
    assert!(partition_key(&mut kit.session, plain).unwrap().is_none());
    // A value between two partitions has none either.
    kit.partition(table, "r1", &COLUMNS, from_to(&[1], &[3]));
    assert_eq!(place(&mut kit.session, table, &[Some(3.into())]), "-");
    assert_eq!(place(&mut kit.session, table, &[Some(2.into())]), "1");
}

fn op(step_id: i32, strategy: u16, exprs: Vec<Node>, nulls: &[usize]) -> Node {
    let cmpfns = exprs.iter().map(|e| {
        Node::OidItem(match e {
            Node::Const(c) if c.consttype == t::TEXTOID => f::F_BTTEXTCMP,
            _ => f::F_BTINT4CMP,
        })
    });
    Node::PartitionPruneStepOp(Box::new(PartitionPruneStepOp {
        step: PartitionPruneStep { step_id },
        opstrategy: strategy,
        cmpfns: cmpfns.collect(),
        exprs,
        nullkeys: nulls.iter().copied().collect(),
    }))
}

fn join(step_id: i32, combine_op: PartitionPruneCombineOp, sources: &[i32]) -> Node {
    Node::PartitionPruneStepCombine(Box::new(PartitionPruneStepCombine {
        step: PartitionPruneStep { step_id },
        combine_op,
        source_stepids: sources.iter().map(|i| Node::IntItem(*i)).collect(),
    }))
}

fn matching(s: &mut Session, table: Oid, steps: &[Node]) -> String {
    let key = need_partition_key(s, table).unwrap();
    let desc = partition_desc(s, table, true).unwrap();
    let mut value = |_: &mut Session, step: i32, column: usize, _: &Node| {
        Ok(Some(Datum::from(step * 10 + column as i32)))
    };
    let found = matching_partitions(s, &key, &desc, steps, &mut value).unwrap();
    let mut names: Vec<String> = found.iter().map(|at| name(s, desc.oids[at])).collect();
    names.sort();
    names.join(" ")
}

const AND: PartitionPruneCombineOp = PartitionPruneCombineOp::PartpruneCombineIntersect;
const OR: PartitionPruneCombineOp = PartitionPruneCombineOp::PartpruneCombineUnion;

#[test]
fn a_condition_leaves_out_ranges() {
    let mut kit = kit();
    let table = range_table(&mut kit);
    let s = &mut kit.session;
    let ints = |values: &[i32]| values.iter().map(|v| int(Some(*v))).collect::<Vec<_>>();
    let simple: [(u16, &[i32], &str); 13] = [
        (EQ, &[1], "r2 r3 rd"),
        (EQ, &[2, 10], "r5"),
        (EQ, &[2, 0], "rd"),
        (GT, &[2], "r5 r6 rd"),
        (GE, &[2], "r4 r5 r6 rd"),
        (LT, &[2], "r1 r2 r3 rd"),
        (LE, &[2], "r1 r2 r3 r4 r5 rd"),
        (GT, &[7], "r6 rd"),
        (LT, &[1], "r1 rd"),
        (LE, &[1], "r1 r2 r3 rd"),
        (GE, &[5], "r5 r6 rd"),
        (EQ, &[6], "rd"),
        (LE, &[5], "r1 r2 r3 r4 r5 rd"),
    ];
    for (strategy, values, expected) in simple {
        let found = matching(s, table, &[op(0, strategy, ints(values), &[])]);
        assert_eq!(found, expected, "{strategy} {values:?}");
    }
    assert_eq!(matching(s, table, &[]), "r1 r2 r3 r4 r5 r6 rd");
    assert_eq!(matching(s, table, &[op(0, EQ, vec![], &[0])]), "rd");
    assert_eq!(matching(s, table, &[op(0, EQ, vec![], &[])]), "r1 r2 r3 r4 r5 r6 rd");
    let joined: [(u16, &[i32], u16, &[i32], PartitionPruneCombineOp, &str); 6] = [
        (EQ, &[2], LT, &[2, 10], AND, "r4 rd"),
        (EQ, &[2], GE, &[2, 10], AND, "r5"),
        (EQ, &[1], GT, &[1, 10], AND, "r3"),
        (EQ, &[7], LE, &[7, 2], AND, "rd"),
        (GT, &[1], LT, &[2], AND, "rd"),
        (EQ, &[1], EQ, &[7], OR, "r2 r3 r6 rd"),
    ];
    for (first, a, second, b, how, expected) in joined {
        let steps =
            [op(0, first, ints(a), &[]), op(1, second, ints(b), &[]), join(2, how, &[0, 1])];
        assert_eq!(matching(s, table, &steps), expected, "{first} {a:?} {second} {b:?}");
    }
}

#[test]
fn a_condition_leaves_out_lists() {
    let mut kit = kit();
    let table = list_table(&mut kit);
    let s = &mut kit.session;
    for (strategy, value, expected) in [
        (EQ, 1, "l1"),
        (EQ, 2, "l2"),
        (NE, 7, "l1 l2 ld"),
        (GT, 4, "l3 ld"),
        (GE, 4, "l1 l3 ld"),
        (LT, 2, "l1 ld"),
        (LE, 2, "l1 l2 ld"),
        (EQ, 9, "ld"),
        (GT, 7, "ld"),
        (LT, 1, "ld"),
    ] {
        let found = matching(s, table, &[op(0, strategy, vec![int(Some(value))], &[])]);
        assert_eq!(found, expected, "{strategy} {value}");
    }
    assert_eq!(matching(s, table, &[op(0, EQ, vec![], &[0])]), "l3");
    assert_eq!(matching(s, table, &[op(0, EQ, vec![], &[])]), "l1 l2 l3 ld");
    assert_eq!(matching(s, table, &[op(0, EQ, vec![int(None)], &[])]), "");
    let not_one_nor_four = [
        op(0, NE, vec![int(Some(1))], &[]),
        op(1, NE, vec![int(Some(4))], &[]),
        join(2, AND, &[0, 1]),
    ];
    assert_eq!(matching(s, table, &not_one_nor_four), "l2 l3 ld");
    let steps = [op(0, EQ, vec![int(Some(1))], &[]), op(1, EQ, vec![], &[0]), join(2, OR, &[0, 1])];
    assert_eq!(matching(s, table, &steps), "l1 l3");
    // What is not a constant is asked for: step 0, column 0 is 0 here, which is in no list.
    let column = Node::Var(Box::default());
    assert_eq!(matching(s, table, &[op(0, EQ, vec![column], &[])]), "ld");
    assert_eq!(matching(s, table, &[join(0, OR, &[])]), "l1 l2 l3 ld");
}

#[test]
fn a_condition_leaves_out_hashes() {
    let mut kit = kit();
    let table = hash_table(&mut kit);
    let s = &mut kit.session;
    let step = |id, exprs: Vec<Node>, nulls: &[usize]| {
        let Node::PartitionPruneStepOp(mut step) = op(id, 1, exprs, nulls) else { unreachable!() };
        for function in &mut step.cmpfns {
            *function = Node::OidItem(match function {
                Node::OidItem(f::F_BTTEXTCMP) => f::F_HASHTEXTEXTENDED,
                _ => f::F_HASHINT4EXTENDED,
            });
        }
        Node::PartitionPruneStepOp(step)
    };
    let one = || vec![int(Some(1)), text("one")];
    assert_eq!(matching(s, table, &[step(0, one(), &[])]), "h6");
    assert_eq!(matching(s, table, &[step(0, vec![int(Some(1))], &[])]), "h1 h2 h3 h4 h5 h6");
    assert_eq!(matching(s, table, &[step(0, vec![], &[0, 1])]), "h1");
    assert_eq!(matching(s, table, &[step(0, vec![text("two")], &[0])]), "h2");
    let two = step(1, vec![int(Some(2)), text("two")], &[]);
    let steps = [step(0, one(), &[]), two, join(2, OR, &[0, 1])];
    assert_eq!(matching(s, table, &steps), "h2 h6");
}

#[test]
fn a_step_that_reads_a_later_one_is_an_error() {
    let mut kit = kit();
    let table = list_table(&mut kit);
    let s = &mut kit.session;
    let key = need_partition_key(s, table).unwrap();
    let desc = partition_desc(s, table, true).unwrap();
    let steps = [join(0, OR, &[0])];
    let error = matching_partitions(s, &key, &desc, &steps, &mut |_, _, _, _| Ok(None));
    assert_eq!(error.unwrap_err().message, "invalid pruning combine step argument");
}

#[test]
fn partitions_in_order_need_no_sort() {
    let mut kit = kit();
    let (range, list, hash) = (range_table(&mut kit), list_table(&mut kit), hash_table(&mut kit));
    let s = &mut kit.session;
    let mut ordered = |table: Oid, live: &[&str]| {
        let desc = partition_desc(s, table, true).unwrap();
        let live: Bitmapset =
            (0..desc.oids.len()).filter(|i| live.contains(&&*name(s, desc.oids[*i]))).collect();
        desc.bounds.as_ref().unwrap().are_ordered(&live)
    };
    assert!(ordered(range, &["r1", "r4", "r6"]));
    assert!(!ordered(range, &["r1", "rd"]));
    // The values of l1 lie on both sides of those of l2, and l1 is the one that comes back.
    assert!(ordered(list, &["l2"]));
    assert!(!ordered(list, &["l1", "l2"]));
    assert!(!ordered(list, &["l2", "ld"]));
    assert!(!ordered(hash, &["h1"]));
}

/// A constraint as the reference prints it, but for the constants, which are all of one type here.
fn show(node: &Node) -> String {
    match node {
        Node::Var(v) => ["?", "a", "b", "c"][v.varattno as usize].to_owned(),
        Node::Const(c) => c.constvalue.as_ref().map_or("null".into(), |v| match v {
            Datum::Int4(v) => v.to_string(),
            Datum::Oid(v) => v.0.to_string(),
            other => format!("{other:?}"),
        }),
        Node::NullTest(n) => {
            let not = if n.nulltesttype == NullTestType::IsNull { "" } else { "NOT " };
            format!("({} IS {not}NULL)", show(n.arg.as_ref().unwrap()))
        }
        Node::OpExpr(o) => {
            let sign = match o.opno.0 {
                96 => "=",
                97 => "<",
                521 => ">",
                523 => "<=",
                525 => ">=",
                other => panic!("operator {other}"),
            };
            format!("({} {sign} {})", show(&o.args[0]), show(&o.args[1]))
        }
        Node::ScalarArrayOpExpr(o) => {
            format!("({} = ANY ({}))", show(&o.args[0]), show(&o.args[1]))
        }
        Node::ArrayExpr(a) => {
            format!("ARRAY[{}]", a.elements.iter().map(show).collect::<Vec<_>>().join(", "))
        }
        Node::FuncExpr(f) => {
            format!("f{}({})", f.funcid.0, f.args.iter().map(show).collect::<Vec<_>>().join(", "))
        }
        Node::BoolExpr(b) => {
            let args: Vec<_> = b.args.iter().map(show).collect();
            match b.boolop {
                BoolExprType::AndExpr => format!("({})", args.join(" AND ")),
                BoolExprType::OrExpr => format!("({})", args.join(" OR ")),
                BoolExprType::NotExpr => format!("(NOT {})", args[0]),
            }
        }
        other => panic!("{other:?}"),
    }
}

fn qual(s: &mut Session, table: Oid, partition: &str) -> String {
    let desc = partition_desc(s, table, true).unwrap();
    let oid = desc.oids.iter().copied().find(|oid| name(s, *oid) == partition).unwrap();
    partition_qual(s, oid).unwrap().iter().map(show).collect::<Vec<_>>().join(" AND ")
}

#[test]
fn a_range_is_a_constraint() {
    let mut kit = kit();
    let table = range_table(&mut kit);
    let nulls = "(a IS NOT NULL) AND (b IS NOT NULL) AND ";
    for (partition, expected) in [
        ("r1", "(a < 1)"),
        ("r2", "(a = 1) AND (b < 10)"),
        ("r3", "(a = 1) AND (b >= 10)"),
        ("r4", "(a = 2) AND (b >= 1) AND (b < 10)"),
        ("r5", "((a > 2) OR ((a = 2) AND (b >= 10))) AND ((a < 5) OR ((a = 5) AND (b < 3)))"),
        ("r6", "((a > 7) OR ((a = 7) AND (b >= 3)))"),
    ] {
        assert_eq!(qual(&mut kit.session, table, partition), format!("{nulls}{expected}"));
    }
    assert_eq!(
        qual(&mut kit.session, table, "rd"),
        "(NOT ((a IS NOT NULL) AND (b IS NOT NULL) AND ((a < 1) OR ((a = 1) AND (b < 10)) OR ((a = 1) AND (b >= 10)) OR ((a = 2) AND (b >= 1) AND (b < 10)) OR (((a > 2) OR ((a = 2) AND (b >= 10))) AND ((a < 5) OR ((a = 5) AND (b < 3)))) OR ((a > 7) OR ((a = 7) AND (b >= 3))))))"
    );
}

#[test]
fn a_list_and_a_hash_are_constraints() {
    let mut kit = kit();
    let (list, hash) = (list_table(&mut kit), hash_table(&mut kit));
    let s = &mut kit.session;
    for (partition, expected) in [
        ("l1", "(a IS NOT NULL) AND (a = ANY (ARRAY[1, 4]))"),
        ("l2", "(a IS NOT NULL) AND (a = ANY (ARRAY[2, 3]))"),
        ("l3", "((a IS NULL) OR (a = 7))"),
        ("ld", "(NOT ((a IS NULL) OR (a = ANY (ARRAY[1, 2, 3, 4, 7]))))"),
    ] {
        assert_eq!(qual(s, list, partition), expected);
    }
    assert_eq!(qual(s, hash, "h3"), format!("f5028({}, 8, 5, a, b)", hash.0));
}

#[test]
fn the_default_partition_alone_takes_everything() {
    let mut kit = kit();
    let table = kit.partitioned("r", &COLUMNS, PARTITION_STRATEGY_RANGE, &[1]);
    kit.partition(table, "rd", &COLUMNS, default_of(PARTITION_STRATEGY_RANGE));
    assert_eq!(qual(&mut kit.session, table, "rd"), "");
    let table = kit.partitioned("l", &COLUMNS, PARTITION_STRATEGY_LIST, &[1]);
    kit.partition(table, "ld", &COLUMNS, default_of(PARTITION_STRATEGY_LIST));
    assert_eq!(qual(&mut kit.session, table, "ld"), "");
    assert_eq!(place(&mut kit.session, table, &[None]), "d");
}

#[test]
fn a_partition_of_a_partition_meets_both_constraints_in_its_own_columns() {
    let mut kit = kit();
    let table = kit.partitioned("r", &COLUMNS, PARTITION_STRATEGY_RANGE, &[1]);
    let middle = kit.partitioned("m", &COLUMNS, PARTITION_STRATEGY_LIST, &[2]);
    kit.attach(table, middle, from_to(&[1], &[5]));
    // Its columns are in another order, after one the others do not have.
    let turned = [("x", t::TEXTOID), ("b", t::INT4OID), ("a", t::INT4OID)];
    let leaf = kit.partition(middle, "m1", &turned, values_in(&[Some(3)]));
    let s = &mut kit.session;
    let found: Vec<_> = partition_qual(s, leaf).unwrap().iter().map(show).collect();
    // Of the leaf, `b` is column 2 and `a` column 3, printed as `c`.
    assert_eq!(
        found.join(" AND "),
        "(c IS NOT NULL) AND (c >= 1) AND (c < 5) AND (b IS NOT NULL) AND (b = 3)"
    );
    assert_eq!(partition_ancestors(s, leaf).unwrap(), [middle, table]);
    assert_eq!(partition_parent(s, leaf, false).unwrap(), middle);
    assert_eq!(partition_desc(s, table, true).unwrap().is_leaf, [false]);
    let alone = partition_parent(s, table, false).unwrap_err().message;
    assert_eq!(alone, format!("could not find tuple for parent of relation {}", table.0));
}

#[test]
fn a_partition_being_detached_can_be_left_out() {
    let mut kit = kit();
    let table = kit.partitioned("r", &COLUMNS, PARTITION_STRATEGY_RANGE, &[1]);
    let first = kit.partition(table, "r1", &COLUMNS, from_to(&[1], &[3]));
    let second = kit.partition(table, "r2", &COLUMNS, from_to(&[3], &[5]));
    let s = &mut kit.session;
    assert_eq!(partition_desc(s, table, true).unwrap().oids, [first, second]);
    let filter = [(pg_inherits::INHRELID, first.into())];
    let row = s.catalog().scan(s, pg_inherits::INHERITS_RELATION_ID, &filter).unwrap()[0]
        .with(pg_inherits::INHDETACHPENDING, Some(true.into()));
    s.catalog().update(s, pg_inherits::INHERITS_RELATION_ID, row).unwrap();
    assert_eq!(partition_desc(s, table, true).unwrap().oids, [second]);
    assert_eq!(partition_desc(s, table, false).unwrap().oids, [first, second]);
    assert_eq!(partition_ancestors(s, first).unwrap(), []);
    let error = partition_parent(s, first, false).unwrap_err().message;
    let expected = format!("relation {} has no parent because it's being detached", first.0);
    assert_eq!(error, expected);
}

#[test]
fn bounds_that_do_not_fit_the_table_are_an_error() {
    let mut kit = kit();
    let table = kit.partitioned("r", &COLUMNS, PARTITION_STRATEGY_RANGE, &[1]);
    let s = &mut kit.session;
    let same = bound_qual(s, table, &from_to(&[1], &[1])).unwrap_err();
    assert_eq!(same.message, "invalid range bound specification");
    kit.partition(table, "r1", &COLUMNS, values_in(&[Some(1)]));
    let error = partition_desc(&mut kit.session, table, true).unwrap_err();
    assert_eq!(error.message, "invalid strategy in partition bound spec");
}

#[test]
fn columns_are_matched_by_name() {
    let mut kit = kit();
    let one = kit.table("one", &COLUMNS, &[]);
    let turned = kit.table("turned", &[("b", t::INT4OID), ("a", t::INT4OID)], &[]);
    let short = kit.table("short", &[("a", t::INT4OID)], &[]);
    let s = &mut kit.session;
    let mut desc = |oid| s.relation(oid).unwrap().desc.clone();
    let (one, turned, short) = (desc(one), desc(turned), desc(short));
    assert_eq!(map_by_name(s, &turned, &one, false).unwrap(), [2, 1]);
    assert_eq!(map_by_name_if_needed(s, &one, &one, false).unwrap(), None);
    assert_eq!(map_by_name_if_needed(s, &short, &one, true).unwrap(), Some(vec![1, 0]));
    let typed = |desc: &TupleDesc, oid| TupleDesc { type_oid: oid, ..desc.clone() };
    let (short, one) = (typed(&short, t::INT4OID), typed(&one, t::TEXTOID));
    let error = map_by_name(s, &short, &one, false).unwrap_err();
    assert_eq!(error.message, "could not convert row type");
    let detail = error.fields.detail.as_deref();
    assert_eq!(detail, Some("Attribute \"b\" of type text does not exist in type int4."));
    let mut other = one.clone();
    other.attributes[0].type_oid = t::INT8OID;
    let error = map_by_name(s, &short, &other, false).unwrap_err();
    assert_eq!(
        error.fields.detail.as_deref(),
        Some("Attribute \"a\" of type text does not match corresponding attribute of type int4.")
    );
}
