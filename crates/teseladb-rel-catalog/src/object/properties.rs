//! Translated from the table of properties of catalog/objectaddress.c of the reference (see NOTICE).

use teseladb_rel_core::{CacheId, Oid, ids};
use teseladb_rel_nodes::ObjectType;

/// What is known of the objects of a catalog.
#[derive(Clone, Copy, Debug)]
pub struct ObjectProperty {
    /// What the messages call one of them.
    pub name: &'static str,
    /// The catalog.
    pub catalog: Oid,
    /// The cache that finds one by its identifier.
    pub cache: Option<CacheId>,
    /// The cache that finds one by its name, and its schema if it has one.
    pub name_cache: Option<CacheId>,
    /// The columns of the name, the schema, the owner and the privileges, 0 for what they do not have.
    columns: [i16; 4],
    /// The kind; none for what no command names on its own.
    pub kind: Option<ObjectType>,
    /// Whether no two have the same name in a schema.
    pub unique_name: bool,
}

impl ObjectProperty {
    /// The column of the name.
    pub fn name_column(&self) -> Option<i16> {
        Some(self.columns[0]).filter(|c| *c != 0)
    }
    /// The column of the schema.
    pub fn namespace_column(&self) -> Option<i16> {
        Some(self.columns[1]).filter(|c| *c != 0)
    }
    /// The column of the owner.
    pub fn owner_column(&self) -> Option<i16> {
        Some(self.columns[2]).filter(|c| *c != 0)
    }
    /// The column of the privileges.
    pub fn acl_column(&self) -> Option<i16> {
        Some(self.columns[3]).filter(|c| *c != 0)
    }
}

/// What is known of the objects of a catalog, or `None` when its rows are not objects.
pub fn property(catalog: Oid) -> Option<&'static ObjectProperty> {
    PROPERTIES.iter().find(|p| p.catalog == catalog)
}

