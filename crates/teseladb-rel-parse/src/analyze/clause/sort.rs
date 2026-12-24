//! Translated from the functions of ORDER BY and DISTINCT of parser/parse_clause.c of the reference (see NOTICE).

use teseladb_rel_catalog::lsyscache::{
    get_equality_op_for_ordering_op, get_operator, op_hashjoinable,
};
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::{expr_type, need};
use teseladb_rel_nodes::{
    CoercionContext, ColumnRef, Node, SortBy, SortByDir, SortByNulls, SortGroupClause, TargetEntry,
    expr_location,
};

use crate::analyze::build::strip_implicit_coercions;
use crate::analyze::coerce::{Coercion, coerce_type};
use crate::analyze::expr::{needed, transform_expr};
use crate::analyze::kind::ExprKind;
use crate::analyze::oper::{compatible_operator, sort_group_operators};
use crate::analyze::relation::find_column;
use crate::analyze::state::ParseState;
use crate::analyze::target_list::target_entry;
use crate::analyze::walk::{
    contain_aggs_of_level, contain_window_functions, locate_agg_of_level, locate_window_function,
};

/// How something is ordered.
#[derive(Clone, Debug)]
pub struct SortKey {
    dir: SortByDir,
    nulls: SortByNulls,
    /// The operator of `USING`.
    operator: Vec<Node>,
    location: i32,
}

impl SortKey {
    /// What a `SORT BY` says.
    pub fn of(by: &SortBy) -> SortKey {
        let location = match by.location {
            location if location >= 0 => location,
            _ => by.node.as_ref().map_or(-1, expr_location),
        };
        SortKey {
            dir: by.sortby_dir,
            nulls: by.sortby_nulls,
            operator: by.use_op.clone(),
            location,
        }
    }
}

/// The column of a list with a number of `ORDER BY` or `GROUP BY`.
pub fn column_of_ref(list: &[TargetEntry], number: u32) -> SqlResult<&TargetEntry> {
    let found = list.iter().find(|c| c.ressortgroupref == number);
    found.ok_or_else(|| SqlError::internal("ORDER/GROUP BY expression not found in targetlist"))
}

/// Gives a column a number to be ordered or grouped by, if it has none.
pub fn assign_ref(list: &mut [TargetEntry], n: usize) -> u32 {
    if list[n].ressortgroupref == 0 {
        let last = list.iter().map(|c| c.ressortgroupref).max().unwrap_or_default();
        list[n].ressortgroupref = last + 1;
    }
    list[n].ressortgroupref
}

