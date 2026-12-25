//! Translated from commands/dropcmds.c and the end of relations of commands/tablecmds.c of the reference (see NOTICE).

mod missing;
mod relations;

use teseladb_rel_catalog::acl::owner_check;
use teseladb_rel_catalog::dependency::{Deletion, drop_objects};
use teseladb_rel_catalog::forms::{Form, PgNamespace};
use teseladb_rel_catalog::lock;
use teseladb_rel_catalog::lsyscache::get_func_prokind;
use teseladb_rel_catalog::namespace::{is_temp_namespace, name_list_to_string, note_temp_access};
use teseladb_rel_catalog::object::{Search, check_ownership, object_address, object_namespace};
use teseladb_rel_core::ids::pg_proc;
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::OutsideBlocks;
use teseladb_rel_nodes::{DropBehavior, DropStmt, Node, ObjectType};

pub(crate) use missing::does_not_exist;

/// `DROP`, of whatever kind of object. `top` is whether the command came by itself from the client.
pub fn drop_statement(s: &mut Session, stmt: &DropStmt, top: bool) -> SqlResult<()> {
    use ObjectType as K;
    match stmt.remove_type {
        K::ObjectIndex
        | K::ObjectTable
        | K::ObjectSequence
        | K::ObjectView
        | K::ObjectMatview
        | K::ObjectForeignTable => {
            if stmt.concurrent {
                let prevent = s.slot::<OutsideBlocks>().0;
                prevent(s, top, "DROP INDEX CONCURRENTLY")?;
            }
            relations::drop_relations(s, stmt)
        }
        _ => drop_others(s, stmt),
    }
}

/// How the objects of a command go.
pub(crate) fn behavior(of: DropBehavior) -> Deletion {
    Deletion { cascade: of == DropBehavior::DropCascade, ..Deletion::default() }
}

fn drop_others(s: &mut Session, stmt: &DropStmt) -> SqlResult<()> {
    let kind = stmt.remove_type;
    let how = Search { lock: lock::ACCESS_EXCLUSIVE, missing_ok: stmt.missing_ok };
    let user = s.user;
    let mut objects = Vec::new();
    for object in &stmt.objects {
        let found = object_address(s, kind, object, how)?;
        let address = found.address;
        if !address.object.is_valid() {
            does_not_exist(s, kind, object)?;
            continue;
        }
        if kind == ObjectType::ObjectFunction
            && get_func_prokind(s, address.object)? == pg_proc::PROKIND_AGGREGATE
        {
            let name = match object {
                Node::ObjectWithArgs(of) => name_list_to_string(&of.objname),
                _ => String::new(),
            };
            let text = format!("\"{name}\" is an aggregate function");
            return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text)
                .hint("Use DROP AGGREGATE to drop aggregate functions."));
        }
        // The owner of a schema can drop what is in it.
        let schema = object_namespace(s, address.catalog, address.object)?;
        if !schema.is_valid() || !owner_check(s, PgNamespace::CATALOG, schema, user)? {
            check_ownership(s, user, kind, found, object)?;
        }
        if schema.is_valid() && is_temp_namespace(s, schema) {
            note_temp_access(s);
        }
        objects.push(address);
    }
    drop_objects(s, &objects, behavior(stmt.behavior))
}

#[cfg(test)]
mod tests;
