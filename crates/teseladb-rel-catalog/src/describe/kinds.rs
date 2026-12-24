//! What the objects of each catalog are called, and the columns that name them. The catalogs whose objects are described in
//! the same way share a table here; `text.rs` and `identity.rs` have the rest.

use std::rc::Rc;

use teseladb_rel_core::ids::*;
use teseladb_rel_core::{Oid, Row, Session, SqlError, SqlResult, states};

use crate::object::ObjectAddress;
use crate::syscache::object_row;

/// The objects with a name of their own.
pub(super) struct Single {
    pub(super) catalog: Oid,
    pub(super) name: i16,
    /// How a description begins.
    pub(super) noun: &'static str,
    /// How the error of a missing one calls it.
    pub(super) lost: &'static str,
}

/// The objects whose name is in a schema and is not that of a relation, a type, a function or an operator.
pub(super) struct Schemed {
    pub(super) catalog: Oid,
    pub(super) name: i16,
    pub(super) schema: i16,
    pub(super) noun: &'static str,
}

/// The objects whose name is of a relation.
pub(super) struct OfRelation {
    pub(super) catalog: Oid,
    pub(super) name: i16,
    pub(super) relation: i16,
    pub(super) noun: &'static str,
}

macro_rules! table {
    ($name:ident: $kind:ident { $($module:ident $catalog:ident $($field:ident $column:ident)* $noun:literal $($lost:literal)?;)* }) => {
        pub(super) static $name: &[$kind] = &[$($kind {
            catalog: $module::$catalog,
            $($field: $module::$column,)*
            noun: $noun,
            $(lost: $lost,)?
        }),*];
    };
}

table!(SINGLE: Single {
    pg_am ACCESS_METHOD_RELATION_ID name AMNAME "access method" "access method";
    pg_language LANGUAGE_RELATION_ID name LANNAME "language" "language";
    pg_namespace NAMESPACE_RELATION_ID name NSPNAME "schema" "namespace";
    pg_authid AUTH_ID_RELATION_ID name ROLNAME "role" "role";
    pg_database DATABASE_RELATION_ID name DATNAME "database" "database";
    pg_tablespace TABLE_SPACE_RELATION_ID name SPCNAME "tablespace" "tablespace";
    pg_foreign_data_wrapper FOREIGN_DATA_WRAPPER_RELATION_ID name FDWNAME "foreign-data wrapper" "foreign-data wrapper";
    pg_foreign_server FOREIGN_SERVER_RELATION_ID name SRVNAME "server" "foreign server";
    pg_extension EXTENSION_RELATION_ID name EXTNAME "extension" "extension";
    pg_event_trigger EVENT_TRIGGER_RELATION_ID name EVTNAME "event trigger" "event trigger";
    pg_parameter_acl PARAMETER_ACL_RELATION_ID name PARNAME "parameter" "parameter ACL";
    pg_publication PUBLICATION_RELATION_ID name PUBNAME "publication" "publication";
    pg_subscription SUBSCRIPTION_RELATION_ID name SUBNAME "subscription" "subscription";
});

table!(SCHEMED: Schemed {
    pg_collation COLLATION_RELATION_ID name COLLNAME schema COLLNAMESPACE "collation";
    pg_conversion CONVERSION_RELATION_ID name CONNAME schema CONNAMESPACE "conversion";
    pg_statistic_ext STATISTIC_EXT_RELATION_ID name STXNAME schema STXNAMESPACE "statistics object";
    pg_ts_parser TSPARSER_RELATION_ID name PRSNAME schema PRSNAMESPACE "text search parser";
    pg_ts_dict TSDICTIONARY_RELATION_ID name DICTNAME schema DICTNAMESPACE "text search dictionary";
    pg_ts_template TSTEMPLATE_RELATION_ID name TMPLNAME schema TMPLNAMESPACE "text search template";
    pg_ts_config TSCONFIG_RELATION_ID name CFGNAME schema CFGNAMESPACE "text search configuration";
});