/// Whether a column is in a list of `ORDER BY` or `GROUP BY`, with that operator or with the opposite one.
fn is_in_list(
    s: &mut Session,
    column: &TargetEntry,
    sortop: Option<Oid>,
    list: &[SortGroupClause],
) -> SqlResult<bool> {
    let number = column.ressortgroupref;
    if number == 0 {
        return Ok(false);
    }
    for clause in list.iter().filter(|c| c.tle_sort_group_ref == number) {
        let Some(sortop) = sortop.filter(|op| *op != clause.sortop) else { return Ok(true) };
        if get_operator(s, clause.sortop)?.is_some_and(|op| op.oprcom == sortop) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The type of a column that is ordered or grouped by; a constant without a type becomes a text.
fn known_type(s: &mut Session, p: &mut ParseState<'_>, column: &mut TargetEntry) -> SqlResult<Oid> {
    let of = expr_type(s, need(column.expr.as_ref())?)?;
    if of != t::UNKNOWNOID {
        return Ok(of);
    }
    let how = Coercion::unwritten(CoercionContext::CoercionImplicit, -1);
    let expr = needed(column.expr.take())?;
    column.expr = Some(coerce_type(s, p, expr, of, t::TEXTOID, how)?);
    Ok(t::TEXTOID)
}

/// The order of a type by an operator: that of equality, whether it goes down and whether it can be hashed.
fn order_by_operator(
    s: &mut Session,
    p: &ParseState<'_>,
    name: &[Node],
    of: Oid,
) -> SqlResult<(Oid, SortGroupClause)> {
    let operator = compatible_operator(s, p, name, (of, of), false, -1)?;
    let operator = operator.ok_or_else(|| SqlError::internal("an operator is missing"))?;
    let (eqop, reverse_sort) = get_equality_op_for_ordering_op(s, operator.oid)?;
    if !eqop.is_valid() {
        let written = name.last().and_then(Node::as_string).unwrap_or_default();
        let message = format!("operator {written} is not a valid ordering operator");
        let error = SqlError::new(states::WRONG_OBJECT_TYPE, message);
        return Err(error.hint(
            "Ordering operators must be \"<\" or \">\" members of btree operator families.",
        ));
    }
    let hashable = op_hashjoinable(s, eqop, of)?;
    let made = SortGroupClause { eqop, reverse_sort, hashable, ..SortGroupClause::default() };
    Ok((operator.oid, made))
}

/// Adds a column of a row to what it is ordered by, unless it is there.
pub fn add_to_sort_list(
    s: &mut Session,
    p: &mut ParseState<'_>,
    list: &mut [TargetEntry],
    n: usize,
    sort: &mut Vec<SortGroupClause>,
    key: &SortKey,
) -> SqlResult<()> {
    let of = known_type(s, p, &mut list[n])?;
    let found = match key.dir {
        SortByDir::SortbyUsing => order_by_operator(s, p, &key.operator, of),
        dir => sort_group_operators(s, of, true, true).map(|found| {
            let reverse_sort = dir == SortByDir::SortbyDesc;
            let sortop = if reverse_sort { found.greater } else { found.less };
            let (eqop, hashable) = (found.equal, found.hashable);
            let made =
                SortGroupClause { eqop, reverse_sort, hashable, ..SortGroupClause::default() };
            (sortop, made)
        }),
    };
    let (sortop, made) = found.map_err(|e| p.called_at(e, key.location))?;
    if is_in_list(s, &list[n], Some(sortop), sort)? {
        return Ok(());
    }
    let nulls_first = match key.nulls {
        SortByNulls::SortbyNullsDefault => made.reverse_sort,
        SortByNulls::SortbyNullsFirst => true,
        SortByNulls::SortbyNullsLast => false,
    };
    let tle_sort_group_ref = assign_ref(list, n);
    sort.push(SortGroupClause { tle_sort_group_ref, sortop, nulls_first, ..made });
    Ok(())
}

/// Adds a column of a row to what it is grouped by, unless it is there. A type without order can be, if it has equality.
pub fn add_to_group_list(
    s: &mut Session,
    p: &mut ParseState<'_>,
    list: &mut [TargetEntry],
    n: usize,
    group: &mut Vec<SortGroupClause>,
    location: i32,
) -> SqlResult<()> {
    let of = known_type(s, p, &mut list[n])?;
    if is_in_list(s, &list[n], None, group)? {
        return Ok(());
    }
    let found = sort_group_operators(s, of, false, true);
    let found = found.map_err(|e| p.called_at(e, location))?;
    group.push(SortGroupClause {
        tle_sort_group_ref: assign_ref(list, n),
        eqop: found.equal,
        sortop: found.less,
        hashable: found.hashable,
        ..SortGroupClause::default()
    });
    Ok(())
}

/// Fails for a column that cannot be grouped by.
fn check_group_column(p: &ParseState<'_>, column: &TargetEntry, kind: ExprKind) -> SqlResult<()> {
    if kind != ExprKind::GroupBy {
        return Ok(());
    }
    let place = kind.name();
    if p.top.has_aggs && contain_aggs_of_level(&column.expr, 0) {
        let message = format!("aggregate functions are not allowed in {place}");
        let location = locate_agg_of_level(&column.expr, 0);
        return Err(p.error(states::GROUPING_ERROR, message, location));
    }
    if p.top.has_windows && contain_window_functions(&column.expr) {
        let message = format!("window functions are not allowed in {place}");
        let location = locate_window_function(&column.expr);
        return Err(p.error(states::WINDOWING_ERROR, message, location));
    }
    Ok(())
}

fn only_name(column: &ColumnRef) -> Option<&str> {
    match column.fields.as_slice() {
        [name] => name.as_string(),
        _ => None,
    }
}

/// The column of the row something in `ORDER BY`, `GROUP BY` or `DISTINCT ON` is: a name or a number of one, as in the
/// standard of 1992, or an expression.
pub(super) fn find_target(
    s: &mut Session,
    p: &mut ParseState<'_>,
    node: Node,
    list: &mut Vec<TargetEntry>,
    kind: ExprKind,
) -> SqlResult<usize> {
    if let Node::ColumnRef(column) = &node
        && let Some(name) = only_name(column)
        // In `GROUP BY` a column of the tables goes before one of the row.
        && (kind != ExprKind::GroupBy || find_column(s, p, name, true, column.location)?.is_none())
    {
        let mut found: Option<usize> = None;
        for (n, entry) in list.iter().enumerate() {
            if entry.resjunk || entry.resname.as_deref() != Some(name) {
                continue;
            }
            match found {
                Some(first) if list[first].expr != entry.expr => {
                    let message = format!("{} \"{name}\" is ambiguous", kind.name());
                    return Err(p.error(states::AMBIGUOUS_COLUMN, message, column.location));
                }
                Some(_) => {}
                None => found = Some(n),
            }
        }
        if let Some(n) = found {
            check_group_column(p, &list[n], kind)?;
            return Ok(n);
        }
    }
    if let Node::A_Const(literal) = &node {
        let Node::Integer(number) = literal.val else {
            let message = format!("non-integer constant in {}", kind.name());
            return Err(p.error(states::SYNTAX_ERROR, message, literal.location));
        };
        let shown = list.iter().enumerate().filter(|(_, c)| !c.resjunk);
        let place = usize::try_from(i64::from(number) - 1).ok();
        let Some((n, _)) = place.and_then(|place| shown.clone().nth(place)) else {
            let message = format!("{} position {number} is not in select list", kind.name());
            return Err(p.error(states::INVALID_COLUMN_REFERENCE, message, literal.location));
        };
        check_group_column(p, &list[n], kind)?;
        return Ok(n);
    }
    find_expression(s, p, node, list, kind)
}

/// The column of the row that is an expression; if there is none, it is added without being shown.
pub(super) fn find_expression(
    s: &mut Session,
    p: &mut ParseState<'_>,
    node: Node,
    list: &mut Vec<TargetEntry>,
    kind: ExprKind,
) -> SqlResult<usize> {
    let expr = transform_expr(s, p, node, kind)?;
    let is = |c: &TargetEntry| {
        c.expr.as_ref().is_some_and(|known| *strip_implicit_coercions(known) == expr)
    };
    if let Some(n) = list.iter().position(is) {
        return Ok(n);
    }
    list.push(target_entry(p, expr, None, true));
    Ok(list.len() - 1)
}

/// The analysis of `ORDER BY`. `only_expressions` leaves out the names and the numbers of the columns of the row.
pub fn transform_sort(
    s: &mut Session,
    p: &mut ParseState<'_>,
    order: Vec<Node>,
    list: &mut Vec<TargetEntry>,
    kind: ExprKind,
    only_expressions: bool,
) -> SqlResult<Vec<SortGroupClause>> {
    let mut sort = Vec::with_capacity(order.len());
    for by in order {
        let Node::SortBy(by) = by else {
            return Err(SqlError::internal("an item of ORDER BY is not one"));
        };
        let key = SortKey::of(&by);
        let node = needed(by.node)?;
        let n = match only_expressions {
            true => find_expression(s, p, node, list, kind)?,
            false => find_target(s, p, node, list, kind)?,
        };
        add_to_sort_list(s, p, list, n, &mut sort, &key)?;
    }
    Ok(sort)
}

/// What `DISTINCT` compares: what the query is ordered by, and then the other columns.
pub fn transform_distinct(
    s: &mut Session,
    p: &mut ParseState<'_>,
    list: &mut [TargetEntry],
    sort: &[SortGroupClause],
    is_aggregate: bool,
) -> SqlResult<Vec<SortGroupClause>> {
    let mut result = Vec::new();
    for clause in sort {
        let column = column_of_ref(list, clause.tle_sort_group_ref)?;
        if column.resjunk {
            let message = if is_aggregate {
                "in an aggregate with DISTINCT, ORDER BY expressions must appear in argument list"
            } else {
                "for SELECT DISTINCT, ORDER BY expressions must appear in select list"
            };
            let location = column.expr.as_ref().map_or(-1, expr_location);
            return Err(p.error(states::INVALID_COLUMN_REFERENCE, message, location));
        }
        result.push(clause.clone());
    }
    for n in 0..list.len() {
        if !list[n].resjunk {
            let location = list[n].expr.as_ref().map_or(-1, expr_location);
            add_to_group_list(s, p, list, n, &mut result, location)?;
        }
    }
    if result.is_empty() {
        let message = if is_aggregate {
            "an aggregate with DISTINCT must have at least one argument"
        } else {
            "SELECT DISTINCT must have at least one column"
        };
        return Err(SqlError::new(states::SYNTAX_ERROR, message));
    }
    Ok(result)
}

/// What `DISTINCT ON` compares, in the order of `ORDER BY`, which has to start by it.
pub fn transform_distinct_on(
    s: &mut Session,
    p: &mut ParseState<'_>,
    distinct: Vec<Node>,
    list: &mut Vec<TargetEntry>,
    sort: &[SortGroupClause],
) -> SqlResult<Vec<SortGroupClause>> {
    let mismatch = |p: &ParseState<'_>, location: i32| {
        let message = "SELECT DISTINCT ON expressions must match initial ORDER BY expressions";
        p.error(states::INVALID_COLUMN_REFERENCE, message, location)
    };
    let mut wanted = Vec::with_capacity(distinct.len());
    for node in distinct {
        let location = expr_location(&node);
        let n = find_target(s, p, node, list, ExprKind::DistinctOn)?;
        wanted.push((assign_ref(list, n), location));
    }
    let mut result: Vec<SortGroupClause> = Vec::new();
    let mut skipped = false;
    for clause in sort {
        match wanted.iter().find(|(number, _)| *number == clause.tle_sort_group_ref) {
            Some((_, location)) if skipped => return Err(mismatch(p, *location)),
            Some(_) => result.push(clause.clone()),
            None => skipped = true,
        }
    }
    for (number, location) in wanted {
        if result.iter().any(|c| c.tle_sort_group_ref == number) {
            continue;
        }
        if skipped {
            return Err(mismatch(p, location));
        }
        let n = list.iter().position(|c| c.ressortgroupref == number);
        let n = n.ok_or_else(|| SqlError::internal("a column of DISTINCT ON is missing"))?;
        add_to_group_list(s, p, list, n, &mut result, location)?;
    }
    Ok(result)
}
