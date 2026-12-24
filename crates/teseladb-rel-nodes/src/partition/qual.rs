//! The constraint the rows of a partition meet. Translated from `get_qual_from_partbound` of partitioning/partbounds.c and
//! `generate_partition_qual` of utils/cache/partcache.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::ids::{pg_amop, pg_class, pg_operator, pg_type as t};
use teseladb_rel_core::{CacheId, Datum, Oid, Session, SqlError, SqlResult, functions};

use super::bounds::constant;
use super::{
    BoundDatum, PARTITION_STRATEGY_HASH, PARTITION_STRATEGY_LIST, PartitionKey, class_row, known,
    map_by_name, map_variables, need_partition_key, partition_bound, partition_desc,
    partition_parent,
};
use crate::{
    ArrayExpr, BoolExpr, BoolExprType, CoercionForm, Const, FuncExpr, Node, NullTest, NullTestType,
    OpExpr, PartitionBoundSpec, PartitionRangeDatumKind, RelabelType, ScalarArrayOpExpr,
};

const LESS: i16 = 1;
const LESS_EQUAL: i16 = 2;
const EQUAL: i16 = 3;
const GREATER_EQUAL: i16 = 4;
const GREATER: i16 = 5;

/// The constraint of a partition, with those of the tables above it: conditions that have to be true or null, over the
/// partition as relation 1.
pub fn partition_qual(s: &mut Session, relation: Oid) -> SqlResult<Rc<Vec<Node>>> {
    s.check_stack()?;
    if let Some(qual) = known(s).quals.get(&relation) {
        return Ok(qual.clone());
    }
    let mut qual = Vec::new();
    if class_row(s, relation)?.bool(pg_class::RELISPARTITION)? {
        let parent = partition_parent(s, relation, true)?;
        qual.extend(partition_qual(s, parent)?.iter().cloned());
        if let Some(spec) = partition_bound(s, relation)? {
            qual.extend(bound_qual(s, parent, &spec)?);
        }
        let (from, to) = (s.relation(parent)?, s.relation(relation)?);
        let map = map_by_name(s, &to.desc, &from.desc, false)?;
        map_variables(&mut qual, 1, &map, to.row.oid(pg_class::RELTYPE)?)?;
    }
    let qual = Rc::new(qual);
    known(s).quals.insert(relation, qual.clone());
    Ok(qual)
}

/// The conditions of the rows between these bounds, over the partitioned table as relation 1.
pub fn bound_qual(s: &mut Session, parent: Oid, spec: &PartitionBoundSpec) -> SqlResult<Vec<Node>> {
    let key = need_partition_key(s, parent)?;
    match key.strategy {
        PARTITION_STRATEGY_HASH => Ok(vec![hash_qual(&key, spec)]),
        PARTITION_STRATEGY_LIST => list_qual(s, &key, spec),
        _ if spec.is_default => default_range_qual(s, &key),
        _ => range_qual(s, &key, spec, false),
    }
}

fn hash_qual(key: &PartitionKey, spec: &PartitionBoundSpec) -> Node {
    let plain = |oid: Oid, value: Datum| {
        Node::Const(Box::new(Const {
            consttype: oid,
            consttypmod: -1,
            constlen: 4,
            constvalue: Some(value),
            constbyval: true,
            location: -1,
            ..Const::default()
        }))
    };
    let fixed = [
        plain(t::OIDOID, key.relation.into()),
        plain(t::INT4OID, spec.modulus.into()),
        plain(t::INT4OID, spec.remainder.into()),
    ];
    Node::FuncExpr(Box::new(FuncExpr {
        funcid: functions::F_SATISFIES_HASH_PARTITION,
        funcresulttype: t::BOOLOID,
        args: fixed.into_iter().chain(key.columns.iter().map(|c| c.node())).collect(),
        location: -1,
        ..FuncExpr::default()
    }))
}

fn boolean(boolop: BoolExprType, args: Vec<Node>) -> Node {
    Node::BoolExpr(Box::new(BoolExpr { boolop, args, location: -1 }))
}

/// Joins some conditions, unless there is only one.
fn join(boolop: BoolExprType, mut args: Vec<Node>) -> Node {
    if args.len() == 1 { args.remove(0) } else { boolean(boolop, args) }
}

fn null_test(arg: Node, nulltesttype: NullTestType) -> Node {
    Node::NullTest(Box::new(NullTest {
        arg: Some(arg),
        nulltesttype,
        argisrow: false,
        location: -1,
    }))
}

