//! The protocol's catalogue: `pg_namespace`, `pg_class`, `pg_attribute`, `pg_type`, `pg_database`, `pg_description`,
//! `pg_index`, `pg_constraint`, `pg_attrdef`, `pg_roles`, `pg_settings`, `pg_tables`, `pg_views`, `pg_range`,
//! `pg_enum`, `pg_proc` and `pg_am` (contracts/bi-wire.md), and those the traces of the tools read besides (T176):
//! `pg_collation`, `pg_extension`, `pg_inherits`, `pg_policy`, `pg_statistic_ext`, `pg_publication`,
//! `pg_publication_namespace`, `pg_publication_rel`, `pg_matviews` and `pg_stat_user_tables`, empty or with what
//! a node has (no inheritance, policies, statistics objects, publications or materialized views).
//!
//! Identifiers are given in a fixed order for each statement: the two catalogue schemas keep the protocol's own
//! (11 and [`INFORMATION_SCHEMA_OID`]); each database is a schema from [`FIRST_SCHEMA_OID`]; each relation takes
//! two from [`FIRST_RELATION_OID`], its own and its primary key's index; the user is role [`USER_OID`].

use super::table::{Cell, Kind, batch};
use super::{
    CatalogTable, INFORMATION_SCHEMA, PG_CATALOG, Relation, RelationKind, Visible, pg_types,
};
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
/// The identifier the protocol gives `pg_class` itself, which the tools name as `'pg_class'::regclass`.
pub const PG_CLASS_OID: i64 = 1_259;
/// The identifier of `array_recv`, the receive function of every array type, by which the drivers tell an array
/// from a base type (`typtype` is `b` for both, as in the protocol).
const ARRAY_RECV_OID: i64 = 2_400;
/// The identifier of the protocol's `anyarray`, what `array_recv` gives.
const ANYARRAY_OID: i64 = 2_277;
/// Where the identifiers of the receive functions of the base types start: the type's identifier follows.
const FIRST_RECEIVE_OID: i64 = FIRST_CONSTRAINT_OID * 3;

/// The receive function of the type `t`: `array_recv` for an array, its own for a base type. The .NET driver of the
/// protocol joins each type to it (an inner join in its versions before 6), so a type without one is not loaded.
fn receive_oid(t: &pg_types::PgType) -> i64 {
    if t.element == 0 { FIRST_RECEIVE_OID + i64::from(t.oid) } else { ARRAY_RECV_OID }
}

/// The rows of `pg_proc` of the receive functions: `array_recv`, and one `<type>recv` for each base type.
fn receive_functions() -> impl Iterator<Item = Vec<Cell>> {
    let row = |oid: i64, name: String, returns: i64| {
        vec![
            oid.into(),
            name.into(),
            PG_CATALOG_OID.into(),
            USER_OID.into(),
            "f".into(),
            returns.into(),
        ]
    };
    let bases = pg_types::TYPES
        .iter()
        .filter(|t| t.element == 0)
        .map(move |t| row(receive_oid(t), format!("{}recv", t.name), i64::from(t.oid)));
    std::iter::once(row(ARRAY_RECV_OID, "array_recv".to_owned(), ANYARRAY_OID)).chain(bases)
}

/// The protocol's number of the UTF8 encoding.
const UTF8_ENCODING: i64 = 6;
/// The access method of the tables.
const HEAP_OID: i64 = 2;
/// The access method of the primary keys.
const BTREE_OID: i64 = 403;
/// The collation every text column has.
const DEFAULT_COLLATION_OID: i64 = 100;

/// The tables of the catalogue a node never has rows in: no defaults, comments, enumerations, ranges, collations
/// other than the bytes' order, extensions, inheritance, policies, statistics objects, publications or
/// materialized views. A statement that reads one of them in its `FROM` has no rows, so the syntax rewrite may drop
/// what such a statement would only compute per row ([`super::syntax`]).
pub const ALWAYS_EMPTY: [&str; 13] = [
    "pg_attrdef",
    "pg_collation",
    "pg_description",
    "pg_enum",
    "pg_extension",
    "pg_inherits",
    "pg_matviews",
    "pg_policy",
    "pg_publication",
    "pg_publication_namespace",
    "pg_publication_rel",
    "pg_range",
    "pg_statistic_ext",
];

