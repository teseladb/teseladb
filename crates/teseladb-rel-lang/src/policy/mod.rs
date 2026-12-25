//! Translated from commands/policy.c, rewrite/rowsecurity.c, utils/misc/rls.c and the row security of commands/tablecmds.c of
//! the reference (see NOTICE): the policies of the tables, by command and by role, and what they add to a query (037 FR-007).

mod apply;
mod define;
#[cfg(test)]
mod tests;

pub use apply::{Status, secure, status};
pub use define::{alter, create, remove, remove_role, rename};

use teseladb_rel_catalog::describe::regtypes::string_to_names;
use teseladb_rel_catalog::forms::{Form, PgClass, PgPolicy};
use teseladb_rel_catalog::lsyscache::get_rel_name;
use teseladb_rel_catalog::namespace::{Lookup, range_var, range_var_relid};
use teseladb_rel_core::ids::pg_policy;
use teseladb_rel_core::relation::Relation;
use teseladb_rel_core::{CacheId, Datum, FnCall, Oid, PgFn, Session, SqlError, SqlResult, states};

/// `ACL_ID_PUBLIC`, the role of a policy for everybody.
pub const PUBLIC: Oid = Oid::INVALID;

/// The command a policy is for, as `polcmd` has it.
mod command {
    pub const ALL: u8 = b'*';
    pub const SELECT: u8 = b'r';
    pub const INSERT: u8 = b'a';
    pub const UPDATE: u8 = b'w';
    pub const DELETE: u8 = b'd';
}

/// The functions about the policies.
pub const FUNCTIONS: &[(&str, PgFn)] = &[
    ("row_security_active", row_security_active),
    ("row_security_active_name", row_security_active_name),
];

/// The policies of a table, in the order of their names.
pub fn policies(s: &mut Session, table: Oid) -> SqlResult<Vec<PgPolicy>> {
    let filter = [(pg_policy::POLRELID, table.into())];
    let rows = s.catalog().known(s, PgPolicy::CATALOG, &filter)?;
    let mut found = rows.iter().map(|r| PgPolicy::of(r)).collect::<SqlResult<Vec<_>>>()?;
    found.sort_by(|a, b| a.polname.cmp(&b.polname));
    Ok(found)
}

fn named(s: &mut Session, table: Oid, name: &str) -> SqlResult<Option<PgPolicy>> {
    Ok(policies(s, table)?.into_iter().find(|p| p.polname == name))
}

fn no_such(name: &str, table: &str) -> SqlError {
    let message = format!("policy \"{name}\" for table \"{table}\" does not exist");
    SqlError::new(states::UNDEFINED_OBJECT, message)
}

/// The policy of a table with a name. The invalid identifier if there is none and it may be missing.
pub fn policy_oid(s: &mut Session, table: Oid, name: &str, missing_ok: bool) -> SqlResult<Oid> {
    match named(s, table, name)? {
        Some(policy) => Ok(policy.oid),
        None if missing_ok => Ok(Oid::INVALID),
        None => {
            let table = get_rel_name(s, table)?.unwrap_or_default();
            Err(no_such(name, &table))
        }
    }
}

fn change_class(
    s: &mut Session,
    table: Oid,
    change: fn(&mut PgClass, bool),
    to: bool,
) -> SqlResult<()> {
    let Some(row) = s.lookup(CacheId::Reloid, &[table.into()])? else {
        return Err(SqlError::internal(format!("cache lookup failed for relation {table}")));
    };
    let mut class = PgClass::of(&row)?;
    change(&mut class, to);
    s.catalog().update(s, PgClass::CATALOG, class.row())
}

/// `ALTER TABLE … ENABLE` or `DISABLE ROW LEVEL SECURITY`.
pub fn enable(s: &mut Session, table: &Relation, on: bool) -> SqlResult<()> {
    change_class(s, table.oid, |class, to| class.relrowsecurity = to, on)
}

/// `ALTER TABLE … FORCE` or `NO FORCE ROW LEVEL SECURITY`: whether the policies are for the owner too.
pub fn force(s: &mut Session, table: &Relation, on: bool) -> SqlResult<()> {
    change_class(s, table.oid, |class, to| class.relforcerowsecurity = to, on)
}

fn active(s: &mut Session, table: Oid) -> SqlResult<Option<Datum>> {
    Ok(Some((status(s, table, Oid::INVALID, true)? == Status::Enabled).into()))
}

/// Whether the policies of a table are for the user.
fn row_security_active(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let table = call.arg_oid(0)?;
    active(s, table)
}

fn row_security_active_name(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let names = string_to_names(call.arg_str(0)?)??;
    let table = range_var_relid(s, &range_var(&names)?, Lookup::default(), None)?;
    active(s, table)
}
