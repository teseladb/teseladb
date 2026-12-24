//! The foreign keys: the triggers that look for the key of a new row and those that do what `ON DELETE` and `ON UPDATE` say.
//! Translated from utils/adt/ri_triggers.c of the reference (see NOTICE).

mod direct;
mod info;
mod query;
mod run;
#[cfg(test)]
mod tests;
mod whole;

use std::rc::Rc;

use teseladb_rel_catalog::lock::{ROW_EXCLUSIVE, ROW_SHARE};
use teseladb_rel_catalog::lsyscache::get_namespace_name;
use teseladb_rel_core::trigger::{
    KeyChanges, Trigger, TriggerData, TriggerOp, TriggerPlaces, TriggerWhen,
};
use teseladb_rel_core::{
    Datum, FnCall, Oid, PgFn, Relation, Row, Session, SqlError, SqlResult, states,
};

pub(crate) use whole::LeavingPartition;
pub use whole::initial_check;

use crate::tables::open_oid;
use info::{Info, info_of};
use query::What;
use run::{Tables, perform, violation};

type Value = SqlResult<Option<Datum>>;

/// The functions of the triggers.
pub const FUNCTIONS: &[(&str, PgFn)] = &[
    ("RI_FKey_check_ins", |s, call| {
        let data = data_of(call, "RI_FKey_check_ins", TriggerOp::Insert)?;
        check(s, &data)
    }),
    ("RI_FKey_check_upd", |s, call| {
        let data = data_of(call, "RI_FKey_check_upd", TriggerOp::Update)?;
        check(s, &data)
    }),
    ("RI_FKey_noaction_del", |s, call| {
        let data = data_of(call, "RI_FKey_noaction_del", TriggerOp::Delete)?;
        restrict(s, &data, true)
    }),
    ("RI_FKey_noaction_upd", |s, call| {
        let data = data_of(call, "RI_FKey_noaction_upd", TriggerOp::Update)?;
        restrict(s, &data, true)
    }),
    ("RI_FKey_restrict_del", |s, call| {
        let data = data_of(call, "RI_FKey_restrict_del", TriggerOp::Delete)?;
        restrict(s, &data, false)
    }),
    ("RI_FKey_restrict_upd", |s, call| {
        let data = data_of(call, "RI_FKey_restrict_upd", TriggerOp::Update)?;
        restrict(s, &data, false)
    }),
    ("RI_FKey_cascade_del", |s, call| {
        let data = data_of(call, "RI_FKey_cascade_del", TriggerOp::Delete)?;
        change(s, &data, What::CascadeDelete)
    }),
    ("RI_FKey_cascade_upd", |s, call| {
        let data = data_of(call, "RI_FKey_cascade_upd", TriggerOp::Update)?;
        change(s, &data, What::CascadeUpdate)
    }),
    ("RI_FKey_setnull_del", |s, call| {
        let data = data_of(call, "RI_FKey_setnull_del", TriggerOp::Delete)?;
        change(s, &data, What::SetNullOnDelete)
    }),
    ("RI_FKey_setnull_upd", |s, call| {
        let data = data_of(call, "RI_FKey_setnull_upd", TriggerOp::Update)?;
        change(s, &data, What::SetNullOnUpdate)
    }),
    ("RI_FKey_setdefault_del", |s, call| {
        let data = data_of(call, "RI_FKey_setdefault_del", TriggerOp::Delete)?;
        set_default(s, &data, What::SetDefaultOnDelete)
    }),
    ("RI_FKey_setdefault_upd", |s, call| {
        let data = data_of(call, "RI_FKey_setdefault_upd", TriggerOp::Update)?;
        set_default(s, &data, What::SetDefaultOnUpdate)
    }),
];

/// What the queue of the triggers asks.
pub const CHANGES: KeyChanges = KeyChanges { referenced, referencing };

/// The trigger that calls a function: `ri_CheckTrigger`.
fn data_of(call: &FnCall<'_>, name: &str, op: TriggerOp) -> SqlResult<Rc<TriggerData>> {
    let wrong = |what: &str| {
        let message = format!("function \"{name}\" {what}");
        SqlError::new(states::E_R_I_E_TRIGGER_PROTOCOL_VIOLATED, message)
    };
    let data = call.state.context.clone().and_then(|c| c.downcast::<TriggerData>().ok());
    let data = data.ok_or_else(|| wrong("was not called by trigger manager"))?;
    if data.when != TriggerWhen::After || !data.for_each_row {
        return Err(wrong("must be fired AFTER ROW"));
    }
    if data.op != op {
        return Err(wrong(match op {
            TriggerOp::Insert => "must be fired for INSERT",
            TriggerOp::Update => "must be fired for UPDATE",
            _ => "must be fired for DELETE",
        }));
    }
    Ok(data)
}

