//! Translated from src/backend/executor/functions.c of the reference (see NOTICE): whether the last statement of a
//! function gives what the function says, and what is added to it for that.

use std::rc::Rc;

use teseladb_rel_core::ids::{pg_proc, pg_type};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, TupleDesc, states};
use teseladb_rel_nodes::hooks::Coercer;
use teseladb_rel_nodes::typing::{describe, expr_type, need};
use teseladb_rel_nodes::{
    Alias, CmdType, CoercionContext, Const, FromExpr, Node, Query, RTEKind, RangeTblEntry,
    RangeTblRef, TargetEntry, Var,
};

use crate::types::format_type;

/// What a function gives back in a call.
#[derive(Clone, Debug)]
pub struct Expected {
    /// The type.
    pub oid: Oid,
    /// The columns, if they are known.
    pub desc: Option<Rc<TupleDesc>>,
    /// `prokind`.
    pub kind: u8,
}

/// A `CALL` inside a function cannot give anything back.
pub fn check_statement(queries: &[Query]) -> SqlResult<()> {
    for query in queries {
        if let Some(Node::CallStmt(call)) = &query.utility_stmt
            && !call.outargs.is_empty()
        {
            let message =
                "calling procedures with output arguments is not supported in SQL functions";
            return Err(SqlError::unsupported(message));
        }
    }
    Ok(())
}

fn mismatch(s: &mut Session, oid: Oid, detail: String) -> SqlResult<SqlError> {
    let of = format_type(s, oid)?;
    let message = format!("return type mismatch in function declared to return {of}");
    Ok(SqlError::new(states::INVALID_FUNCTION_DEFINITION, message).detail(detail))
}

/// The columns of the statement and the ones of a query around it, which is only made if it is needed.
struct Columns {
    /// Whether the statement itself can have its columns changed.
    modifiable: bool,
    upper: Vec<Node>,
    needed: bool,
}

impl Columns {
    fn add(&mut self, expr: Node, name: Option<String>) {
        let resno = self.upper.len() as i16 + 1;
        let entry = TargetEntry { expr: Some(expr), resno, resname: name, ..Default::default() };
        self.upper.push(Node::TargetEntry(Box::new(entry)));
    }

    /// The null that takes the place of a dropped column.
    fn add_dropped(&mut self) {
        let null = Const { consttype: pg_type::INT4OID, consttypmod: -1, ..Const::default() };
        self.add(Node::Const(Box::new(null)), None);
        self.needed = true;
    }

    /// Makes a column be of a type; `false` when there is no way.
    fn coerce(
        &mut self,
        s: &mut Session,
        entry: &mut TargetEntry,
        to: (Oid, i32),
    ) -> SqlResult<bool> {
        let convert = s.slot::<Coercer>().0;
        let how = CoercionContext::CoercionAssignment;
        let column = |s: &mut Session, entry: &TargetEntry| -> SqlResult<Node> {
            let of = describe(s, need(entry.expr.as_ref())?)?;
            Ok(Node::Var(Box::new(Var {
                varno: 1,
                varattno: entry.resno,
                vartype: of.oid,
                vartypmod: of.modifier,
                varcollid: of.collation,
                varnosyn: 1,
                varattnosyn: entry.resno,
                location: -1,
                ..Var::default()
            })))
        };
        if self.modifiable && entry.ressortgroupref == 0 {
            let expr = need(entry.expr.as_ref())?.clone();
            let from = expr_type(s, &expr)?;
            let Some(cast) = convert(s, expr, from, to, how)? else { return Ok(false) };
            entry.expr = Some(cast);
            let var = column(s, entry)?;
            self.add(var, entry.resname.clone());
        } else {
            let var = column(s, entry)?;
            let from = expr_type(s, &var)?;
            let Some(cast) = convert(s, var.clone(), from, to, how)? else { return Ok(false) };
            self.needed |= cast != var;
            self.add(cast, entry.resname.clone());
        }
        Ok(true)
    }
}

/// The place of the query that gives the result among those of a statement.
fn main_query(queries: &[Query]) -> Option<usize> {
    queries.iter().rposition(|q| q.can_set_tag)
}

/// Checks the last statement of a function, and makes its columns be those of the result. Says whether each row of the
/// statement is a whole row of the result; otherwise its only column is the result. With `insert_dropped` the columns that
/// were dropped from the type have a null.
pub fn check_retval(
    s: &mut Session,
    queries: &mut [Query],
    expected: &Expected,
    insert_dropped: bool,
) -> SqlResult<bool> {
    let oid = expected.oid;
    if oid == pg_type::VOIDOID {
        return Ok(false);
    }
    let main = main_query(queries).map(|i| &mut queries[i]);
    let Some(query) = main.filter(|q| match q.command_type {
        CmdType::CmdSelect => true,
        CmdType::CmdInsert | CmdType::CmdUpdate | CmdType::CmdDelete | CmdType::CmdMerge => {
            !q.returning_list.is_empty()
        }
        _ => false,
    }) else {
        return Err(no_result(s, oid)?);
    };
    let is_select = query.command_type == CmdType::CmdSelect;
    let modifiable = !is_select || query.set_operations.is_none();
    let mut columns = Columns { modifiable, upper: Vec::new(), needed: false };
    let list = if is_select { &mut query.target_list } else { &mut query.returning_list };
    let whole = match_columns(s, list, expected, insert_dropped, &mut columns)?;
    if columns.needed {
        wrap(query, columns.upper);
    }
    Ok(whole)
}

