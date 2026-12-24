//! Translated from parser/parse_collate.c of the reference (see NOTICE). The collations of the expressions, found once a
//! query is complete.

use teseladb_rel_catalog::lsyscache::{
    get_collation_name, get_func_variadictype, get_typcollation,
};
use teseladb_rel_core::ids::{pg_aggregate as agg, pg_collation};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::{describe, expr_type};
use teseladb_rel_nodes::{
    Aggref, CoercionForm, Flow, Node, Query, RelabelType, Visit, VisitorMut, expr_location,
};

use super::state::ParseState;

/// How a collation was found, from the weakest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Strength {
    /// The type has none.
    #[default]
    None,
    /// That of a column or of a type.
    Implicit,
    /// Two of the former that are not the same.
    Conflict,
    /// `COLLATE`.
    Explicit,
}

/// The collation of what has been seen of an expression.
#[derive(Clone, Copy, Debug)]
struct Seen {
    collation: Oid,
    strength: Strength,
    location: i32,
    /// The other collation of a conflict and its place.
    other: (Oid, i32),
}

impl Seen {
    const NOTHING: Seen = Seen {
        collation: Oid::INVALID,
        strength: Strength::None,
        location: -1,
        other: (Oid::INVALID, -1),
    };

    fn implicit(collation: Oid, location: i32) -> Seen {
        if !collation.is_valid() {
            return Seen::NOTHING;
        }
        Seen { collation, strength: Strength::Implicit, location, ..Seen::NOTHING }
    }

    /// The collation the expression is marked with.
    fn mark(self) -> Oid {
        if self.strength == Strength::Conflict { Oid::INVALID } else { self.collation }
    }
}

struct Assign<'a, 'b, 'c> {
    s: &'a mut Session,
    p: &'b ParseState<'c>,
}

/// Goes through the children of a node, which count for the same collation.
struct Children<'a, 'b, 'c, 'd> {
    assign: &'d mut Assign<'a, 'b, 'c>,
    seen: &'d mut Seen,
    failed: Option<SqlError>,
}

impl VisitorMut for Children<'_, '_, '_, '_> {
    fn node(&mut self, node: &mut Node) -> Flow {
        match self.assign.node(node, self.seen) {
            Ok(()) => Flow::Continue(()),
            Err(error) => {
                self.failed = Some(error);
                Flow::Break(())
            }
        }
    }
}

