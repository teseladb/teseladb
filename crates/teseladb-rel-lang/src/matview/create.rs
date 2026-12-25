//! Translated from commands/createas.c of the reference (see NOTICE): a table or a materialized view with the columns of a
//! query.

use std::rc::Rc;

use teseladb_rel_catalog::dependency::check_membership;
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lsyscache::{format_type_be, get_relname_relid, type_is_collatable};
use teseladb_rel_catalog::namespace::range_var_creation_namespace;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::{Oid, Row, Session, Severity, SqlError, SqlResult, TupleDesc, states};
use teseladb_rel_nodes::explain::Explaining;
use teseladb_rel_nodes::pipeline::{Dest, Params, Pipeline};
use teseladb_rel_nodes::typing::describe;
use teseladb_rel_nodes::{
    ColumnDef, CreateStmt, CreateTableAsStmt, ExecuteStmt, IntoClause, Node, Query, TypeName,
};

use super::refresh::set_populated;
use super::{Fill, Refresh, plan_one, refresh_by_oid, run};
use crate::links::Links;
use crate::policy::{Status, status};
use crate::tables::address;

/// What `CREATE TABLE AS` did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Made {
    /// The relation; none if there was one with its name already.
    pub address: ObjectAddress,
    /// How many rows it was filled with, which its tag says; nothing if it was not to be filled.
    pub rows: Option<u64>,
}

/// A column of the query.
struct Column<'a> {
    name: &'a str,
    of: Oid,
    modifier: i32,
    collation: Oid,
}

/// The definitions of the columns, with the names the command gives to the first ones.
fn definitions(s: &mut Session, columns: &[Column<'_>], into: &IntoClause) -> SqlResult<Vec<Node>> {
    let mut names = into.col_names.iter();
    let mut made = Vec::with_capacity(columns.len());
    for column in columns {
        let name = names.next().and_then(Node::as_string).unwrap_or(column.name);
        if !column.collation.is_valid() && type_is_collatable(s, column.of)? {
            let of = format_type_be(s, column.of)?;
            let message =
                format!("no collation was derived for column \"{name}\" with collatable type {of}");
            return Err(SqlError::new(states::INDETERMINATE_COLLATION, message)
                .hint("Use the COLLATE clause to set the collation explicitly."));
        }
        let of = TypeName {
            type_oid: column.of,
            typemod: column.modifier,
            location: -1,
            ..TypeName::default()
        };
        made.push(Node::ColumnDef(Box::new(ColumnDef {
            colname: Some(name.to_owned()),
            type_name: Some(Box::new(of)),
            is_local: true,
            coll_oid: column.collation,
            location: -1,
            ..ColumnDef::default()
        })));
    }
    if names.next().is_some() {
        return Err(SqlError::new(states::SYNTAX_ERROR, "too many column names were specified"));
    }
    Ok(made)
}

/// Makes the relation, and the rule of a materialized view: `create_ctas_internal`.
fn define(s: &mut Session, columns: Vec<Node>, into: &IntoClause) -> SqlResult<Oid> {
    let kind = match into.view_query {
        Some(_) => pg_class::RELKIND_MATVIEW,
        None => pg_class::RELKIND_RELATION,
    };
    let create = CreateStmt {
        relation: into.rel.clone(),
        table_elts: columns,
        options: into.options.clone(),
        oncommit: into.on_commit,
        tablespacename: into.table_space_name.clone(),
        access_method: into.access_method.clone(),
        ..CreateStmt::default()
    };
    let links = *s.slot::<Links>();
    let relation = (links.define_relation)(s, &create, kind)?;
    increment(s)?;
    if let Some(query) = &into.view_query {
        (links.store_view_query)(s, relation, query)?;
        increment(s)?;
    }
    Ok(relation)
}

/// Makes the relation of a query that is not run: `create_ctas_nodata`.
fn define_empty(s: &mut Session, query: &Query, into: &IntoClause) -> SqlResult<Oid> {
    let mut columns = Vec::new();
    for target in &query.target_list {
        let Node::TargetEntry(target) = target else {
            return Err(SqlError::internal(format!("a target list holds a {}", target.tag())));
        };
        let Some(expr) = target.expr.as_ref().filter(|_| !target.resjunk) else { continue };
        let of = describe(s, expr)?;
        columns.push(Column {
            name: target.resname.as_deref().unwrap_or_default(),
            of: of.oid,
            modifier: of.modifier,
            collation: of.collation,
        });
    }
    let columns = definitions(s, &columns, into)?;
    define(s, columns, into)
}

/// Makes the table when it knows the columns, and fills it: the receiver of `CREATE TABLE AS`.
struct Into<'a> {
    into: &'a IntoClause,
    fill: Fill,
}

