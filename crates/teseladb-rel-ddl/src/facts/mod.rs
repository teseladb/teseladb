//! Functions of SQL that say something of the catalogs. Translated from utils/adt/{amutils,misc,pg_upgrade_support}.c,
//! catalog/catalog.c and foreign/foreign.c of the reference (see NOTICE).

mod index;
#[cfg(test)]
mod tests;

use teseladb_rel_catalog::acl::is_superuser;
use teseladb_rel_catalog::forms::{Form, PgAttribute, PgClass, PgIndex, PgType, Vector};
use teseladb_rel_catalog::is_system_class;
use teseladb_rel_catalog::lock::{ACCESS_SHARE, ROW_EXCLUSIVE};
use teseladb_rel_catalog::lsyscache::get_namespace_name;
use teseladb_rel_catalog::namespace::fetch_search_path;
use teseladb_rel_catalog::relcache::key_indexes;
use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{
    CacheId, Datum, FnCall, Oid, PgFn, Relation, Row, Session, SqlError, SqlResult, states,
};
use teseladb_rel_data::array::text_array;
use teseladb_rel_nodes::{Bitmapset, CmdType, Node};
use teseladb_rel_parse::rewrite::updatable_events;

use crate::reloptions::written;

type Answer = SqlResult<Option<Datum>>;

/// The functions of this module.
pub const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_indexam_has_property", index::of_method),
    ("pg_index_has_property", index::of_index),
    ("pg_index_column_has_property", index::of_column),
    ("pg_indexam_progress_phasename", index::phase_name),
    ("current_schema", current_schema),
    ("current_schemas", current_schemas),
    ("pg_basetype", base_type),
    ("pg_relation_is_updatable", relation_is_updatable),
    ("pg_column_is_updatable", column_is_updatable),
    ("pg_get_replica_identity_index", replica_identity_index),
    ("pg_get_catalog_foreign_keys", catalog_foreign_keys),
    ("pg_options_to_table", options_to_table),
    ("pg_nextoid", next_oid),
    ("pg_stop_making_pinned_objects", stop_making_pinned_objects),
    ("binary_upgrade_add_sub_rel_state", only_in_an_upgrade),
    ("binary_upgrade_check_logical_slot_pending_wal", only_in_an_upgrade),
    ("binary_upgrade_create_conflict_detection_slot", only_in_an_upgrade),
    ("binary_upgrade_create_empty_extension", only_in_an_upgrade),
    ("binary_upgrade_replorigin_advance", only_in_an_upgrade),
    ("binary_upgrade_set_missing_value", only_in_an_upgrade),
    ("binary_upgrade_set_next_array_pg_type_oid", only_in_an_upgrade),
    ("binary_upgrade_set_next_attribute_versions", only_in_an_upgrade),
    ("binary_upgrade_set_next_heap_pg_class_oid", only_in_an_upgrade),
    ("binary_upgrade_set_next_heap_relfilenode", only_in_an_upgrade),
    ("binary_upgrade_set_next_index_pg_class_oid", only_in_an_upgrade),
    ("binary_upgrade_set_next_index_relfilenode", only_in_an_upgrade),
    ("binary_upgrade_set_next_multirange_array_pg_type_oid", only_in_an_upgrade),
    ("binary_upgrade_set_next_multirange_pg_type_oid", only_in_an_upgrade),
    ("binary_upgrade_set_next_pg_authid_oid", only_in_an_upgrade),
    ("binary_upgrade_set_next_pg_enum_oid", only_in_an_upgrade),
    ("binary_upgrade_set_next_pg_tablespace_oid", only_in_an_upgrade),
    ("binary_upgrade_set_next_pg_type_oid", only_in_an_upgrade),
    ("binary_upgrade_set_next_toast_pg_class_oid", only_in_an_upgrade),
    ("binary_upgrade_set_next_toast_relfilenode", only_in_an_upgrade),
    ("binary_upgrade_set_record_init_privs", only_in_an_upgrade),
];

/// The keys between the catalogs: the table, its columns, the table they point to and its columns, whether the last of
/// the columns is an array and whether it can be 0. They are made with `system_fk_info.h` of the reference.
const FOREIGN_KEYS: &str = include_str!("foreign_keys.tsv");

