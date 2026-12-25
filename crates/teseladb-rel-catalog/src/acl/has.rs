//! Translated from the `has_…_privilege` functions of utils/adt/acl.c of the reference (see NOTICE).
//!
//! Each question comes with the role by its name, by its identifier or left out, and with the object by its name or by its
//! identifier. An object that is not there is an error by its name and a null by its identifier.

use teseladb_rel_core::ids::*;
use teseladb_rel_core::{CacheId, Datum, FnCall, Oid, PgFn, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::*;

use super::{
    attribute_check_all, attribute_mask, class_mask, grant_option_for, has_privs_of_role,
    is_admin_of_role, is_member_of_role, member_can_set_role, object_mask, parameter_mask,
    role_oid, role_oid_or_public,
};
use crate::acl::AclResult;
use crate::describe::large_object_exists;
use crate::describe::regtypes::{Reg, read, table_oid};
use crate::lsyscache::{get_rel_name, get_rel_relkind};
use crate::object::oid_by_name;

/// Reads a list of privileges with commas; `of` gives the bits of one of them.
pub(super) fn read_privileges(text: &str, of: impl Fn(&str) -> Option<u64>) -> SqlResult<u64> {
    let space = |c: char| c.is_ascii_whitespace() || c == '\x0b';
    text.split(',').try_fold(0, |bits, part| {
        let part = part.trim_matches(space);
        of(part).map(|b| bits | b).ok_or_else(|| {
            let text = format!("unrecognized privilege type: \"{part}\"");
            SqlError::new(states::INVALID_PARAMETER_VALUE, text)
        })
    })
}

/// The bits of a list of the privileges a kind of object has, each alone or with the right to grant it.
fn privileges(text: &str, known: &[(&str, u64)]) -> SqlResult<u64> {
    const OPTION: &str = " WITH GRANT OPTION";
    read_privileges(text, |part| {
        known.iter().find_map(|(name, bits)| {
            let rest = part.get(name.len()..)?;
            if !part[..name.len()].eq_ignore_ascii_case(name) {
                return None;
            }
            match rest {
                "" => Some(*bits),
                _ if rest.eq_ignore_ascii_case(OPTION) => Some(grant_option_for(*bits)),
                _ => None,
            }
        })
    })
}

const TABLE: &[(&str, u64)] = &[
    ("SELECT", ACL_SELECT),
    ("INSERT", ACL_INSERT),
    ("UPDATE", ACL_UPDATE),
    ("DELETE", ACL_DELETE),
    ("TRUNCATE", ACL_TRUNCATE),
    ("REFERENCES", ACL_REFERENCES),
    ("TRIGGER", ACL_TRIGGER),
    ("MAINTAIN", ACL_MAINTAIN),
];
const COLUMN: &[(&str, u64)] = &[
    ("SELECT", ACL_SELECT),
    ("INSERT", ACL_INSERT),
    ("UPDATE", ACL_UPDATE),
    ("REFERENCES", ACL_REFERENCES),
];
const SEQUENCE: &[(&str, u64)] =
    &[("USAGE", ACL_USAGE), ("SELECT", ACL_SELECT), ("UPDATE", ACL_UPDATE)];
const DATABASE: &[(&str, u64)] = &[
    ("CREATE", ACL_CREATE),
    ("TEMPORARY", ACL_CREATE_TEMP),
    ("TEMP", ACL_CREATE_TEMP),
    ("CONNECT", ACL_CONNECT),
];
const FUNCTION: &[(&str, u64)] = &[("EXECUTE", ACL_EXECUTE)];
const USAGE: &[(&str, u64)] = &[("USAGE", ACL_USAGE)];
const SCHEMA: &[(&str, u64)] = &[("CREATE", ACL_CREATE), ("USAGE", ACL_USAGE)];
const TABLESPACE: &[(&str, u64)] = &[("CREATE", ACL_CREATE)];
const PARAMETER: &[(&str, u64)] = &[("SET", ACL_SET), ("ALTER SYSTEM", ACL_ALTER_SYSTEM)];
const LARGE_OBJECT: &[(&str, u64)] = &[("SELECT", ACL_SELECT), ("UPDATE", ACL_UPDATE)];

/// How the role is given.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Who {
    Name,
    Oid,
    Current,
}

