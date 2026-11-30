//! The protocol's catalogue: `pg_namespace`, `pg_class`, `pg_attribute`, `pg_type`, `pg_database`, `pg_description`,
//! `pg_index`, `pg_constraint`, `pg_attrdef`, `pg_roles`, `pg_settings`, `pg_tables`, `pg_views`, `pg_range`,
//! `pg_enum`, `pg_proc` and `pg_am`.
//!
//! Identifiers are given in a fixed order for each statement: the two catalogue schemas keep the protocol's own
//! (11 and [`INFORMATION_SCHEMA_OID`]); each database is a schema from [`FIRST_SCHEMA_OID`]; each relation takes
//! two from [`FIRST_RELATION_OID`], its own and its primary key's index; the user is role [`USER_OID`].

use super::table::{Cell, Kind, batch};
use super::{CatalogTable, INFORMATION_SCHEMA, PG_CATALOG, RelationKind, Visible, pg_types};
use crate::catalog::TableName;
use crate::schema::ID_COLUMN;
use crate::vars::Vars;

/// The identifier of `pg_catalog`.
pub const PG_CATALOG_OID: i64 = 11;
/// The identifier of `information_schema`.
pub const INFORMATION_SCHEMA_OID: i64 = 13_000;
/// The identifier of the first database's schema.
pub const FIRST_SCHEMA_OID: i64 = 16_384;
/// The identifier of the first database.
pub const FIRST_DATABASE_OID: i64 = 16_000;
/// The identifier of the first relation.
pub const FIRST_RELATION_OID: i64 = 100_000;
/// The identifier of the first constraint.
pub const FIRST_CONSTRAINT_OID: i64 = 200_000;
/// The identifier of the session's user.
pub const USER_OID: i64 = 10;
/// The protocol's number of the UTF8 encoding.
const UTF8_ENCODING: i64 = 6;
/// The access method of the primary keys.
const BTREE_OID: i64 = 403;

/// The functions of the introspection, as `pg_proc` lists them, with the type each gives.
const FUNCTIONS: [(&str, i64); 14] = [
    ("version", 25),
    ("current_database", 19),
    ("current_schema", 19),
    ("current_schemas", 1003),
    ("current_user", 19),
    ("pg_get_expr", 25),
    ("format_type", 25),
    ("pg_table_is_visible", 16),
    ("obj_description", 25),
    ("col_description", 25),
    ("pg_encoding_to_char", 19),
    ("has_schema_privilege", 16),
    ("has_table_privilege", 16),
    ("pg_backend_pid", 23),
];

