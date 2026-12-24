//! Translated from `ReplaceVarFromTargetList` of rewrite/rewriteManip.c and the parts of `expandRTE` of parser/parse_relation.c
//! of the reference (see NOTICE) that the planner uses: the expressions of a target list in the place of the columns of a
//! relation.

use teseladb_rel_core::ids::pg_type::RECORDOID;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{
    CoercionForm, Node, Query, RangeTblEntry, ReturningExpr, RowExpr, Var, VarReturningType,
};

use teseladb_rel_parse::analyze::relation::{Expansion, entry_columns};

use super::walk::{Mutate, mutate_children, mutate_query, mutate_query_or_expr};

/// What is known of the relation whose columns go away.
#[derive(Clone, Debug, Default)]
#[allow(missing_docs)]
pub struct Target {
    pub lateral: bool,
    /// The columns of the relation as one row: the names, and the columns with the number of the relation or a null for one
    /// that was dropped.
    pub names: Vec<Node>,
    pub fields: Vec<Node>,
    /// The expression of each column by its number, from 1.
    pub targetlist: Vec<Node>,
    /// The relation a query changes, or 0.
    pub result_relation: i32,
}

/// `expandRTE`: the names of the columns of a relation and the columns, with a null for each one that was dropped.
pub fn expand(
    s: &mut Session,
    rtindex: i32,
    rte: &RangeTblEntry,
) -> SqlResult<(Vec<Node>, Vec<Node>)> {
    let how = Expansion { rtindex, location: -1, dropped: true, ..Expansion::default() };
    let columns = entry_columns(s, rte, how)?;
    Ok(columns.into_iter().map(|(name, column)| (Node::String(name), column)).unzip())
}

/// The column `attno` of a relation, with its type.
pub fn column_of(varno: i32, attno: usize, (of, typmod, collation): (Oid, i32, Oid)) -> Node {
    Var {
        varno,
        varattno: attno as i16,
        vartype: of,
        vartypmod: typmod,
        varcollid: collation,
        varnosyn: varno as u32,
        varattnosyn: attno as i16,
        location: -1,
        ..Var::default()
    }
    .into()
}

/// `ReplaceVarFromTargetList`: the expression of a column, or the row of all of them.
pub fn from_target_list(v: &Var, target: &Target) -> SqlResult<Node> {
    if v.varattno == 0 {
        let is_record = v.vartype == Oid(RECORDOID.0);
        let mut args = Vec::with_capacity(target.fields.len());
        for field in &target.fields {
            args.push(match field {
                Node::Var(field) => {
                    let returning = v.varreturningtype;
                    from_target_list(
                        &Var { varreturningtype: returning, ..(**field).clone() },
                        target,
                    )?
                }
                // Without a type of its own the row has no place for what was dropped.
                _ if is_record => continue,
                other => other.clone(),
            });
        }
        let row = RowExpr {
            args,
            row_typeid: v.vartype,
            row_format: CoercionForm::CoerceImplicitCast,
            colnames: if is_record { target.names.clone() } else { Vec::new() },
            location: v.location,
        };
        return Ok(returning(v.varreturningtype, row.into()));
    }
    let found = target.targetlist.iter().find_map(|node| match node {
        Node::TargetEntry(entry) if entry.resno == v.varattno && !entry.resjunk => {
            Some(entry.expr.clone().unwrap_or_default())
        }
        _ => None,
    });
    let mut new = found.ok_or_else(|| {
        let message =
            format!("could not find replacement targetlist entry for attno {}", v.varattno);
        SqlError::internal(message)
    })?;
    if v.varreturningtype != VarReturningType::VarReturningDefault {
        if target.result_relation == 0 {
            return Err(SqlError::internal(
                "variable returning old/new found outside RETURNING list",
            ));
        }
        set_returning_type(&mut new, target.result_relation, v.varreturningtype)?;
        let is_column = matches!(&new, Node::Var(new)
            if new.varno == target.result_relation && new.varlevelsup == 0);
        if !is_column {
            new = returning(v.varreturningtype, new);
        }
    }
    Ok(new)
}

fn returning(of: VarReturningType, expr: Node) -> Node {
    if of == VarReturningType::VarReturningDefault {
        return expr;
    }
    let retold = of == VarReturningType::VarReturningOld;
    ReturningExpr { retlevelsup: 0, retold, retexpr: Some(expr) }.into()
}

/// `SetVarReturningType`.
fn set_returning_type(node: &mut Node, relation: i32, of: VarReturningType) -> SqlResult<()> {
    struct Set(i32, VarReturningType, u32);
    impl Mutate for Set {
        fn node(&mut self, node: &mut Node) -> SqlResult<()> {
            if let Node::Var(v) = node {
                if v.varno == self.0 && v.varlevelsup == self.2 {
                    v.varreturningtype = self.1;
                }
                return Ok(());
            }
            mutate_children(node, self)
        }

        fn query(&mut self, query: &mut Query) -> SqlResult<()> {
            self.2 += 1;
            let result = mutate_query(query, self, 0);
            self.2 -= 1;
            result
        }
    }
    mutate_query_or_expr(node, &mut Set(relation, of, 0), 0)
}

/// `CombineRangeTables`: the relations of a query after those of another.
pub fn combine_range_tables(to: &mut Query, mut rtable: Vec<Node>, perminfos: Vec<Node>) {
    let offset = to.rteperminfos.len() as u32;
    for node in &mut rtable {
        if let Node::RangeTblEntry(rte) = node
            && rte.perminfoindex > 0
        {
            rte.perminfoindex += offset;
        }
    }
    to.rteperminfos.extend(perminfos);
    to.rtable.extend(rtable);
}