/// How the object is given.
#[derive(Clone, Copy, PartialEq, Eq)]
enum By {
    Name,
    Oid,
}

/// The role, and the place of the argument after it.
fn role(s: &mut Session, call: &FnCall, who: Who) -> SqlResult<(Oid, usize)> {
    Ok(match who {
        Who::Name => (role_oid_or_public(s, call.arg_str(0)?)?, 1),
        Who::Oid => (call.arg_oid(0)?, 1),
        Who::Current => (s.user, 0),
    })
}

type Answer = SqlResult<Option<Datum>>;

fn answer(mask: Option<u64>) -> Answer {
    Ok(mask.map(|m| (m != 0).into()))
}

fn table(s: &mut Session, call: &FnCall, by: By, at: usize) -> SqlResult<Oid> {
    if by == By::Name { table_oid(s, call.arg_str(at)?) } else { call.arg_oid(at) }
}

fn has_table(s: &mut Session, call: &mut FnCall, who: Who, by: By) -> Answer {
    let (who, at) = role(s, call, who)?;
    let table = table(s, call, by, at)?;
    let mode = privileges(call.arg_str(at + 1)?, TABLE)?;
    answer(class_mask(s, table, who, mode, true)?)
}

fn has_sequence(s: &mut Session, call: &mut FnCall, who: Who, by: By) -> Answer {
    let (who, at) = role(s, call, who)?;
    let mode = privileges(call.arg_str(at + 1)?, SEQUENCE)?;
    let sequence = table(s, call, by, at)?;
    let kind = get_rel_relkind(s, sequence)?;
    if kind == 0 {
        return Ok(None);
    }
    if kind != pg_class::RELKIND_SEQUENCE {
        let name = match by {
            By::Name => call.arg_str(at)?.to_owned(),
            By::Oid => get_rel_name(s, sequence)?.unwrap_or_default(),
        };
        let text = format!("\"{name}\" is not a sequence");
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text));
    }
    answer(class_mask(s, sequence, who, mode, true)?)
}

fn has_any_column(s: &mut Session, call: &mut FnCall, who: Who, by: By) -> Answer {
    let (who, at) = role(s, call, who)?;
    let table = table(s, call, by, at)?;
    let mode = privileges(call.arg_str(at + 1)?, COLUMN)?;
    // The whole table, and then each of its columns.
    match class_mask(s, table, who, mode, true)? {
        None => Ok(None),
        Some(0) => {
            let result = attribute_check_all(s, table, who, mode, true)?;
            Ok(Some((result == AclResult::Ok).into()))
        }
        Some(_) => Ok(Some(true.into())),
    }
}

/// The number of a column; 0 when it was dropped or the table is not there.
fn column_number(s: &mut Session, table: Oid, name: &str) -> SqlResult<i16> {
    if let Some(row) = s.lookup(CacheId::Attname, &[table.into(), name.into()])? {
        let dropped = row.bool(pg_attribute::ATTISDROPPED)?;
        return if dropped { Ok(0) } else { row.need(pg_attribute::ATTNUM)?.as_i16() };
    }
    let Some(table) = get_rel_name(s, table)? else { return Ok(0) };
    let text = format!("column \"{name}\" of relation \"{table}\" does not exist");
    Err(SqlError::new(states::UNDEFINED_COLUMN, text))
}

fn has_column(s: &mut Session, call: &mut FnCall, who: Who, by: By, column: By) -> Answer {
    let (who, at) = role(s, call, who)?;
    let table = table(s, call, by, at)?;
    let number = match column {
        By::Name => column_number(s, table, call.arg_str(at + 1)?)?,
        By::Oid => call.arg_i16(at + 1)?,
    };
    let mode = privileges(call.arg_str(at + 2)?, COLUMN)?;
    if number == 0 {
        return Ok(None);
    }
    // That of the column first, which says whether it is there.
    match attribute_mask(s, table, number, who, mode, true)? {
        None => Ok(None),
        Some(0) => answer(class_mask(s, table, who, mode, true)?),
        some => answer(some),
    }
}

