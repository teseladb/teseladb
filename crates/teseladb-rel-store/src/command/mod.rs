//! The commands that keep the tables in order (FR-012, DP-003): `VACUUM`, `ANALYZE`, `CLUSTER` and `REPACK`. The old
//! versions of the rows are taken away by the ranges, so what is left of these commands is what a client sees: who can run
//! them, on what, the numbers of `pg_class` and the statistics. `REINDEX` is of the crate of the definitions.

mod repack;
#[cfg(test)]
mod tests;
mod vacuum;

use std::rc::Rc;

use teseladb_rel_catalog::acl::{AclResult, class_check};
use teseladb_rel_catalog::lsyscache::get_namespace_name;
use teseladb_rel_catalog::namespace::is_other_temp_namespace;
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::ids::{pg_class, pg_index};
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult, SqlState, states};
use teseladb_rel_nodes::{ACL_MAINTAIN, Node};

use crate::analyze::update_relations;
use crate::online::gather;
use crate::size;
use crate::store::RelStore;
use crate::table::is_system;

/// Runs a command of this crate; `false` when it is of another. `top` is whether the client sent it by itself.
pub fn run(s: &mut Session, command: &Node, text: &str, top: bool) -> SqlResult<bool> {
    match command {
        Node::VacuumStmt(stmt) => vacuum::execute(s, stmt, text, top)?,
        Node::RepackStmt(stmt) => repack::execute(s, stmt, text, top)?,
        _ => return Ok(false),
    }
    Ok(true)
}

fn warning(code: SqlState, text: impl Into<String>) -> SqlError {
    SqlError::message(Severity::Warning, code, text)
}

fn info(s: &mut Session, text: impl Into<String>) {
    s.notice(SqlError::message(Severity::Info, states::SUCCESSFUL_COMPLETION, text));
}

fn unknown_option(command: &str, name: &str) -> SqlError {
    SqlError::new(states::SYNTAX_ERROR, format!("unrecognized {command} option \"{name}\""))
}

/// The names of a list of columns, or `None` for all of them.
fn columns(list: &[Node]) -> Option<Vec<String>> {
    let names = || list.iter().filter_map(Node::as_string).map(str::to_owned).collect();
    (!list.is_empty()).then(names)
}

fn can_maintain(s: &mut Session, table: Oid) -> SqlResult<bool> {
    let user = s.user;
    Ok(class_check(s, table, user, ACL_MAINTAIN)? == AclResult::Ok)
}

/// Whether it is a temporary table of another session.
fn is_of_another(s: &mut Session, rel: &Relation) -> SqlResult<bool> {
    Ok(rel.row.need(pg_class::RELPERSISTENCE)?.as_char()? == pg_class::RELPERSISTENCE_TEMP
        && is_other_temp_namespace(s, rel.namespace)?)
}

fn is_populated(rel: &Relation) -> SqlResult<bool> {
    Ok(rel.kind != pg_class::RELKIND_MATVIEW
        || rel.row.need(pg_class::RELISPOPULATED)?.as_bool()?)
}

/// Puts the loose entries of the indexes of a table in their trees and their runs.
fn gather_indexes(s: &mut Session, rel: &Rc<Relation>) -> SqlResult<()> {
    if is_system(rel) {
        return Ok(());
    }
    // Those that nobody has dropped, without the one that is the rows themselves.
    let open = RelStore::of(s)?.reader(s, rel, None)?.table;
    open.indexes.iter().try_for_each(|index| gather(s, index.oid, Some(1)))
}

/// Fills the indexes of a table again. Nobody else changes it meanwhile.
fn rebuild_indexes(s: &mut Session, rel: &Rc<Relation>, verbose: bool) -> SqlResult<()> {
    if verbose {
        let schema = get_namespace_name(s, rel.namespace)?.unwrap_or_default();
        info(s, format!("repacking \"{schema}.{}\" in physical order", rel.name));
    }
    if is_system(rel) {
        return Ok(());
    }
    let store = s.store();
    for index in &rel.indexes {
        let index = s.relation(*index)?;
        // One that could not be made stays as it was until it is made again: its rows can repeat its key.
        let valid = index.index.as_ref().map(|i| i.row.need(pg_index::INDISVALID)?.as_bool());
        if valid.transpose()?.unwrap_or(false) {
            store.build_index(s, rel, &index)?;
        }
    }
    Ok(())
}

/// Leaves in `pg_class` how much a table and its indexes have.
fn count(s: &mut Session, rel: &Rc<Relation>) -> SqlResult<()> {
    let source = RelStore::of(s)?.source;
    let rows = size::keys(&source, s, rel)? as f64;
    let mut sizes = vec![(rel.oid, rows, Some(!rel.indexes.is_empty()))];
    for oid in &rel.indexes {
        let index = s.relation(*oid)?;
        let whole = index.index.as_ref().is_some_and(|i| i.row.get(pg_index::INDPRED).is_none());
        // How many rows a partial index has is only known by who reads them.
        let known =
            if whole { rows } else { index.row.need(pg_class::RELTUPLES)?.as_f32()?.into() };
        sizes.push((*oid, known, None));
    }
    update_relations(s, &sizes)
}