/// The error of a function without a statement that gives its result.
pub fn no_result(s: &mut Session, oid: Oid) -> SqlResult<SqlError> {
    let detail =
        "Function's final statement must be SELECT or INSERT/UPDATE/DELETE/MERGE RETURNING.";
    mismatch(s, oid, detail.to_owned())
}

fn entry(node: &mut Node) -> Option<&mut TargetEntry> {
    match node {
        Node::TargetEntry(entry) if !entry.resjunk => Some(entry),
        _ => None,
    }
}

fn match_columns(
    s: &mut Session,
    list: &mut [Node],
    expected: &Expected,
    insert_dropped: bool,
    columns: &mut Columns,
) -> SqlResult<bool> {
    let oid = expected.oid;
    let given = list.iter_mut().filter_map(entry).count();
    let of = s.type_info(oid)?.kind;
    match of {
        pg_type::TYPTYPE_BASE
        | pg_type::TYPTYPE_DOMAIN
        | pg_type::TYPTYPE_ENUM
        | pg_type::TYPTYPE_RANGE
        | pg_type::TYPTYPE_MULTIRANGE => {
            let only = list.iter_mut().filter_map(entry).next();
            let Some(only) = only.filter(|_| given == 1) else {
                let detail = "Final statement must return exactly one column.".to_owned();
                return Err(mismatch(s, oid, detail)?);
            };
            if !columns.coerce(s, only, (oid, -1))? {
                let actual = expr_type(s, need(only.expr.as_ref())?)?;
                let actual = format_type(s, actual)?;
                return Err(mismatch(s, oid, format!("Actual return type is {actual}."))?);
            }
            return Ok(false);
        }
        pg_type::TYPTYPE_COMPOSITE => {}
        _ if oid == pg_type::RECORDOID => {}
        _ => {
            let of = format_type(s, oid)?;
            let message = format!("return type {of} is not supported for SQL functions");
            return Err(SqlError::new(states::INVALID_FUNCTION_DEFINITION, message));
        }
    }
    // The only column can be the whole row.
    if given == 1
        && expected.kind != pg_proc::PROKIND_PROCEDURE
        && let Some(only) = list.iter_mut().filter_map(entry).next()
        && columns.coerce(s, only, (oid, -1))?
    {
        return Ok(false);
    }
    let Some(desc) = &expected.desc else { return Ok(true) };
    let mut wanted = desc.attributes.iter();
    let mut place = 0;
    for entry in list.iter_mut().filter_map(entry) {
        let column = loop {
            let Some(column) = wanted.next() else {
                let detail = "Final statement returns too many columns.".to_owned();
                return Err(mismatch(s, oid, detail)?);
            };
            if !column.dropped {
                break column;
            }
            if insert_dropped {
                columns.add_dropped();
            }
        };
        place += 1;
        if !columns.coerce(s, entry, (column.type_oid, column.type_mod))? {
            let actual = expr_type(s, need(entry.expr.as_ref())?)?;
            let (actual, needed) = (format_type(s, actual)?, format_type(s, column.type_oid)?);
            let detail =
                format!("Final statement returns {actual} instead of {needed} at column {place}.");
            return Err(mismatch(s, oid, detail)?);
        }
    }
    for column in wanted {
        if !column.dropped {
            let detail = "Final statement returns too few columns.".to_owned();
            return Err(mismatch(s, oid, detail)?);
        }
        if insert_dropped {
            columns.add_dropped();
        }
    }
    Ok(true)
}

/// Puts a query around another, with these columns.
fn wrap(query: &mut Query, target_list: Vec<Node>) {
    let inner = std::mem::take(query);
    let colnames = inner.target_list.iter().filter_map(|t| match t {
        Node::TargetEntry(t) if !t.resjunk => {
            Some(Node::string(t.resname.clone().unwrap_or_default()))
        }
        _ => None,
    });
    let alias =
        Alias { aliasname: Some("unnamed_subquery".to_owned()), colnames: colnames.collect() };
    *query = Query {
        command_type: CmdType::CmdSelect,
        query_source: inner.query_source,
        can_set_tag: true,
        has_row_security: inner.has_row_security,
        target_list,
        jointree: Some(Box::new(FromExpr {
            fromlist: vec![Node::RangeTblRef(Box::new(RangeTblRef { rtindex: 1 }))],
            quals: None,
        })),
        ..Query::default()
    };
    query.rtable = vec![Node::RangeTblEntry(Box::new(RangeTblEntry {
        rtekind: RTEKind::RteSubquery,
        subquery: Some(Box::new(inner)),
        eref: Some(Box::new(alias)),
        in_from_cl: true,
        ..RangeTblEntry::default()
    }))];
}