fn list_qual(
    s: &mut Session,
    key: &PartitionKey,
    spec: &PartitionBoundSpec,
) -> SqlResult<Vec<Node>> {
    let column = key.columns[0].node();
    let (mut elements, mut has_null) = (Vec::new(), false);
    if spec.is_default {
        // Everything the other partitions do not take.
        let desc = partition_desc(s, key.relation, false)?;
        let Some(bounds) = &desc.bounds else { return Ok(Vec::new()) };
        has_null = bounds.null_index.is_some();
        if bounds.datums.is_empty() && !has_null {
            return Ok(Vec::new());
        }
        let typed = key.columns[0].typed;
        let info = s.type_info(typed.oid)?;
        let by_value = info.row.bool(t::TYPBYVAL)?;
        for datum in &bounds.datums {
            let BoundDatum::Value(value) = &datum[0] else { continue };
            elements.push(Node::Const(Box::new(Const {
                consttype: typed.oid,
                consttypmod: typed.modifier,
                constcollid: typed.collation,
                constlen: info.layout.length.into(),
                constvalue: Some(value.clone()),
                constbyval: by_value,
                location: -1,
            })));
        }
    } else {
        for value in &spec.listdatums {
            if constant(value)?.constvalue.is_none() {
                has_null = true;
            } else {
                elements.push(value.clone());
            }
        }
    }
    let equal = if elements.is_empty() {
        None
    } else {
        Some(list_operator(s, key, column.clone(), elements)?)
    };
    let mut qual = if has_null {
        let null = null_test(column, NullTestType::IsNull);
        match equal {
            Some(equal) => vec![boolean(BoolExprType::OrExpr, vec![null, equal])],
            None => vec![null],
        }
    } else {
        let mut qual = vec![null_test(column, NullTestType::IsNotNull)];
        qual.extend(equal);
        qual
    };
    if spec.is_default {
        let others = join(BoolExprType::AndExpr, qual);
        qual = vec![boolean(BoolExprType::NotExpr, vec![others])];
    }
    Ok(qual)
}

/// The operator of a column of the key, its function and the column as the operator takes it.
fn operator(
    s: &mut Session,
    key: &PartitionKey,
    column: usize,
    strategy: i16,
    left: Node,
) -> SqlResult<(Oid, Oid, Node)> {
    let of = &key.columns[column];
    let input = of.input_type;
    let keys = [of.family.into(), input.into(), input.into(), strategy.into()];
    let row = s.lookup(CacheId::Amopstrategy, &keys)?.ok_or_else(|| {
        SqlError::internal(format!(
            "missing operator {strategy}({input},{input}) in partition opfamily {}",
            of.family
        ))
    })?;
    let operator = row.oid(pg_amop::AMOPOPR)?;
    let function = s.need(CacheId::Operoid, &[operator.into()])?.oid(pg_operator::OPRCODE)?;
    let polymorphic = input == t::RECORDOID
        || s.type_info(input)?.row.char(t::TYPCATEGORY)? == t::TYPCATEGORY_PSEUDOTYPE;
    let relabel = of.typed.oid != input && !polymorphic;
    let left = if !matches!(left, Node::Const(_)) && (relabel || of.collation != of.typed.collation)
    {
        Node::RelabelType(Box::new(RelabelType {
            arg: Some(left),
            resulttype: input,
            resulttypmod: -1,
            resultcollid: of.collation,
            relabelformat: CoercionForm::CoerceExplicitCast,
            location: -1,
        }))
    } else {
        left
    };
    Ok((operator, function, left))
}

fn clause(opno: Oid, opfuncid: Oid, collation: Oid, left: Node, right: Node) -> Node {
    Node::OpExpr(Box::new(OpExpr {
        opno,
        opfuncid,
        opresulttype: t::BOOLOID,
        inputcollid: collation,
        args: vec![left, right],
        location: -1,
        ..OpExpr::default()
    }))
}

/// A column of a range compared with a value.
fn comparison(
    s: &mut Session,
    key: &PartitionKey,
    column: usize,
    strategy: i16,
    right: Node,
) -> SqlResult<Node> {
    let (opno, function, left) = operator(s, key, column, strategy, key.columns[column].node())?;
    Ok(clause(opno, function, key.columns[column].collation, left, right))
}

/// The column of a list compared with its values.
fn list_operator(
    s: &mut Session,
    key: &PartitionKey,
    column: Node,
    elements: Vec<Node>,
) -> SqlResult<Node> {
    let (opno, opfuncid, left) = operator(s, key, 0, EQUAL, column)?;
    let of = &key.columns[0];
    let info = s.type_info(of.typed.oid)?;
    let is_array = info.element.is_valid()
        && info.row.oid(t::TYPSUBSCRIPT)? == functions::F_ARRAY_SUBSCRIPT_HANDLER;
    // There are no arrays of arrays, so the values of a list of arrays are compared one by one.
    if elements.len() == 1 || is_array {
        let each = elements.into_iter();
        let each = each.map(|e| clause(opno, opfuncid, of.collation, left.clone(), e));
        return Ok(join(BoolExprType::OrExpr, each.collect()));
    }
    let array = Node::ArrayExpr(Box::new(ArrayExpr {
        array_typeid: info.array,
        array_collid: of.typed.collation,
        element_typeid: of.typed.oid,
        elements,
        location: -1,
        ..ArrayExpr::default()
    }));
    Ok(Node::ScalarArrayOpExpr(Box::new(ScalarArrayOpExpr {
        opno,
        opfuncid,
        use_or: true,
        inputcollid: of.collation,
        args: vec![left, array],
        location: -1,
        ..ScalarArrayOpExpr::default()
    })))
}

