//! Translated from commands/comment.c of the reference (see NOTICE): what is said of the objects.

use teseladb_rel_catalog::forms::{Form, PgClass, PgDatabase, PgDescription, PgShdescription};
use teseladb_rel_catalog::lock::SHARE_UPDATE_EXCLUSIVE;
use teseladb_rel_catalog::object::address::relkind_not_supported;
use teseladb_rel_catalog::object::{ObjectAddress, Search, check_ownership, object_address};
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::ids::pg_class::*;
use teseladb_rel_core::ids::{pg_database, pg_description as d, pg_shdescription as sd};
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{CommentStmt, Node, ObjectType};

use crate::rows::{add, class, erase, forms};

/// `COMMENT ON`.
pub fn comment(s: &mut Session, stmt: &CommentStmt) -> SqlResult<ObjectAddress> {
    let named = stmt.object.as_ref();
    let named = named.ok_or_else(|| SqlError::internal("the command has no object"))?;
    if let (ObjectType::ObjectDatabase, Node::String(name)) = (stmt.objtype, named)
        && forms::<PgDatabase>(s, &[(pg_database::DATNAME, (&**name).into())])?.is_empty()
    {
        // The copy of a database can have another name.
        let text = format!("database \"{name}\" does not exist");
        s.notice(SqlError::message(Severity::Warning, states::UNDEFINED_DATABASE, text));
        return Ok(ObjectAddress::default());
    }
    let of = labelled(s, stmt.objtype, named, "comment")?;
    let text = stmt.comment.as_deref();
    match stmt.objtype {
        ObjectType::ObjectDatabase | ObjectType::ObjectTablespace | ObjectType::ObjectRole => {
            set_shared_comment(s, of, text)?;
        }
        _ => set_comment(s, of, text)?,
    }
    Ok(of)
}

/// The object of a command that says something of it (`what`), which only its owner can.
pub(crate) fn labelled(
    s: &mut Session,
    kind: ObjectType,
    named: &Node,
    what: &str,
) -> SqlResult<ObjectAddress> {
    let how = Search { lock: SHARE_UPDATE_EXCLUSIVE, missing_ok: false };
    let found = object_address(s, kind, named, how)?;
    let user = s.user;
    check_ownership(s, user, kind, found, named)?;
    if kind == ObjectType::ObjectColumn {
        let PgClass { relkind, relname, .. } = class(s, found.relation)?;
        if !matches!(
            relkind,
            RELKIND_RELATION
                | RELKIND_VIEW
                | RELKIND_MATVIEW
                | RELKIND_COMPOSITE_TYPE
                | RELKIND_FOREIGN_TABLE
                | RELKIND_PARTITIONED_TABLE
        ) {
            let text = format!("cannot set {what} on relation \"{relname}\"");
            return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text)
                .detail(relkind_not_supported(relkind)));
        }
    }
    Ok(found.address)
}

/// Says something of an object, in the place of what was said before. An empty text says nothing.
pub fn set_comment(s: &mut Session, of: ObjectAddress, text: Option<&str>) -> SqlResult<()> {
    let filter = [
        (d::OBJOID, of.object.into()),
        (d::CLASSOID, of.catalog.into()),
        (d::OBJSUBID, of.sub.into()),
    ];
    erase(s, PgDescription::CATALOG, &filter)?;
    let Some(text) = text.filter(|t| !t.is_empty()) else { return Ok(()) };
    let form = PgDescription {
        objoid: of.object,
        classoid: of.catalog,
        objsubid: of.sub,
        description: text.to_owned(),
    };
    add(s, &form)
}

/// The same of an object all the databases share.
pub fn set_shared_comment(s: &mut Session, of: ObjectAddress, text: Option<&str>) -> SqlResult<()> {
    let filter = [(sd::OBJOID, of.object.into()), (sd::CLASSOID, of.catalog.into())];
    erase(s, PgShdescription::CATALOG, &filter)?;
    let Some(text) = text.filter(|t| !t.is_empty()) else { return Ok(()) };
    let form =
        PgShdescription { objoid: of.object, classoid: of.catalog, description: text.to_owned() };
    add(s, &form)
}

#[cfg(test)]
mod tests;
