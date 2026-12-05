//! `information_schema`: `schemata`, `tables`, `columns`, `views`, `key_column_usage` and `table_constraints`. `_id`
//! is the primary key of every collection.

use teseladb_columns::datatypes::{DataType, Field};

use super::table::{Cell, Kind, batch};
use super::{CatalogTable, INFORMATION_SCHEMA, PG_CATALOG, RelationKind, Visible, pg_types};
use crate::catalog::TableName;
use crate::schema::ID_COLUMN;
use crate::types::{VECTOR_TYPE_NAME, vector_dimensions};

const SCHEMATA: [(&str, Kind); 3] =
    [("catalog_name", Kind::Text), ("schema_name", Kind::Text), ("schema_owner", Kind::Text)];

const TABLES: [(&str, Kind); 4] = [
    ("table_catalog", Kind::Text),
    ("table_schema", Kind::Text),
    ("table_name", Kind::Text),
    ("table_type", Kind::Text),
];

const COLUMNS: [(&str, Kind); 22] = [
    ("table_catalog", Kind::Text),
    ("table_schema", Kind::Text),
    ("table_name", Kind::Text),
    ("column_name", Kind::Text),
    ("ordinal_position", Kind::Int),
    ("column_default", Kind::Text),
    ("is_nullable", Kind::Text),
    ("data_type", Kind::Text),
    ("character_maximum_length", Kind::Int),
    ("numeric_precision", Kind::Int),
    ("numeric_scale", Kind::Int),
    ("datetime_precision", Kind::Int),
    ("udt_name", Kind::Text),
    ("udt_schema", Kind::Text),
    ("is_identity", Kind::Text),
    ("is_generated", Kind::Text),
    ("character_octet_length", Kind::Int),
    ("numeric_precision_radix", Kind::Int),
    ("character_set_catalog", Kind::Text),
    ("character_set_schema", Kind::Text),
    ("character_set_name", Kind::Text),
    ("collation_catalog", Kind::Text),
];

const VIEWS: [(&str, Kind); 4] = [
    ("table_catalog", Kind::Text),
    ("table_schema", Kind::Text),
    ("table_name", Kind::Text),
    ("view_definition", Kind::Text),
];

const TABLE_CONSTRAINTS: [(&str, Kind); 7] = [
    ("constraint_catalog", Kind::Text),
    ("constraint_schema", Kind::Text),
    ("constraint_name", Kind::Text),
    ("table_catalog", Kind::Text),
    ("table_schema", Kind::Text),
    ("table_name", Kind::Text),
    ("constraint_type", Kind::Text),
];

const KEY_COLUMN_USAGE: [(&str, Kind); 8] = [
    ("constraint_catalog", Kind::Text),
    ("constraint_schema", Kind::Text),
    ("constraint_name", Kind::Text),
    ("table_catalog", Kind::Text),
    ("table_schema", Kind::Text),
    ("table_name", Kind::Text),
    ("column_name", Kind::Text),
    ("ordinal_position", Kind::Int),
];

/// The name of the primary key of table `table`.
pub(super) fn primary_key_name(table: &str) -> String {
    format!("{table}_pkey")
}

/// The precision, the scale and the precision of the time of a column type, as `information_schema` gives them.
fn numeric_of(data_type: &DataType) -> (Cell, Cell, Cell) {
    match data_type {
        DataType::Int64 => (Cell::Int(64), Cell::Int(0), Cell::Null),
        DataType::Float64 => (Cell::Int(53), Cell::Null, Cell::Null),
        DataType::Decimal128(precision, scale) => {
            (Cell::Int(i64::from(*precision)), Cell::Int(i64::from(*scale)), Cell::Null)
        }
        DataType::Timestamp(_, _) => (Cell::Null, Cell::Null, Cell::Int(3)),
        DataType::Date32 => (Cell::Null, Cell::Null, Cell::Int(0)),
        _ => (Cell::Null, Cell::Null, Cell::Null),
    }
}

