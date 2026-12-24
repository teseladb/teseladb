//! Translated from catalog/pg_enum.c and the part of the enumerated types of commands/typecmds.c of the reference (see
//! NOTICE).

use teseladb_rel_catalog::forms::{Form, PgEnum, PgType};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lock::EXCLUSIVE;
use teseladb_rel_catalog::lsyscache::format_type_be;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::object::address::lock_object;
use teseladb_rel_catalog::typcache::enum_labels;
use teseladb_rel_core::enums::add_uncommitted;
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::ids::pg_type::{TYPALIGN_INT, TYPCATEGORY_ENUM, TYPTYPE_ENUM};
use teseladb_rel_core::{HashSet, Oid, Session, SqlError, SqlResult, functions, states};
use teseladb_rel_nodes::{AlterEnumStmt, CreateEnumStmt, Node};

use super::{NewType, add_array, create_type, free_name, new_form, place_for};
use crate::alter::types::{named, own};
use crate::names::NAME_MAX;
use crate::rows::{add, new_oid, save};

/// The enumerated types made by the transaction in course, whose values can be used at once.
#[derive(Default)]
struct Made(HashSet<Oid>);

fn check_label(label: &str) -> SqlResult<()> {
    if label.len() <= NAME_MAX {
        return Ok(());
    }
    let text = format!("invalid enum label \"{label}\"");
    Err(SqlError::new(states::INVALID_NAME, text)
        .detail(format!("Labels must be {NAME_MAX} bytes or less.")))
}

fn duplicated(text: String) -> SqlError {
    SqlError::new(states::DUPLICATE_OBJECT, text)
}

fn no_label(label: &str) -> SqlError {
    let text = format!("\"{label}\" is not an existing enum label");
    SqlError::new(states::INVALID_PARAMETER_VALUE, text)
}

/// `CREATE TYPE … AS ENUM`: `DefineEnum`.
pub fn create_enum(s: &mut Session, stmt: &CreateEnumStmt) -> SqlResult<ObjectAddress> {
    let (name, schema) = place_for(s, &stmt.type_name)?;
    free_name(s, &name, schema)?;
    let form = PgType {
        typlen: 4,
        typtype: TYPTYPE_ENUM,
        typcategory: TYPCATEGORY_ENUM,
        typinput: functions::F_ENUM_IN,
        typoutput: functions::F_ENUM_OUT,
        typreceive: functions::F_ENUM_RECV,
        typsend: functions::F_ENUM_SEND,
        typarray: new_oid::<PgType>(s)?,
        typbyval: true,
        typalign: TYPALIGN_INT,
        ..new_form(s, &name, schema)
    };
    let oid = create_type(s, NewType { form: form.clone(), ..NewType::default() })?;
    create_values(s, oid, &stmt.vals)?;
    add_array(s, &PgType { oid, ..form })?;
    Ok(ObjectAddress::new(PgType::CATALOG, oid))
}

/// Whether what is done now lasts as long as the transaction.
fn at_the_top(s: &mut Session) -> bool {
    s.txn().depth(s) == 1
}

/// The first values of a type. Their identifiers are even, which says that they sort as the values.
fn create_values(s: &mut Session, type_oid: Oid, labels: &[Node]) -> SqlResult<()> {
    if at_the_top(s) {
        s.slot::<Made>().0.insert(type_oid);
        let forget = |s: &mut Session, _| {
            s.slot::<Made>().0.clear();
            Ok(())
        };
        s.txn().at_end(s, Box::new(forget));
    }
    let mut oids = Vec::with_capacity(labels.len());
    while oids.len() < labels.len() {
        let oid = new_oid::<PgEnum>(s)?;
        if oid.0 & 1 == 0 {
            oids.push(oid);
        }
    }
    oids.sort_unstable();
    let mut before: Vec<&str> = Vec::with_capacity(labels.len());
    for ((label, oid), order) in labels.iter().zip(oids).zip(1u16..) {
        let label = label.as_string().ok_or_else(|| SqlError::internal("a label is not a text"))?;
        check_label(label)?;
        if before.contains(&label) {
            return Err(duplicated(format!("enum label \"{label}\" used more than once")));
        }
        before.push(label);
        let enumlabel = label.to_owned();
        add(s, &PgEnum { oid, enumtypid: type_oid, enumsortorder: order.into(), enumlabel })?;
    }
    Ok(())
}

