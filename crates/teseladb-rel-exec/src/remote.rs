//! Which conditions and groups of a plan the ranges of a table can work out where its rows are (034 FR-006): the ones of
//! `teseladb_rel_core::pushed`, which have no effects and do not fail for a value. The planner asks with [`sends`] and
//! [`adds_up`]; the same reading makes what is asked of the store when the plan runs.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_aggregate;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::pushed::{Call, Filter, Side, State, Test};
use teseladb_rel_core::relation::Storage;
use teseladb_rel_core::result_type::base_type;
use teseladb_rel_core::{CacheId, Datum, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{Aggref, BoolExprType, Node, NullTestType, Var};

use crate::lookup::operator_function;
use crate::typing::{expr_type, target};
use crate::vector::allowed::{Kernel, Order, Reduce, TRANSITIONS, find, internal_name};

/// A condition, whose values are still expressions.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Condition {
    All(Vec<Condition>),
    Any(Vec<Condition>),
    Not(Box<Condition>),
    IsNull(i16),
    Columns(i16, Test, i16),
    Value(i16, Test, Storage, Node),
    /// The column against each element of an array: any of them will do, or it has to be all.
    Elements {
        column: i16,
        test: Test,
        storage: Storage,
        array: Node,
        element: Oid,
        any: bool,
    },
}

/// How a column of the table is found in an expression.
type Find<'a> = &'a dyn Fn(&Node) -> Option<Var>;

/// A column of the table that the ranges compare.
#[derive(Clone, Copy)]
struct Column {
    number: i16,
    /// Its type without domains; those of text are one.
    base: Oid,
    storage: Storage,
    collation: Oid,
}

fn plain(mut node: &Node) -> &Node {
    while let Node::RelabelType(label) = node {
        let Some(arg) = &label.arg else { break };
        node = arg;
    }
    node
}

fn column(s: &mut Session, find: Find<'_>, node: &Node) -> SqlResult<Option<Column>> {
    let Some(var) = find(plain(node)).filter(|var| var.varattno > 0) else { return Ok(None) };
    let base = match base_type(s, var.vartype)? {
        t::VARCHAROID => t::TEXTOID,
        base => base,
    };
    let is_known = matches!(
        base,
        t::BOOLOID
            | t::CHAROID
            | t::OIDOID
            | t::INT2OID
            | t::INT4OID
            | t::INT8OID
            | t::DATEOID
            | t::TIMEOID
            | t::TIMESTAMPOID
            | t::TIMESTAMPTZOID
            | t::FLOAT4OID
            | t::FLOAT8OID
            | t::UUIDOID
            | t::BYTEAOID
            | t::TEXTOID
    );
    if !is_known {
        return Ok(None);
    }
    let storage = s.type_info(base)?.layout.storage;
    Ok(Some(Column { number: var.varattno, base, storage, collation: var.varcollid }))
}

/// What a comparison asks: the test and how its sides are held. The collation has to be that of the column.
fn test(
    s: &mut Session,
    function: Oid,
    sides: [Storage; 2],
    collation: Oid,
) -> SqlResult<Option<Test>> {
    let Some(found) = find(s, function, &sides, collation)? else { return Ok(None) };
    let (Kernel::Compare(order) | Kernel::CompareFloats(order)) = found.kernel else {
        return Ok(None);
    };
    Ok(Some(match order {
        Order::Eq => Test::Equal,
        Order::Ne => Test::NotEqual,
        Order::Lt => Test::Less,
        Order::Le => Test::LessOrEqual,
        Order::Gt => Test::Greater,
        Order::Ge => Test::GreaterOrEqual,
    }))
}

/// Whether an expression is the same for all the rows and is known before the first one.
fn is_value(node: &Node) -> bool {
    matches!(plain(node), Node::Const(_) | Node::Param(_))
}

fn storage_of(s: &mut Session, node: &Node) -> SqlResult<Storage> {
    let of = expr_type(s, node)?;
    Ok(s.type_info(of)?.layout.storage)
}

/// Whether the values held one way can be turned into those of a column.
fn turns_into(from: Storage, to: Storage) -> bool {
    use Storage::{Float4, Float8, Int2, Int4, Int8};
    from == to || matches!((from, to), (Int2 | Int4 | Int8, Int2 | Int4 | Int8) | (Float4, Float8))
}

