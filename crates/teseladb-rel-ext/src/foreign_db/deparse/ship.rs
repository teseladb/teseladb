//! Which expressions the other server works out with the same result.

use teseladb_rel_core::ids::pg_collation::DEFAULT_COLLATION_OID;
use teseladb_rel_core::ids::{
    pg_authid, pg_class, pg_collation, pg_database, pg_namespace, pg_operator, pg_opfamily,
    pg_proc, pg_ts_config, pg_ts_dict, pg_type,
};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{AggSplit, Aggref, CaseExpr, Const, Node, ParamKind, Var};
use teseladb_rel_parse::analyze::build::strip_implicit_coercions;
use teseladb_rel_plan::info::clause::PathKey;
use teseladb_rel_plan::info::rel::RelKind;
use teseladb_rel_plan::info::target::entry;
use teseladb_rel_plan::info::{EcId, EmId, Planner, RelId, Relids, RinfoId, RootId};
use teseladb_rel_plan::path::equivclass::members_for;
use teseladb_rel_plan::util::clauses::contain_mutable_functions;
use teseladb_rel_plan::util::expr::expr_type;
use teseladb_rel_plan::util::typcache::type_ops;

use super::super::info::{info, scanned};
use super::super::shippable::Shippable;

/// `ctid`.
pub(super) const ROW_ID: i16 = -1;
/// `FirstNormalObjectId`.
const FIRST_NORMAL: u32 = 16_384;

/// Where the collation of an expression comes from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum From {
    /// It has none, or it is the default one and no column gave it.
    #[default]
    Nowhere,
    /// A column of the other server.
    There,
    /// Something else.
    Here,
}

/// The collation of an expression and where it comes from.
#[derive(Clone, Copy, Debug, Default)]
struct Collated {
    collation: Oid,
    from: From,
}

impl Collated {
    /// Of a value of this side.
    fn local(collation: Oid) -> Collated {
        let plain = !collation.is_valid() || collation == DEFAULT_COLLATION_OID;
        Collated { collation, from: if plain { From::Nowhere } else { From::Here } }
    }

    /// Of what a function gives from arguments with this collation.
    fn result(self, collation: Oid) -> Collated {
        if collation.is_valid() && self.from == From::There && collation == self.collation {
            return self;
        }
        Collated::local(collation)
    }

    /// Whether something that compares by a collation can be done there with these arguments.
    fn compares(self, by: Oid) -> bool {
        !by.is_valid() || (self.from == From::There && by == self.collation)
    }

    /// Adds the collation of another part.
    fn merge(&mut self, one: Collated) {
        if one.from > self.from {
            *self = one;
            return;
        }
        if one.from < self.from || self.from != From::There || one.collation == self.collation {
            return;
        }
        if self.collation == DEFAULT_COLLATION_OID {
            // Any other is stronger than the default one.
            self.collation = one.collation;
        } else if one.collation != DEFAULT_COLLATION_OID {
            // There is no telling which one it is. What is above may not mind.
            self.from = From::Here;
        }
    }
}

/// `foreign_expr_walker`.
struct Walker<'a> {
    s: &'a mut Session,
    /// The tables that are read there.
    relids: &'a Relids,
    /// Whether the relation is a step above the joins, where aggregates can be.
    is_upper: bool,
    shippable: &'a Shippable,
}