table!(OF_RELATION: OfRelation {
    pg_rewrite REWRITE_RELATION_ID name RULENAME relation EV_CLASS "rule";
    pg_trigger TRIGGER_RELATION_ID name TGNAME relation TGRELID "trigger";
    pg_policy POLICY_RELATION_ID name POLNAME relation POLRELID "policy";
});

/// The row of an object, or `None` when it is not there and that is no error.
pub(super) fn row_of(
    s: &mut Session,
    address: ObjectAddress,
    lost: &str,
    missing_ok: bool,
) -> SqlResult<Option<Rc<Row>>> {
    let found = object_row(s, address.catalog, address.object)?;
    if found.is_some() || missing_ok {
        return Ok(found);
    }
    // Those without a cache are read from the catalog, and the message says so.
    let object = address.object;
    let kept = crate::object::property(address.catalog).is_some_and(|p| p.cache.is_some());
    Err(if address.catalog == pg_authid::AUTH_ID_RELATION_ID {
        SqlError::new(states::UNDEFINED_OBJECT, format!("invalid role OID: {object}"))
    } else if kept && address.catalog != pg_transform::TRANSFORM_RELATION_ID {
        SqlError::internal(format!("cache lookup failed for {lost} {object}"))
    } else {
        SqlError::internal(format!("could not find tuple for {lost} {object}"))
    })
}

/// The row of an object that has to be there.
pub(super) fn needed(s: &mut Session, address: ObjectAddress, lost: &str) -> SqlResult<Rc<Row>> {
    row_of(s, address, lost, false)?
        .ok_or_else(|| SqlError::internal(format!("cache lookup failed for {lost}")))
}

/// The error of a catalog whose rows are not objects.
pub(super) fn unsupported(catalog: Oid) -> SqlError {
    SqlError::internal(format!("unsupported object class: {catalog}"))
}

/// The column a default value is of, or `None` when there is no such value.
pub fn attrdef_column(s: &mut Session, default: Oid) -> SqlResult<Option<ObjectAddress>> {
    let Some(row) = object_row(s, pg_attrdef::ATTR_DEFAULT_RELATION_ID, default)? else {
        return Ok(None);
    };
    let number = row.need(pg_attrdef::ADNUM)?.as_i16()?;
    Ok(Some(ObjectAddress::column(row.oid(pg_attrdef::ADRELID)?, number)))
}

/// Whether there is a large object.
pub fn large_object_exists(s: &mut Session, object: Oid) -> SqlResult<bool> {
    let catalog = pg_largeobject_metadata::LARGE_OBJECT_METADATA_RELATION_ID;
    object_row(s, catalog, object).map(|r| r.is_some())
}

/// What a kind of relation is called.
fn relation_noun(kind: u8) -> &'static str {
    match kind {
        pg_class::RELKIND_RELATION | pg_class::RELKIND_PARTITIONED_TABLE => "table",
        pg_class::RELKIND_INDEX | pg_class::RELKIND_PARTITIONED_INDEX => "index",
        pg_class::RELKIND_SEQUENCE => "sequence",
        pg_class::RELKIND_TOASTVALUE => "toast table",
        pg_class::RELKIND_VIEW => "view",
        pg_class::RELKIND_MATVIEW => "materialized view",
        pg_class::RELKIND_COMPOSITE_TYPE => "composite type",
        pg_class::RELKIND_FOREIGN_TABLE => "foreign table",
        _ => "relation",
    }
}

/// `table s.t`, or `None` when there is no such relation and that is no error.
pub fn relation_description(
    s: &mut Session,
    relation: Oid,
    missing_ok: bool,
) -> SqlResult<Option<String>> {
    let address = ObjectAddress::new(pg_class::RELATION_RELATION_ID, relation);
    let Some(row) = row_of(s, address, "relation", missing_ok)? else { return Ok(None) };
    let name = super::regtypes::visible_name(s, address.catalog, relation)?.unwrap_or_default();
    Ok(Some(format!("{} {name}", relation_noun(row.char(pg_class::RELKIND)?))))
}

