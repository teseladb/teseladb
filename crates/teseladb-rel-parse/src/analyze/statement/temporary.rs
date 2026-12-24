//! Translated from query_uses_temp_object of catalog/dependency.c of the reference (see NOTICE).

use teseladb_rel_catalog::dependency::references_of;
use teseladb_rel_catalog::describe::description;
use teseladb_rel_catalog::namespace::is_any_temp_namespace;
use teseladb_rel_catalog::object::object_namespace;
use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_nodes::{Node, Query};

/// The description of a temporary object a query uses, of any session, if there is one.
pub(super) fn temporary_object(s: &mut Session, query: &Query) -> SqlResult<Option<String>> {
    for object in references_of(s, &Node::from(query.clone()), &[])? {
        let schema = object_namespace(s, object.catalog, object.object)?;
        if schema.is_valid() && is_any_temp_namespace(s, schema)? {
            return description(s, object, false);
        }
    }
    Ok(None)
}