/// Every catalog of objects.
pub static PROPERTIES: &[ObjectProperty] = &[
    ObjectProperty {
        name: "access method",
        catalog: ids::pg_am::ACCESS_METHOD_RELATION_ID,
        cache: Some(CacheId::Amoid),
        name_cache: Some(CacheId::Amname),
        columns: [ids::pg_am::AMNAME, 0, 0, 0],
        kind: Some(ObjectType::ObjectAccessMethod),
        unique_name: true,
    },
    ObjectProperty {
        name: "access method operator",
        catalog: ids::pg_amop::ACCESS_METHOD_OPERATOR_RELATION_ID,
        cache: None,
        name_cache: None,
        columns: [0, 0, 0, 0],
        kind: Some(ObjectType::ObjectAmop),
        unique_name: false,
    },
    ObjectProperty {
        name: "access method procedure",
        catalog: ids::pg_amproc::ACCESS_METHOD_PROCEDURE_RELATION_ID,
        cache: None,
        name_cache: None,
        columns: [0, 0, 0, 0],
        kind: Some(ObjectType::ObjectAmproc),
        unique_name: false,
    },
    ObjectProperty {
        name: "cast",
        catalog: ids::pg_cast::CAST_RELATION_ID,
        cache: None,
        name_cache: None,
        columns: [0, 0, 0, 0],
        kind: Some(ObjectType::ObjectCast),
        unique_name: false,
    },
    ObjectProperty {
        name: "collation",
        catalog: ids::pg_collation::COLLATION_RELATION_ID,
        cache: Some(CacheId::Colloid),
        name_cache: None,
        columns: [
            ids::pg_collation::COLLNAME,
            ids::pg_collation::COLLNAMESPACE,
            ids::pg_collation::COLLOWNER,
            0,
        ],
        kind: Some(ObjectType::ObjectCollation),
        unique_name: true,
    },
    ObjectProperty {
        name: "constraint",
        catalog: ids::pg_constraint::CONSTRAINT_RELATION_ID,
        cache: Some(CacheId::Constroid),
        name_cache: None,
        columns: [ids::pg_constraint::CONNAME, ids::pg_constraint::CONNAMESPACE, 0, 0],
        kind: None,
        unique_name: false,
    },
    ObjectProperty {
        name: "conversion",
        catalog: ids::pg_conversion::CONVERSION_RELATION_ID,
        cache: Some(CacheId::Convoid),
        name_cache: Some(CacheId::Connamensp),
        columns: [
            ids::pg_conversion::CONNAME,
            ids::pg_conversion::CONNAMESPACE,
            ids::pg_conversion::CONOWNER,
            0,
        ],
        kind: Some(ObjectType::ObjectConversion),
        unique_name: true,
    },
    ObjectProperty {
        name: "database",
        catalog: ids::pg_database::DATABASE_RELATION_ID,
        cache: Some(CacheId::Databaseoid),
        name_cache: None,
        columns: [ids::pg_database::DATNAME, 0, ids::pg_database::DATDBA, ids::pg_database::DATACL],
        kind: Some(ObjectType::ObjectDatabase),
        unique_name: true,
    },
    ObjectProperty {
        name: "default ACL",
        catalog: ids::pg_default_acl::DEFAULT_ACL_RELATION_ID,
        cache: None,
        name_cache: None,
        columns: [0, 0, 0, 0],
        kind: Some(ObjectType::ObjectDefacl),
        unique_name: false,
    },
    ObjectProperty {
        name: "extension",
        catalog: ids::pg_extension::EXTENSION_RELATION_ID,
        cache: None,
        name_cache: None,
        columns: [ids::pg_extension::EXTNAME, 0, ids::pg_extension::EXTOWNER, 0],
        kind: Some(ObjectType::ObjectExtension),
        unique_name: true,
    },
    ObjectProperty {
        name: "foreign-data wrapper",
        catalog: ids::pg_foreign_data_wrapper::FOREIGN_DATA_WRAPPER_RELATION_ID,
        cache: Some(CacheId::Foreigndatawrapperoid),
        name_cache: Some(CacheId::Foreigndatawrappername),
        columns: [
            ids::pg_foreign_data_wrapper::FDWNAME,
            0,
            ids::pg_foreign_data_wrapper::FDWOWNER,
            ids::pg_foreign_data_wrapper::FDWACL,
        ],
        kind: Some(ObjectType::ObjectFdw),
        unique_name: true,
    },
    ObjectProperty {
        name: "foreign server",
        catalog: ids::pg_foreign_server::FOREIGN_SERVER_RELATION_ID,
        cache: Some(CacheId::Foreignserveroid),
        name_cache: Some(CacheId::Foreignservername),
        columns: [
            ids::pg_foreign_server::SRVNAME,
            0,
            ids::pg_foreign_server::SRVOWNER,
            ids::pg_foreign_server::SRVACL,
        ],
        kind: Some(ObjectType::ObjectForeignServer),
        unique_name: true,
    },
    ObjectProperty {
        name: "function",
        catalog: ids::pg_proc::PROCEDURE_RELATION_ID,
        cache: Some(CacheId::Procoid),
        name_cache: None,
        columns: [
            ids::pg_proc::PRONAME,
            ids::pg_proc::PRONAMESPACE,
            ids::pg_proc::PROOWNER,
            ids::pg_proc::PROACL,
        ],
        kind: Some(ObjectType::ObjectFunction),
        unique_name: false,
    },
    ObjectProperty {
        name: "language",
        catalog: ids::pg_language::LANGUAGE_RELATION_ID,
        cache: Some(CacheId::Langoid),
        name_cache: Some(CacheId::Langname),
        columns: [
            ids::pg_language::LANNAME,
            0,
            ids::pg_language::LANOWNER,
            ids::pg_language::LANACL,
        ],
        kind: Some(ObjectType::ObjectLanguage),
        unique_name: true,
    },
    ObjectProperty {
        name: "large object metadata",
        catalog: ids::pg_largeobject_metadata::LARGE_OBJECT_METADATA_RELATION_ID,
        cache: None,
        name_cache: None,
        columns: [
            0,
            0,
            ids::pg_largeobject_metadata::LOMOWNER,
            ids::pg_largeobject_metadata::LOMACL,
        ],
        kind: Some(ObjectType::ObjectLargeobject),
        unique_name: false,
    },
    ObjectProperty {
        name: "operator class",
        catalog: ids::pg_opclass::OPERATOR_CLASS_RELATION_ID,
        cache: Some(CacheId::Claoid),
        name_cache: None,
        columns: [
            ids::pg_opclass::OPCNAME,
            ids::pg_opclass::OPCNAMESPACE,
            ids::pg_opclass::OPCOWNER,
            0,
        ],
        kind: Some(ObjectType::ObjectOpclass),
        unique_name: true,
    },
    ObjectProperty {
        name: "operator",
        catalog: ids::pg_operator::OPERATOR_RELATION_ID,
        cache: Some(CacheId::Operoid),
        name_cache: None,
        columns: [
            ids::pg_operator::OPRNAME,
            ids::pg_operator::OPRNAMESPACE,
            ids::pg_operator::OPROWNER,
            0,
        ],
        kind: Some(ObjectType::ObjectOperator),
        unique_name: false,
    },
    ObjectProperty {
        name: "operator family",
        catalog: ids::pg_opfamily::OPERATOR_FAMILY_RELATION_ID,
        cache: Some(CacheId::Opfamilyoid),
        name_cache: None,
        columns: [
            ids::pg_opfamily::OPFNAME,
            ids::pg_opfamily::OPFNAMESPACE,
            ids::pg_opfamily::OPFOWNER,
            0,
        ],
        kind: Some(ObjectType::ObjectOpfamily),
        unique_name: true,
    },
    ObjectProperty {
        name: "role",
        catalog: ids::pg_authid::AUTH_ID_RELATION_ID,
        cache: Some(CacheId::Authoid),
        name_cache: Some(CacheId::Authname),
        columns: [ids::pg_authid::ROLNAME, 0, 0, 0],
        kind: Some(ObjectType::ObjectRole),
        unique_name: true,
    },
    ObjectProperty {
        name: "role membership",
        catalog: ids::pg_auth_members::AUTH_MEM_RELATION_ID,
        cache: None,
        name_cache: None,
        columns: [0, 0, ids::pg_auth_members::GRANTOR, 0],
        kind: None,
        unique_name: true,
    },
    ObjectProperty {
        name: "rule",
        catalog: ids::pg_rewrite::REWRITE_RELATION_ID,
        cache: None,
        name_cache: None,
        columns: [ids::pg_rewrite::RULENAME, 0, 0, 0],
        kind: Some(ObjectType::ObjectRule),
        unique_name: false,
    },
    ObjectProperty {
        name: "schema",
        catalog: ids::pg_namespace::NAMESPACE_RELATION_ID,
        cache: Some(CacheId::Namespaceoid),
        name_cache: Some(CacheId::Namespacename),
        columns: [
            ids::pg_namespace::NSPNAME,
            0,
            ids::pg_namespace::NSPOWNER,
            ids::pg_namespace::NSPACL,
        ],
        kind: Some(ObjectType::ObjectSchema),
        unique_name: true,
    },
    ObjectProperty {
        name: "relation",
        catalog: ids::pg_class::RELATION_RELATION_ID,
        cache: Some(CacheId::Reloid),
        name_cache: Some(CacheId::Relnamensp),
        columns: [
            ids::pg_class::RELNAME,
            ids::pg_class::RELNAMESPACE,
            ids::pg_class::RELOWNER,
            ids::pg_class::RELACL,
        ],
        kind: Some(ObjectType::ObjectTable),
        unique_name: true,
    },
    ObjectProperty {
        name: "tablespace",
        catalog: ids::pg_tablespace::TABLE_SPACE_RELATION_ID,
        cache: Some(CacheId::Tablespaceoid),
        name_cache: None,
        columns: [
            ids::pg_tablespace::SPCNAME,
            0,
            ids::pg_tablespace::SPCOWNER,
            ids::pg_tablespace::SPCACL,
        ],
        kind: Some(ObjectType::ObjectTablespace),
        unique_name: true,
    },
    ObjectProperty {
        name: "transform",
        catalog: ids::pg_transform::TRANSFORM_RELATION_ID,
        cache: Some(CacheId::Trfoid),
        name_cache: None,
        columns: [0, 0, 0, 0],
        kind: Some(ObjectType::ObjectTransform),
        unique_name: false,
    },
    ObjectProperty {
        name: "trigger",
        catalog: ids::pg_trigger::TRIGGER_RELATION_ID,
        cache: None,
        name_cache: None,
        columns: [ids::pg_trigger::TGNAME, 0, 0, 0],
        kind: Some(ObjectType::ObjectTrigger),
        unique_name: false,
    },
    ObjectProperty {
        name: "policy",
        catalog: ids::pg_policy::POLICY_RELATION_ID,
        cache: None,
        name_cache: None,
        columns: [ids::pg_policy::POLNAME, 0, 0, 0],
        kind: Some(ObjectType::ObjectPolicy),
        unique_name: false,
    },
    ObjectProperty {
        name: "event trigger",
        catalog: ids::pg_event_trigger::EVENT_TRIGGER_RELATION_ID,
        cache: Some(CacheId::Eventtriggeroid),
        name_cache: Some(CacheId::Eventtriggername),
        columns: [ids::pg_event_trigger::EVTNAME, 0, ids::pg_event_trigger::EVTOWNER, 0],
        kind: Some(ObjectType::ObjectEventTrigger),
        unique_name: true,
    },
    ObjectProperty {
        name: "text search configuration",
        catalog: ids::pg_ts_config::TSCONFIG_RELATION_ID,
        cache: Some(CacheId::Tsconfigoid),
        name_cache: Some(CacheId::Tsconfignamensp),
        columns: [
            ids::pg_ts_config::CFGNAME,
            ids::pg_ts_config::CFGNAMESPACE,
            ids::pg_ts_config::CFGOWNER,
            0,
        ],
        kind: Some(ObjectType::ObjectTsconfiguration),
        unique_name: true,
    },
    ObjectProperty {
        name: "text search dictionary",
        catalog: ids::pg_ts_dict::TSDICTIONARY_RELATION_ID,
        cache: Some(CacheId::Tsdictoid),
        name_cache: Some(CacheId::Tsdictnamensp),
        columns: [
            ids::pg_ts_dict::DICTNAME,
            ids::pg_ts_dict::DICTNAMESPACE,
            ids::pg_ts_dict::DICTOWNER,
            0,
        ],
        kind: Some(ObjectType::ObjectTsdictionary),
        unique_name: true,
    },
    ObjectProperty {
        name: "text search parser",
        catalog: ids::pg_ts_parser::TSPARSER_RELATION_ID,
        cache: Some(CacheId::Tsparseroid),
        name_cache: Some(CacheId::Tsparsernamensp),
        columns: [ids::pg_ts_parser::PRSNAME, ids::pg_ts_parser::PRSNAMESPACE, 0, 0],
        kind: Some(ObjectType::ObjectTsparser),
        unique_name: true,
    },
    ObjectProperty {
        name: "text search template",
        catalog: ids::pg_ts_template::TSTEMPLATE_RELATION_ID,
        cache: Some(CacheId::Tstemplateoid),
        name_cache: Some(CacheId::Tstemplatenamensp),
        columns: [ids::pg_ts_template::TMPLNAME, ids::pg_ts_template::TMPLNAMESPACE, 0, 0],
        kind: Some(ObjectType::ObjectTstemplate),
        unique_name: true,
    },
    ObjectProperty {
        name: "type",
        catalog: ids::pg_type::TYPE_RELATION_ID,
        cache: Some(CacheId::Typeoid),
        name_cache: Some(CacheId::Typenamensp),
        columns: [
            ids::pg_type::TYPNAME,
            ids::pg_type::TYPNAMESPACE,
            ids::pg_type::TYPOWNER,
            ids::pg_type::TYPACL,
        ],
        kind: Some(ObjectType::ObjectType),
        unique_name: true,
    },
    ObjectProperty {
        name: "publication",
        catalog: ids::pg_publication::PUBLICATION_RELATION_ID,
        cache: Some(CacheId::Publicationoid),
        name_cache: Some(CacheId::Publicationname),
        columns: [ids::pg_publication::PUBNAME, 0, ids::pg_publication::PUBOWNER, 0],
        kind: Some(ObjectType::ObjectPublication),
        unique_name: true,
    },
    ObjectProperty {
        name: "subscription",
        catalog: ids::pg_subscription::SUBSCRIPTION_RELATION_ID,
        cache: Some(CacheId::Subscriptionoid),
        name_cache: Some(CacheId::Subscriptionname),
        columns: [ids::pg_subscription::SUBNAME, 0, ids::pg_subscription::SUBOWNER, 0],
        kind: Some(ObjectType::ObjectSubscription),
        unique_name: true,
    },
    ObjectProperty {
        name: "extended statistics",
        catalog: ids::pg_statistic_ext::STATISTIC_EXT_RELATION_ID,
        cache: Some(CacheId::Statextoid),
        name_cache: Some(CacheId::Statextnamensp),
        columns: [
            ids::pg_statistic_ext::STXNAME,
            ids::pg_statistic_ext::STXNAMESPACE,
            ids::pg_statistic_ext::STXOWNER,
            0,
        ],
        kind: Some(ObjectType::ObjectStatisticExt),
        unique_name: true,
    },
    ObjectProperty {
        name: "user mapping",
        catalog: ids::pg_user_mapping::USER_MAPPING_RELATION_ID,
        cache: Some(CacheId::Usermappingoid),
        name_cache: None,
        columns: [0, 0, 0, 0],
        kind: Some(ObjectType::ObjectUserMapping),
        unique_name: false,
    },
];