/// The schema where a new object without one goes.
fn current_schema(s: &mut Session, _: &mut FnCall<'_>) -> Answer {
    let Some(first) = fetch_search_path(s, false)?.first().copied() else { return Ok(None) };
    // It may have been dropped just now.
    Ok(get_namespace_name(s, first)?.map(Datum::from))
}

/// The schemas a name is looked for in, with those that are always there if it is asked.
fn current_schemas(s: &mut Session, call: &mut FnCall<'_>) -> Answer {
    let mut names = Vec::new();
    for schema in fetch_search_path(s, call.arg_bool(0)?)? {
        if let Some(name) = get_namespace_name(s, schema)? {
            names.push(Some(name.into()));
        }
    }
    let layout = ElementLayout::builtin(pg_type::NAMEOID)
        .ok_or_else(|| SqlError::internal("the layout of name is missing"))?;
    Array::vector(pg_type::NAMEOID, names).to_datum(layout).map(Some)
}

/// The type under a domain, and under those it is made of.
fn base_type(s: &mut Session, call: &mut FnCall<'_>) -> Answer {
    let mut of = call.arg_oid(0)?;
    loop {
        let Some(row) = s.lookup(CacheId::Typeoid, &[of.into()])? else { return Ok(None) };
        let form = PgType::of(&row)?;
        if form.typtype != pg_type::TYPTYPE_DOMAIN {
            return Ok(Some(of.into()));
        }
        of = form.typbasetype;
    }
}

fn relation_is_updatable(s: &mut Session, call: &mut FnCall<'_>) -> Answer {
    let (table, triggers) = (call.arg_oid(0)?, call.arg_bool(1)?);
    updatable_events(s, table, &mut Vec::new(), triggers, None).map(|events| Some(events.into()))
}

fn column_is_updatable(s: &mut Session, call: &mut FnCall<'_>) -> Answer {
    /// Before the first of the columns of the system.
    const LOWEST: i32 = -7;
    let (table, number, triggers) = (call.arg_oid(0)?, call.arg_i16(1)?, call.arg_bool(2)?);
    if number <= 0 {
        return Ok(Some(false.into()));
    }
    let mut column = Bitmapset::new();
    column.insert(usize::try_from(i32::from(number) - LOWEST).unwrap_or_default());
    let events = updatable_events(s, table, &mut Vec::new(), triggers, Some(&column))?;
    // It has to be possible to delete its rows too.
    let both = (1 << CmdType::CmdUpdate as i32) | (1 << CmdType::CmdDelete as i32);
    Ok(Some((events & both == both).into()))
}

/// A relation, with a lock.
fn opened(s: &mut Session, oid: Oid, lock: i32) -> SqlResult<std::rc::Rc<Relation>> {
    s.txn().lock_table(s, oid, lock, WaitPolicy::Block)?;
    s.catalog()
        .relation(s, oid)?
        .ok_or_else(|| SqlError::internal(format!("could not open relation with OID {oid}")))
}

fn replica_identity_index(s: &mut Session, call: &mut FnCall<'_>) -> Answer {
    let table = opened(s, call.arg_oid(0)?, ACCESS_SHARE)?;
    let (_, index) = key_indexes(s, &table)?;
    Ok(Some(index).filter(|i| i.is_valid()).map(Datum::from))
}

/// Gives all the rows in one call.
fn rows(call: &mut FnCall<'_>, rows: Vec<Row>) -> Answer {
    call.state.set.rows = Some(rows);
    call.state.set.done = true;
    Ok(None)
}

fn catalog_foreign_keys(_: &mut Session, call: &mut FnCall<'_>) -> Answer {
    let wrong = || SqlError::internal("a key between catalogs is not right");
    let table = |text: &str| text.parse().map(Oid).map_err(|_| wrong());
    let names = |text: &str| text_array(text.split(',').map(|n| Some(n.into())).collect());
    let mut out = Vec::new();
    for line in FOREIGN_KEYS.lines() {
        let [from, columns, to, keys, is_array, is_opt] = line.split('\t').collect::<Vec<_>>()[..]
        else {
            return Err(wrong());
        };
        out.push(Row(vec![
            Some(table(from)?.into()),
            Some(names(columns)?),
            Some(table(to)?.into()),
            Some(names(keys)?),
            Some((is_array == "t").into()),
            Some((is_opt == "t").into()),
        ]));
    }
    rows(call, out)
}