impl Walker<'_> {
    fn has(&mut self, catalog: Oid, object: Oid) -> SqlResult<bool> {
        self.shippable.has(self.s, catalog, object)
    }

    fn list<'a>(
        &mut self,
        nodes: impl IntoIterator<Item = &'a Node>,
        outer: &mut Collated,
        case: Option<Collated>,
    ) -> SqlResult<bool> {
        for node in nodes {
            if !self.node(node, outer, case)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Looks at the arguments; `None` when they cannot be sent.
    fn inner<'a>(
        &mut self,
        nodes: impl IntoIterator<Item = &'a Node>,
        case: Option<Collated>,
    ) -> SqlResult<Option<Collated>> {
        let mut inner = Collated::default();
        Ok(self.list(nodes, &mut inner, case)?.then_some(inner))
    }

    fn constant(&mut self, c: &Const) -> SqlResult<bool> {
        let Some(value) = &c.constvalue else { return Ok(true) };
        let catalog = match c.consttype {
            pg_type::REGPROCOID | pg_type::REGPROCEDUREOID => pg_proc::PROCEDURE_RELATION_ID,
            pg_type::REGOPEROID | pg_type::REGOPERATOROID => pg_operator::OPERATOR_RELATION_ID,
            pg_type::REGCLASSOID => pg_class::RELATION_RELATION_ID,
            pg_type::REGTYPEOID => pg_type::TYPE_RELATION_ID,
            pg_type::REGCOLLATIONOID => pg_collation::COLLATION_RELATION_ID,
            pg_type::REGCONFIGOID => pg_ts_config::TSCONFIG_RELATION_ID,
            pg_type::REGDICTIONARYOID => pg_ts_dict::TSDICTIONARY_RELATION_ID,
            pg_type::REGNAMESPACEOID => pg_namespace::NAMESPACE_RELATION_ID,
            pg_type::REGROLEOID => pg_authid::AUTH_ID_RELATION_ID,
            pg_type::REGDATABASEOID => pg_database::DATABASE_RELATION_ID,
            _ => return Ok(true),
        };
        let object = value.as_oid()?;
        // The configurations and the dictionaries of a new database are in every server.
        let is_of_search = matches!(c.consttype, pg_type::REGCONFIGOID | pg_type::REGDICTIONARYOID);
        Ok((is_of_search && object.0 < FIRST_NORMAL) || self.has(catalog, object)?)
    }

    fn column(&self, var: &Var) -> Option<Collated> {
        let is_there = usize::try_from(var.varno).is_ok_and(|n| self.relids.contains(n));
        if !is_there || var.varlevelsup != 0 {
            return Some(Collated::local(var.varcollid));
        }
        // The other columns of the system have other values there.
        if var.varattno < 0 && var.varattno != ROW_ID {
            return None;
        }
        let from = if var.varcollid.is_valid() { From::There } else { From::Nowhere };
        Some(Collated { collation: var.varcollid, from })
    }

    fn case(&mut self, e: &CaseExpr, case: Option<Collated>) -> SqlResult<Option<Collated>> {
        let Some(arg) = self.inner(&e.arg, case)? else { return Ok(None) };
        let mut inner = Collated::default();
        for when in &e.args {
            let Node::CaseWhen(when) = when else { return Ok(None) };
            if e.arg.is_some() && !when.expr.as_ref().is_some_and(compares_the_argument) {
                return Ok(None);
            }
            // What the condition is of does not matter to the result.
            if self.inner(&when.expr, Some(arg))?.is_none()
                || !self.list(&when.result, &mut inner, case)?
            {
                return Ok(None);
            }
        }
        if !self.list(&e.defresult, &mut inner, case)? {
            return Ok(None);
        }
        Ok(Some(inner.result(e.casecollid)))
    }

    fn aggregate(&mut self, e: &Aggref, case: Option<Collated>) -> SqlResult<Option<Collated>> {
        if !self.is_upper
            || e.aggsplit != AggSplit::AggsplitSimple
            || !self.has(pg_proc::PROCEDURE_RELATION_ID, e.aggfnoid)?
        {
            return Ok(None);
        }
        // The direct arguments, the order and the distinct ones are all among them.
        let args = e.args.iter().filter_map(|a| entry(a).map_or(Some(a), |t| t.expr.as_ref()));
        let mut inner = Collated::default();
        if !self.list(args, &mut inner, case)? {
            return Ok(None);
        }
        for clause in &e.aggorder {
            let Node::SortGroupClause(clause) = clause else { return Ok(None) };
            let sorted = sorted_by(clause.tle_sort_group_ref, &e.args)?;
            let type_oid = expr_type(self.s, sorted)?;
            let ops = type_ops(self.s, type_oid)?;
            if clause.sortop != ops.lt
                && clause.sortop != ops.gt
                && !self.has(pg_operator::OPERATOR_RELATION_ID, clause.sortop)?
            {
                return Ok(None);
            }
        }
        if !self.list(&e.aggfilter, &mut inner, case)? || !inner.compares(e.inputcollid) {
            return Ok(None);
        }
        Ok(Some(inner.result(e.aggcollid)))
    }

    /// The collation of an expression, or `None` when it cannot be sent.
    fn collated(&mut self, node: &Node, case: Option<Collated>) -> SqlResult<Option<Collated>> {
        const FUNCTIONS: Oid = pg_proc::PROCEDURE_RELATION_ID;
        const OPERATORS: Oid = pg_operator::OPERATOR_RELATION_ID;
        // What is called or compared, by which collation, and the collation of its result.
        let (catalog, object, args, by, result) = match node {
            Node::Var(v) => return Ok(self.column(v)),
            Node::Const(c) => {
                return Ok(self.constant(c)?.then(|| Collated::local(c.constcollid)));
            }
            Node::Param(p) if p.paramkind == ParamKind::ParamMultiexpr => return Ok(None),
            Node::Param(p) => return Ok(Some(Collated::local(p.paramcollid))),
            Node::SubscriptingRef(r) => {
                if r.refassgnexpr.is_some()
                    || self.inner(&r.refupperindexpr, case)?.is_none()
                    || self.inner(&r.reflowerindexpr, case)?.is_none()
                {
                    return Ok(None);
                }
                return Ok(self.inner(&r.refexpr, case)?.map(|i| i.result(r.refcollid)));
            }
            Node::RelabelType(r) => {
                return Ok(self.inner(&r.arg, case)?.map(|i| i.result(r.resultcollid)));
            }
            Node::ArrayCoerceExpr(e) => {
                // Any other conversion of the elements could be another one there.
                if !matches!(e.elemexpr, Some(Node::RelabelType(_) | Node::CaseTestExpr(_))) {
                    return Ok(None);
                }
                return Ok(self.inner(&e.arg, case)?.map(|i| i.result(e.resultcollid)));
            }
            Node::BoolExpr(b) => {
                return Ok(self.inner(&b.args, case)?.map(|_| Collated::default()));
            }
            Node::NullTest(n) => {
                return Ok(self.inner(&n.arg, case)?.map(|_| Collated::default()));
            }
            Node::CaseExpr(e) => return self.case(e, case),
            Node::CaseTestExpr(c) => return Ok(case.map(|arg| arg.result(c.collation))),
            Node::ArrayExpr(a) => {
                return Ok(self.inner(&a.elements, case)?.map(|i| i.result(a.array_collid)));
            }
            Node::Aggref(e) => return self.aggregate(e, case),
            Node::FuncExpr(e) => (FUNCTIONS, e.funcid, &e.args, e.inputcollid, e.funccollid),
            Node::OpExpr(e) => (OPERATORS, e.opno, &e.args, e.inputcollid, e.opcollid),
            Node::DistinctExpr(e) => (OPERATORS, e.opno, &e.args, e.inputcollid, e.opcollid),
            Node::ScalarArrayOpExpr(e) => (OPERATORS, e.opno, &e.args, e.inputcollid, Oid::INVALID),
            _ => return Ok(None),
        };
        if !self.has(catalog, object)? {
            return Ok(None);
        }
        let inner = self.inner(args, case)?.filter(|inner| inner.compares(by));
        Ok(inner.map(|inner| inner.result(result)))
    }

    fn node(
        &mut self,
        node: &Node,
        outer: &mut Collated,
        case: Option<Collated>,
    ) -> SqlResult<bool> {
        match node {
            Node::Null => return Ok(true),
            Node::List(nodes) => {
                let Some(inner) = self.inner(nodes, case)? else { return Ok(false) };
                outer.merge(inner);
                return Ok(true);
            }
            _ => {}
        }
        let Some(collated) = self.collated(node, case)? else { return Ok(false) };
        let type_oid = expr_type(self.s, node)?;
        if !self.has(pg_type::TYPE_RELATION_ID, type_oid)? {
            return Ok(false);
        }
        outer.merge(collated);
        Ok(true)
    }
}

