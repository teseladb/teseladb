//! Translated from `ATExecChangeOwner` of commands/tablecmds.c and `AlterTypeOwnerInternal` of commands/typecmds.c of the
//! reference (see NOTICE).

use teseladb_rel_catalog::acl::{Acl, check_can_set_role, is_superuser, object_check, require};
use teseladb_rel_catalog::dependency::{DependencyType, change_owner, rows_on, sequence_owner};
use teseladb_rel_catalog::forms::{Form, PgAttribute, PgClass, PgNamespace};
use teseladb_rel_catalog::lsyscache::{
    format_type_be, get_namespace_name, get_range_multirange, get_rel_name, get_rel_relkind,
};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::ids::{pg_attribute, pg_class::*, pg_type};
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_lang::tables::require_owner;
use teseladb_rel_nodes::{ACL_CREATE, ObjectType};

use super::{unsupported_kind, wrong_kind};
use crate::rows::{class, forms, save, type_row};

fn acl_with_owner(list: Option<Datum>, old: Oid, new: Oid) -> SqlResult<Option<Datum>> {
    list.map(|l| Acl::from_datum(&l)?.with_owner(old, new).to_datum()).transpose()
}

/// Gives a type, with those made with it, to another role. It asks nothing.
pub(crate) fn give_type(s: &mut Session, type_oid: Oid, to: Oid) -> SqlResult<()> {
    let mut form = type_row(s, type_oid)?;
    form.typacl = acl_with_owner(form.typacl.take(), form.typowner, to)?;
    form.typowner = to;
    save(s, &form)?;
    if form.typarray.is_valid() {
        give_type(s, form.typarray, to)?;
    }
    if form.typtype == pg_type::TYPTYPE_RANGE {
        let multirange = get_range_multirange(s, type_oid)?;
        if !multirange.is_valid() {
            let name = format_type_be(s, type_oid)?;
            let text = format!("could not find multirange type for data type {name}");
            return Err(SqlError::new(states::UNDEFINED_OBJECT, text));
        }
        give_type(s, multirange, to)?;
    }
    Ok(())
}

/// Whether the owner of a relation can be changed. An index asked for by its name stays as it is.
fn check_kind(s: &mut Session, form: &PgClass, to: Oid) -> SqlResult<bool> {
    let name = &form.relname;
    const OF_TABLE: &str = "Change the ownership of the index's table instead.";
    match form.relkind {
        RELKIND_RELATION
        | RELKIND_VIEW
        | RELKIND_MATVIEW
        | RELKIND_FOREIGN_TABLE
        | RELKIND_PARTITIONED_TABLE => {}
        RELKIND_INDEX => {
            if form.relowner != to {
                let text = format!("cannot change owner of index \"{name}\"");
                let state = states::WRONG_OBJECT_TYPE;
                s.notice(SqlError::message(Severity::Warning, state, text).hint(OF_TABLE));
            }
            return Ok(false);
        }
        RELKIND_PARTITIONED_INDEX => {
            let text = format!("cannot change owner of index \"{name}\"");
            return Err(wrong_kind(text).hint(OF_TABLE));
        }
        RELKIND_SEQUENCE => {
            if form.relowner == to {
                return Ok(true);
            }
            for how in [DependencyType::Auto, DependencyType::Internal] {
                if let Some((table, _)) = sequence_owner(s, form.oid, how)? {
                    let table = get_rel_name(s, table)?.unwrap_or_default();
                    let text = format!("cannot change owner of sequence \"{name}\"");
                    return Err(SqlError::unsupported(text)
                        .detail(format!("Sequence \"{name}\" is linked to table \"{table}\".")));
                }
            }
        }
        RELKIND_COMPOSITE_TYPE => {
            let text = format!("\"{name}\" is a composite type");
            return Err(wrong_kind(text).hint("Use ALTER TYPE instead."));
        }
        kind => {
            let text = format!("cannot change owner of relation \"{name}\"");
            return Err(unsupported_kind(text, kind));
        }
    }
    Ok(true)
}

fn check_rights(s: &mut Session, form: &PgClass, to: Oid) -> SqlResult<()> {
    let user = s.user;
    if is_superuser(s, user)? {
        return Ok(());
    }
    let relation = s.relation(form.oid)?;
    require_owner(s, &relation)?;
    check_can_set_role(s, user, to)?;
    let schema = form.relnamespace;
    let result = object_check(s, PgNamespace::CATALOG, schema, to, ACL_CREATE)?;
    let name = get_namespace_name(s, schema)?.unwrap_or_default();
    require(result, ObjectType::ObjectSchema, &name)
}

/// `OWNER TO`. `inside` is for what goes with another object, about which nothing is asked.
pub(crate) fn give_relation(
    s: &mut Session,
    relation: Oid,
    to: Oid,
    inside: bool,
    mode: i32,
) -> SqlResult<()> {
    s.txn().lock_table(s, relation, mode, WaitPolicy::Block)?;
    let mut form = class(s, relation)?;
    if !inside && !check_kind(s, &form, to)? || form.relowner == to {
        return Ok(());
    }
    if !inside {
        check_rights(s, &form, to)?;
    }
    let old = std::mem::replace(&mut form.relowner, to);
    form.relacl = acl_with_owner(form.relacl.take(), old, to)?;
    save(s, &form)?;
    let filter = [(pg_attribute::ATTRELID, relation.into())];
    for mut column in forms::<PgAttribute>(s, &filter)? {
        if !column.attisdropped && column.attacl.is_some() {
            column.attacl = acl_with_owner(column.attacl.take(), old, to)?;
            save(s, &column)?;
        }
    }
    let kind = form.relkind;
    if !matches!(
        kind,
        RELKIND_COMPOSITE_TYPE | RELKIND_INDEX | RELKIND_PARTITIONED_INDEX | RELKIND_TOASTVALUE
    ) {
        change_owner(s, PgClass::CATALOG, relation, to)?;
    }
    if form.reltype.is_valid() {
        give_type(s, form.reltype, to)?;
    }
    if matches!(kind, RELKIND_RELATION | RELKIND_PARTITIONED_TABLE | RELKIND_MATVIEW) {
        for index in s.relation(relation)?.indexes.clone() {
            give_relation(s, index, to, true, mode)?;
        }
    }
    let how = [DependencyType::Auto, DependencyType::Internal].map(DependencyType::letter);
    for row in rows_on(s, ObjectAddress::new(PgClass::CATALOG, relation))? {
        if row.refobjsubid != 0
            && row.classid == PgClass::CATALOG
            && row.objsubid == 0
            && how.contains(&row.deptype)
            && get_rel_relkind(s, row.objid)? == RELKIND_SEQUENCE
        {
            give_relation(s, row.objid, to, true, mode)?;
        }
    }
    Ok(())
}
