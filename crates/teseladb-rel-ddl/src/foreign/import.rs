//! `IMPORT FOREIGN SCHEMA`.

use teseladb_rel_catalog::foreign::{self, server_oid};
use teseladb_rel_catalog::lsyscache::get_function;
use teseladb_rel_catalog::namespace::lookup_creation_namespace;
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::foreign_import::{SchemaImports, is_asked};
use teseladb_rel_nodes::{ImportForeignSchemaStmt, Node};

use super::{can_use_server, word};
use crate::utility::run_inner;

/// Makes the tables the wrapper of a server says it has: `ImportForeignSchema`.
pub(crate) fn import_schema(s: &mut Session, stmt: &ImportForeignSchemaStmt) -> SqlResult<()> {
    let server = server_oid(s, word(stmt.server_name.as_ref()), false)?;
    let server = foreign::server(s, server)?;
    can_use_server(s, server.oid, &server.name)?;
    lookup_creation_namespace(s, word(stmt.local_schema.as_ref()))?;
    let wrapper = foreign::wrapper(s, server.wrapper)?;
    if !wrapper.handler.is_valid() {
        let text = format!("foreign-data wrapper \"{}\" has no handler", wrapper.name);
        return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, text));
    }
    let handler = get_function(s, wrapper.handler)?.prosrc;
    let import = s.slot::<SchemaImports>().of(&handler).ok_or_else(|| {
        let what = "does not support IMPORT FOREIGN SCHEMA";
        let text = format!("foreign-data wrapper \"{}\" {what}", wrapper.name);
        SqlError::new(states::FDW_NO_SCHEMAS, text)
    })?;
    for command in import(s, stmt, server.oid)? {
        run_command(s, stmt, &wrapper.name, &command)?;
    }
    Ok(())
}

/// An error of a command nobody wrote is shown with it.
fn within(mut error: SqlError, command: &str, table: Option<&str>) -> SqlError {
    if let Some(position) = error.fields.position.take() {
        error.fields.internal_position = Some(position);
        error.fields.internal_query = Some(command.to_owned());
    }
    match table {
        Some(table) => error.within(format!("importing foreign table \"{table}\"")),
        None => error,
    }
}

fn run_command(
    s: &mut Session,
    stmt: &ImportForeignSchemaStmt,
    wrapper: &str,
    command: &str,
) -> SqlResult<()> {
    let parsed = teseladb_rel_parse::parse(s, command).map_err(|e| within(e, command, None))?;
    for raw in parsed {
        let Some(Node::CreateForeignTableStmt(mut table)) = raw.stmt else {
            let tag = raw.stmt.as_ref().map_or("nothing", Node::tag);
            let what = "returned incorrect statement type";
            return Err(SqlError::internal(format!(
                "foreign-data wrapper \"{wrapper}\" {what} {tag}"
            )));
        };
        let Some(relation) = &mut table.base.relation else {
            return Err(SqlError::internal("a table has no name"));
        };
        let name = word(relation.relname.as_ref()).to_owned();
        if !is_asked(stmt, &name) {
            continue;
        }
        relation.schemaname.clone_from(&stmt.local_schema);
        run_inner(s, Node::CreateForeignTableStmt(table), command)
            .map_err(|e| within(e, command, Some(&name)))?;
    }
    Ok(())
}
