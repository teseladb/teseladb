//! Translated from catalog/pg_type.c of the reference (see NOTICE): the names of the types that come with others.

use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lsyscache::{
    get_array_type, get_element_type, get_oid, get_typisdefined,
};
use teseladb_rel_catalog::namespace::{
    QualifiedName, creation_namespace, is_any_temp_namespace, qualified_name,
};
use teseladb_rel_core::security::SecurityContext;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::Node;

use crate::names::{NAME_MAX, clip, make_object_name};
use crate::rows::{save, type_row};
use crate::schema::can_create_in;

/// The type of a schema with a name, or 0.
pub(super) fn named_type(s: &mut Session, name: &str, schema: Oid) -> SqlResult<Oid> {
    get_oid(s, CacheId::Typenamensp, &[name.into(), schema.into()])
}

pub(super) fn exists(name: &str) -> SqlError {
    SqlError::new(states::DUPLICATE_OBJECT, format!("type \"{name}\" already exists"))
}

/// The name and the schema of a new type.
pub(super) fn creation_place(s: &mut Session, names: &[Node]) -> SqlResult<(String, Oid)> {
    let QualifiedName { schema, name } = qualified_name(s, names)?;
    let schema = creation_namespace(s, schema.as_deref())?;
    Ok((name, schema))
}

/// The same, when the user can make objects there.
pub(super) fn place_for(s: &mut Session, names: &[Node]) -> SqlResult<(String, Oid)> {
    let (name, schema) = creation_place(s, names)?;
    can_create_in(s, schema)?;
    if s.slot::<SecurityContext>().restricted && is_any_temp_namespace(s, schema)? {
        let text =
            "cannot create a type in a temporary schema within security-restricted operation";
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text));
    }
    Ok((name, schema))
}

/// Fails for a name that a type has already, unless it is an array that can have another.
pub(super) fn free_name(s: &mut Session, name: &str, schema: Oid) -> SqlResult<()> {
    let known = named_type(s, name, schema)?;
    if known.is_valid() && !make_way(s, known, name, schema)? {
        return Err(exists(name));
    }
    Ok(())
}

/// A free name for the array of a type.
pub fn array_name(s: &mut Session, name: &str, schema: Oid) -> SqlResult<String> {
    let mut array = make_object_name("", Some(name), None);
    let mut pass = 0;
    while named_type(s, &array, schema)?.is_valid() {
        pass += 1;
        array = make_object_name("", Some(name), Some(&pass.to_string()));
    }
    Ok(array)
}

/// Changes the name of a type and that of its array.
pub fn rename_type(s: &mut Session, type_oid: Oid, name: &str) -> SqlResult<()> {
    let mut form = type_row(s, type_oid)?;
    let old = named_type(s, name, form.typnamespace)?;
    if old.is_valid() && !(get_typisdefined(s, old)? && make_way(s, old, name, form.typnamespace)?)
    {
        return Err(exists(name));
    }
    form.typname = name.to_owned();
    save(s, &form)?;
    // The array that was in the way has a new name already.
    if form.typarray.is_valid() && form.typarray != old {
        let array = array_name(s, name, form.typnamespace)?;
        rename_type(s, form.typarray, &array)?;
    }
    Ok(())
}

/// Gives another name to a type whose name is wanted, when it is an array the server named. `false` when it is not. A type
/// that is only declared is left for who wants to define it.
pub fn make_way(s: &mut Session, type_oid: Oid, name: &str, schema: Oid) -> SqlResult<bool> {
    if !get_typisdefined(s, type_oid)? {
        return Ok(true);
    }
    let element = get_element_type(s, type_oid)?;
    if !element.is_valid() || get_array_type(s, element)? != type_oid {
        return Ok(false);
    }
    let other = array_name(s, name, schema)?;
    rename_type(s, type_oid, &other)?;
    // The rest of the command can meet it again.
    increment(s)?;
    Ok(true)
}

/// The name of the multirange of a range.
pub fn multirange_name(s: &mut Session, range: &str, schema: Oid) -> SqlResult<String> {
    const SUFFIX: usize = 12;
    let name = match range.find("range") {
        Some(at) => format!("{}multi{}", &range[..at], &range[at..]),
        None => format!("{}_multirange", clip(range, NAME_MAX + 1 - SUFFIX)),
    };
    let name = clip(&name, NAME_MAX).to_owned();
    if named_type(s, &name, schema)?.is_valid() {
        let detail = format!("Failed while creating a multirange type for type \"{range}\".");
        return Err(exists(&name).detail(detail).hint(
            "You can manually specify a multirange type name using the \"multirange_type_name\" attribute.",
        ));
    }
    Ok(name)
}