/// The functions of the introspection, as `pg_proc` lists them, with the type each gives.
const FUNCTIONS: [(&str, i64); 15] = [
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
    ("pg_client_encoding", 19),
];

fn int(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// A relation the user can list with the identifiers the catalogue gives it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Numbered<'a> {
    /// Its schema: the database's name.
    pub schema: &'a str,
    /// The identifier of its schema.
    pub schema_oid: i64,
    /// The relation.
    pub relation: &'a Relation,
    /// Its identifier; its primary key's index is the next one.
    pub oid: i64,
    /// The identifier of its primary key's constraint.
    pub constraint_oid: i64,
    /// Whether it has a primary key: a collection with `_id`.
    pub keyed: bool,
}

impl Numbered<'_> {
    /// The identifier of its primary key's index.
    pub fn index_oid(&self) -> i64 {
        self.oid + 1
    }

    /// The place of `_id` among its columns, from 1.
    pub fn id_number(&self) -> i64 {
        self.relation.schema.index_of(ID_COLUMN).map_or(1, |at| int(at + 1))
    }
}

/// Every relation of `visible` with its identifiers, in the order the catalogue gives them.
pub(super) fn numbered(visible: &Visible) -> Vec<Numbered<'_>> {
    let mut out = Vec::new();
    for (d, database) in visible.databases.iter().enumerate() {
        let schema_oid = FIRST_SCHEMA_OID + int(d);
        for relation in &database.relations {
            let number = int(out.len());
            let keyed =
                relation.kind == RelationKind::Table && relation.schema.index_of(ID_COLUMN).is_ok();
            out.push(Numbered {
                schema: database.name.as_str(),
                schema_oid,
                relation,
                oid: FIRST_RELATION_OID + 2 * number,
                constraint_oid: FIRST_CONSTRAINT_OID + number,
                keyed,
            });
        }
    }
    out
}

