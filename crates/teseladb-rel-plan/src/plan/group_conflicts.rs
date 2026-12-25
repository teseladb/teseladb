//! Translated from `expression_has_grouping_conflict` of optimizer/util/clauses.c and those that call it of the reference (see
//! NOTICE): the conditions that tell apart rows that are the same for the groups, which cannot be looked at before them.

use teseladb_rel_catalog::lsyscache::equality_ops_are_compatible;
use teseladb_rel_core::ids::pg_am;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{CaseExpr, Node, Query, Var};

use crate::info::target::entry;
use crate::path::keys::group_clause;
use crate::path::pushdown::column_equality;
use crate::util::catalog::collation_deterministic;
use crate::util::opfamily::members_of;
use crate::util::walk::{Walk, walk, walk_children};

/// `grouping_conflict_walker`. A column of the groups only goes with a comparison that is the equality of the groups, and with
/// its own collation if two texts that are not the same can be equal in it.
struct Conflict<'a> {
    s: &'a mut Session,
    query: &'a Query,
    /// The relation of the groups, or `None` when the columns are those the query gives.
    group: Option<i32>,
    /// The column that each `WHEN` compares.
    case_var: Option<Var>,
}

impl Conflict<'_> {
    /// The equality a column of the groups is grouped by.
    fn equality(&self, var: &Var) -> SqlResult<Oid> {
        if var.varlevelsup != 0 {
            return Ok(Oid::INVALID);
        }
        let Some(group) = self.group else { return column_equality(self.query, var.varattno) };
        if var.varno != group {
            return Ok(Oid::INVALID);
        }
        let mut place = 0;
        for clause in &self.query.group_clause {
            let clause = group_clause(clause)?;
            let mut entries = self.query.target_list.iter().filter_map(entry);
            if entries.any(|e| e.ressortgroupref == clause.tle_sort_group_ref) {
                place += 1;
                if place == var.varattno {
                    return Ok(clause.eqop);
                }
            }
        }
        let message = format!("could not find GROUP clause for GROUP Var attno {}", var.varattno);
        Err(SqlError::internal(message))
    }

    /// Whether the collation of a column has texts that are equal without being the same.
    fn is_loose(&mut self, var: &Var) -> SqlResult<bool> {
        Ok(var.varcollid.is_valid() && !collation_deterministic(self.s, var.varcollid)?)
    }

    /// A column that is not what a comparison compares.
    fn column(&mut self, var: &Var) -> SqlResult<bool> {
        Ok(self.equality(var)?.is_valid() && self.is_loose(var)?)
    }

    /// `op_is_safe_index_member`.
    fn is_comparison(&mut self, op: Oid) -> SqlResult<bool> {
        let members = members_of(self.s, op)?;
        Ok(members.iter().any(|m| matches!(m.method, pg_am::BTREE_AM_OID | pg_am::HASH_AM_OID)))
    }

    /// `grouping_check_operand`: a side of a comparison, with its operator and its collation.
    fn operand(&mut self, node: &Node, (op, collation): (Oid, Oid)) -> SqlResult<bool> {
        let var = match (without_labels(node), &self.case_var) {
            (Node::Var(var), _) => (**var).clone(),
            (Node::CaseTestExpr(_), Some(var)) => var.clone(),
            _ => return walk(node, self),
        };
        let equality = self.equality(&var)?;
        if !equality.is_valid() {
            return Ok(false);
        }
        Ok(!equality_ops_are_compatible(self.s, op, equality)?
            || collation != var.varcollid && self.is_loose(&var)?)
    }

    fn operands(&mut self, nodes: &[Node], how: (Oid, Oid)) -> SqlResult<bool> {
        for node in nodes {
            if self.operand(node, how)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn any<'n>(&mut self, nodes: impl IntoIterator<Item = &'n Node>) -> SqlResult<bool> {
        for node in nodes {
            if walk(node, self)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The same where a `CaseTestExpr` is another value, or the one of a column.
    fn any_with<'n>(
        &mut self,
        case_var: Option<Var>,
        nodes: impl IntoIterator<Item = &'n Node>,
    ) -> SqlResult<bool> {
        let before = std::mem::replace(&mut self.case_var, case_var);
        let found = self.any(nodes);
        self.case_var = before;
        found
    }

    /// `CASE x WHEN …`, where `x` is compared as each `WHEN` does.
    fn case(&mut self, case: &CaseExpr, arg: &Node) -> SqlResult<bool> {
        let compared = match without_labels(arg) {
            Node::Var(var) => Some((**var).clone()),
            other if walk(other, self)? => return Ok(true),
            _ => None,
        };
        let whens = || {
            case.args.iter().filter_map(|when| match when {
                Node::CaseWhen(when) => Some(when),
                _ => None,
            })
        };
        Ok(self.any_with(compared, whens().filter_map(|when| when.expr.as_ref()))?
            || self.any(whens().filter_map(|when| when.result.as_ref()).chain(&case.defresult))?)
    }
}

fn without_labels(node: &Node) -> &Node {
    match node {
        Node::RelabelType(e) => e.arg.as_ref().map_or(node, without_labels),
        _ => node,
    }
}

impl Walk for Conflict<'_> {
    fn node(&mut self, node: &Node) -> SqlResult<bool> {
        match node {
            Node::Var(var) => self.column(var),
            Node::OpExpr(e) if self.is_comparison(e.opno)? => {
                self.operands(&e.args, (e.opno, e.inputcollid))
            }
            Node::ScalarArrayOpExpr(e) if self.is_comparison(e.opno)? => {
                self.operands(&e.args, (e.opno, e.inputcollid))
            }
            Node::RowCompareExpr(e) => {
                let how = e.opnos.iter().zip(&e.inputcollids);
                for ((left, right), how) in e.largs.iter().zip(&e.rargs).zip(how) {
                    let (Node::OidItem(op), Node::OidItem(collation)) = how else { continue };
                    let how = (*op, *collation);
                    if self.operand(left, how)? || self.operand(right, how)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Node::CaseTestExpr(_) => match self.case_var.clone() {
                Some(var) => self.column(&var),
                None => Ok(false),
            },
            // What each element or the whole is converted from is not a column.
            Node::ArrayCoerceExpr(e) => Ok(self.any(&e.arg)? || self.any_with(None, &e.elemexpr)?),
            Node::JsonConstructorExpr(e) => {
                Ok(self.any(e.args.iter().chain(&e.func))? || self.any_with(None, &e.coercion)?)
            }
            Node::CaseExpr(e) => match &e.arg {
                Some(arg) => self.case(e, arg),
                None => walk_children(node, self),
            },
            _ => walk_children(node, self),
        }
    }
}

/// `find_having_conflicts`: the conditions of `HAVING` that have to look at the groups for how they compare, by their place.
pub fn having_conflicts(s: &mut Session, query: &Query, group: i32) -> SqlResult<Vec<bool>> {
    let Some(Node::List(quals)) = &query.having_qual else { return Ok(Vec::new()) };
    let mut conflicts = Vec::with_capacity(quals.len());
    for qual in quals {
        let mut conflict = Conflict { s, query, group: Some(group), case_var: None };
        conflicts.push(walk(qual, &mut conflict)?);
    }
    Ok(conflicts)
}

/// Whether a condition on what a subquery gives can tell apart two rows that are the same for it.
pub fn subquery_conflict(s: &mut Session, query: &Query, qual: &Node) -> SqlResult<bool> {
    walk(qual, &mut Conflict { s, query, group: None, case_var: None })
}
