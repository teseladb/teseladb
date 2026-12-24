//! Runs the queries of a foreign key and gives its errors. Translated from `ri_PlanCheck`, `ri_PerformCheck` and
//! `ri_ReportViolation` of utils/adt/ri_triggers.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_catalog::acl::{AclResult, attribute_check, class_check};
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::security::{SecurityContext, as_user};
use teseladb_rel_core::services::{CheckMoment, CheckRun, Isolation, SpiPlan};
use teseladb_rel_core::{
    Datum, Oid, Relation, Row, Session, SqlError, SqlResult, SqlState, TupleDesc, states,
};
use teseladb_rel_nodes::ACL_SELECT;

use super::info::{Info, known};
use super::of_constraint;
use super::query::{What, write};
use crate::cast::text_of;
use crate::policy::{Status, status};

/// The two tables of a foreign key.
#[derive(Clone, Copy)]
pub(super) struct Tables<'a> {
    /// The one that references.
    pub fk: &'a Rc<Relation>,
    /// The referenced one.
    pub pk: &'a Rc<Relation>,
}

/// The queries run as the owner of their table, who sees all its rows even when its policies are forced.
pub(super) const AS_OWNER: SecurityContext =
    SecurityContext { local_user: true, restricted: false, no_force_rls: true };

/// The plan of a query. The partitions of a table share those of its foreign key, except the one of the referenced table by
/// its own columns, whose places can be others.
fn plan_of(s: &mut Session, info: &Info, what: What, tables: Tables<'_>) -> SqlResult<SpiPlan> {
    let key = (if what == What::LookAgain { info.oid } else { info.root }, what);
    if let Some(plan) = known(s).plans.get(&key) {
        return Ok(plan.clone());
    }
    let (text, types) = write(s, info, what, tables)?;
    let owner = owner_of(what, tables)?;
    let plan = as_user(s, owner, AS_OWNER, |s| s.spi().prepare(s, &text, &types))?;
    known(s).plans.insert(key, plan.clone());
    Ok(plan)
}

fn owner_of(what: What, tables: Tables<'_>) -> SqlResult<Oid> {
    let table = if what.is_on_referenced() { tables.pk } else { tables.fk };
    table.row.oid(pg_class::RELOWNER)
}

/// Runs a query with the values of its parameters. Says whether it read or changed some row.
pub(super) fn perform(
    s: &mut Session,
    info: &Info,
    what: What,
    tables: Tables<'_>,
    args: &[Option<Datum>],
) -> SqlResult<bool> {
    let plan = plan_of(s, info, what, tables)?;
    // A new row needs a key its transaction can see. Everything else has to see the rows that others have written since,
    // and also that search when it goes through a partitioned table, whose partitions can have changed.
    let sees_new = what != What::Look || info.pk_is_partitioned;
    let txn = s.txn();
    let moment = if sees_new && txn.isolation(s) >= Isolation::RepeatableRead {
        txn.command_counter_increment(s)?;
        CheckMoment::LatestCrosschecked
    } else {
        CheckMoment::Statement
    };
    let limit = u64::from(what.tag() == "SELECT");
    let how = CheckRun { moment, read_only: false, limit };
    let owner = owner_of(what, tables)?;
    let done = as_user(s, owner, AS_OWNER, |s| s.spi().execute_check(s, &plan, args, how))?;
    if done.tag != what.tag() {
        let message = format!(
            "referential integrity query on \"{}\" from constraint \"{}\" on \"{}\" gave unexpected result",
            tables.pk.name, info.name, tables.fk.name
        );
        let hint = "This is most likely due to a rule having rewritten the query.";
        return Err(SqlError::internal(message).hint(hint));
    }
    Ok(done.processed != 0)
}

/// Whether the user can see the columns of a key in the detail of an error.
pub(super) fn can_see(s: &mut Session, table: Oid, columns: &[i16]) -> SqlResult<bool> {
    if status(s, table, Oid::INVALID, true)? == Status::Enabled {
        return Ok(false);
    }
    let user = s.user;
    if class_check(s, table, user, ACL_SELECT)? == AclResult::Ok {
        return Ok(true);
    }
    for column in columns {
        if attribute_check(s, table, *column, user, ACL_SELECT)? != AclResult::Ok {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The names of some columns and their values in a row, such as `(a, b)=(1, null)`.
pub(super) fn written_key(
    s: &mut Session,
    desc: &TupleDesc,
    columns: &[i16],
    row: &Row,
) -> SqlResult<String> {
    let (mut names, mut values) = (Vec::new(), Vec::new());
    for number in columns {
        let of = desc
            .attribute(*number)
            .ok_or_else(|| SqlError::internal(format!("a key has no column {number}")))?;
        names.push(of.name.to_string());
        values.push(match row.get(*number) {
            Some(value) => text_of(s, value, of.type_oid)?,
            None => "null".to_owned(),
        });
    }
    Ok(format!("({})=({})", names.join(", "), values.join(", ")))
}

/// The error of a row that breaks a foreign key.
pub(super) fn violation(
    s: &mut Session,
    info: &Info,
    tables: Tables<'_>,
    row: &Row,
    what: What,
) -> SqlResult<SqlError> {
    let (table, columns) = if what == What::Look {
        (tables.fk, &info.fk_columns)
    } else {
        (tables.pk, &info.pk_columns)
    };
    let key = if can_see(s, table.oid, columns)? {
        format!(" {}", written_key(s, &table.desc, columns, row)?)
    } else {
        String::new()
    };
    described(s, info, tables, what, &key)
}

/// The same with its key written; it is empty when the user cannot see it.
pub(super) fn described(
    s: &mut Session,
    info: &Info,
    Tables { fk, pk }: Tables<'_>,
    what: What,
    key: &str,
) -> SqlResult<SqlError> {
    let (code, message, detail): (SqlState, String, String) = match what {
        What::Look => (
            states::FOREIGN_KEY_VIOLATION,
            format!(
                "insert or update on table \"{}\" violates foreign key constraint \"{}\"",
                fk.name, info.name
            ),
            format!("Key{key} is not present in table \"{}\".", pk.name),
        ),
        What::Restrict => (
            states::RESTRICT_VIOLATION,
            format!(
                "update or delete on table \"{}\" violates RESTRICT setting of foreign key constraint \"{}\" on table \"{}\"",
                pk.name, info.name, fk.name
            ),
            format!("Key{key} is referenced from table \"{}\".", fk.name),
        ),
        _ => (
            states::FOREIGN_KEY_VIOLATION,
            format!(
                "update or delete on table \"{}\" violates foreign key constraint \"{}\" on table \"{}\"",
                pk.name, info.name, fk.name
            ),
            format!("Key{key} is still referenced from table \"{}\".", fk.name),
        ),
    };
    of_constraint(s, SqlError::new(code, message).detail(detail), fk, &info.name)
}