fn int(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// The tables of the protocol's catalogue for `visible` and the session's `vars`.
pub(super) fn tables(visible: &Visible, vars: &Vars) -> Vec<CatalogTable> {
    let user: Cell = visible.user.as_str().into();
    let mut namespaces = vec![
        vec![PG_CATALOG_OID.into(), PG_CATALOG.into(), USER_OID.into()],
        vec![INFORMATION_SCHEMA_OID.into(), INFORMATION_SCHEMA.into(), USER_OID.into()],
    ];
    let mut databases = Vec::new();
    let (mut classes, mut attributes, mut indexes, mut constraints) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut pg_tables, mut pg_views) = (Vec::new(), Vec::new());
    let mut relation_number = 0;
    for (d, database) in visible.databases.iter().enumerate() {
        let schema_oid = FIRST_SCHEMA_OID + int(d);
        let schema: Cell = database.name.as_str().into();
        namespaces.push(vec![schema_oid.into(), schema.clone(), USER_OID.into()]);
        databases.push(vec![
            (FIRST_DATABASE_OID + int(d)).into(),
            schema.clone(),
            USER_OID.into(),
            UTF8_ENCODING.into(),
            "C".into(),
            "C".into(),
            true.into(),
            false.into(),
        ]);
        for relation in &database.relations {
            let oid = FIRST_RELATION_OID + 2 * relation_number;
            let constraint_oid = FIRST_CONSTRAINT_OID + relation_number;
            relation_number += 1;
            let name: Cell = relation.name.as_str().into();
            let is_table = relation.kind == RelationKind::Table;
            let keyed = is_table && relation.schema.index_of(ID_COLUMN).is_ok();
            let relkind = if is_table { "r" } else { "v" };
            classes.push(class_row(oid, name.clone(), schema_oid, relkind, keyed));
            for (at, field) in relation.schema.fields().iter().enumerate() {
                attributes.push(vec![
                    oid.into(),
                    field.name().as_str().into(),
                    i64::from(pg_types::of(field.data_type()).oid).into(),
                    int(at + 1).into(),
                    (!field.is_nullable()).into(),
                    false.into(),
                    false.into(),
                    Cell::Int(-1),
                ]);
            }
            match &relation.kind {
                RelationKind::Table => pg_tables.push(vec![
                    schema.clone(),
                    name.clone(),
                    user.clone(),
                    Cell::Null,
                    keyed.into(),
                    false.into(),
                    false.into(),
                    false.into(),
                ]),
                RelationKind::View { definition } => pg_views.push(vec![
                    schema.clone(),
                    name.clone(),
                    user.clone(),
                    definition.as_str().into(),
                ]),
            }
            if keyed {
                let key = super::information_schema::primary_key_name(&relation.name);
                let id_number = relation.schema.index_of(ID_COLUMN).map_or(1, |at| int(at + 1));
                classes.push(class_row(oid + 1, key.as_str().into(), schema_oid, "i", false));
                indexes.push(vec![
                    (oid + 1).into(),
                    oid.into(),
                    true.into(),
                    true.into(),
                    id_number.to_string().into(),
                ]);
                constraints.push(vec![
                    constraint_oid.into(),
                    key.as_str().into(),
                    schema_oid.into(),
                    "p".into(),
                    oid.into(),
                    (oid + 1).into(),
                    format!("{{{id_number}}}").into(),
                ]);
            }
        }
    }
    let types: Vec<Vec<Cell>> = pg_types::TYPES
        .iter()
        .map(|t| {
            vec![
                i64::from(t.oid).into(),
                t.name.into(),
                PG_CATALOG_OID.into(),
                USER_OID.into(),
                i64::from(t.len).into(),
                "b".into(),
                t.category.into(),
                i64::from(t.element).into(),
                i64::from(t.array).into(),
                0_i64.into(),
                false.into(),
                0_i64.into(),
                ",".into(),
            ]
        })
        .collect();
    let roles = vec![vec![
        USER_OID.into(),
        user,
        false.into(),
        true.into(),
        false.into(),
        false.into(),
        true.into(),
        false.into(),
        Cell::Int(-1),
        Cell::Null,
        false.into(),
    ]];
    let settings: Vec<Vec<Cell>> = vars
        .all()
        .into_iter()
        .map(|(name, value)| {
            vec![
                name.into(),
                value.into(),
                Cell::Null,
                "Client Connection Defaults".into(),
                Cell::Null,
                "user".into(),
                "string".into(),
                "session".into(),
            ]
        })
        .collect();
    let procs: Vec<Vec<Cell>> = FUNCTIONS
        .iter()
        .enumerate()
        .map(|(at, (name, returns))| {
            vec![
                (FIRST_CONSTRAINT_OID * 2 + int(at)).into(),
                (*name).into(),
                PG_CATALOG_OID.into(),
                USER_OID.into(),
                "f".into(),
                (*returns).into(),
            ]
        })
        .collect();
    let am = vec![
        vec![2_i64.into(), "heap".into(), "t".into()],
        vec![BTREE_OID.into(), "btree".into(), "i".into()],
    ];
    let name = |table: &str| TableName::new(PG_CATALOG, table);
    let table = |table: &str, columns: &[(&str, Kind)], rows: &[Vec<Cell>]| CatalogTable {
        name: name(table),
        rows: batch(columns, rows),
    };
    vec![
        table("pg_namespace", &NAMESPACE, &namespaces),
        table("pg_class", &CLASS, &classes),
        table("pg_attribute", &ATTRIBUTE, &attributes),
        table("pg_type", &TYPE, &types),
        table("pg_database", &DATABASE, &databases),
        table("pg_description", &DESCRIPTION, &[]),
        table("pg_index", &INDEX, &indexes),
        table("pg_constraint", &CONSTRAINT, &constraints),
        table("pg_attrdef", &ATTRDEF, &[]),
        table("pg_roles", &ROLES, &roles),
        table("pg_settings", &SETTINGS, &settings),
        table("pg_tables", &TABLES, &pg_tables),
        table("pg_views", &VIEWS, &pg_views),
        table("pg_range", &RANGE, &[]),
        table("pg_enum", &ENUM, &[]),
        table("pg_proc", &PROC, &procs),
        table("pg_am", &AM, &am),
    ]
}

fn class_row(oid: i64, name: Cell, namespace: i64, relkind: &str, has_index: bool) -> Vec<Cell> {
    let access_method = if relkind == "i" { BTREE_OID } else { 0 };
    vec![
        oid.into(),
        name,
        namespace.into(),
        relkind.into(),
        USER_OID.into(),
        access_method.into(),
        has_index.into(),
        "p".into(),
        false.into(),
        Cell::Float(-1.0),
    ]
}

const NAMESPACE: [(&str, Kind); 3] =
    [("oid", Kind::Int), ("nspname", Kind::Text), ("nspowner", Kind::Int)];

const CLASS: [(&str, Kind); 10] = [
    ("oid", Kind::Int),
    ("relname", Kind::Text),
    ("relnamespace", Kind::Int),
    ("relkind", Kind::Text),
    ("relowner", Kind::Int),
    ("relam", Kind::Int),
    ("relhasindex", Kind::Bool),
    ("relpersistence", Kind::Text),
    ("relispartition", Kind::Bool),
    ("reltuples", Kind::Float),
];

