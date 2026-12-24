//! Translated from ReplaceVarsFromTargetList and replace_rte_variables of rewrite/rewriteManip.c of the reference (see
//! NOTICE): the columns of an entry, changed for the expressions of a list.

use teseladb_rel_core::ids::pg_type::RECORDOID;
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    CoercionForm, Flow, Node, Query, RangeTblEntry, ReturningExpr, RowExpr, Var, VarReturningType,
    Visit, VisitorMut,
};

use super::manip::{column_numbered, has_multiexpr, has_sublink, increment_levels, set_returning};
use crate::analyze::coerce::coerce_null_to_domain;
use crate::analyze::relation::{Expansion, entry_columns};
use crate::analyze::walk::parts_mut;

/// What a column that is not in the list becomes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Missing {
    /// An error.
    Error,
    /// The same column of another entry.
    Entry(i32),
    /// A null.
    Null,
}

/// The columns of an entry and what goes in their place.
#[derive(Clone, Copy, Debug)]
pub struct Replacement<'a> {
    /// The number of the entry.
    pub varno: i32,
    /// The entry.
    pub entry: &'a RangeTblEntry,
    /// The expressions, `TargetEntry` nodes with the number of the column.
    pub list: &'a [Node],
    /// The table the query changes, whose old and new rows `RETURNING` can name.
    pub result: i32,
    /// What a column that is not there becomes.
    pub missing: Missing,
}

/// `ReplaceVarFromTargetList`: what goes in the place of a column.
fn replacement(s: &mut Session, var: &Var, how: &Replacement<'_>) -> SqlResult<Node> {
    let returning = var.varreturningtype;
    let is_default = returning == VarReturningType::VarReturningDefault;
    let of_row = |expr: Node| -> Node {
        let retold = returning == VarReturningType::VarReturningOld;
        ReturningExpr { retlevelsup: 0, retold, retexpr: Some(expr) }.into()
    };
    if var.varattno == 0 {
        let is_record = var.vartype == RECORDOID;
        let how_expanded = Expansion {
            rtindex: var.varno,
            up: 0,
            returning,
            location: var.location,
            dropped: !is_record,
        };
        let columns = entry_columns(s, how.entry, how_expanded)?;
        let mut row = RowExpr {
            args: Vec::with_capacity(columns.len()),
            row_typeid: var.vartype,
            row_format: CoercionForm::CoerceImplicitCast,
            colnames: Vec::new(),
            location: var.location,
        };
        for (name, field) in columns {
            if is_record {
                row.colnames.push(Node::string(name));
            }
            row.args.push(match field {
                Node::Var(field) => replacement(s, &field, how)?,
                field => field,
            });
        }
        let row = row.into();
        return Ok(if is_default { row } else { of_row(row) });
    }
    let Some(column) = column_numbered(how.list, var.varattno).filter(|c| !c.resjunk) else {
        return match how.missing {
            Missing::Error => {
                let number = var.varattno;
                let message =
                    format!("could not find replacement targetlist entry for attno {number}");
                Err(SqlError::internal(message))
            }
            Missing::Entry(varno) => Ok(Var { varno, varlevelsup: 0, ..var.clone() }.into()),
            Missing::Null => coerce_null_to_domain(s, var.vartype, var.vartypmod, var.varcollid),
        };
    };
    let mut node = column.expr.clone().unwrap_or(Node::Null);
    if has_multiexpr(&node) {
        return Err(SqlError::new(
            states::FEATURE_NOT_SUPPORTED,
            "NEW variables in ON UPDATE rules cannot reference columns that are part of a multiple assignment in the subject UPDATE command",
        ));
    }
    if is_default {
        return Ok(node);
    }
    if how.result == 0 {
        let message = "variable returning old/new found outside RETURNING list";
        return Err(SqlError::internal(message));
    }
    set_returning(&mut node, how.result, returning);
    let is_own = matches!(&node, Node::Var(v) if v.varno == how.result && v.varlevelsup == 0);
    Ok(if is_own { node } else { of_row(node) })
}

struct Replace<'a, 'b> {
    s: &'a mut Session,
    how: &'a Replacement<'b>,
    level: u32,
    inserted: bool,
    error: Option<SqlError>,
}

impl VisitorMut for Replace<'_, '_> {
    fn node(&mut self, node: &mut Node) -> Flow {
        let Node::Var(var) = node else { return node.visit_children_mut(self) };
        if var.varno != self.how.varno || var.varlevelsup != self.level {
            return Flow::Continue(());
        }
        let mut new = replacement(self.s, var, self.how);
        if let Ok(new) = &mut new
            && self.level > 0
            && let Err(error) = increment_levels(new, self.level, 0)
        {
            self.error = Some(error);
            return Flow::Break(());
        }
        match new {
            Ok(new) => {
                self.inserted = self.inserted || has_sublink(&new);
                *node = new;
                Flow::Continue(())
            }
            Err(error) => {
                self.error = Some(error);
                Flow::Break(())
            }
        }
    }

    fn enter_query(&mut self, query: &mut Query) -> std::ops::ControlFlow<(), bool> {
        self.level += 1;
        let before = std::mem::replace(&mut self.inserted, query.has_sub_links);
        let flow = parts_mut(query, self);
        query.has_sub_links |= self.inserted;
        self.inserted = before;
        self.level -= 1;
        flow?;
        std::ops::ControlFlow::Continue(false)
    }
}

/// Replaces the columns of an entry in an expression. `has_sub_links` says whether what holds it has subqueries, and is set
/// when some are put in.
pub fn replace_vars(
    s: &mut Session,
    tree: &mut impl Visit,
    how: &Replacement<'_>,
    has_sub_links: &mut bool,
) -> SqlResult<()> {
    let mut replace = Replace { s, how, level: 0, inserted: *has_sub_links, error: None };
    let _ = tree.visit_mut(&mut replace);
    *has_sub_links |= replace.inserted;
    replace.error.map_or(Ok(()), Err)
}

/// The same in all a query holds.
pub fn replace_vars_of_query(
    s: &mut Session,
    query: &mut Query,
    how: &Replacement<'_>,
) -> SqlResult<()> {
    let mut replace = Replace { s, how, level: 0, inserted: query.has_sub_links, error: None };
    let _ = parts_mut(query, &mut replace);
    query.has_sub_links |= replace.inserted;
    replace.error.map_or(Ok(()), Err)
}