fn not_nulls(key: &PartitionKey) -> Vec<Node> {
    key.columns.iter().map(|c| null_test(c.node(), NullTestType::IsNotNull)).collect()
}

fn default_range_qual(s: &mut Session, key: &PartitionKey) -> SqlResult<Vec<Node>> {
    let desc = partition_desc(s, key.relation, false)?;
    let mut others = Vec::new();
    for oid in &desc.oids {
        let spec = partition_bound(s, *oid)?
            .ok_or_else(|| SqlError::internal("expected PartitionBoundSpec"))?;
        if !spec.is_default {
            others.push(join(BoolExprType::AndExpr, range_qual(s, key, &spec, true)?));
        }
    }
    if others.is_empty() {
        return Ok(Vec::new());
    }
    // A row belongs here when a column is null or no other partition takes it.
    let mut taken = not_nulls(key);
    taken.push(join(BoolExprType::OrExpr, others));
    let taken = boolean(BoolExprType::AndExpr, taken);
    Ok(vec![boolean(BoolExprType::NotExpr, vec![taken])])
}

/// A column of a bound as it was written: its kind and its value.
type Side<'a> = (PartitionRangeDatumKind, Option<&'a Node>);

fn sides(datums: &[Node]) -> SqlResult<Vec<Side<'_>>> {
    datums
        .iter()
        .map(|datum| match datum {
            Node::PartitionRangeDatum(d) => Ok((d.kind, d.value.as_ref())),
            other => Err(SqlError::internal(format!("a bound holds a {}", other.tag()))),
        })
        .collect()
}

/// The conditions of a range. Of `(a, b)` between `(1, 2)` and `(1, 9)`: `a = 1 AND b >= 2 AND b < 9`. Of columns that
/// differ from the first: `(a > 1 OR (a = 1 AND b >= 2)) AND (a < 3 OR (a = 3 AND b < 4))`.
fn range_qual(
    s: &mut Session,
    key: &PartitionKey,
    spec: &PartitionBoundSpec,
    for_default: bool,
) -> SqlResult<Vec<Node>> {
    let (lower, upper) = (sides(&spec.lowerdatums)?, sides(&spec.upperdatums)?);
    let mut qual = if for_default { Vec::new() } else { not_nulls(key) };
    let columns = key.columns.len();
    // The columns in which both bounds are equal.
    let mut first = 0;
    while let (Some((_, Some(low))), Some((_, Some(high)))) = (lower.get(first), upper.get(first)) {
        let (Some(a), Some(b)) = (&constant(low)?.constvalue, &constant(high)?.constvalue) else {
            break;
        };
        if key.support[first].compare(s, a, b)? != 0 {
            break;
        }
        if first == columns - 1 {
            return Err(SqlError::internal("invalid range bound specification"));
        }
        qual.push(comparison(s, key, first, EQUAL, (*low).clone())?);
        first += 1;
    }
    for (bound, is_lower) in [(&lower, true), (&upper, false)] {
        let arms = range_arms(s, key, bound, first, is_lower)?;
        if !arms.is_empty() {
            qual.push(join(BoolExprType::OrExpr, arms));
        }
    }
    if qual.is_empty() {
        // The bounds are infinite: any row without nulls.
        qual = not_nulls(key);
    }
    Ok(qual)
}

/// The alternatives one bound gives: the first column beyond it, or equal to it and the next one beyond, and so on.
fn range_arms(
    s: &mut Session,
    key: &PartitionKey,
    bound: &[Side<'_>],
    first: usize,
    is_lower: bool,
) -> SqlResult<Vec<Node>> {
    use PartitionRangeDatumKind::{
        PartitionRangeDatumMaxvalue as Max, PartitionRangeDatumMinvalue as Min,
        PartitionRangeDatumValue as Value,
    };
    let mut arms = Vec::new();
    for last in first..key.columns.len() {
        let mut arm = Vec::new();
        for column in first..=last {
            let Some((_, Some(value))) = bound.get(column) else { continue };
            let next = bound.get(column + 1).map(|b| b.0);
            let strategy = match (column < last, is_lower) {
                (true, _) => EQUAL,
                (_, true) if column == key.columns.len() - 1 || next == Some(Min) => GREATER_EQUAL,
                (_, true) => GREATER,
                (_, false) if next == Some(Max) => LESS_EQUAL,
                (_, false) => LESS,
            };
            arm.push(comparison(s, key, column, strategy, (*value).clone())?);
        }
        if !arm.is_empty() {
            arms.push(join(BoolExprType::AndExpr, arm));
        }
        let has_value = bound.get(last).is_some_and(|b| b.1.is_some());
        if !has_value || bound.get(last + 1).is_none_or(|b| b.0 != Value) {
            break;
        }
    }
    Ok(arms)
}
