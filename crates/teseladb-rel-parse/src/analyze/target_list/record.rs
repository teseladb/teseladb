//! Translated from ExpandRowReference and expandRecordVariable of parser/parse_target.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Attribute, Session, SqlError, SqlResult, TupleDesc};
use teseladb_rel_nodes::typing::describe;
use teseladb_rel_nodes::{
    CommonTableExpr, FieldSelect, Node, RTEKind, RangeTblEntry, TargetEntry, Var,
};

use super::{column_by_number, cte_columns};
use crate::analyze::relation::{Expansion, cte_of_entry, entry_columns, expand_item};
use crate::analyze::result::expr_result_desc;
use crate::analyze::state::ParseState;

/// The columns of a row, with their names.
pub fn expand_row(
    s: &mut Session,
    p: &mut ParseState<'_>,
    row: Node,
) -> SqlResult<Vec<(String, Node)>> {
    let desc = match &row {
        // Those of a table are its columns themselves.
        Node::Var(var) if var.varattno == 0 => {
            let item = p.item_of(var).cloned();
            let item =
                item.ok_or_else(|| SqlError::internal("nsitem not found (internal error)"))?;
            let columns = expand_item(p, &item, var.varlevelsup, var.location)?;
            return Ok(columns.into_iter().map(|(name, var)| (name, var.into())).collect());
        }
        Node::Var(var) if var.vartype == t::RECORDOID => record_desc(s, p, var)?,
        row => expr_result_desc(s, row)?,
    };
    let mut found = Vec::with_capacity(desc.len());
    for (n, column) in desc.attributes.iter().enumerate().filter(|(_, c)| !c.dropped) {
        found.push((column.name.to_string(), field(&row, n, column).into()));
    }
    Ok(found)
}

/// A field of a value of a type of rows, by its place.
pub(crate) fn field(row: &Node, place: usize, column: &Attribute) -> FieldSelect {
    FieldSelect {
        arg: Some(row.clone()),
        fieldnum: i16::try_from(place + 1).unwrap_or(i16::MAX),
        resulttype: column.type_oid,
        resulttypmod: column.type_mod,
        resultcollid: column.collation,
    }
}

/// The range tables a column is looked up in: those of the queries in analysis, or the one of a query that is done with
/// those around it.
#[derive(Clone, Copy)]
enum Scope<'a> {
    Analysis(u32),
    Done(&'a [Node], &'a Scope<'a>),
}

impl<'a> Scope<'a> {
    fn around(self, up: u32) -> Scope<'a> {
        match self {
            Scope::Analysis(base) => Scope::Analysis(base + up),
            Scope::Done(..) if up == 0 => self,
            Scope::Done(_, around) => around.around(up - 1),
        }
    }

    fn entry(self, p: &'a ParseState<'_>, varno: i32, up: u32) -> SqlResult<&'a RangeTblEntry> {
        match self.around(up) {
            Scope::Analysis(up) => p.entry(varno, up),
            Scope::Done(rtable, _) => {
                let place = usize::try_from(varno - 1).ok();
                match place.and_then(|n| rtable.get(n)) {
                    Some(Node::RangeTblEntry(entry)) => Ok(entry),
                    _ => Err(SqlError::internal("a column is of an entry that does not exist")),
                }
            }
        }
    }

    fn cte(
        self,
        p: &'a ParseState<'_>,
        entry: &RangeTblEntry,
        up: u32,
    ) -> SqlResult<&'a CommonTableExpr> {
        match self.around(up + entry.ctelevelsup) {
            Scope::Analysis(level) => {
                // `cte_of_entry` counts the queries of the entry too.
                let ctename = entry.ctename.clone();
                let apart = RangeTblEntry { ctename, ..RangeTblEntry::default() };
                cte_of_entry(p, &apart, level)
            }
            Scope::Done(..) => {
                let name = entry.ctename.as_deref().unwrap_or_default();
                Err(SqlError::internal(format!("could not find CTE \"{name}\"")))
            }
        }
    }
}

/// The columns of a value of type `record`, from where it was made.
pub fn record_desc(s: &mut Session, p: &ParseState<'_>, var: &Var) -> SqlResult<Rc<TupleDesc>> {
    find(s, p, Scope::Analysis(0), var, 0)
}

fn find(
    s: &mut Session,
    p: &ParseState<'_>,
    scope: Scope<'_>,
    var: &Var,
    around: u32,
) -> SqlResult<Rc<TupleDesc>> {
    s.check_stack()?;
    let up = var.varlevelsup + around;
    let entry = scope.entry(p, var.varno, up)?;
    let number = var.varattno;
    if number == 0 {
        let how = Expansion {
            rtindex: var.varno,
            up: 0,
            returning: var.varreturningtype,
            location: var.location,
            dropped: false,
        };
        let mut columns = Vec::new();
        for (name, column) in entry_columns(s, entry, how)? {
            let is = describe(s, &column)?;
            columns.push(Attribute::new(name, is.oid, is.modifier, is.collation));
        }
        return Ok(Rc::new(TupleDesc::new(columns)));
    }
    let name = || entry.eref.as_deref().and_then(|a| a.aliasname.clone()).unwrap_or_default();
    let expr_of = |column: &TargetEntry| column.expr.clone();
    let expr = match entry.rtekind {
        RTEKind::RteSubquery => {
            let query = entry.subquery.as_deref();
            let query = query.ok_or_else(|| SqlError::internal("a subquery is missing"))?;
            let of = || format!("subquery {}", name());
            let column = column_by_number(&query.target_list, number, of)?;
            if let Some(Node::Var(inner)) = &column.expr {
                let around = scope.around(up);
                return find(s, p, Scope::Done(&query.rtable, &around), inner, 0);
            }
            expr_of(column)
        }
        RTEKind::RteJoin => {
            let expr = entry.joinaliasvars.get(number as usize - 1);
            if let Some(Node::Var(inner)) = expr {
                return find(s, p, scope, inner, up);
            }
            expr.cloned()
        }
        RTEKind::RteCte if !entry.self_reference => {
            let cte = scope.cte(p, entry, up)?;
            let of = || format!("CTE {}", name());
            let column = column_by_number(cte_columns(cte)?, number, of)?;
            if let (Some(Node::Var(inner)), Some(Node::Query(query))) =
                (&column.expr, &cte.ctequery)
            {
                let around = scope.around(up + entry.ctelevelsup);
                return find(s, p, Scope::Done(&query.rtable, &around), inner, 0);
            }
            expr_of(column)
        }
        _ => None,
    };
    match expr {
        Some(expr) => expr_result_desc(s, &expr),
        None => expr_result_desc(s, &var.clone().into()),
    }
}