impl Assign<'_, '_, '_> {
    fn children(&mut self, node: &mut Node, seen: &mut Seen) -> SqlResult<()> {
        let mut children = Children { assign: self, seen, failed: None };
        let _ = node.visit_children_mut(&mut children);
        children.failed.map_or(Ok(()), Err)
    }

    fn list(&mut self, nodes: &mut [Node], seen: &mut Seen) -> SqlResult<()> {
        nodes.iter_mut().try_for_each(|node| self.node(node, seen))
    }

    /// An expression whose collation does not count for what it is in.
    fn alone(&mut self, node: &mut Node) -> SqlResult<()> {
        self.node(node, &mut Seen::NOTHING.clone())
    }

    fn mismatch(&mut self, seen: &Seen) -> SqlResult<SqlError> {
        let one = get_collation_name(self.s, seen.collation)?.unwrap_or_default();
        let other = get_collation_name(self.s, seen.other.0)?.unwrap_or_default();
        let message =
            format!("collation mismatch between implicit collations \"{one}\" and \"{other}\"");
        let hint = "You can choose the collation by applying the COLLATE clause to one or both expressions.";
        let error = SqlError::new(states::COLLATION_MISMATCH, message).hint(hint);
        Ok(self.p.at(error, seen.other.1))
    }

    fn node(&mut self, node: &mut Node, seen: &mut Seen) -> SqlResult<()> {
        self.s.check_stack()?;
        let mut below = Seen::NOTHING;
        let own = match node {
            Node::CollateExpr(_) => {
                self.children(node, &mut below)?;
                let Node::CollateExpr(c) = node else { return Ok(()) };
                Seen {
                    collation: c.coll_oid,
                    strength: Strength::Explicit,
                    location: c.location,
                    ..Seen::NOTHING
                }
            }
            Node::FieldSelect(_) => {
                self.children(node, &mut below)?;
                let location = expr_location(node);
                let Node::FieldSelect(f) = node else { return Ok(()) };
                Seen::implicit(f.resultcollid, location)
            }
            Node::RowExpr(row) => {
                // Its columns do not count for one another nor for what the row is in.
                return row.args.iter_mut().try_for_each(|arg| self.alone(arg));
            }
            Node::RowCompareExpr(rows) => {
                let mut collations = Vec::with_capacity(rows.largs.len());
                for (left, right) in rows.largs.iter_mut().zip(&mut rows.rargs) {
                    let mut pair = Seen::NOTHING;
                    self.node(left, &mut pair)?;
                    self.node(right, &mut pair)?;
                    collations.push(Node::OidItem(pair.mark()));
                }
                rows.inputcollids = collations;
                return Ok(());
            }
            Node::CoerceToDomain(_) => self.domain(node, &mut below)?,
            Node::TargetEntry(entry) => {
                if let Some(expr) = &mut entry.expr {
                    self.node(expr, &mut below)?;
                }
                if below.strength == Strength::Conflict && entry.ressortgroupref != 0 {
                    return Err(self.mismatch(&below)?);
                }
                below
            }
            Node::InferenceElem(_)
            | Node::RangeTblRef(_)
            | Node::JoinExpr(_)
            | Node::FromExpr(_)
            | Node::OnConflictExpr(_)
            | Node::SortGroupClause(_)
            | Node::MergeAction(_) => return self.children(node, &mut below),
            Node::Query(query) => {
                // It is complete already: it gives its first column.
                let first = query.target_list.first();
                let Some(Node::TargetEntry(first)) = first.filter(|_| true) else { return Ok(()) };
                if first.resjunk {
                    return Ok(());
                }
                let Some(expr) = &first.expr else { return Ok(()) };
                let collation = describe(self.s, expr)?.collation;
                Seen {
                    collation,
                    strength: Strength::Implicit,
                    location: expr_location(expr),
                    ..Seen::NOTHING
                }
            }
            Node::List(items) => {
                self.list(items, &mut below)?;
                below
            }
            Node::Var(_)
            | Node::Const(_)
            | Node::Param(_)
            | Node::CoerceToDomainValue(_)
            | Node::CaseTestExpr(_)
            | Node::SetToDefault(_)
            | Node::CurrentOfExpr(_) => {
                Seen::implicit(describe(self.s, node)?.collation, expr_location(node))
            }
            // The names inside some expressions.
            Node::Null
            | Node::String(_)
            | Node::Integer(_)
            | Node::IntItem(_)
            | Node::OidItem(_) => return Ok(()),
            _ => self.general(node, &mut below)?,
        };
        self.merge(own, Seen { other: below.other, ..own }, seen)
    }

    /// The conversion to a domain takes the collation of the domain when it has its own.
    fn domain(&mut self, node: &mut Node, below: &mut Seen) -> SqlResult<Seen> {
        self.children(node, below)?;
        let oid = expr_type(self.s, node)?;
        let collation = get_typcollation(self.s, oid)?;
        let own = match collation {
            pg_collation::DEFAULT_COLLATION_OID => *below,
            other => Seen::implicit(other, expr_location(node)),
        };
        set_collation(node, own.mark())?;
        Ok(own)
    }

    fn general(&mut self, node: &mut Node, below: &mut Seen) -> SqlResult<Seen> {
        match node {
            Node::Aggref(aggref) => {
                self.aggregate(aggref, below)?;
                if let Some(filter) = &mut aggref.aggfilter {
                    self.alone(filter)?;
                }
            }
            Node::WindowFunc(call) => {
                self.list(&mut call.args, below)?;
                if let Some(filter) = &mut call.aggfilter {
                    self.alone(filter)?;
                }
            }
            Node::CaseExpr(case) => {
                // Its argument was seen when it was analysed, and does not count for the result.
                for arm in &mut case.args {
                    let Node::CaseWhen(arm) = arm else { continue };
                    for part in [&mut arm.expr, &mut arm.result].into_iter().flatten() {
                        self.node(part, below)?;
                    }
                }
                if let Some(result) = &mut case.defresult {
                    self.node(result, below)?;
                }
            }
            Node::SubscriptingRef(sub) => {
                for list in [&mut sub.refupperindexpr, &mut sub.reflowerindexpr] {
                    // All the subscripts of a side go together.
                    self.list(list, &mut Seen::NOTHING.clone())?;
                }
                for part in [&mut sub.refexpr, &mut sub.refassgnexpr].into_iter().flatten() {
                    self.node(part, below)?;
                }
            }
            _ => self.children(node, below)?,
        }
        let oid = expr_type(self.s, node)?;
        let collation = get_typcollation(self.s, oid)?;
        let own = if collation.is_valid() && below.strength > Strength::None {
            *below
        } else {
            Seen::implicit(collation, expr_location(node))
        };
        set_collation(node, own.mark())?;
        set_input_collation(node, below.mark());
        Ok(own)
    }

    /// Adds the collation of an expression to that of what it is in.
    fn merge(&mut self, own: Seen, with_other: Seen, seen: &mut Seen) -> SqlResult<()> {
        if own.strength > seen.strength {
            *seen = with_other;
            return Ok(());
        }
        if own.strength < seen.strength || own.collation == seen.collation {
            return Ok(());
        }
        match own.strength {
            Strength::None | Strength::Conflict => Ok(()),
            Strength::Implicit => {
                // One that is not the default counts more than it.
                if seen.collation == pg_collation::DEFAULT_COLLATION_OID {
                    *seen = with_other;
                } else if own.collation != pg_collation::DEFAULT_COLLATION_OID {
                    seen.strength = Strength::Conflict;
                    seen.other = (own.collation, own.location);
                }
                Ok(())
            }
            Strength::Explicit => {
                let one = get_collation_name(self.s, seen.collation)?.unwrap_or_default();
                let other = get_collation_name(self.s, own.collation)?.unwrap_or_default();
                let message = format!(
                    "collation mismatch between explicit collations \"{one}\" and \"{other}\""
                );
                let error = SqlError::new(states::COLLATION_MISMATCH, message);
                Err(self.p.at(error, own.location))
            }
        }
    }

    fn aggregate(&mut self, aggref: &mut Aggref, seen: &mut Seen) -> SqlResult<()> {
        match aggref.aggkind {
            agg::AGGKIND_NORMAL => {
                for entry in &mut aggref.args {
                    // What only orders the rows does not count.
                    match entry {
                        Node::TargetEntry(e) if e.resjunk => self.alone(entry)?,
                        _ => self.node(entry, seen)?,
                    }
                }
                Ok(())
            }
            agg::AGGKIND_ORDERED_SET => {
                let merges = self.has_one_column(aggref)?;
                self.list(&mut aggref.aggdirectargs, seen)?;
                for entry in &mut aggref.args {
                    if merges {
                        self.node(entry, seen)?;
                    } else {
                        self.alone(entry)?;
                    }
                }
                Ok(())
            }
            agg::AGGKIND_HYPOTHETICAL => self.hypothetical(aggref, seen),
            other => Err(SqlError::internal(format!("unrecognized aggkind: {other}"))),
        }
    }

    /// Whether an aggregate with an order can only have one column: with several, each one is on its own.
    fn has_one_column(&mut self, aggref: &Aggref) -> SqlResult<bool> {
        Ok(aggref.args.len() == 1 && !get_func_variadictype(self.s, aggref.aggfnoid)?.is_valid())
    }

    /// Each hypothetical argument is compared with its column by the collation of both.
    fn hypothetical(&mut self, aggref: &mut Aggref, seen: &mut Seen) -> SqlResult<()> {
        let merges = self.has_one_column(aggref)?;
        let extra = aggref.aggdirectargs.len().checked_sub(aggref.args.len());
        let Some(extra) = extra else {
            let message = "a hypothetical-set aggregate lacks direct arguments";
            return Err(SqlError::internal(message));
        };
        let (others, values) = aggref.aggdirectargs.split_at_mut(extra);
        self.list(others, seen)?;
        for (value, entry) in values.iter_mut().zip(&mut aggref.args) {
            let Node::TargetEntry(entry) = entry else { continue };
            let Some(column) = &mut entry.expr else { continue };
            let mut pair = Seen::NOTHING;
            self.node(value, &mut pair)?;
            self.node(column, &mut pair)?;
            if pair.strength == Strength::Conflict {
                return Err(self.mismatch(&pair)?);
            }
            let own = describe(self.s, column)?;
            if pair.collation.is_valid() && pair.collation != own.collation {
                let arg = entry.expr.take();
                entry.expr = Some(Node::from(RelabelType {
                    arg,
                    resulttype: own.oid,
                    resulttypmod: own.modifier,
                    resultcollid: pair.collation,
                    relabelformat: CoercionForm::CoerceImplicitCast,
                    location: -1,
                }));
            }
            if merges {
                self.merge(pair, pair, seen)?;
            }
        }
        Ok(())
    }
}