/// The options of an array, one in each row.
fn options_to_table(_: &mut Session, call: &mut FnCall<'_>) -> Answer {
    let layout = ElementLayout::builtin(pg_type::TEXTOID)
        .ok_or_else(|| SqlError::internal("the layout of text is missing"))?;
    let values = Array::from_datum(call.arg(0)?, layout)?.values;
    let text = |v: &Option<Datum>| match v {
        Some(v) => v.as_str().map(str::to_owned),
        None => Err(SqlError::new(
            states::NULL_VALUE_NOT_ALLOWED,
            "null array element not allowed in this context",
        )),
    };
    let options = values.iter().map(text).collect::<SqlResult<Vec<_>>>()?;
    let row = |option: teseladb_rel_nodes::DefElem| {
        let value = match option.arg {
            Some(Node::String(value)) => Some(value.into()),
            _ => None,
        };
        Row(vec![option.defname.map(Datum::from), value])
    };
    rows(call, written(&options).into_iter().map(row).collect())
}

/// Fails for whoever is not a superuser.
fn only_superuser(s: &mut Session, name: &str) -> SqlResult<()> {
    let user = s.user;
    if is_superuser(s, user)? {
        return Ok(());
    }
    let text = format!("must be superuser to call {name}()");
    Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text))
}

/// A new identifier for a row of a catalog.
fn next_oid(s: &mut Session, call: &mut FnCall<'_>) -> Answer {
    only_superuser(s, "pg_nextoid")?;
    let (table, name, index) = (call.arg_oid(0)?, call.arg_str(1)?, call.arg_oid(2)?);
    let table = opened(s, table, ROW_EXCLUSIVE)?;
    let index = opened(s, index, ROW_EXCLUSIVE)?;
    let Some(info) = index.index.clone() else {
        let text = format!("\"{}\" is not an index", index.name);
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text));
    };
    let wrong = |text: String| Err(SqlError::new(states::INVALID_PARAMETER_VALUE, text));
    if !is_system_class(&PgClass::of(&table.row)?) {
        return wrong("pg_nextoid() can only be used on system catalogs".to_owned());
    }
    let info = PgIndex::of(&info.row)?;
    if info.indrelid != table.oid {
        let text = format!("index \"{}\" does not belong to table \"{}\"", index.name, table.name);
        return wrong(text);
    }
    let Some(column) = s.lookup(CacheId::Attname, &[table.oid.into(), name.into()])? else {
        let text = format!("column \"{name}\" of relation \"{}\" does not exist", table.name);
        return Err(SqlError::new(states::UNDEFINED_COLUMN, text));
    };
    if PgAttribute::of(&column)?.atttypid != pg_type::OIDOID {
        return wrong(format!("column \"{name}\" is not of type oid"));
    }
    let Vector(keys) = &info.indkey;
    if info.indnkeyatts != 1 || keys.first() != Some(&PgAttribute::of(&column)?.attnum) {
        let text = format!("index \"{}\" is not the index for column \"{name}\"", index.name);
        return wrong(text);
    }
    s.catalog().new_oid(s, table.oid).map(|oid| Some(oid.into()))
}

/// It is for the start of a cluster, which here gives its identifiers itself.
fn stop_making_pinned_objects(s: &mut Session, _: &mut FnCall<'_>) -> Answer {
    only_superuser(s, "pg_stop_making_pinned_objects")?;
    // What the reference says out of the start of a cluster.
    Err(SqlError::internal("cannot advance OID counter anymore"))
}

/// The functions with which the reference puts a cluster in the files of another version. There is no such mode here.
fn only_in_an_upgrade(_: &mut Session, _: &mut FnCall<'_>) -> Answer {
    let text = "function can only be called when server is in binary upgrade mode";
    Err(SqlError::new(states::CANT_CHANGE_RUNTIME_PARAM, text))
}