/// The objects that are not relations.
struct Kind {
    catalog: Oid,
    known: &'static [(&'static str, u64)],
}

fn object_oid(s: &mut Session, catalog: Oid, name: &str) -> SqlResult<Oid> {
    let (kind, noun, state) = match catalog {
        pg_proc::PROCEDURE_RELATION_ID => (Reg::Procedure, "function", states::UNDEFINED_FUNCTION),
        pg_type::TYPE_RELATION_ID => (Reg::Type, "type", states::UNDEFINED_OBJECT),
        _ => return oid_by_name(s, catalog, name, false),
    };
    let oid = read(s, kind, name, false)??;
    if oid.is_valid() {
        return Ok(oid);
    }
    Err(SqlError::new(state, format!("{noun} \"{name}\" does not exist")))
}

fn has_object(s: &mut Session, call: &mut FnCall, kind: Kind, who: Who, by: By) -> Answer {
    let (who, at) = role(s, call, who)?;
    let object = match by {
        By::Name => object_oid(s, kind.catalog, call.arg_str(at)?)?,
        By::Oid => call.arg_oid(at)?,
    };
    let mode = privileges(call.arg_str(at + 1)?, kind.known)?;
    answer(object_mask(s, kind.catalog, object, who, mode, true)?)
}

fn has_large_object(s: &mut Session, call: &mut FnCall, who: Who) -> Answer {
    let (who, at) = role(s, call, who)?;
    let object = call.arg_oid(at)?;
    let mode = privileges(call.arg_str(at + 1)?, LARGE_OBJECT)?;
    if !large_object_exists(s, object)? {
        return Ok(None);
    }
    if s.guc.on("lo_compat_privileges", false) {
        return Ok(Some(true.into()));
    }
    let catalog = pg_largeobject_metadata::LARGE_OBJECT_METADATA_RELATION_ID;
    answer(object_mask(s, catalog, object, who, mode, true)?)
}

fn has_parameter(s: &mut Session, call: &mut FnCall, who: Who) -> Answer {
    let at = usize::from(who != Who::Current);
    let mode = privileges(call.arg_str(at + 1)?, PARAMETER)?;
    let (who, _) = role(s, call, who)?;
    answer(Some(parameter_mask(s, call.arg_str(at)?, who, mode, true)?))
}

/// What a role is of another: a member (`CREATE`), one with its privileges (`USAGE`), one that can become it (`SET`) or one
/// that manages it (the right to grant).
fn role_privileges(text: &str) -> SqlResult<u64> {
    read_privileges(text, |part| {
        let known = [("USAGE", ACL_USAGE), ("MEMBER", ACL_CREATE), ("SET", ACL_SET)];
        known.iter().find_map(|(name, bits)| {
            let rest = part.get(name.len()..)?;
            if !part[..name.len()].eq_ignore_ascii_case(name) {
                return None;
            }
            let options = [" WITH GRANT OPTION", " WITH ADMIN OPTION"];
            match rest {
                "" => Some(*bits),
                _ if options.iter().any(|o| rest.eq_ignore_ascii_case(o)) => {
                    Some(grant_option_for(ACL_CREATE))
                }
                _ => None,
            }
        })
    })
}

fn has_role(s: &mut Session, call: &mut FnCall, who: Who, by: By) -> Answer {
    // Here `public` is not a role.
    let (who, at) = match who {
        Who::Name => (role_oid(s, call.arg_str(0)?, false)?, 1),
        Who::Oid => (call.arg_oid(0)?, 1),
        Who::Current => (s.user, 0),
    };
    let role = match by {
        By::Name => role_oid(s, call.arg_str(at)?, false)?,
        By::Oid => call.arg_oid(at)?,
    };
    let mode = role_privileges(call.arg_str(at + 1)?)?;
    let has = (mode & grant_option_for(ACL_CREATE) != 0 && is_admin_of_role(s, who, role)?)
        || (mode & ACL_CREATE != 0 && is_member_of_role(s, who, role)?)
        || (mode & ACL_USAGE != 0 && has_privs_of_role(s, who, role)?)
        || (mode & ACL_SET != 0 && member_can_set_role(s, who, role)?);
    Ok(Some(has.into()))
}

