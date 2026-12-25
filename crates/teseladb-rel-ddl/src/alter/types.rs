//! Translated from the changes of the name, the schema and the owner of a type of commands/typecmds.c of the reference (see
//! NOTICE).

use teseladb_rel_catalog::acl::{
    AclResult, check_can_set_role, denied_type, is_superuser, object_check, owner_check, require,
};
use teseladb_rel_catalog::dependency::{change_owner, change_reference};
use teseladb_rel_catalog::forms::{Form, PgNamespace, PgType};
use teseladb_rel_catalog::lock;
use teseladb_rel_catalog::lsyscache::{
    format_type_be, get_array_type, get_element_type, get_multirange_range, get_namespace_name,
    get_oid, get_rel_relkind,
};
use teseladb_rel_catalog::namespace::{check_set_namespace, lookup_creation_namespace};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::object::address::type_oid;
use teseladb_rel_core::ids::{pg_class::RELKIND_COMPOSITE_TYPE, pg_type as t};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{ACL_CREATE, Node, ObjectType, TypeName};
use teseladb_rel_parse::analyze::type_name::typename_type;

use super::incomplete;
use super::relation::{move_row, rename_to};
use crate::alter_table::{give_relation, give_type};
use crate::rows::{save, type_row};
use crate::table::{ConstraintOwner, move_constraints};
use crate::types::rename_type;

fn wrong_kind(text: String) -> SqlError {
    SqlError::new(states::WRONG_OBJECT_TYPE, text)
}

/// The name of a type as a command gives it.
fn name_of(object: &Node) -> SqlResult<TypeName> {
    match object {
        Node::TypeName(name) => Ok((**name).clone()),
        Node::List(names) => {
            Ok(TypeName { names: names.clone(), typemod: -1, location: -1, ..TypeName::default() })
        }
        _ => Err(incomplete("type")),
    }
}

/// A type that is defined, by its name.
pub(crate) fn named(s: &mut Session, object: &Node) -> SqlResult<PgType> {
    typename_type(s, &name_of(object)?, None).map(|(form, _)| form)
}

/// Fails for a type of another role.
pub(crate) fn own(s: &mut Session, type_oid: Oid) -> SqlResult<()> {
    let user = s.user;
    if owner_check(s, PgType::CATALOG, type_oid, user)? {
        return Ok(());
    }
    Err(denied_type(s, AclResult::NotOwner, type_oid)?)
}

fn check_domain(s: &mut Session, kind: ObjectType, form: &PgType) -> SqlResult<()> {
    if kind == ObjectType::ObjectDomain && form.typtype != t::TYPTYPE_DOMAIN {
        return Err(wrong_kind(format!("{} is not a domain", format_type_be(s, form.oid)?)));
    }
    Ok(())
}

/// Whether a type is that of the rows of a table, which goes with it.
fn is_of_table(s: &mut Session, form: &PgType) -> SqlResult<bool> {
    Ok(form.typtype == t::TYPTYPE_COMPOSITE
        && get_rel_relkind(s, form.typrelid)? != RELKIND_COMPOSITE_TYPE)
}

fn row_type(s: &mut Session, type_oid: Oid) -> SqlResult<SqlError> {
    let text = format!("{} is a table's row type", format_type_be(s, type_oid)?);
    Ok(wrong_kind(text).hint("Use ALTER TABLE instead."))
}

fn array(s: &mut Session, type_oid: Oid, element: Oid) -> SqlResult<SqlError> {
    let text = format!("cannot alter array type {}", format_type_be(s, type_oid)?);
    let hint = format!(
        "You can alter type {}, which will alter the array type as well.",
        format_type_be(s, element)?
    );
    Ok(wrong_kind(text).hint(hint))
}

/// Fails for a type that goes with something else.
fn is_its_own(s: &mut Session, form: &PgType) -> SqlResult<()> {
    if is_of_table(s, form)? {
        return Err(row_type(s, form.oid)?);
    }
    let element = get_element_type(s, form.oid)?;
    if element.is_valid() {
        return Err(array(s, form.oid, element)?);
    }
    Ok(())
}

/// `ALTER TYPE … RENAME TO`: `RenameType`.
pub(super) fn rename(
    s: &mut Session,
    kind: ObjectType,
    object: &Node,
    new: &str,
) -> SqlResult<ObjectAddress> {
    let form = named(s, object)?;
    own(s, form.oid)?;
    check_domain(s, kind, &form)?;
    is_its_own(s, &form)?;
    if form.typtype == t::TYPTYPE_COMPOSITE {
        rename_to(s, form.typrelid, new, false)?;
    } else {
        rename_type(s, form.oid, new)?;
    }
    Ok(ObjectAddress::new(PgType::CATALOG, form.oid))
}

/// `ALTER TYPE … SET SCHEMA`: `AlterTypeNamespace`.
pub(super) fn set_schema(
    s: &mut Session,
    kind: ObjectType,
    object: &Node,
    new: &str,
) -> SqlResult<(ObjectAddress, Oid)> {
    let form = named(s, object)?;
    check_domain(s, kind, &form)?;
    let to = lookup_creation_namespace(s, new)?;
    let old = move_named(s, form.oid, to, false, &mut Vec::new())?;
    Ok((ObjectAddress::new(PgType::CATALOG, form.oid), old))
}