fn need(row: Option<&Row>) -> SqlResult<&Row> {
    row.ok_or_else(|| SqlError::internal("a trigger of a foreign key has no row"))
}

/// How many of the columns of a key are null.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Nulls {
    All,
    Some,
    None,
}

/// `ri_NullCheck`
fn nulls(row: &Row, columns: &[i16]) -> Nulls {
    match columns.iter().filter(|c| row.get(**c).is_none()).count() {
        0 => Nulls::None,
        n if n == columns.len() => Nulls::All,
        _ => Nulls::Some,
    }
}

/// The values of a key: `ri_ExtractValues`.
fn values(row: &Row, columns: &[i16]) -> Vec<Option<Datum>> {
    columns.iter().map(|c| row.get(*c).cloned()).collect()
}

/// Names a constraint and its table in an error: `errtableconstraint`.
fn of_constraint(
    s: &mut Session,
    error: SqlError,
    table: &Relation,
    name: &str,
) -> SqlResult<SqlError> {
    let schema = get_namespace_name(s, table.namespace)?.unwrap_or_default();
    Ok(error.schema(schema).table(&table.name).constraint(name))
}

/// The error of a key that is only null in part with `MATCH FULL`.
fn mixed(s: &mut Session, table: &Relation, info: &Info) -> SqlResult<SqlError> {
    let message = format!(
        "insert or update on table \"{}\" violates foreign key constraint \"{}\"",
        table.name, info.name
    );
    let detail = "MATCH FULL does not allow mixing of null and nonnull key values.";
    let error = SqlError::new(states::FOREIGN_KEY_VIOLATION, message).detail(detail);
    of_constraint(s, error, table, &info.name)
}

/// Whether a row a trigger waited for still has the key of its change. When it has not, what it is now has a trigger of its
/// own, or it is gone.
fn is_current(
    s: &mut Session,
    table: &Rc<Relation>,
    row: &Row,
    columns: &[i16],
) -> SqlResult<bool> {
    // A row that was there when the key is made comes as the only one of the trigger, as the one of an `INSERT`.
    let places = s.slot::<TriggerPlaces>().clone();
    let Some(place) = places.new.or(places.old) else {
        return Err(SqlError::internal("a trigger of a foreign key does not know its row"));
    };
    let now = s.store().fetch_latest(s, table, &place)?;
    Ok(now.is_some_and(|now| {
        columns.iter().all(|c| match (now.row.get(*c), row.get(*c)) {
            (Some(now), Some(given)) => same_image(now, given),
            (now, given) => now.is_none() && given.is_none(),
        })
    }))
}

/// Looks for the key of a new row or of a changed one: `RI_FKey_check`.
fn check(s: &mut Session, data: &TriggerData) -> Value {
    let table = &data.relation;
    let info = info_of(s, &data.trigger, table, false)?;
    let row = if data.op == TriggerOp::Update { &data.new_row } else { &data.row };
    let row = need(row.as_ref())?;
    if !is_current(s, table, row, &info.fk_columns)? {
        return Ok(None);
    }
    match nulls(row, &info.fk_columns) {
        Nulls::All => return Ok(None),
        Nulls::Some if info.full => return Err(mixed(s, table, &info)?),
        Nulls::Some => return Ok(None),
        Nulls::None => {}
    }
    if direct::check(s, &info, table, row)? {
        return Ok(None);
    }
    let other = open_oid(s, info.pk, ROW_SHARE)?;
    let tables = Tables { fk: table, pk: &other };
    let key = values(row, &info.fk_columns);
    if !perform(s, &info, What::Look, tables, &key)? {
        return Err(violation(s, &info, tables, row, What::Look)?);
    }
    Ok(None)
}

/// Fails if a row that is gone or whose key is another now is still referenced: `ri_restrict`.
fn restrict(s: &mut Session, data: &TriggerData, no_action: bool) -> Value {
    let table = &data.relation;
    let info = info_of(s, &data.trigger, table, true)?;
    let other = open_oid(s, info.fk, ROW_SHARE)?;
    let tables = Tables { fk: &other, pk: table };
    let old = need(data.row.as_ref())?;
    let key = values(old, &info.pk_columns);
    // Another row can have the key now. With a period it can cover only a part of it, and the query below sees to it.
    if no_action && info.period.is_none() && perform(s, &info, What::LookAgain, tables, &key)? {
        return Ok(None);
    }
    let what = if no_action { What::NoAction } else { What::Restrict };
    if perform(s, &info, what, tables, &key)? {
        return Err(violation(s, &info, tables, old, what)?);
    }
    Ok(None)
}