fn comparison(
    s: &mut Session,
    find: Find<'_>,
    (function, collation): (Oid, Oid),
    args: &[Node],
) -> SqlResult<Option<Condition>> {
    let [left, right] = args else { return Ok(None) };
    let (a, b) = (column(s, find, left)?, column(s, find, right)?);
    let (at, value, turned) = match (a, b) {
        (Some(a), Some(b)) => {
            let same = a.base == b.base && a.collation == b.collation && collation == a.collation;
            let test = test(s, function, [a.storage, b.storage], collation)?.filter(|_| same);
            return Ok(test.map(|test| Condition::Columns(a.number, test, b.number)));
        }
        (Some(a), None) if is_value(right) => (a, right, false),
        (None, Some(b)) if is_value(left) => (b, left, true),
        _ => return Ok(None),
    };
    if collation != at.collation {
        return Ok(None);
    }
    let of = storage_of(s, value)?;
    let sides = if turned { [of, at.storage] } else { [at.storage, of] };
    let test = test(s, function, sides, collation)?.filter(|_| turns_into(of, at.storage));
    let test = test.map(|test| if turned { test.commuted() } else { test });
    Ok(test.map(|test| Condition::Value(at.number, test, at.storage, value.clone())))
}

fn all(s: &mut Session, find: Find<'_>, nodes: &[Node]) -> SqlResult<Option<Vec<Condition>>> {
    let mut found = Vec::with_capacity(nodes.len());
    for node in nodes {
        let Some(one) = condition(s, find, node)? else { return Ok(None) };
        found.push(one);
    }
    Ok(Some(found))
}

/// A condition of a scan as the ranges take it; `None` when they do not.
fn condition(s: &mut Session, find: Find<'_>, node: &Node) -> SqlResult<Option<Condition>> {
    s.check_stack()?;
    match node {
        Node::BoolExpr(n) => {
            let Some(mut args) = all(s, find, &n.args)? else { return Ok(None) };
            Ok(match n.boolop {
                BoolExprType::AndExpr => Some(Condition::All(args)),
                BoolExprType::OrExpr => Some(Condition::Any(args)),
                BoolExprType::NotExpr => args.pop().map(|one| Condition::Not(Box::new(one))),
            })
        }
        Node::NullTest(n) if !n.argisrow => {
            let var = n.arg.as_ref().and_then(|arg| find(plain(arg)));
            let is = var.filter(|var| var.varattno > 0).map(|v| Condition::IsNull(v.varattno));
            Ok(is.map(|is| match n.nulltesttype {
                NullTestType::IsNull => is,
                NullTestType::IsNotNull => Condition::Not(Box::new(is)),
            }))
        }
        Node::Var(_) => {
            let is_bool = column(s, find, node)?.filter(|column| column.base == t::BOOLOID);
            let value = teseladb_rel_nodes::Const {
                consttype: t::BOOLOID,
                constvalue: Some(true.into()),
                ..Default::default()
            };
            Ok(is_bool.map(|column| {
                Condition::Value(column.number, Test::Equal, Storage::Bool, value.into())
            }))
        }
        Node::OpExpr(n) => {
            let function = operator_function(s, n.opno)?;
            comparison(s, find, (function, n.inputcollid), &n.args)
        }
        Node::ScalarArrayOpExpr(n) => {
            let [left, array] = &n.args[..] else { return Ok(None) };
            let Some(at) = column(s, find, left)? else { return Ok(None) };
            if !is_value(array) || n.inputcollid != at.collation {
                return Ok(None);
            }
            let of = expr_type(s, array)?;
            let element = s.type_info(of)?.element;
            if !element.is_valid() {
                return Ok(None);
            }
            let of = s.type_info(element)?.layout.storage;
            let function = operator_function(s, n.opno)?;
            let test = test(s, function, [at.storage, of], n.inputcollid)?;
            Ok(test.filter(|_| turns_into(of, at.storage)).map(|test| Condition::Elements {
                column: at.number,
                test,
                storage: at.storage,
                array: array.clone(),
                element,
                any: n.use_or,
            }))
        }
        _ => Ok(None),
    }
}

/// The column of the table with this number in the statement.
fn of_table(table: i32) -> impl Fn(&Node) -> Option<Var> {
    move |node| match node {
        Node::Var(var) if var.varno == table && var.varlevelsup == 0 => Some((**var).clone()),
        _ => None,
    }
}

/// The conditions of a scan of a table, all of them; `None` when some cannot be sent.
pub(crate) fn conditions(
    s: &mut Session,
    table: u32,
    quals: &[Node],
) -> SqlResult<Option<Condition>> {
    let found = all(s, &of_table(table as i32), quals)?;
    Ok(found.map(Condition::All))
}