/// Whether the condition of a `WHEN` is still the argument of the `CASE` compared with something: the planner can have
/// changed it for anything.
fn compares_the_argument(condition: &Node) -> bool {
    let Node::OpExpr(e) = condition else { return false };
    let [left, _] = &e.args[..] else { return false };
    matches!(strip_implicit_coercions(left), Node::CaseTestExpr(_))
}

/// `get_sortgroupref_tle`: the expression of a list that a clause names.
pub(super) fn sorted_by(reference: u32, list: &[Node]) -> SqlResult<&Node> {
    let mut entries = list.iter().filter_map(entry);
    let found = entries.find(|e| e.ressortgroupref == reference);
    found
        .and_then(|e| e.expr.as_ref())
        .ok_or_else(|| SqlError::internal("ORDER/GROUP BY expression not found in targetlist"))
}

/// `is_foreign_expr`: whether an expression can be worked out there.
pub fn is_safe(p: &mut Planner<'_>, rel: RelId, expr: &Node) -> SqlResult<bool> {
    let (kept, relids) = (info(p, rel)?, scanned(p, rel)?);
    let is_upper = p.st[rel].kind == RelKind::Upper;
    let mut walker = Walker { s: p.s, relids: &relids, is_upper, shippable: &kept.shippable };
    let mut all = Collated::default();
    if !walker.node(expr, &mut all, None)? || all.from == From::Here {
        return Ok(false);
    }
    // What can change between two calls could be something else there. It is the last thing looked at because it is the
    // one that takes the most.
    Ok(!contain_mutable_functions(p.s, expr)?)
}