/// Marks an expression with its collation. Those that cannot have one are left as they are.
fn set_collation(node: &mut Node, collation: Oid) -> SqlResult<()> {
    let place = match node {
        Node::Aggref(n) => &mut n.aggcollid,
        Node::WindowFunc(n) => &mut n.wincollid,
        Node::MergeSupportFunc(n) => &mut n.msfcollid,
        Node::SubscriptingRef(n) => &mut n.refcollid,
        Node::FuncExpr(n) => &mut n.funccollid,
        Node::OpExpr(n) => &mut n.opcollid,
        Node::DistinctExpr(n) => &mut n.opcollid,
        Node::NullIfExpr(n) => &mut n.opcollid,
        Node::RelabelType(n) => &mut n.resultcollid,
        Node::CoerceViaIO(n) => &mut n.resultcollid,
        Node::ArrayCoerceExpr(n) => &mut n.resultcollid,
        Node::CaseExpr(n) => &mut n.casecollid,
        Node::ArrayExpr(n) => &mut n.array_collid,
        Node::CoalesceExpr(n) => &mut n.coalescecollid,
        Node::MinMaxExpr(n) => &mut n.minmaxcollid,
        Node::CoerceToDomain(n) => &mut n.resultcollid,
        Node::JsonExpr(n) => &mut n.collation,
        Node::Var(n) => &mut n.varcollid,
        Node::Const(n) => &mut n.constcollid,
        Node::Param(n) => &mut n.paramcollid,
        Node::FieldSelect(n) => &mut n.resultcollid,
        Node::CoerceToDomainValue(n) => &mut n.collation,
        Node::SetToDefault(n) => &mut n.collation,
        Node::JsonValueExpr(n) => {
            return n.formatted_expr.as_mut().map_or(Ok(()), |e| set_collation(e, collation));
        }
        Node::JsonConstructorExpr(n) => {
            let made_by = n.coercion.as_mut().or(n.func.as_mut());
            return made_by.map_or(Ok(()), |e| set_collation(e, collation));
        }
        Node::GroupingFunc(_)
        | Node::NamedArgExpr(_)
        | Node::ScalarArrayOpExpr(_)
        | Node::BoolExpr(_)
        | Node::SubLink(_)
        | Node::FieldStore(_)
        | Node::ConvertRowtypeExpr(_)
        | Node::RowExpr(_)
        | Node::RowCompareExpr(_)
        | Node::SQLValueFunction(_)
        | Node::XmlExpr(_)
        | Node::JsonIsPredicate(_)
        | Node::JsonBehavior(_)
        | Node::NullTest(_)
        | Node::BooleanTest(_)
        | Node::CurrentOfExpr(_)
        | Node::NextValueExpr(_) => return Ok(()),
        other => {
            return Err(SqlError::internal(format!("unrecognized node type: {}", other.tag())));
        }
    };
    *place = collation;
    Ok(())
}