fn column_row(
    catalog: &str,
    schema: &str,
    table: &str,
    position: usize,
    field: &Field,
) -> Vec<Cell> {
    let pg = pg_types::of(field.data_type());
    let (precision, scale, time) = numeric_of(field.data_type());
    let nullable = if crate::schema::reported_nullable(field) { "YES" } else { "NO" };
    vec![
        catalog.into(),
        schema.into(),
        table.into(),
        field.name().as_str().into(),
        Cell::Int(i64::try_from(position).unwrap_or(i64::MAX)),
        Cell::Null,
        nullable.into(),
        data_type_name(field.data_type(), pg.sql_name).into(),
        Cell::Null,
        precision,
        scale,
        time,
        pg.name.into(),
        PG_CATALOG.into(),
        "NO".into(),
        "NEVER".into(),
        // character_octet_length: the node's texts have no length.
        Cell::Null,
        numeric_radix(pg.name),
        // character_set_catalog, character_set_schema, character_set_name, collation_catalog: as the protocol's
        // server leaves them.
        Cell::Null,
        Cell::Null,
        Cell::Null,
        Cell::Null,
    ]
}

/// The `data_type` of a column of `data_type`, announced as the protocol's type of SQL name `announced`: a vector is
/// `VECTOR(n)` or `VECTOR`, its name in SQL (026 FR-050), whose values the protocol carries as text.
fn data_type_name(data_type: &DataType, announced: &str) -> String {
    match vector_dimensions(data_type) {
        Some(Some(n)) => format!("{VECTOR_TYPE_NAME}({n})"),
        Some(None) => VECTOR_TYPE_NAME.to_owned(),
        None => announced.to_owned(),
    }
}

/// The base of the precision of a numeric type, as `numeric_precision_radix` gives it: 2 for the integers and the
/// floats, 10 for `numeric`, none for the rest.
fn numeric_radix(type_name: &str) -> Cell {
    match type_name {
        "int2" | "int4" | "int8" | "float4" | "float8" => Cell::Int(2),
        "numeric" => Cell::Int(10),
        _ => Cell::Null,
    }
}

/// The tables of `information_schema` for `visible`.
pub(super) fn tables(visible: &Visible) -> Vec<CatalogTable> {
    let catalog = visible.current_database.as_str();
    let mut schemata: Vec<Vec<Cell>> = [PG_CATALOG, INFORMATION_SCHEMA]
        .iter()
        .map(|schema| vec![catalog.into(), (*schema).into(), visible.user.as_str().into()])
        .collect();
    let (mut tables, mut columns, mut views, mut constraints, mut keys) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for database in &visible.databases {
        let schema = database.name.as_str();
        schemata.push(vec![catalog.into(), schema.into(), visible.user.as_str().into()]);
        for relation in &database.relations {
            let table = relation.name.as_str();
            let table_type = match &relation.kind {
                RelationKind::Table => "BASE TABLE",
                RelationKind::View { definition } => {
                    views.push(vec![
                        catalog.into(),
                        schema.into(),
                        table.into(),
                        definition.as_str().into(),
                    ]);
                    "VIEW"
                }
            };
            tables.push(vec![catalog.into(), schema.into(), table.into(), table_type.into()]);
            for (at, field) in relation.schema.fields().iter().enumerate() {
                columns.push(column_row(catalog, schema, table, at + 1, field));
            }
            if relation.kind == RelationKind::Table && relation.schema.index_of(ID_COLUMN).is_ok() {
                let key = primary_key_name(table);
                let head: Vec<Cell> = vec![
                    catalog.into(),
                    schema.into(),
                    key.as_str().into(),
                    catalog.into(),
                    schema.into(),
                    table.into(),
                ];
                constraints.push([head.clone(), vec!["PRIMARY KEY".into()]].concat());
                keys.push([head, vec![ID_COLUMN.into(), Cell::Int(1)]].concat());
            }
        }
    }
    let name = |table: &str| TableName::new(INFORMATION_SCHEMA, table);
    vec![
        CatalogTable { name: name("schemata"), rows: batch(&SCHEMATA, &schemata) },
        CatalogTable { name: name("tables"), rows: batch(&TABLES, &tables) },
        CatalogTable { name: name("columns"), rows: batch(&COLUMNS, &columns) },
        CatalogTable { name: name("views"), rows: batch(&VIEWS, &views) },
        CatalogTable {
            name: name("table_constraints"),
            rows: batch(&TABLE_CONSTRAINTS, &constraints),
        },
        CatalogTable { name: name("key_column_usage"), rows: batch(&KEY_COLUMN_USAGE, &keys) },
    ]
}
