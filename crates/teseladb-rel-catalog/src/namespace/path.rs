//! The search path.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_namespace::NAMESPACE_RELATION_ID;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::ACL_USAGE;

use super::{access_temp_namespace, get_namespace_oid, temp};
use crate::acl::{AclResult, object_check, role_name_opt};
use crate::known::PG_CATALOG_NAMESPACE;

/// The path of a session that did not set one.
const DEFAULT: &str = "\"$user\", public";
/// The most bytes of a name, without the zero at its end.
const NAME_BYTES: usize = 63;

/// The search path as it is used.
#[derive(Debug, Default)]
pub(super) struct Path {
    /// The schemas, those that are searched without being named too.
    pub schemas: Vec<Oid>,
    /// Where what has no schema is created; the invalid identifier when no schema of the path exists.
    pub creation: Oid,
    /// Whether that is the temporary schema and it has to be made first.
    pub temp_pending: bool,
}

#[derive(Default)]
struct Slot {
    key: Option<(u64, u64, Oid)>,
    path: Rc<Path>,
}

/// The names of a list separated by a character, or `None` when the list is badly written.
pub fn split_identifiers(text: &str, separator: char) -> Option<Vec<String>> {
    let space = |c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c');
    let mut rest = text.trim_start_matches(space);
    let mut names = Vec::new();
    if rest.is_empty() {
        return Some(names);
    }
    loop {
        let mut name = String::new();
        if let Some(quoted) = rest.strip_prefix('"') {
            rest = quoted;
            loop {
                let end = rest.find('"')?;
                name.push_str(&rest[..end]);
                rest = &rest[end + 1..];
                let Some(more) = rest.strip_prefix('"') else { break };
                name.push('"');
                rest = more;
            }
        } else {
            let end = rest.find(|c| c == separator || space(c)).unwrap_or(rest.len());
            name = rest[..end].to_ascii_lowercase();
            rest = &rest[end..];
            // Only a quoted name can be empty: `SET search_path = ''` leaves one.
            if name.is_empty() {
                return None;
            }
        }
        name.truncate(name.floor_char_boundary(NAME_BYTES));
        names.push(name);
        rest = rest.trim_start_matches(space);
        if rest.is_empty() {
            return Some(names);
        }
        rest = rest.strip_prefix(separator)?.trim_start_matches(space);
    }
}

/// Whether a value can be the search path. The schemas that do not exist are left out when it is used.
pub fn check_search_path(value: &str) -> bool {
    split_identifiers(value, ',').is_some()
}

/// The path of the session now.
pub(super) fn active(s: &mut Session) -> SqlResult<Rc<Path>> {
    let key = Some((s.catalog().version(s), s.guc.version(), s.user));
    let slot = s.slot::<Slot>();
    if slot.key == key {
        return Ok(slot.path.clone());
    }
    let path = Rc::new(compute(s)?);
    *s.slot::<Slot>() = Slot { key, path: path.clone() };
    Ok(path)
}

/// Forgets the path worked out: the temporary schema of the session changed.
pub(super) fn forget(s: &mut Session) {
    s.slot::<Slot>().key = None;
}

fn compute(s: &mut Session) -> SqlResult<Path> {
    let text = s.guc.get("search_path").unwrap_or(DEFAULT).to_owned();
    let names =
        split_identifiers(&text, ',').ok_or_else(|| SqlError::internal("invalid list syntax"))?;
    let temp = temp::current(s)?.schema;
    let role = s.user;
    let mut path = Path::default();
    for name in names {
        let schema = match name.as_str() {
            "pg_temp" => {
                // It is the one to create in if it comes first, even if it is not there yet.
                path.temp_pending |= !temp.is_valid() && path.schemas.is_empty();
                temp
            }
            "$user" => match role_name_opt(s, role)? {
                Some(name) => usable(s, &name, role)?,
                None => Oid::INVALID,
            },
            name => usable(s, name, role)?,
        };
        if schema.is_valid() && !path.schemas.contains(&schema) {
            path.schemas.push(schema);
        }
    }
    path.creation = path.schemas.first().copied().unwrap_or_default();
    if !path.schemas.contains(&PG_CATALOG_NAMESPACE) {
        path.schemas.insert(0, PG_CATALOG_NAMESPACE);
    }
    if temp.is_valid() && !path.schemas.contains(&temp) {
        path.schemas.insert(0, temp);
    }
    Ok(path)
}

/// A schema of the path, if it is there and the role can use it.
fn usable(s: &mut Session, name: &str, role: Oid) -> SqlResult<Oid> {
    let schema = get_namespace_oid(s, name, true)?;
    let allowed = schema.is_valid()
        && object_check(s, NAMESPACE_RELATION_ID, schema, role, ACL_USAGE)? == AclResult::Ok;
    Ok(if allowed { schema } else { Oid::INVALID })
}

/// The schemas of the path; with `implicit`, those searched without being named too.
pub fn fetch_search_path(s: &mut Session, implicit: bool) -> SqlResult<Vec<Oid>> {
    let mut path = active(s)?;
    if path.temp_pending {
        access_temp_namespace(s)?;
        path = active(s)?;
    }
    if implicit {
        return Ok(path.schemas.clone());
    }
    let first = path.schemas.iter().position(|n| *n == path.creation);
    Ok(path.schemas[first.unwrap_or(path.schemas.len())..].to_vec())
}

/// A path to compare with that of later: what a plan was made with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathMatcher {
    schemas: Vec<Oid>,
    add_catalog: bool,
    add_temp: bool,
}

impl PathMatcher {
    /// Whether the path of the session is the same now.
    pub fn matches(&self, s: &mut Session) -> SqlResult<bool> {
        Ok(path_matcher(s)? == *self)
    }
}

/// The path of the session to compare with later.
pub fn path_matcher(s: &mut Session) -> SqlResult<PathMatcher> {
    let path = active(s)?;
    let first = path.schemas.iter().position(|n| *n == path.creation);
    let (implicit, schemas) = path.schemas.split_at(first.unwrap_or(path.schemas.len()));
    let temp = temp::current(s)?.schema;
    Ok(PathMatcher {
        schemas: schemas.to_vec(),
        add_catalog: implicit.contains(&PG_CATALOG_NAMESPACE),
        add_temp: temp.is_valid() && implicit.contains(&temp),
    })
}

/// Whether a schema is still there.
pub(super) fn exists(s: &mut Session, schema: Oid) -> SqlResult<bool> {
    s.lookup(CacheId::Namespaceoid, &[schema.into()]).map(|r| r.is_some())
}