/// Changes the rows that reference a row: `RI_FKey_cascade_del`, `RI_FKey_cascade_upd` and `ri_set`.
fn change(s: &mut Session, data: &TriggerData, what: What) -> Value {
    let table = &data.relation;
    let info = info_of(s, &data.trigger, table, true)?;
    let other = open_oid(s, info.fk, ROW_EXCLUSIVE)?;
    let old = values(need(data.row.as_ref())?, &info.pk_columns);
    let args = if what == What::CascadeUpdate {
        let new = values(need(data.new_row.as_ref())?, &info.pk_columns);
        [new, old].concat()
    } else {
        old
    };
    perform(s, &info, what, Tables { fk: &other, pk: table }, &args)?;
    Ok(None)
}

/// A row whose key was already the default does not change, and nothing else looks whether that default is there.
fn set_default(s: &mut Session, data: &TriggerData, what: What) -> Value {
    change(s, data, what)?;
    restrict(s, data, true)
}

/// Whether two values are written the same, which is more than being equal.
fn same_image(a: &Datum, b: &Datum) -> bool {
    match (a, b) {
        (Datum::Float4(a), Datum::Float4(b)) => a.to_bits() == b.to_bits(),
        (Datum::Float8(a), Datum::Float8(b)) => a.to_bits() == b.to_bits(),
        _ => a == b,
    }
}

/// `RI_FKey_pk_upd_check_required`
fn referenced(
    s: &mut Session,
    trigger: &Trigger,
    table: &Rc<Relation>,
    old: &Row,
    new: Option<&Row>,
) -> SqlResult<bool> {
    let info = info_of(s, trigger, table, true)?;
    // Nobody references a key with a null.
    if nulls(old, &info.pk_columns) != Nulls::None {
        return Ok(false);
    }
    let Some(new) = new else { return Ok(true) };
    Ok(!info.pk_columns.iter().all(|c| match (old.get(*c), new.get(*c)) {
        (Some(old), Some(new)) => same_image(old, new),
        _ => false,
    }))
}

/// `RI_FKey_fk_upd_check_required`
fn referencing(
    s: &mut Session,
    trigger: &Trigger,
    table: &Rc<Relation>,
    old: &Row,
    new: &Row,
    old_is_ours: bool,
) -> SqlResult<bool> {
    let info = info_of(s, trigger, table, false)?;
    match nulls(new, &info.fk_columns) {
        Nulls::All => return Ok(false),
        // With `MATCH FULL` the trigger gives the error.
        Nulls::Some => return Ok(info.full),
        Nulls::None => {}
    }
    // The trigger of the row as it was may have not run yet, and will do nothing: this one has to look for the key.
    if old_is_ours {
        return Ok(true);
    }
    for (at, number) in info.fk_columns.iter().enumerate() {
        let (Some(old), Some(new)) = (old.get(*number), new.get(*number)) else {
            return Ok(true);
        };
        let operator = match &info.period {
            // A period inside the one it was is still covered.
            Some(period) if at + 1 == info.fk_columns.len() => period.contained,
            _ => info.ff_operators[at],
        };
        let (_, of, collation) = query::column(table, *number)?;
        if !info::compare(s, operator, (of, collation), new, old)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The privileges of the user on a table for a query of a foreign key: all of `mode` on it, or to read these columns.
fn can_read(s: &mut Session, table: Oid, columns: &[i16], mode: u64) -> SqlResult<bool> {
    use teseladb_rel_catalog::acl::{AclResult, attribute_check, attribute_check_all, class_mask};
    use teseladb_rel_nodes::ACL_SELECT;
    let user = s.user;
    let has = class_mask(s, table, user, mode, false)?.unwrap_or(0);
    let missing = mode & !has;
    if missing & ACL_SELECT != 0 {
        for number in columns {
            if attribute_check(s, table, *number, user, ACL_SELECT)? != AclResult::Ok {
                return Ok(false);
            }
        }
    }
    // To lock a row, the right to change any of its columns is enough.
    let rest = missing & !ACL_SELECT;
    Ok(rest == 0 || attribute_check_all(s, table, user, rest, true)? == AclResult::Ok)
}