const ATTRIBUTE: [(&str, Kind); 8] = [
    ("attrelid", Kind::Int),
    ("attname", Kind::Text),
    ("atttypid", Kind::Int),
    ("attnum", Kind::Int),
    ("attnotnull", Kind::Bool),
    ("attisdropped", Kind::Bool),
    ("atthasdef", Kind::Bool),
    ("atttypmod", Kind::Int),
];

const TYPE: [(&str, Kind); 13] = [
    ("oid", Kind::Int),
    ("typname", Kind::Text),
    ("typnamespace", Kind::Int),
    ("typowner", Kind::Int),
    ("typlen", Kind::Int),
    ("typtype", Kind::Text),
    ("typcategory", Kind::Text),
    ("typelem", Kind::Int),
    ("typarray", Kind::Int),
    ("typbasetype", Kind::Int),
    ("typnotnull", Kind::Bool),
    ("typrelid", Kind::Int),
    ("typdelim", Kind::Text),
];

const DATABASE: [(&str, Kind); 8] = [
    ("oid", Kind::Int),
    ("datname", Kind::Text),
    ("datdba", Kind::Int),
    ("encoding", Kind::Int),
    ("datcollate", Kind::Text),
    ("datctype", Kind::Text),
    ("datallowconn", Kind::Bool),
    ("datistemplate", Kind::Bool),
];

const DESCRIPTION: [(&str, Kind); 4] = [
    ("objoid", Kind::Int),
    ("classoid", Kind::Int),
    ("objsubid", Kind::Int),
    ("description", Kind::Text),
];

const INDEX: [(&str, Kind); 5] = [
    ("indexrelid", Kind::Int),
    ("indrelid", Kind::Int),
    ("indisunique", Kind::Bool),
    ("indisprimary", Kind::Bool),
    ("indkey", Kind::Text),
];

const CONSTRAINT: [(&str, Kind); 7] = [
    ("oid", Kind::Int),
    ("conname", Kind::Text),
    ("connamespace", Kind::Int),
    ("contype", Kind::Text),
    ("conrelid", Kind::Int),
    ("conindid", Kind::Int),
    ("conkey", Kind::Text),
];

const ATTRDEF: [(&str, Kind); 4] =
    [("oid", Kind::Int), ("adrelid", Kind::Int), ("adnum", Kind::Int), ("adbin", Kind::Text)];

const ROLES: [(&str, Kind); 11] = [
    ("oid", Kind::Int),
    ("rolname", Kind::Text),
    ("rolsuper", Kind::Bool),
    ("rolinherit", Kind::Bool),
    ("rolcreaterole", Kind::Bool),
    ("rolcreatedb", Kind::Bool),
    ("rolcanlogin", Kind::Bool),
    ("rolreplication", Kind::Bool),
    ("rolconnlimit", Kind::Int),
    ("rolvaliduntil", Kind::Text),
    ("rolbypassrls", Kind::Bool),
];

const SETTINGS: [(&str, Kind); 8] = [
    ("name", Kind::Text),
    ("setting", Kind::Text),
    ("unit", Kind::Text),
    ("category", Kind::Text),
    ("short_desc", Kind::Text),
    ("context", Kind::Text),
    ("vartype", Kind::Text),
    ("source", Kind::Text),
];

const TABLES: [(&str, Kind); 8] = [
    ("schemaname", Kind::Text),
    ("tablename", Kind::Text),
    ("tableowner", Kind::Text),
    ("tablespace", Kind::Text),
    ("hasindexes", Kind::Bool),
    ("hasrules", Kind::Bool),
    ("hastriggers", Kind::Bool),
    ("rowsecurity", Kind::Bool),
];

const VIEWS: [(&str, Kind); 4] = [
    ("schemaname", Kind::Text),
    ("viewname", Kind::Text),
    ("viewowner", Kind::Text),
    ("definition", Kind::Text),
];

const RANGE: [(&str, Kind); 2] = [("rngtypid", Kind::Int), ("rngsubtype", Kind::Int)];

const ENUM: [(&str, Kind); 4] = [
    ("oid", Kind::Int),
    ("enumtypid", Kind::Int),
    ("enumsortorder", Kind::Float),
    ("enumlabel", Kind::Text),
];

const PROC: [(&str, Kind); 6] = [
    ("oid", Kind::Int),
    ("proname", Kind::Text),
    ("pronamespace", Kind::Int),
    ("proowner", Kind::Int),
    ("prokind", Kind::Text),
    ("prorettype", Kind::Int),
];

const AM: [(&str, Kind); 3] = [("oid", Kind::Int), ("amname", Kind::Text), ("amtype", Kind::Text)];