/// `ALTER TYPE … ADD VALUE` and `RENAME VALUE`: `AlterEnum`.
pub fn alter_enum(s: &mut Session, stmt: &AlterEnumStmt) -> SqlResult<ObjectAddress> {
    let form = named(s, &Node::List(stmt.type_name.clone()))?;
    if form.typtype != TYPTYPE_ENUM {
        let text = format!("{} is not an enum", format_type_be(s, form.oid)?);
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text));
    }
    own(s, form.oid)?;
    let new = stmt.new_val.as_deref().unwrap_or_default();
    match &stmt.old_val {
        Some(old) => rename_value(s, form.oid, old, new)?,
        None => add_value(s, form.oid, new, stmt)?,
    }
    Ok(ObjectAddress::new(PgType::CATALOG, form.oid))
}

/// Where a new value goes among the others. `None` when there is no number between its neighbours.
fn order_for(there: &[PgEnum], neighbour: Option<&str>, after: bool) -> SqlResult<Option<f32>> {
    let Some(neighbour) = neighbour else {
        return Ok(Some(there.last().map_or(1.0, |last| last.enumsortorder + 1.0)));
    };
    let at = there.iter().position(|v| v.enumlabel == neighbour);
    let at = at.ok_or_else(|| no_label(neighbour))?;
    let near = there[at].enumsortorder;
    let other = if after { there.get(at + 1) } else { at.checked_sub(1).map(|n| &there[n]) };
    let Some(other) = other else {
        return Ok(Some(if after { near + 1.0 } else { near - 1.0 }));
    };
    let middle = (near + other.enumsortorder) / 2.0;
    Ok((middle != near && middle != other.enumsortorder).then_some(middle))
}

/// Whether an identifier sorts among those of the first values as the place of its value.
fn sorts(there: &[PgEnum], oid: Oid, order: f32) -> bool {
    there
        .iter()
        .filter(|v| v.oid.0 & 1 == 0)
        .all(|v| if v.enumsortorder < order { v.oid < oid } else { v.oid > oid })
}

fn add_value(s: &mut Session, type_oid: Oid, label: &str, stmt: &AlterEnumStmt) -> SqlResult<()> {
    check_label(label)?;
    // Only one adds values at a time.
    lock_object(s, ObjectAddress::new(PgType::CATALOG, type_oid), EXCLUSIVE)?;
    let mut there = enum_labels(s, type_oid)?;
    if there.iter().any(|v| v.enumlabel == label) {
        let text = format!("enum label \"{label}\" already exists");
        if !stmt.skip_if_new_val_exists {
            return Err(duplicated(text));
        }
        let text = format!("{text}, skipping");
        s.notice(SqlError::message(Severity::Notice, states::DUPLICATE_OBJECT, text));
        return Ok(());
    }
    let neighbour = stmt.new_val_neighbor.as_deref();
    let order = loop {
        if let Some(order) = order_for(&there, neighbour, stmt.new_val_is_after)? {
            break order;
        }
        renumber(s, there)?;
        there = enum_labels(s, type_oid)?;
    };
    let oid = loop {
        let oid = new_oid::<PgEnum>(s)?;
        // An odd one says that the values have to be looked up to know their order.
        if sorts(&there, oid, order) == (oid.0 & 1 == 0) {
            break oid;
        }
    };
    let enumlabel = label.to_owned();
    add(s, &PgEnum { oid, enumtypid: type_oid, enumsortorder: order, enumlabel })?;
    if at_the_top(s) && s.slot::<Made>().0.contains(&type_oid) {
        return Ok(());
    }
    add_uncommitted(s, oid)
}

/// Gives the values whole numbers, the last one first so that no two are equal meanwhile.
fn renumber(s: &mut Session, there: Vec<PgEnum>) -> SqlResult<()> {
    let numbered: Vec<_> = there.into_iter().zip(1u16..).collect();
    for (value, order) in numbered.into_iter().rev() {
        let order = f32::from(order);
        if value.enumsortorder != order {
            save(s, &PgEnum { enumsortorder: order, ..value })?;
        }
    }
    increment(s)
}

fn rename_value(s: &mut Session, type_oid: Oid, old: &str, new: &str) -> SqlResult<()> {
    check_label(new)?;
    lock_object(s, ObjectAddress::new(PgType::CATALOG, type_oid), EXCLUSIVE)?;
    let there = enum_labels(s, type_oid)?;
    let taken = there.iter().any(|v| v.enumlabel == new);
    let value = there.into_iter().find(|v| v.enumlabel == old).ok_or_else(|| no_label(old))?;
    if taken {
        return Err(duplicated(format!("enum label \"{new}\" already exists")));
    }
    save(s, &PgEnum { enumlabel: new.to_owned(), ..value })
}