/// `classifyConditions`: the conditions that can be looked at there, and those that cannot.
pub fn classify(
    p: &mut Planner<'_>,
    rel: RelId,
    conditions: &[RinfoId],
) -> SqlResult<(Vec<RinfoId>, Vec<RinfoId>)> {
    let (mut there, mut here) = (Vec::new(), Vec::new());
    for rinfo in conditions {
        let clause = p.st[*rinfo].clause.clone();
        let list = if is_safe(p, rel, &clause)? { &mut there } else { &mut here };
        list.push(*rinfo);
    }
    Ok((there, here))
}

/// `is_foreign_param`: whether an expression is a value that this side has to send.
pub fn is_param(p: &Planner<'_>, rel: RelId, expr: &Node) -> SqlResult<bool> {
    Ok(match expr {
        Node::Param(_) => true,
        Node::Var(v) => !is_column_of(v, &scanned(p, rel)?),
        _ => false,
    })
}

/// Whether a column is of one of some tables of this level.
pub(super) fn is_column_of(var: &Var, relids: &Relids) -> bool {
    var.varlevelsup == 0 && usize::try_from(var.varno).is_ok_and(|n| relids.contains(n))
}

/// `is_foreign_pathkey`: whether the rows can be ordered there by a key.
pub fn is_pathkey(p: &mut Planner<'_>, rel: RelId, key: &PathKey) -> SqlResult<bool> {
    if p.st[key.ec].has_volatile {
        return Ok(false);
    }
    let kept = info(p, rel)?;
    Ok(kept.shippable.has(p.s, pg_opfamily::OPERATOR_FAMILY_RELATION_ID, key.opfamily)?
        && find_member(p, key.ec, rel)?.is_some())
}

/// `find_em_for_rel`: an expression of a class that uses only columns of a relation and can be worked out there.
pub fn find_member(p: &mut Planner<'_>, ec: EcId, rel: RelId) -> SqlResult<Option<EmId>> {
    let kept = info(p, rel)?;
    let relids = p.st[rel].relids.clone();
    for id in members_for(p, ec, &relids) {
        let member = &p.st[id];
        // One without columns is of no use to order.
        if member.relids.is_empty()
            || !member.relids.is_subset(&relids)
            || member.relids.overlaps(&kept.hidden_subquery_rels)
        {
            continue;
        }
        let expr = member.expr.clone();
        if is_safe(p, rel, &expr)? {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

fn without_relabel(mut node: &Node) -> &Node {
    while let Node::RelabelType(r) = node {
        let Some(arg) = &r.arg else { break };
        node = arg;
    }
    node
}

/// `find_em_for_rel_target`: the same among what the relation gives to be ordered by.
pub fn find_member_of_target(
    p: &mut Planner<'_>,
    root: RootId,
    ec: EcId,
    rel: RelId,
) -> SqlResult<Option<EmId>> {
    let target = p.st[rel].reltarget.clone();
    for (at, expr) in target.exprs.iter().enumerate() {
        let reference = target.sortgroupref(at);
        let sorts =
            |c: &Node| matches!(c, Node::SortGroupClause(c) if c.tle_sort_group_ref == reference);
        if reference == 0 || !p.st[root].parse.sort_clause.iter().any(sorts) {
            continue;
        }
        let expr = without_relabel(expr);
        for id in p.st[ec].members.clone() {
            let member = &p.st[id];
            if member.is_const || without_relabel(&member.expr) != expr {
                continue;
            }
            let whole = member.expr.clone();
            if is_safe(p, rel, &whole)? {
                return Ok(Some(id));
            }
        }
    }
    Ok(None)
}
