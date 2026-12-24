//! The names with dots and the schemas they name.

use teseladb_rel_core::ids::pg_class::RELPERSISTENCE_PERMANENT;
use teseladb_rel_core::ids::pg_namespace::NAMESPACE_RELATION_ID;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{ACL_CREATE, ACL_USAGE, Node, ObjectType, RangeVar};

use super::{access_temp_namespace, is_any_temp_namespace, path, temp};
use crate::acl::{object_check, require};
use crate::known::PG_TOAST_NAMESPACE;
use crate::lsyscache::{get_database_name, get_oid, quote_identifier};

/// The other name of the temporary schema of the session.
const TEMP: &str = "pg_temp";

/// A name with its schema, if it was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QualifiedName {
    /// The schema.
    pub schema: Option<String>,
    /// The name.
    pub name: String,
}

fn text(node: &Node) -> SqlResult<&str> {
    node.as_string().ok_or_else(|| SqlError::internal("unexpected node type in name list"))
}

fn too_many(what: &str, names: &[Node]) -> SqlError {
    let names = name_list_to_string(names);
    let text = format!("improper {what} name (too many dotted names): {names}");
    SqlError::new(states::SYNTAX_ERROR, text)
}

/// Takes a list of names apart.
pub fn qualified_name(s: &mut Session, names: &[Node]) -> SqlResult<QualifiedName> {
    let (schema, name) = match names {
        [name] => (None, name),
        [schema, name] => (Some(schema), name),
        [database, schema, name] => {
            let current = s.database;
            if get_database_name(s, current)?.as_deref() != Some(text(database)?) {
                return Err(SqlError::unsupported(format!(
                    "cross-database references are not implemented: {}",
                    name_list_to_string(names)
                )));
            }
            (Some(schema), name)
        }
        _ => return Err(too_many("qualified", names)),
    };
    let schema = schema.map(|n| text(n).map(str::to_owned)).transpose()?;
    Ok(QualifiedName { schema, name: text(name)?.to_owned() })
}

/// The relation a list of names stands for.
pub fn range_var(names: &[Node]) -> SqlResult<RangeVar> {
    let (database, schema, name) = match names {
        [name] => (None, None, name),
        [schema, name] => (None, Some(schema), name),
        [database, schema, name] => (Some(database), Some(schema), name),
        _ => return Err(too_many("relation", names)),
    };
    let owned = |n: Option<&Node>| n.map(|n| text(n).map(str::to_owned)).transpose();
    Ok(RangeVar {
        catalogname: owned(database)?,
        schemaname: owned(schema)?,
        relname: owned(Some(name))?,
        inh: true,
        relpersistence: RELPERSISTENCE_PERMANENT,
        location: -1,
        ..RangeVar::default()
    })
}

/// A list of names as it was written, for a message.
pub fn name_list_to_string(names: &[Node]) -> String {
    names.iter().map(|n| n.as_string().unwrap_or("*")).collect::<Vec<_>>().join(".")
}

/// The same with each name between quotes if it needs them.
pub fn name_list_to_quoted_string(s: &Session, names: &[Node]) -> String {
    let name = |n: &Node| quote_identifier(s, n.as_string().unwrap_or_default());
    names.iter().map(name).collect::<Vec<_>>().join(".")
}

/// A schema by its name.
pub fn get_namespace_oid(s: &mut Session, name: &str, missing_ok: bool) -> SqlResult<Oid> {
    let oid = get_oid(s, CacheId::Namespacename, &[name.into()])?;
    if oid.is_valid() || missing_ok {
        return Ok(oid);
    }
    Err(SqlError::new(states::UNDEFINED_SCHEMA, format!("schema \"{name}\" does not exist")))
}

/// A schema by its name, without asking whether the user can use it.
pub fn lookup_namespace_no_error(s: &mut Session, name: &str) -> SqlResult<Oid> {
    if name == TEMP {
        return temp::current(s).map(|t| t.schema);
    }
    get_namespace_oid(s, name, true)
}

/// The schema a name was written with. The user has to be able to use it.
pub fn lookup_explicit_namespace(s: &mut Session, name: &str, missing_ok: bool) -> SqlResult<Oid> {
    if name == TEMP {
        let schema = temp::current(s)?.schema;
        if schema.is_valid() {
            return Ok(schema);
        }
        // Without one, it fails as any other name that is not there.
    }
    let schema = get_namespace_oid(s, name, missing_ok)?;
    if schema.is_valid() {
        allow(s, schema, name, ACL_USAGE)?;
    }
    Ok(schema)
}

fn allow(s: &mut Session, schema: Oid, name: &str, mode: u64) -> SqlResult<()> {
    let user = s.user;
    let result = object_check(s, NAMESPACE_RELATION_ID, schema, user, mode)?;
    require(result, ObjectType::ObjectSchema, name)
}

/// A schema to create something in. The user has to be able to.
pub fn lookup_creation_namespace(s: &mut Session, name: &str) -> SqlResult<Oid> {
    if name == TEMP {
        return access_temp_namespace(s).map(|t| t.schema);
    }
    let schema = get_namespace_oid(s, name, false)?;
    allow(s, schema, name, ACL_CREATE)?;
    Ok(schema)
}

/// Fails if an object cannot go from a schema to another.
pub fn check_set_namespace(s: &mut Session, old: Oid, new: Oid) -> SqlResult<()> {
    if is_any_temp_namespace(s, new)? || is_any_temp_namespace(s, old)? {
        return Err(SqlError::unsupported("cannot move objects into or out of temporary schemas"));
    }
    if [old, new].contains(&PG_TOAST_NAMESPACE) {
        return Err(SqlError::unsupported("cannot move objects into or out of TOAST schema"));
    }
    Ok(())
}

/// Where something is created, by the schema it was written with. It does not ask whether the user can.
pub fn creation_namespace(s: &mut Session, schema: Option<&str>) -> SqlResult<Oid> {
    if let Some(schema) = schema.filter(|n| *n != TEMP) {
        return get_namespace_oid(s, schema, false);
    }
    let path = path::active(s)?;
    if schema.is_some() || path.temp_pending {
        return access_temp_namespace(s).map(|t| t.schema);
    }
    if !path.creation.is_valid() {
        let text = "no schema has been selected to create in";
        return Err(SqlError::new(states::UNDEFINED_SCHEMA, text));
    }
    Ok(path.creation)
}