impl Dest for Into<'_> {
    fn start(&mut self, s: &mut Session, desc: &Rc<TupleDesc>) -> SqlResult<()> {
        let columns: Vec<Column<'_>> = desc
            .attributes
            .iter()
            .map(|a| Column {
                name: &a.name,
                of: a.type_oid,
                modifier: a.type_mod,
                collation: a.collation,
            })
            .collect();
        let columns = definitions(s, &columns, self.into)?;
        self.fill.table = define(s, columns, self.into)?;
        if status(s, self.fill.table, Oid::INVALID, false)? == Status::Enabled {
            return Err(SqlError::unsupported("policies not yet implemented for this command"));
        }
        if self.into.view_query.is_some() && !self.into.skip_data {
            set_populated(s, self.fill.table, true)?;
        }
        Ok(())
    }

    fn row(&mut self, s: &mut Session, row: &Row) -> SqlResult<bool> {
        self.fill.row(s, row)
    }
}

/// What makes the relation of a `CREATE TABLE AS` and takes its rows, for `EXPLAIN`.
pub(crate) fn new_table<'a>(into: &'a IntoClause) -> SqlResult<Box<dyn Dest + 'a>> {
    Ok(Box::new(Into { into, fill: Fill { table: Oid::INVALID } }))
}

/// Whether the relation of a `CREATE TABLE AS` is there already, for `EXPLAIN`.
pub(crate) fn table_exists(s: &mut Session, stmt: &CreateTableAsStmt) -> SqlResult<bool> {
    exists(s, stmt, stmt.into.as_deref().ok_or_else(malformed)?)
}

fn malformed() -> SqlError {
    SqlError::internal("a CREATE TABLE AS is malformed")
}

/// Whether there is a relation with the name of the new one, which is an error without `IF NOT EXISTS`:
/// `CreateTableAsRelExists`.
fn exists(s: &mut Session, stmt: &CreateTableAsStmt, into: &IntoClause) -> SqlResult<bool> {
    let Some(name) = into.rel.as_deref() else {
        return Err(SqlError::internal("a new table has no name"));
    };
    let schema = range_var_creation_namespace(s, name)?;
    let name = name.relname.as_deref().unwrap_or_default();
    let existing = get_relname_relid(s, name, schema)?;
    if !existing.is_valid() {
        return Ok(false);
    }
    let message = format!("relation \"{name}\" already exists");
    if !stmt.if_not_exists {
        return Err(SqlError::new(states::DUPLICATE_TABLE, message));
    }
    check_membership(s, address(existing))?;
    let message = format!("{message}, skipping");
    s.notice(SqlError::message(Severity::Notice, states::DUPLICATE_TABLE, message));
    Ok(true)
}

/// The table of the rows of a prepared statement. Without data only its columns are asked for.
fn from_prepared(
    s: &mut Session,
    execute: &ExecuteStmt,
    params: &Params,
    text: &str,
    into: &IntoClause,
    dest: &mut Into<'_>,
) -> SqlResult<u64> {
    let prepared = s.slot::<Links>().prepared_select;
    let (plan, params) = prepared(s, execute, params, text)?;
    if !into.skip_data {
        return run(s, plan, params, dest);
    }
    let start = s.slot::<Pipeline>().execute;
    let mut execution = start(s, plan, params)?;
    let desc = execution.desc();
    dest.start(s, &desc)?;
    execution.finish(s)?;
    Ok(0)
}

/// `CREATE TABLE AS`, `SELECT INTO` and `CREATE MATERIALIZED VIEW`: `ExecCreateTableAs`.
pub fn create_table_as(
    s: &mut Session,
    stmt: &CreateTableAsStmt,
    params: &Params,
    text: &str,
) -> SqlResult<Made> {
    let into = stmt.into.as_deref().ok_or_else(malformed)?;
    let Some(Node::Query(query)) = &stmt.query else { return Err(malformed()) };
    if exists(s, stmt, into)? {
        return Ok(Made::default());
    }
    let mut dest = Into { into, fill: Fill { table: Oid::INVALID } };
    let mut query = (**query).clone();
    let identify = s.slot::<Explaining>().identify;
    identify(s, &mut query, text)?;
    if let Some(Node::ExecuteStmt(execute)) = &query.utility_stmt {
        let rows = from_prepared(s, execute, params, text, into, &mut dest)?;
        return Ok(Made { address: address(dest.fill.table), rows: Some(rows) });
    }
    if into.view_query.is_some() || into.skip_data {
        // A materialized view is made empty and refreshed, so that its first rows come out as those of any refresh.
        let relation = define_empty(s, &query, into)?;
        let rows = if into.skip_data {
            None
        } else {
            Some(refresh_by_oid(s, relation, Refresh { create: true, ..Refresh::default() })?)
        };
        return Ok(Made { address: address(relation), rows });
    }
    let plan = plan_one(s, query, Some(params.clone()), "CREATE TABLE AS SELECT")?;
    let rows = run(s, plan, params.clone(), &mut dest)?;
    Ok(Made { address: address(dest.fill.table), rows: Some(rows) })
}