/// The type of an object, as `pg_identify_object` gives it.
pub fn object_type(s: &mut Session, address: ObjectAddress, missing_ok: bool) -> SqlResult<String> {
    let of = address.catalog;
    if let Some(kind) = SINGLE.iter().find(|k| k.catalog == of) {
        let parameter = of == pg_parameter_acl::PARAMETER_ACL_RELATION_ID;
        return Ok(if parameter { "parameter ACL" } else { kind.noun }.to_owned());
    }
    if let Some(kind) = SCHEMED.iter().find(|k| k.catalog == of) {
        return Ok(kind.noun.to_owned());
    }
    if let Some(kind) = OF_RELATION.iter().find(|k| k.catalog == of) {
        return Ok(kind.noun.to_owned());
    }
    let text = match of {
        pg_class::RELATION_RELATION_ID => {
            let Some(row) = row_of(s, address, "relation", missing_ok)? else {
                return Ok("relation".to_owned());
            };
            let noun = relation_noun(row.char(pg_class::RELKIND)?);
            return Ok(if address.sub == 0 { noun.to_owned() } else { format!("{noun} column") });
        }
        pg_proc::PROCEDURE_RELATION_ID => {
            let row = row_of(s, address, "procedure", missing_ok)?;
            match row.map(|r| r.char(pg_proc::PROKIND)).transpose()? {
                None => "routine",
                Some(pg_proc::PROKIND_AGGREGATE) => "aggregate",
                Some(pg_proc::PROKIND_PROCEDURE) => "procedure",
                Some(_) => "function",
            }
        }
        pg_constraint::CONSTRAINT_RELATION_ID => {
            match row_of(s, address, "constraint", missing_ok)? {
                None => "constraint",
                Some(row) if row.oid(pg_constraint::CONRELID)?.is_valid() => "table constraint",
                Some(row) if row.oid(pg_constraint::CONTYPID)?.is_valid() => "domain constraint",
                Some(_) => {
                    let text = format!("invalid constraint {}", address.object);
                    return Err(SqlError::internal(text));
                }
            }
        }
        pg_publication_rel::PUBLICATION_REL_RELATION_ID => {
            match row_of(s, address, "publication table", missing_ok)? {
                Some(row) if row.bool(pg_publication_rel::PREXCEPT)? => {
                    "publication excluded relation"
                }
                _ => "publication relation",
            }
        }
        pg_type::TYPE_RELATION_ID => "type",
        pg_cast::CAST_RELATION_ID => "cast",
        pg_attrdef::ATTR_DEFAULT_RELATION_ID => "default value",
        pg_largeobject::LARGE_OBJECT_RELATION_ID => "large object",
        pg_operator::OPERATOR_RELATION_ID => "operator",
        pg_opclass::OPERATOR_CLASS_RELATION_ID => "operator class",
        pg_opfamily::OPERATOR_FAMILY_RELATION_ID => "operator family",
        pg_amop::ACCESS_METHOD_OPERATOR_RELATION_ID => "operator of access method",
        pg_amproc::ACCESS_METHOD_PROCEDURE_RELATION_ID => "function of access method",
        pg_auth_members::AUTH_MEM_RELATION_ID => "role membership",
        pg_user_mapping::USER_MAPPING_RELATION_ID => "user mapping",
        pg_default_acl::DEFAULT_ACL_RELATION_ID => "default acl",
        pg_publication_namespace::PUBLICATION_NAMESPACE_RELATION_ID => "publication namespace",
        pg_transform::TRANSFORM_RELATION_ID => "transform",
        _ => return Err(unsupported(of)),
    };
    Ok(text.to_owned())
}
