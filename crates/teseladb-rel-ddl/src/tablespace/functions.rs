//! Translated from pg_tablespace_databases and pg_tablespace_location of utils/adt/misc.c of the reference (see NOTICE).

use teseladb_rel_catalog::forms::{PgDatabase, PgTablespace};
use teseladb_rel_core::ids::pg_tablespace::{
    self, DEFAULTTABLESPACE_OID as DEFAULT, GLOBALTABLESPACE_OID as GLOBAL,
};
use teseladb_rel_core::{
    Datum, FnCall, Oid, PgFn, Row, Session, Severity, SqlError, SqlResult, states,
};

use super::of_database;
use crate::database::has_relations_in;
use crate::rows::forms;

/// The functions of SQL of the tablespaces.
pub(crate) const FUNCTIONS: &[(&str, PgFn)] =
    &[("pg_tablespace_databases", databases), ("pg_tablespace_location", location)];

/// Where the reference has the tablespaces.
const FOLDER: &str = "pg_tblspc";

fn warning(text: impl Into<String>) -> SqlError {
    SqlError::message(Severity::Warning, states::WARNING, text)
}

fn is_there(s: &mut Session, space: Oid) -> SqlResult<bool> {
    Ok(!forms::<PgTablespace>(s, &[(pg_tablespace::OID, space.into())])?.is_empty())
}

/// The databases with something in a tablespace.
fn databases(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let space = call.arg_oid(0)?;
    let mut rows = Vec::new();
    if space == GLOBAL {
        s.notice(warning("global tablespace never has databases"));
    } else if !is_there(s, space)? {
        s.notice(warning(format!("{space} is not a tablespace OID")));
    } else {
        for database in forms::<PgDatabase>(s, &[])? {
            if database.dattablespace == space || has_relations_in(s, database.oid, space)? {
                rows.push(Row(vec![Some(database.oid.into())]));
            }
        }
    }
    call.state.set.rows = Some(rows);
    call.state.set.done = true;
    Ok(None)
}

/// The folder of a tablespace. Those there are have it in the folder of the cluster, and 0 is that of the database.
fn location(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let space = match call.arg_oid(0)? {
        Oid::INVALID => of_database(s)?,
        space => space,
    };
    if space == DEFAULT || space == GLOBAL {
        return Ok(Some("".into()));
    }
    let folder = format!("{FOLDER}/{space}");
    if !is_there(s, space)? {
        let text = format!("could not stat file \"{folder}\": No such file or directory");
        return Err(SqlError::new(states::UNDEFINED_FILE, text));
    }
    Ok(Some(folder.into()))
}