/// The tables of the protocol's catalogue for `visible` and the session's `vars`.
pub(super) fn tables(visible: &Visible, vars: &Vars) -> Vec<CatalogTable> {
    let user: Cell = visible.user.as_str().into();
    let mut namespaces = vec![
        vec![PG_CATALOG_OID.into(), PG_CATALOG.into(), USER_OID.into()],
        vec![INFORMATION_SCHEMA_OID.into(), INFORMATION_SCHEMA.into(), USER_OID.into()],
    ];
    let mut databases = Vec::new();
    for (d, database) in visible.databases.iter().enumerate() {
        let schema: Cell = database.name.as_str().into();
        namespaces.push(vec![(FIRST_SCHEMA_OID + int(d)).into(), schema.clone(), USER_OID.into()]);
        databases.push(vec![
            (FIRST_DATABASE_OID + int(d)).into(),
            schema,
            USER_OID.into(),
            UTF8_ENCODING.into(),
            "C".into(),
            "C".into(),
            true.into(),
            false.into(),
            "c".into(),
            Cell::Null,
            Cell::Null,
            Cell::Null,
        ]);
    }
    let (mut classes, mut attributes, mut indexes, mut constraints) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut pg_tables, mut pg_views, mut statistics) = (Vec::new(), Vec::new(), Vec::new());
    for numbered in numbered(visible) {
        let relation = numbered.relation;
        let schema: Cell = numbered.schema.into();
        let name: Cell = relation.name.as_str().into();
        let is_table = relation.kind == RelationKind::Table;
        let relkind = if is_table { "r" } else { "v" };
        classes.push(class_row(
            numbered.oid,
            name.clone(),
            numbered.schema_oid,
            relkind,
            numbered.keyed,
        ));
        for (at, field) in relation.schema.fields().iter().enumerate() {
            let pg = pg_types::of(field.data_type());
            let collation = if pg.category == "S" { DEFAULT_COLLATION_OID } else { 0 };
            attributes.push(vec![
                numbered.oid.into(),
                field.name().as_str().into(),
                i64::from(pg.oid).into(),
                int(at + 1).into(),
                (!crate::schema::reported_nullable(field)).into(),
                false.into(),
                false.into(),
                Cell::Int(-1),
                collation.into(),
                "".into(),
                "".into(),
                i64::from(pg.len).into(),
            ]);
        }
        match &relation.kind {
            RelationKind::Table => {
                pg_tables.push(vec![
                    schema.clone(),
                    name.clone(),
                    user.clone(),
                    Cell::Null,
                    numbered.keyed.into(),
                    false.into(),
                    false.into(),
                    false.into(),
                ]);
                statistics.push(vec![
                    numbered.oid.into(),
                    schema.clone(),
                    name.clone(),
                    Cell::Null,
                ]);
            }
            RelationKind::View { definition } => pg_views.push(vec![
                schema.clone(),
                name.clone(),
                user.clone(),
                definition.as_str().into(),
            ]),
        }
        if numbered.keyed {
            let key = super::information_schema::primary_key_name(&relation.name);
            let id_number = numbered.id_number();
            classes.push(class_row(
                numbered.index_oid(),
                key.as_str().into(),
                numbered.schema_oid,
                "i",
                false,
            ));
            // The index's own column, as the protocol lists one for each column of an index: the ODBC driver's
            // primary keys join the table's columns to it by `indkey[n - 1]`.
            // A keyed relation has `_id` ([`numbered`]).
            let pg = pg_types::of(
                relation
                    .schema
                    .field_with_name(ID_COLUMN)
                    .map_or(&crate::schema::DEFAULT_ID_TYPE, |field| field.data_type()),
            );
            let collation = if pg.category == "S" { DEFAULT_COLLATION_OID } else { 0 };
            attributes.push(vec![
                numbered.index_oid().into(),
                ID_COLUMN.into(),
                i64::from(pg.oid).into(),
                1_i64.into(),
                false.into(),
                false.into(),
                false.into(),
                Cell::Int(-1),
                collation.into(),
                "".into(),
                "".into(),
                i64::from(pg.len).into(),
            ]);
            indexes.push(vec![
                numbered.index_oid().into(),
                numbered.oid.into(),
                true.into(),
                true.into(),
                // The columns of the index as a list (an `int2vector` in the protocol, whose subscripts count from
                // 0: the syntax rewrite shifts `indkey[n]` to the list's `indkey[n + 1]`).
                Cell::IntList(vec![id_number]),
                false.into(),
                true.into(),
                false.into(),
            ]);
            constraints.push(vec![
                numbered.constraint_oid.into(),
                key.as_str().into(),
                numbered.schema_oid.into(),
                "p".into(),
                numbered.oid.into(),
                numbered.index_oid().into(),
                Cell::IntList(vec![id_number]),
                false.into(),
                false.into(),
                false.into(),
                0_i64.into(),
                0_i64.into(),
                Cell::Null,
            ]);
        }
    }
    let types: Vec<Vec<Cell>> = pg_types::TYPES
        .iter()
        .map(|t| {
            let collation = if t.category == "S" { DEFAULT_COLLATION_OID } else { 0 };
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
                collation.into(),
                receive_oid(t).into(),
                // typtypmod: no domain, no modifier.
                Cell::Int(-1),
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
        .chain(receive_functions())
        .collect();
    let am = vec![
        vec![HEAP_OID.into(), "heap".into(), "t".into()],
        vec![BTREE_OID.into(), "btree".into(), "i".into()],
    ];
    let table = |table: &str, columns: &[(&str, Kind)], rows: &[Vec<Cell>]| CatalogTable {
        name: TableName::new(PG_CATALOG, table),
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
        // The text columns name the default collation (attcollation = typcollation), which has no row: psql's
        // `\d` asks for a collation only where they differ.
        table("pg_collation", &COLLATION, &[]),
        table("pg_extension", &EXTENSION, &[]),
        table("pg_inherits", &INHERITS, &[]),
        table("pg_policy", &POLICY, &[]),
        table("pg_statistic_ext", &STATISTIC_EXT, &[]),
        table("pg_publication", &PUBLICATION, &[]),
        table("pg_publication_namespace", &PUBLICATION_NAMESPACE, &[]),
        table("pg_publication_rel", &PUBLICATION_REL, &[]),
        table("pg_matviews", &MATVIEWS, &[]),
        table("pg_stat_user_tables", &STAT_USER_TABLES, &statistics),
    ]
}

/// The columns of the catalogue's table `table` of `pg_catalog`, when it is one.
pub(super) fn columns_of(table: &str) -> Option<&'static [(&'static str, Kind)]> {
    let columns: &'static [(&'static str, Kind)] = match table {
        "pg_namespace" => &NAMESPACE,
        "pg_class" => &CLASS,
        "pg_attribute" => &ATTRIBUTE,
        "pg_type" => &TYPE,
        "pg_database" => &DATABASE,
        "pg_description" => &DESCRIPTION,
        "pg_index" => &INDEX,
        "pg_constraint" => &CONSTRAINT,
        "pg_attrdef" => &ATTRDEF,
        "pg_roles" => &ROLES,
        "pg_settings" => &SETTINGS,
        "pg_tables" => &TABLES,
        "pg_views" => &VIEWS,
        "pg_range" => &RANGE,
        "pg_enum" => &ENUM,
        "pg_proc" => &PROC,
        "pg_am" => &AM,
        "pg_collation" => &COLLATION,
        "pg_extension" => &EXTENSION,
        "pg_inherits" => &INHERITS,
        "pg_policy" => &POLICY,
        "pg_statistic_ext" => &STATISTIC_EXT,
        "pg_publication" => &PUBLICATION,
        "pg_publication_namespace" => &PUBLICATION_NAMESPACE,
        "pg_publication_rel" => &PUBLICATION_REL,
        "pg_matviews" => &MATVIEWS,
        "pg_stat_user_tables" => &STAT_USER_TABLES,
        _ => return None,
    };
    Some(columns)
}