/// Whether the ranges of a table can leave out the rows that do not meet a condition.
pub fn sends(s: &mut Session, table: u32, qual: &Node) -> SqlResult<bool> {
    Ok(condition(s, &of_table(table as i32), qual)?.is_some())
}

/// A value held as those of a column; `None` when it does not fit.
pub(crate) fn turned(value: Datum, to: Storage) -> Option<Datum> {
    let whole = match (&value, to) {
        (Datum::Int2(v), _) => i64::from(*v),
        (Datum::Int4(v), _) => i64::from(*v),
        (Datum::Int8(v), _) => *v,
        (Datum::Float4(v), Storage::Float8) => return Some(Datum::Float8(f64::from(*v))),
        _ => return Some(value),
    };
    match to {
        Storage::Int2 => i16::try_from(whole).ok().map(Datum::Int2),
        Storage::Int4 => i32::try_from(whole).ok().map(Datum::Int4),
        Storage::Int8 => Some(Datum::Int8(whole)),
        _ => Some(value),
    }
}

/// Gives the value of an expression that is the same for all the rows.
pub(crate) type Give<'a> = &'a mut dyn FnMut(&mut Session, &Node) -> SqlResult<Option<Datum>>;

impl Condition {
    /// The filter with its values; `None` when one of them cannot be said to the ranges. `is_plain` says that a row for which
    /// this is null is left out as if it was false, which is not so below a `NOT`.
    pub fn filter(
        &self,
        s: &mut Session,
        give: Give<'_>,
        is_plain: bool,
    ) -> SqlResult<Option<Filter>> {
        let never = || is_plain.then(|| Filter::Any(Vec::new()));
        let mut each = |s: &mut Session, all: &[Condition]| -> SqlResult<Option<Vec<Filter>>> {
            all.iter().map(|one| one.filter(s, give, is_plain)).collect()
        };
        Ok(match self {
            Condition::All(all) => each(s, all)?.map(Filter::All),
            Condition::Any(all) => each(s, all)?.map(Filter::Any),
            Condition::Not(one) => one.filter(s, give, false)?.map(|f| Filter::Not(Box::new(f))),
            Condition::IsNull(column) => Some(Filter::IsNull(*column)),
            Condition::Columns(a, test, b) => Some(Filter::Compare(*a, *test, Side::Column(*b))),
            Condition::Value(column, test, storage, value) => match give(s, value)? {
                None => never(),
                Some(value) => turned(value, *storage)
                    .map(|value| Filter::Compare(*column, *test, Side::Value(value))),
            },
            Condition::Elements { column, test, storage, array, element, any } => {
                let Some(array) = give(s, array)? else { return Ok(never()) };
                let layout = s.type_info(*element)?.layout;
                let mut parts = Vec::new();
                for value in Array::from_datum(&array, layout)?.values {
                    let part = match value {
                        None => never(),
                        Some(value) => turned(value, *storage)
                            .map(|value| Filter::Compare(*column, *test, Side::Value(value))),
                    };
                    let Some(part) = part else { return Ok(None) };
                    parts.push(part);
                }
                Some(if *any { Filter::Any(parts) } else { Filter::All(parts) })
            }
        })
    }
}

/// A column of the groups the ranges give.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Output {
    /// The value of the column by which they are, by its place.
    Group(usize),
    /// What a call added up, as the state of an aggregate.
    State(usize, Reduce),
}

/// What the first of the two phases of some groups asks of the ranges.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Adds {
    pub by: Vec<i16>,
    pub calls: Vec<Call>,
    pub outputs: Vec<Output>,
}