/// Marks an expression with the collation its function uses.
fn set_input_collation(node: &mut Node, collation: Oid) {
    match node {
        Node::Aggref(n) => n.inputcollid = collation,
        Node::WindowFunc(n) => n.inputcollid = collation,
        Node::FuncExpr(n) => n.inputcollid = collation,
        Node::OpExpr(n) => n.inputcollid = collation,
        Node::DistinctExpr(n) => n.inputcollid = collation,
        Node::NullIfExpr(n) => n.inputcollid = collation,
        Node::ScalarArrayOpExpr(n) => n.inputcollid = collation,
        Node::MinMaxExpr(n) => n.inputcollid = collation,
        _ => {}
    }
}

/// Marks an expression and all it holds with their collations.
pub fn assign_expr_collations(
    s: &mut Session,
    p: &ParseState<'_>,
    node: &mut Node,
) -> SqlResult<()> {
    Assign { s, p }.alone(node)
}

/// Marks some expressions, which can each have its own collation.
pub fn assign_list_collations(
    s: &mut Session,
    p: &ParseState<'_>,
    nodes: &mut [Node],
) -> SqlResult<()> {
    nodes.iter_mut().try_for_each(|node| assign_expr_collations(s, p, node))
}

/// Marks the expressions of a query. The queries it holds were marked when they were made, and so were its set operations.
pub fn assign_query_collations(
    s: &mut Session,
    p: &ParseState<'_>,
    query: &mut Query,
) -> SqlResult<()> {
    for list in [
        &mut query.target_list,
        &mut query.with_check_options,
        &mut query.merge_action_list,
        &mut query.returning_list,
    ] {
        assign_list_collations(s, p, list)?;
    }
    for window in &mut query.window_clause {
        if let Node::WindowClause(window) = window {
            for bound in [&mut window.start_offset, &mut window.end_offset].into_iter().flatten() {
                assign_expr_collations(s, p, bound)?;
            }
        }
    }
    for expr in [
        &mut query.merge_join_condition,
        &mut query.having_qual,
        &mut query.limit_offset,
        &mut query.limit_count,
    ]
    .into_iter()
    .flatten()
    {
        assign_expr_collations(s, p, expr)?;
    }
    let mut seen = Seen::NOTHING;
    let mut assign = Assign { s, p };
    let mut children = Children { assign: &mut assign, seen: &mut seen, failed: None };
    if let Some(on_conflict) = &mut query.on_conflict {
        let _ = on_conflict.visit_mut(&mut children);
    }
    if let Some(error) = children.failed.take() {
        return Err(error);
    }
    *children.seen = Seen::NOTHING;
    if let Some(jointree) = &mut query.jointree {
        let _ = jointree.visit_mut(&mut children);
    }
    children.failed.map_or(Ok(()), Err)
}

/// The collation some expressions of the same type share. When there is none it is an error, or the invalid identifier with
/// `none_ok`.
pub fn select_common_collation(
    s: &mut Session,
    p: &ParseState<'_>,
    nodes: &mut [Node],
    none_ok: bool,
) -> SqlResult<Oid> {
    let mut seen = Seen::NOTHING;
    let mut assign = Assign { s, p };
    assign.list(nodes, &mut seen)?;
    if seen.strength == Strength::Conflict && !none_ok {
        return Err(assign.mismatch(&seen)?);
    }
    Ok(seen.mark())
}