/// Whether `column` of the catalogue's table `table` holds booleans.
pub(super) fn is_bool_column(table: &str, column: &str) -> bool {
    columns_of(table).is_some_and(|columns| {
        columns.iter().any(|(name, kind)| *kind == Kind::Bool && name.eq_ignore_ascii_case(column))
    })
}

fn class_row(oid: i64, name: Cell, namespace: i64, relkind: &str, has_index: bool) -> Vec<Cell> {
    let access_method = match relkind {
        "i" => BTREE_OID,
        "r" => HEAP_OID,
        _ => 0,
    };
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
        0_i64.into(),
        false.into(),
        false.into(),
        false.into(),
        false.into(),
        0_i64.into(),
        0_i64.into(),
        "d".into(),
        0_i64.into(),
        Cell::Null,
        false.into(),
    ]
}

const NAMESPACE: [(&str, Kind); 3] =
    [("oid", Kind::Int), ("nspname", Kind::Text), ("nspowner", Kind::Int)];

const CLASS: [(&str, Kind); 21] = [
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
    ("relchecks", Kind::Int),
    ("relhasrules", Kind::Bool),
    ("relhastriggers", Kind::Bool),
    ("relrowsecurity", Kind::Bool),
    ("relforcerowsecurity", Kind::Bool),
    ("reltablespace", Kind::Int),
    ("reloftype", Kind::Int),
    ("relreplident", Kind::Text),
    ("reltoastrelid", Kind::Int),
    ("relpartbound", Kind::Text),
    ("relhassubclass", Kind::Bool),
];

const ATTRIBUTE: [(&str, Kind); 12] = [
    ("attrelid", Kind::Int),
    ("attname", Kind::Text),
    ("atttypid", Kind::Int),
    ("attnum", Kind::Int),
    ("attnotnull", Kind::Bool),
    ("attisdropped", Kind::Bool),
    ("atthasdef", Kind::Bool),
    ("atttypmod", Kind::Int),
    ("attcollation", Kind::Int),
    ("attidentity", Kind::Text),
    ("attgenerated", Kind::Text),
    ("attlen", Kind::Int),
];

const TYPE: [(&str, Kind); 16] = [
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
    ("typcollation", Kind::Int),
    ("typreceive", Kind::Int),
    ("typtypmod", Kind::Int),
];