/// `AlterTypeNamespace_oid`. What goes with something else stays when `ignore`, and then the old schema is 0.
pub(super) fn move_named(
    s: &mut Session,
    type_oid: Oid,
    to: Oid,
    ignore: bool,
    moved: &mut Vec<ObjectAddress>,
) -> SqlResult<Oid> {
    own(s, type_oid)?;
    let element = get_element_type(s, type_oid)?;
    if element.is_valid() && get_array_type(s, element)? == type_oid {
        return if ignore { Ok(Oid::INVALID) } else { Err(array(s, type_oid, element)?) };
    }
    let how = if ignore { Move::IfItsOwn } else { Move::Named };
    move_type(s, type_oid, to, how, moved)
}

/// How a type goes to another schema.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Move {
    /// With the relation whose rows it is of.
    WithRelation,
    /// With its element.
    Array,
    /// By its name: that of a table is an error.
    Named,
    /// That of a table stays.
    IfItsOwn,
}

/// `AlterTypeNamespaceInternal`. It gives the old schema.
pub(super) fn move_type(
    s: &mut Session,
    type_oid: Oid,
    to: Oid,
    how: Move,
    moved: &mut Vec<ObjectAddress>,
) -> SqlResult<Oid> {
    let address = ObjectAddress::new(PgType::CATALOG, type_oid);
    if moved.contains(&address) {
        return Ok(Oid::INVALID);
    }
    let mut form = type_row(s, type_oid)?;
    let from = form.typnamespace;
    if from != to {
        check_set_namespace(s, from, to)?;
        let keys = [form.typname.as_str().into(), to.into()];
        if get_oid(s, CacheId::Typenamensp, &keys)?.is_valid() {
            let schema = get_namespace_name(s, to)?.unwrap_or_default();
            let text = format!("type \"{}\" already exists in schema \"{schema}\"", form.typname);
            return Err(SqlError::new(states::DUPLICATE_OBJECT, text));
        }
    }
    let of_table = is_of_table(s, &form)?;
    match how {
        Move::IfItsOwn if of_table => return Ok(Oid::INVALID),
        Move::Named | Move::Array if of_table => return Err(row_type(s, type_oid)?),
        _ => {}
    }
    let composite = form.typtype == t::TYPTYPE_COMPOSITE && !of_table;
    if from != to {
        form.typnamespace = to;
        save(s, &form)?;
    }
    if composite {
        move_row(s, form.typrelid, to, false, moved)?;
        move_constraints(s, ConstraintOwner::Relation(form.typrelid), from, to, moved)?;
    } else if form.typtype == t::TYPTYPE_DOMAIN {
        move_constraints(s, ConstraintOwner::Domain(type_oid), from, to, moved)?;
    }
    if from != to
        && !of_table
        && how != Move::Array
        && change_reference(s, address, PgNamespace::CATALOG, from, to)? != 1
    {
        let name = format_type_be(s, type_oid)?;
        let text = format!("could not change schema dependency for type \"{name}\"");
        return Err(SqlError::internal(text));
    }
    moved.push(address);
    if form.typarray.is_valid() {
        move_type(s, form.typarray, to, Move::Array, moved)?;
    }
    Ok(from)
}

/// `ALTER TYPE … OWNER TO`: `AlterTypeOwner`.
pub(super) fn owner(
    s: &mut Session,
    kind: ObjectType,
    object: &Node,
    to: Oid,
) -> SqlResult<ObjectAddress> {
    let oid = type_oid(s, &name_of(object)?, false)?;
    let form = type_row(s, oid)?;
    check_domain(s, kind, &form)?;
    is_its_own(s, &form)?;
    if form.typtype == t::TYPTYPE_MULTIRANGE {
        let name = format_type_be(s, oid)?;
        let error = wrong_kind(format!("cannot alter multirange type {name}"));
        let range = get_multirange_range(s, oid)?;
        if !range.is_valid() {
            return Err(error);
        }
        let range = format_type_be(s, range)?;
        return Err(error.hint(format!(
            "You can alter type {range}, which will alter the multirange type as well."
        )));
    }
    if form.typowner != to {
        let user = s.user;
        if !is_superuser(s, user)? {
            own(s, oid)?;
            check_can_set_role(s, user, to)?;
            let schema = form.typnamespace;
            let result = object_check(s, PgNamespace::CATALOG, schema, to, ACL_CREATE)?;
            let name = get_namespace_name(s, schema)?.unwrap_or_default();
            require(result, ObjectType::ObjectSchema, &name)?;
        }
        give(s, &form, to)?;
    }
    Ok(ObjectAddress::new(PgType::CATALOG, oid))
}

/// Gives a type to another role without asking anything: `AlterTypeOwner_oid`.
pub(crate) fn give(s: &mut Session, form: &PgType, to: Oid) -> SqlResult<()> {
    if form.typtype == t::TYPTYPE_COMPOSITE {
        give_relation(s, form.typrelid, to, true, lock::ACCESS_EXCLUSIVE)?;
    } else {
        give_type(s, form.oid, to)?;
    }
    change_owner(s, PgType::CATALOG, form.oid, to)
}