fn call(s: &mut Session, find: Find<'_>, n: &Aggref) -> SqlResult<Option<(Call, Reduce)>> {
    let is_plain = n.aggkind == pg_aggregate::AGGKIND_NORMAL
        && n.aggdistinct.is_empty()
        && n.aggorder.is_empty()
        && n.aggfilter.is_none()
        && n.aggdirectargs.is_empty()
        && !n.aggvariadic;
    if !is_plain {
        return Ok(None);
    }
    let row = s.need(CacheId::Aggfnoid, &[n.aggfnoid.into()])?;
    let function = row.oid(pg_aggregate::AGGTRANSFN)?;
    let Some(name) = internal_name(s, function)? else { return Ok(None) };
    let Some(of) = TRANSITIONS.iter().find(|of| *of.name == *name) else { return Ok(None) };
    let arg = match &n.args[..] {
        [] if of.reduce == Reduce::Count => return Ok(Some((Call::Rows, of.reduce))),
        [arg] => target(arg)?.expr.as_ref(),
        _ => return Ok(None),
    };
    let Some(arg) = arg else { return Ok(None) };
    if of.reduce == Reduce::Count {
        let var = find(plain(arg)).filter(|var| var.varattno > 0);
        return Ok(var.map(|var| (Call::Count(var.varattno), of.reduce)));
    }
    let column = column(s, find, arg)?.filter(|column| Some(column.storage) == of.arg);
    let Some(column) = column else { return Ok(None) };
    let call = match of.reduce {
        Reduce::Sum | Reduce::Pair | Reduce::Wide => Call::Sum(column.number),
        Reduce::Min | Reduce::And => Call::Min(column.number),
        Reduce::Max | Reduce::Or => Call::Max(column.number),
        _ => return Ok(None),
    };
    Ok(Some((call, of.reduce)))
}

/// What gives `targets`, which are the columns of the groups and the states of aggregates. Each column of the groups comes with
/// its equality and the collation of it.
pub(crate) fn adds(
    s: &mut Session,
    find: Find<'_>,
    groups: &[(Node, Oid, Oid)],
    targets: &mut dyn Iterator<Item = &Node>,
) -> SqlResult<Option<Adds>> {
    let mut adds = Adds::default();
    for (node, equal, collation) in groups {
        let Some(column) = column(s, find, node)? else { return Ok(None) };
        let function = operator_function(s, *equal)?;
        let found = self::find(s, function, &[column.storage; 2], *collation)?;
        // Two floats that are equal can have different bytes.
        let same = found.is_some_and(|f| f.kernel == Kernel::Compare(Order::Eq));
        if !same || *collation != column.collation {
            return Ok(None);
        }
        adds.by.push(column.number);
    }
    for node in targets {
        let output = if let Node::Aggref(n) = node {
            let Some((call, reduce)) = call(s, find, n)? else { return Ok(None) };
            let at = adds.calls.iter().position(|c| *c == call).unwrap_or(adds.calls.len());
            if at == adds.calls.len() {
                adds.calls.push(call);
            }
            Output::State(at, reduce)
        } else {
            let place = |var: Var| adds.by.iter().position(|column| *column == var.varattno);
            let Some(at) = find(plain(node)).and_then(place) else { return Ok(None) };
            Output::Group(at)
        };
        adds.outputs.push(output);
    }
    Ok(Some(adds))
}

/// Whether the ranges of a table can give the groups of its rows with the states of `targets`. Each column of the groups comes
/// with its equality.
pub fn adds_up(
    s: &mut Session,
    table: u32,
    groups: &[(Node, Oid)],
    targets: &[Node],
) -> SqlResult<bool> {
    let mut by = Vec::with_capacity(groups.len());
    for (node, equal) in groups {
        let Some(var) = of_table(table as i32)(plain(node)) else { return Ok(false) };
        by.push((node.clone(), *equal, var.varcollid));
    }
    Ok(adds(s, &of_table(table as i32), &by, &mut targets.iter())?.is_some())
}

/// What a call added up as the state of an aggregate, in the form the second phase reads.
pub(crate) fn state_value(
    s: &mut Session,
    state: &State,
    reduce: Reduce,
) -> SqlResult<Option<Datum>> {
    let out_of_range = || SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, "bigint out of range");
    let small = |sum: i128| i64::try_from(sum).map_err(|_| out_of_range());
    Ok(match (state, reduce) {
        (State::Count(count), Reduce::Count) => Some((*count).into()),
        (State::Sum(sum, count), Reduce::Sum) => match count {
            0 => None,
            _ => Some(small(*sum)?.into()),
        },
        (State::Sum(sum, count), Reduce::Pair) => {
            let pair = vec![Some((*count).into()), Some(small(*sum)?.into())];
            let layout = s.type_info(t::INT8OID)?.layout;
            Some(Array::vector(t::INT8OID, pair).to_datum(layout)?)
        }
        // As `int8_avg_serialize` writes it.
        (State::Sum(sum, count), Reduce::Wide) => {
            Some(Datum::bytes([&count.to_be_bytes()[..], &sum.to_be_bytes()].concat()))
        }
        (State::Best(best), _) => best.clone(),
        _ => return Err(SqlError::internal("the ranges gave the state of another call")),
    })
}