const DATABASE: [(&str, Kind); 12] = [
    ("oid", Kind::Int),
    ("datname", Kind::Text),
    ("datdba", Kind::Int),
    ("encoding", Kind::Int),
    ("datcollate", Kind::Text),
    ("datctype", Kind::Text),
    ("datallowconn", Kind::Bool),
    ("datistemplate", Kind::Bool),
    ("datlocprovider", Kind::Text),
    ("datlocale", Kind::Text),
    ("daticurules", Kind::Text),
    ("datacl", Kind::TextList),
];

const DESCRIPTION: [(&str, Kind); 4] = [
    ("objoid", Kind::Int),
    ("classoid", Kind::Int),
    ("objsubid", Kind::Int),
    ("description", Kind::Text),
];

const INDEX: [(&str, Kind); 8] = [
    ("indexrelid", Kind::Int),
    ("indrelid", Kind::Int),
    ("indisunique", Kind::Bool),
    ("indisprimary", Kind::Bool),
    ("indkey", Kind::IntList),
    ("indisclustered", Kind::Bool),
    ("indisvalid", Kind::Bool),
    ("indisreplident", Kind::Bool),
];

const CONSTRAINT: [(&str, Kind); 13] = [
    ("oid", Kind::Int),
    ("conname", Kind::Text),
    ("connamespace", Kind::Int),
    ("contype", Kind::Text),
    ("conrelid", Kind::Int),
    ("conindid", Kind::Int),
    ("conkey", Kind::IntList),
    ("condeferrable", Kind::Bool),
    ("condeferred", Kind::Bool),
    ("conperiod", Kind::Bool),
    ("conparentid", Kind::Int),
    ("confrelid", Kind::Int),
    ("confkey", Kind::IntList),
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

const RANGE: [(&str, Kind); 3] =
    [("rngtypid", Kind::Int), ("rngsubtype", Kind::Int), ("rngmultitypid", Kind::Int)];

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

const COLLATION: [(&str, Kind); 3] =
    [("oid", Kind::Int), ("collname", Kind::Text), ("collnamespace", Kind::Int)];

const EXTENSION: [(&str, Kind); 3] =
    [("oid", Kind::Int), ("extname", Kind::Text), ("extversion", Kind::Text)];

const INHERITS: [(&str, Kind); 4] = [
    ("inhrelid", Kind::Int),
    ("inhparent", Kind::Int),
    ("inhseqno", Kind::Int),
    ("inhdetachpending", Kind::Bool),
];

const POLICY: [(&str, Kind); 8] = [
    ("oid", Kind::Int),
    ("polname", Kind::Text),
    ("polrelid", Kind::Int),
    ("polcmd", Kind::Text),
    ("polpermissive", Kind::Bool),
    ("polroles", Kind::IntList),
    ("polqual", Kind::Text),
    ("polwithcheck", Kind::Text),
];

const STATISTIC_EXT: [(&str, Kind); 6] = [
    ("oid", Kind::Int),
    ("stxrelid", Kind::Int),
    ("stxname", Kind::Text),
    ("stxnamespace", Kind::Int),
    ("stxkind", Kind::TextList),
    ("stxstattarget", Kind::Int),
];

const PUBLICATION: [(&str, Kind); 3] =
    [("oid", Kind::Int), ("pubname", Kind::Text), ("puballtables", Kind::Bool)];

const PUBLICATION_NAMESPACE: [(&str, Kind); 3] =
    [("oid", Kind::Int), ("pnpubid", Kind::Int), ("pnnspid", Kind::Int)];

const PUBLICATION_REL: [(&str, Kind); 5] = [
    ("oid", Kind::Int),
    ("prpubid", Kind::Int),
    ("prrelid", Kind::Int),
    ("prqual", Kind::Text),
    ("prattrs", Kind::IntList),
];

const MATVIEWS: [(&str, Kind); 4] = [
    ("schemaname", Kind::Text),
    ("matviewname", Kind::Text),
    ("matviewowner", Kind::Text),
    ("definition", Kind::Text),
];

/// The node keeps no estimate of a collection's rows here: `n_live_tup` is NULL, which the tools take as unknown.
const STAT_USER_TABLES: [(&str, Kind); 4] = [
    ("relid", Kind::Int),
    ("schemaname", Kind::Text),
    ("relname", Kind::Text),
    ("n_live_tup", Kind::Int),
];