macro_rules! questions {
    ($($prefix:literal $function:ident $(($catalog:path, $known:ident))?;)*) => {
        const QUESTIONS: &[(&str, PgFn)] = &[$(
            (concat!($prefix, "_name_name"), |s, c| $function(s, c, $(Kind { catalog: $catalog, known: $known },)? Who::Name, By::Name)),
            (concat!($prefix, "_name"), |s, c| $function(s, c, $(Kind { catalog: $catalog, known: $known },)? Who::Current, By::Name)),
            (concat!($prefix, "_name_id"), |s, c| $function(s, c, $(Kind { catalog: $catalog, known: $known },)? Who::Name, By::Oid)),
            (concat!($prefix, "_id"), |s, c| $function(s, c, $(Kind { catalog: $catalog, known: $known },)? Who::Current, By::Oid)),
            (concat!($prefix, "_id_name"), |s, c| $function(s, c, $(Kind { catalog: $catalog, known: $known },)? Who::Oid, By::Name)),
            (concat!($prefix, "_id_id"), |s, c| $function(s, c, $(Kind { catalog: $catalog, known: $known },)? Who::Oid, By::Oid)),
        )*];
    };
}

questions! {
    "has_table_privilege" has_table;
    "has_sequence_privilege" has_sequence;
    "has_any_column_privilege" has_any_column;
    "has_database_privilege" has_object(pg_database::DATABASE_RELATION_ID, DATABASE);
    "has_foreign_data_wrapper_privilege" has_object(pg_foreign_data_wrapper::FOREIGN_DATA_WRAPPER_RELATION_ID, USAGE);
    "has_function_privilege" has_object(pg_proc::PROCEDURE_RELATION_ID, FUNCTION);
    "has_language_privilege" has_object(pg_language::LANGUAGE_RELATION_ID, USAGE);
    "has_schema_privilege" has_object(pg_namespace::NAMESPACE_RELATION_ID, SCHEMA);
    "has_server_privilege" has_object(pg_foreign_server::FOREIGN_SERVER_RELATION_ID, USAGE);
    "has_tablespace_privilege" has_object(pg_tablespace::TABLE_SPACE_RELATION_ID, TABLESPACE);
    "has_type_privilege" has_object(pg_type::TYPE_RELATION_ID, USAGE);
    "pg_has_role" has_role;
}

macro_rules! columns {
    ($($name:literal $who:ident $by:ident $column:ident;)*) => {
        const COLUMNS: &[(&str, PgFn)] = &[
            $((concat!("has_column_privilege_", $name), |s, c| {
                has_column(s, c, Who::$who, By::$by, By::$column)
            }),)*
            ("has_parameter_privilege_name_name", |s, c| has_parameter(s, c, Who::Name)),
            ("has_parameter_privilege_name", |s, c| has_parameter(s, c, Who::Current)),
            ("has_parameter_privilege_id_name", |s, c| has_parameter(s, c, Who::Oid)),
            ("has_largeobject_privilege_name_id", |s, c| has_large_object(s, c, Who::Name)),
            ("has_largeobject_privilege_id", |s, c| has_large_object(s, c, Who::Current)),
            ("has_largeobject_privilege_id_id", |s, c| has_large_object(s, c, Who::Oid)),
        ];
    };
}

columns! {
    "name_name_name" Name Name Name;
    "name_name_attnum" Name Name Oid;
    "name_id_name" Name Oid Name;
    "name_id_attnum" Name Oid Oid;
    "id_name_name" Oid Name Name;
    "id_name_attnum" Oid Name Oid;
    "id_id_name" Oid Oid Name;
    "id_id_attnum" Oid Oid Oid;
    "name_name" Current Name Name;
    "name_attnum" Current Name Oid;
    "id_name" Current Oid Name;
    "id_attnum" Current Oid Oid;
}

pub(super) fn functions() -> Vec<(&'static str, PgFn)> {
    [QUESTIONS, COLUMNS].concat()
}
