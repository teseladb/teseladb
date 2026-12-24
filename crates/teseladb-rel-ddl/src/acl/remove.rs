//! Taking a role out of the privileges of an object: `RemoveRoleFromObjectACL`.

use teseladb_rel_catalog::forms::*;
use teseladb_rel_core::ids::pg_largeobject;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::ObjectType;

use super::{Change, defaults, grant};

/// Takes from a role all the privileges it was given of an object.
pub(crate) fn remove_role(s: &mut Session, role: Oid, catalog: Oid, object: Oid) -> SqlResult<()> {
    let kind = match catalog {
        PgDefaultAcl::CATALOG => return defaults::remove_role(s, role, object),
        // It is also for a sequence.
        PgClass::CATALOG => ObjectType::ObjectTable,
        PgDatabase::CATALOG => ObjectType::ObjectDatabase,
        PgType::CATALOG => ObjectType::ObjectType,
        PgProc::CATALOG => ObjectType::ObjectRoutine,
        PgLanguage::CATALOG => ObjectType::ObjectLanguage,
        pg_largeobject::LARGE_OBJECT_RELATION_ID => ObjectType::ObjectLargeobject,
        PgNamespace::CATALOG => ObjectType::ObjectSchema,
        PgTablespace::CATALOG => ObjectType::ObjectTablespace,
        PgForeignServer::CATALOG => ObjectType::ObjectForeignServer,
        PgForeignDataWrapper::CATALOG => ObjectType::ObjectFdw,
        PgParameterAcl::CATALOG => ObjectType::ObjectParameterAcl,
        other => return Err(SqlError::internal(format!("unexpected object class {other}"))),
    };
    grant::apply(s, &Change::take_all(kind, role), vec![object])
}
