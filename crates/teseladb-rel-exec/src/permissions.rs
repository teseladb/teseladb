//! What the user can do with the tables of a statement. Translated from `ExecCheckPermissions` and `ExecCheckXactReadOnly` of
//! executor/execMain.c of the reference (see NOTICE).

use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::{Datum, Oid, Relation, Session, SqlError, SqlResult, functions, states};
use teseladb_rel_nodes::{
    ACL_DELETE, ACL_INSERT, ACL_MAINTAIN, ACL_REFERENCES, ACL_SELECT, ACL_TRIGGER, ACL_TRUNCATE,
    ACL_UPDATE, Bitmapset, CmdType, LockClauseStrength, Node, PlannedStmt, RTEPermissionInfo,
};

/// The rights on a table that a statement can ask for.
const NAMES: [(u64, &str); 8] = [
    (ACL_SELECT, "SELECT"),
    (ACL_INSERT, "INSERT"),
    (ACL_UPDATE, "UPDATE"),
    (ACL_DELETE, "DELETE"),
    (ACL_TRUNCATE, "TRUNCATE"),
    (ACL_REFERENCES, "REFERENCES"),
    (ACL_TRIGGER, "TRIGGER"),
    (ACL_MAINTAIN, "MAINTAIN"),
];

/// The members of the sets of columns count from the lowest system column.
const FIRST_COLUMN: i32 = 7;

/// Whether the owner of a table is asking and nobody has changed what the owner can do.
pub(crate) fn is_plain_owner(rel: &Relation, user: Oid) -> SqlResult<bool> {
    Ok(rel.row.get(pg_class::RELACL).is_none() && rel.row.oid(pg_class::RELOWNER)? == user)
}

fn ask(s: &mut Session, function: Oid, args: &[Option<Datum>]) -> SqlResult<bool> {
    Ok(s.call(function, Oid::INVALID, args)? == Some(Datum::Bool(true)))
}

pub(crate) fn has_on_table(s: &mut Session, user: Oid, table: Oid, right: &str) -> SqlResult<bool> {
    let args = [Some(user.into()), Some(table.into()), Some(Datum::text(right))];
    ask(s, functions::F_HAS_TABLE_PRIVILEGE_OID_OID_TEXT, &args)
}

pub(crate) fn has_on_column(
    s: &mut Session,
    user: Oid,
    (table, column): (Oid, i16),
    right: &str,
) -> SqlResult<bool> {
    let args =
        [Some(user.into()), Some(table.into()), Some(column.into()), Some(Datum::text(right))];
    ask(s, functions::F_HAS_COLUMN_PRIVILEGE_OID_OID_INT2_TEXT, &args)
}

/// Whether the user can do something with some columns of a table; without columns, with any of them.
fn has_on_columns(
    s: &mut Session,
    user: Oid,
    rel: &Relation,
    columns: &Bitmapset,
    right: &str,
) -> SqlResult<bool> {
    if columns.is_empty() {
        let args = [Some(user.into()), Some(rel.oid.into()), Some(Datum::text(right))];
        return ask(s, functions::F_HAS_ANY_COLUMN_PRIVILEGE_OID_OID_TEXT, &args);
    }
    for column in columns.iter() {
        let attnum = (column as i32 - FIRST_COLUMN) as i16;
        if attnum != 0 {
            if !has_on_column(s, user, (rel.oid, attnum), right)? {
                return Ok(false);
            }
            continue;
        }
        if right != "SELECT" {
            return Err(SqlError::internal("whole-row update is not implemented"));
        }
        for (at, column) in rel.desc.attributes.iter().enumerate() {
            if !column.dropped && !has_on_column(s, user, (rel.oid, at as i16 + 1), right)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn is_allowed(s: &mut Session, info: &RTEPermissionInfo, rel: &Relation) -> SqlResult<bool> {
    let user = if info.check_as_user.is_valid() { info.check_as_user } else { s.user };
    if is_plain_owner(rel, user)? {
        return Ok(true);
    }
    for (bit, right) in NAMES {
        if info.required_perms & bit == 0 || has_on_table(s, user, rel.oid, right)? {
            continue;
        }
        let columns = match bit {
            ACL_SELECT => &info.selected_cols,
            ACL_INSERT => &info.inserted_cols,
            ACL_UPDATE => &info.updated_cols,
            _ => return Ok(false),
        };
        if !has_on_columns(s, user, rel, columns, right)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Fails when the user cannot do with a table what a statement asks.
pub fn check_permissions(s: &mut Session, info: &RTEPermissionInfo) -> SqlResult<()> {
    if info.required_perms == 0 {
        return Ok(());
    }
    let rel = s.relation(info.relid)?;
    if is_allowed(s, info, &rel)? {
        return Ok(());
    }
    let what = match rel.kind {
        pg_class::RELKIND_INDEX | pg_class::RELKIND_PARTITIONED_INDEX => "index",
        pg_class::RELKIND_SEQUENCE => "sequence",
        pg_class::RELKIND_VIEW => "view",
        pg_class::RELKIND_MATVIEW => "materialized view",
        pg_class::RELKIND_FOREIGN_TABLE => "foreign table",
        _ => "table",
    };
    let message = format!("permission denied for {what} {}", rel.name);
    Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message))
}

/// The name of a statement, as its tag has it.
fn command_name(stmt: &PlannedStmt) -> &'static str {
    match stmt.command_type {
        CmdType::CmdInsert => "INSERT",
        CmdType::CmdUpdate => "UPDATE",
        CmdType::CmdDelete => "DELETE",
        CmdType::CmdMerge => "MERGE",
        _ => match stmt.row_marks.first() {
            Some(Node::PlanRowMark(mark)) => match mark.strength {
                LockClauseStrength::LcsForkeyshare => "SELECT FOR KEY SHARE",
                LockClauseStrength::LcsForshare => "SELECT FOR SHARE",
                LockClauseStrength::LcsFornokeyupdate => "SELECT FOR NO KEY UPDATE",
                LockClauseStrength::LcsForupdate => "SELECT FOR UPDATE",
                LockClauseStrength::LcsNone => "SELECT",
            },
            _ => "SELECT",
        },
    }
}

/// Checks what a statement asks before it starts.
pub(crate) fn check_statement(s: &mut Session, stmt: &PlannedStmt) -> SqlResult<()> {
    let reads_only = s.txn().read_only(s);
    for info in &stmt.perm_infos {
        let Node::RTEPermissionInfo(info) = info else {
            return Err(SqlError::internal("what a table needs is of another kind"));
        };
        // A transaction that only reads can write to the temporary tables of its session.
        if reads_only
            && info.required_perms & !ACL_SELECT != 0
            && s.relation(info.relid)?.persistence != pg_class::RELPERSISTENCE_TEMP
        {
            let name = command_name(stmt);
            let message = format!("cannot execute {name} in a read-only transaction");
            return Err(SqlError::new(states::READ_ONLY_SQL_TRANSACTION, message));
        }
    }
    for info in &stmt.perm_infos {
        if let Node::RTEPermissionInfo(info) = info {
            check_permissions(s, info)?;
        }
    }
    Ok(())
}
