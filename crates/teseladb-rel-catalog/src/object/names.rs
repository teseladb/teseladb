//! The objects that have no schema, by their names.

use teseladb_rel_core::ids::*;
use teseladb_rel_core::{CacheId, Datum, Oid, Session, SqlError, SqlResult, SqlState, states};

use teseladb_rel_nodes::ObjectType;

use super::property;
use crate::lsyscache::get_oid;

/// How the messages call the objects of a catalog and the state of the error of a missing one.
fn missing(catalog: Oid) -> (&'static str, SqlState) {
    match catalog {
        pg_database::DATABASE_RELATION_ID => ("database", states::UNDEFINED_DATABASE),
        pg_namespace::NAMESPACE_RELATION_ID => ("schema", states::UNDEFINED_SCHEMA),
        pg_parameter_acl::PARAMETER_ACL_RELATION_ID => ("parameter ACL", states::UNDEFINED_OBJECT),
        pg_foreign_server::FOREIGN_SERVER_RELATION_ID => ("server", states::UNDEFINED_OBJECT),
        other => (property(other).map_or("object", |p| p.name), states::UNDEFINED_OBJECT),
    }
}

/// The object of a catalog without schemas that has this name.
pub fn oid_by_name(s: &mut Session, catalog: Oid, name: &str, missing_ok: bool) -> SqlResult<Oid> {
    if catalog == pg_parameter_acl::PARAMETER_ACL_RELATION_ID {
        let oid = get_oid(s, CacheId::Parameteraclname, &[name.to_lowercase().into()])?;
        return found(catalog, name, oid, missing_ok);
    }
    let known = property(catalog);
    let column = known.and_then(|p| p.name_column());
    let column = column.ok_or_else(|| SqlError::internal(format!("no names in {catalog}")))?;
    let oid = match known.and_then(|p| p.name_cache) {
        // The subscriptions are of a database.
        Some(cache) if catalog == pg_subscription::SUBSCRIPTION_RELATION_ID => {
            let database = s.database.into();
            get_oid(s, cache, &[database, name.into()])?
        }
        Some(cache) => get_oid(s, cache, &[name.into()])?,
        None => {
            let rows = s.catalog().scan(s, catalog, &[(column, Datum::from(name))])?;
            rows.first().map_or(Ok(Oid::INVALID), |r| r.oid(1))?
        }
    };
    found(catalog, name, oid, missing_ok)
}

fn found(catalog: Oid, name: &str, oid: Oid, missing_ok: bool) -> SqlResult<Oid> {
    if oid.is_valid() || missing_ok {
        return Ok(oid);
    }
    let (noun, state) = missing(catalog);
    Err(SqlError::new(state, format!("{noun} \"{name}\" does not exist")))
}

/// The catalog of the kinds of objects that are found by their name, and whether they have a schema.
pub(super) fn catalog_of(kind: ObjectType) -> Option<(Oid, bool)> {
    use ObjectType as K;
    Some(match kind {
        K::ObjectAccessMethod => (pg_am::ACCESS_METHOD_RELATION_ID, false),
        K::ObjectDatabase => (pg_database::DATABASE_RELATION_ID, false),
        K::ObjectExtension => (pg_extension::EXTENSION_RELATION_ID, false),
        K::ObjectTablespace => (pg_tablespace::TABLE_SPACE_RELATION_ID, false),
        K::ObjectSchema => (pg_namespace::NAMESPACE_RELATION_ID, false),
        K::ObjectLanguage => (pg_language::LANGUAGE_RELATION_ID, false),
        K::ObjectFdw => (pg_foreign_data_wrapper::FOREIGN_DATA_WRAPPER_RELATION_ID, false),
        K::ObjectForeignServer => (pg_foreign_server::FOREIGN_SERVER_RELATION_ID, false),
        K::ObjectEventTrigger => (pg_event_trigger::EVENT_TRIGGER_RELATION_ID, false),
        K::ObjectParameterAcl => (pg_parameter_acl::PARAMETER_ACL_RELATION_ID, false),
        K::ObjectPublication => (pg_publication::PUBLICATION_RELATION_ID, false),
        K::ObjectSubscription => (pg_subscription::SUBSCRIPTION_RELATION_ID, false),
        K::ObjectCollation => (pg_collation::COLLATION_RELATION_ID, true),
        K::ObjectConversion => (pg_conversion::CONVERSION_RELATION_ID, true),
        K::ObjectStatisticExt => (pg_statistic_ext::STATISTIC_EXT_RELATION_ID, true),
        K::ObjectTsparser => (pg_ts_parser::TSPARSER_RELATION_ID, true),
        K::ObjectTsdictionary => (pg_ts_dict::TSDICTIONARY_RELATION_ID, true),
        K::ObjectTstemplate => (pg_ts_template::TSTEMPLATE_RELATION_ID, true),
        K::ObjectTsconfiguration => (pg_ts_config::TSCONFIG_RELATION_ID, true),
        _ => return None,
    })
}
