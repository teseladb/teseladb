//! The catalog commands of Flight SQL (025 FR-076): `CommandGetCatalogs`, `CommandGetDbSchemas`, `CommandGetTables`,
//! `CommandGetTableTypes`, `CommandGetSqlInfo` and the keys (`CommandGetPrimaryKeys`: `_id` of each collection;
//! `CommandGetExportedKeys`, `CommandGetImportedKeys`, `CommandGetCrossReference`: none, the node declares no foreign
//! key), each with the fixed schema Flight SQL gives it and its rows, in the order Flight SQL asks for (catalog,
//! schema, table).
//!
//! `GetFlightInfo` gives the schema alone without listing anything; `DoGet` lists. A table's columns are described
//! only when the command asks for them (`include_schema`) and only for the tables its patterns keep: describing one
//! plans a statement on it.

use std::rc::Rc;

use teseladb_columns::array::{
    ArrayRef, BinaryArray, BooleanArray, Int32Array, Int64Array, RecordBatch, StringArray,
    UInt32Array, UnionArray, make_array, new_empty_array,
};
use teseladb_columns::buffer::ScalarBuffer;
use teseladb_columns::schema::{DataType, Field, Schema, UnionFields, UnionMode};
use teseladb_http::grpc::{Code, Status};

use super::messages::{Command, TableRef};
use super::service::{FlightEngine, InfoValue, TableEntry, internal, schema_bytes};

/// The kinds of tables.
const TABLE_TYPES: [&str; 2] = ["TABLE", "VIEW"];

/// The most bytes of a pattern of `LIKE` of a catalog command: matching costs the pattern's length times each
/// name's, for every name of the catalog.
pub const MAX_PATTERN: usize = 1_024;

/// The character that makes the next one of a pattern match itself, which the port announces as its
/// `SQL_SEARCH_STRING_ESCAPE`: the drivers of BI tools escape the `_` of a name they look up exactly with it.
pub const PATTERN_ESCAPE: char = '\\';

/// Refuses a catalog command whose patterns pass [`MAX_PATTERN`].
///
/// # Errors
///
/// `INVALID_ARGUMENT` for a pattern past the limit.
pub fn check_patterns(command: &Command) -> Result<(), Status> {
    let patterns = match command {
        Command::GetDbSchemas { pattern, .. } => [pattern.as_deref(), None],
        Command::GetTables { schema_pattern, table_pattern, .. } => {
            [schema_pattern.as_deref(), table_pattern.as_deref()]
        }
        _ => [None, None],
    };
    if patterns.iter().flatten().any(|p| p.len() > MAX_PATTERN) {
        return Err(Status::new(
            Code::InvalidArgument,
            format!("a pattern has {MAX_PATTERN} bytes at most"),
        ));
    }
    Ok(())
}

/// A part of a pattern of `LIKE`.
enum Part {
    /// `%`: any run.
    Any,
    /// `_`: one character.
    One,
    /// A character that matches itself.
    Char(char),
}

/// Whether `name` matches a pattern of `LIKE`: `%` any run, `_` one character, and [`PATTERN_ESCAPE`] before a
/// character makes it match itself (a last escape alone matches itself).
pub fn like(pattern: &str, name: &str) -> bool {
    let mut parts = Vec::new();
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        parts.push(match c {
            '%' => Part::Any,
            '_' => Part::One,
            PATTERN_ESCAPE => Part::Char(chars.next().unwrap_or(PATTERN_ESCAPE)),
            c => Part::Char(c),
        });
    }
    let n: Vec<char> = name.chars().collect();
    // Dynamic programming over (pattern position, name position).
    let mut row = vec![false; n.len() + 1];
    row[0] = true;
    for part in &parts {
        let mut next = vec![false; n.len() + 1];
        match part {
            Part::Any => {
                let mut any = false;
                for j in 0..=n.len() {
                    any = any || row[j];
                    next[j] = any;
                }
            }
            Part::One | Part::Char(_) => {
                for j in 1..=n.len() {
                    let fits = match part {
                        Part::Char(c) => *c == n[j - 1],
                        Part::One | Part::Any => true,
                    };
                    next[j] = row[j - 1] && fits;
                }
            }
        }
        row = next;
    }
    row[n.len()]
}

/// The types of the union of `CommandGetSqlInfo`'s values, as Flight SQL fixes them.
fn info_union_fields() -> UnionFields {
    let list = DataType::List(Rc::new(Field::new("item", DataType::Utf8, true)));
    let int_list = DataType::List(Rc::new(Field::new("item", DataType::Int32, true)));
    let entries = Field::new(
        "entries",
        DataType::Struct(
            vec![Field::new("key", DataType::Int32, false), Field::new("value", int_list, true)]
                .into(),
        ),
        false,
    );
    UnionFields::try_new(
        vec![0, 1, 2, 3, 4, 5],
        vec![
            Field::new("string_value", DataType::Utf8, false),
            Field::new("bool_value", DataType::Boolean, false),
            Field::new("bigint_value", DataType::Int64, false),
            Field::new("int32_bitmask", DataType::Int32, false),
            Field::new("string_list", list, false),
            Field::new("int32_to_int32_list_map", DataType::Map(Rc::new(entries), false), false),
        ],
    )
    .expect("the union of Flight SQL's information is valid")
}

/// The fixed schema Flight SQL gives the rows of catalog command `command`, or `None` for another command.
#[must_use]
pub fn schema(command: &Command) -> Option<Schema> {
    let utf8 = |name: &str, nullable: bool| Field::new(name, DataType::Utf8, nullable);
    let fields = match command {
        Command::GetCatalogs => vec![utf8("catalog_name", false)],
        Command::GetTableTypes => vec![utf8("table_type", false)],
        Command::GetDbSchemas { .. } => {
            vec![utf8("catalog_name", true), utf8("db_schema_name", false)]
        }
        Command::GetTables { include_schema, .. } => {
            let mut fields = vec![
                utf8("catalog_name", true),
                utf8("db_schema_name", true),
                utf8("table_name", false),
                utf8("table_type", false),
            ];
            if *include_schema {
                fields.push(Field::new("table_schema", DataType::Binary, false));
            }
            fields
        }
        Command::GetSqlInfo { .. } => vec![
            Field::new("info_name", DataType::UInt32, false),
            Field::new("value", DataType::Union(info_union_fields(), UnionMode::Dense), false),
        ],
        Command::GetPrimaryKeys(_) => vec![
            utf8("catalog_name", true),
            utf8("db_schema_name", true),
            utf8("table_name", false),
            utf8("column_name", false),
            utf8("key_name", true),
            Field::new("key_sequence", DataType::Int32, false),
        ],
        Command::GetExportedKeys(_)
        | Command::GetImportedKeys(_)
        | Command::GetCrossReference { .. } => vec![
            utf8("pk_catalog_name", true),
            utf8("pk_db_schema_name", true),
            utf8("pk_table_name", false),
            utf8("pk_column_name", false),
            utf8("fk_catalog_name", true),
            utf8("fk_db_schema_name", true),
            utf8("fk_table_name", false),
            utf8("fk_column_name", false),
            Field::new("key_sequence", DataType::Int32, false),
            utf8("fk_key_name", true),
            utf8("pk_key_name", true),
            Field::new("update_rule", DataType::UInt8, false),
            Field::new("delete_rule", DataType::UInt8, false),
        ],
        Command::GetXdbcTypeInfo { .. } => super::xdbc::fields(),
        _ => return None,
    };
    Some(Schema::new(fields))
}

/// The column every collection is keyed by, and the name of its key: the node's primary key of a table.
pub const PRIMARY_KEY: &str = "_id";
/// See [`PRIMARY_KEY`].
pub const PRIMARY_KEY_NAME: &str = "_id_";

/// The tables `CommandGetPrimaryKeys` names, by exact names (no patterns): only collections (`TABLE`) have one.
fn keyed_tables(table: &TableRef, engine: &mut dyn FlightEngine) -> Vec<TableEntry> {
    let schema_wanted = |s: &str| table.db_schema.as_deref().is_none_or(|d| d == s);
    let table_wanted = |t: &TableEntry| t.name == table.table && t.kind == TABLE_TYPES[0];
    let mut tables = engine.tables(&schema_wanted, &table_wanted, false);
    tables.retain(|t| schema_wanted(t.schema.as_str()) && table_wanted(t));
    tables.sort_by(|a, b| a.schema.cmp(&b.schema));
    tables
}

fn text(values: Vec<Option<String>>) -> ArrayRef {
    Rc::new(StringArray::from(values))
}

/// The batch of `columns` with the command's [`schema`] `schema`.
fn rows(schema: Schema, columns: Vec<ArrayRef>) -> Result<RecordBatch, Status> {
    RecordBatch::try_new(Rc::new(schema), columns).map_err(internal)
}

/// The rows of catalog command `command`.
///
/// # Errors
///
/// `INVALID_ARGUMENT` for a pattern past [`MAX_PATTERN`], `UNIMPLEMENTED` for a command that is not of the catalog.
pub fn batch(command: &Command, engine: &mut dyn FlightEngine) -> Result<RecordBatch, Status> {
    check_patterns(command)?;
    // A command of the catalog is one with a fixed schema; every other is not served.
    let Some(schema) = schema(command) else {
        return Err(Status::new(Code::Unimplemented, "a command the node does not serve"));
    };
    let catalog = engine.catalog();
    let catalog_matches = |c: &Option<String>| c.as_deref().is_none_or(|c| c == catalog);
    match command {
        Command::GetCatalogs => rows(schema, vec![text(vec![Some(catalog.clone())])]),
        Command::GetTableTypes => {
            rows(schema, vec![text(TABLE_TYPES.iter().map(|t| Some((*t).to_owned())).collect())])
        }
        Command::GetDbSchemas { catalog: c, pattern } => {
            let mut schemas: Vec<String> = if catalog_matches(c) {
                engine
                    .schemas()
                    .into_iter()
                    .filter(|s| pattern.as_deref().is_none_or(|p| like(p, s)))
                    .collect()
            } else {
                Vec::new()
            };
            schemas.sort();
            rows(
                schema,
                vec![
                    text(vec![Some(catalog.clone()); schemas.len()]),
                    text(schemas.into_iter().map(Some).collect()),
                ],
            )
        }
        Command::GetTables {
            catalog: c,
            schema_pattern,
            table_pattern,
            table_types,
            include_schema,
        } => {
            let wanted = Wanted {
                schema_pattern: schema_pattern.as_deref(),
                table_pattern: table_pattern.as_deref(),
                table_types,
                include_schema: *include_schema,
            };
            let tables =
                if catalog_matches(c) { listed_tables(&wanted, engine) } else { Vec::new() };
            let mut columns = vec![
                text(vec![Some(catalog.clone()); tables.len()]),
                text(tables.iter().map(|t| Some(t.schema.clone())).collect()),
                text(tables.iter().map(|t| Some(t.name.clone())).collect()),
                text(tables.iter().map(|t| Some(t.kind.clone())).collect()),
            ];
            if *include_schema {
                let schemas = tables
                    .iter()
                    .map(|t| schema_bytes(&t.columns))
                    .collect::<Result<Vec<_>, _>>()?;
                columns.push(Rc::new(BinaryArray::from(
                    schemas.iter().map(Vec::as_slice).collect::<Vec<_>>(),
                )));
            }
            rows(schema, columns)
        }
        Command::GetSqlInfo { info } => sql_info(schema, info, engine),
        Command::GetPrimaryKeys(table) => {
            let tables = if catalog_matches(&table.catalog) {
                keyed_tables(table, engine)
            } else {
                Vec::new()
            };
            let n = tables.len();
            rows(
                schema,
                vec![
                    text(vec![Some(catalog.clone()); n]),
                    text(tables.iter().map(|t| Some(t.schema.clone())).collect()),
                    text(tables.iter().map(|t| Some(t.name.clone())).collect()),
                    text(vec![Some(PRIMARY_KEY.to_owned()); n]),
                    text(vec![Some(PRIMARY_KEY_NAME.to_owned()); n]),
                    Rc::new(Int32Array::from(vec![1; n])),
                ],
            )
        }
        Command::GetXdbcTypeInfo { data_type } => super::xdbc::batch(*data_type),
        // The keys commands (`GetExportedKeys`, `GetImportedKeys`, `GetCrossReference`), the only others with a
        // schema: the node declares no foreign keys, so none references a table and a table references none.
        _ => Ok(RecordBatch::new_empty(Rc::new(schema))),
    }
}

/// What `CommandGetTables` asks for.
struct Wanted<'a> {
    schema_pattern: Option<&'a str>,
    table_pattern: Option<&'a str>,
    table_types: &'a [String],
    include_schema: bool,
}

/// The tables `CommandGetTables` keeps, sorted by schema and name: the engine is given the patterns and the kinds
/// so that it describes only the tables listed, and only when their schema is asked for.
fn listed_tables(wanted: &Wanted<'_>, engine: &mut dyn FlightEngine) -> Vec<TableEntry> {
    let schema_wanted = |s: &str| wanted.schema_pattern.is_none_or(|p| like(p, s));
    let table_wanted = |t: &TableEntry| {
        wanted.table_pattern.is_none_or(|p| like(p, &t.name))
            && (wanted.table_types.is_empty() || wanted.table_types.contains(&t.kind))
    };
    let mut tables = engine.tables(&schema_wanted, &table_wanted, wanted.include_schema);
    // The engine is asked to keep only these; what it gives is held to them all the same.
    tables.retain(|t| schema_wanted(t.schema.as_str()) && table_wanted(t));
    tables.sort_by(|a, b| (&a.schema, &a.name).cmp(&(&b.schema, &b.name)));
    tables
}

/// The rows of `CommandGetSqlInfo` for identifiers `info` (none is all): each value in the member of the dense union
/// of its type.
fn sql_info(
    schema: Schema,
    info: &[u32],
    engine: &mut dyn FlightEngine,
) -> Result<RecordBatch, Status> {
    let all = engine.info();
    let chosen: Vec<&(u32, InfoValue)> =
        all.iter().filter(|(id, _)| info.is_empty() || info.contains(id)).collect();
    let mut type_ids = Vec::with_capacity(chosen.len());
    let mut offsets = Vec::with_capacity(chosen.len());
    let (mut texts, mut bools, mut ints, mut int32s) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for (_, value) in &chosen {
        let (id, at) = match value {
            InfoValue::Text(s) => {
                texts.push(s.clone());
                (0i8, texts.len() - 1)
            }
            InfoValue::Bool(b) => {
                bools.push(*b);
                (1, bools.len() - 1)
            }
            InfoValue::Int(i) => {
                ints.push(*i);
                (2, ints.len() - 1)
            }
            InfoValue::Int32(i) => {
                int32s.push(*i);
                (3, int32s.len() - 1)
            }
        };
        type_ids.push(id);
        offsets.push(i32::try_from(at).map_err(internal)?);
    }
    let fields = info_union_fields();
    let mut children: Vec<ArrayRef> = vec![
        Rc::new(StringArray::from(texts)),
        Rc::new(BooleanArray::from(bools)),
        Rc::new(Int64Array::from(ints)),
        Rc::new(Int32Array::from(int32s)),
    ];
    for (_, f) in fields.iter().skip(4) {
        children.push(new_empty_array(f.data_type()));
    }
    let union = UnionArray::try_new(
        fields,
        ScalarBuffer::from(type_ids),
        Some(ScalarBuffer::from(offsets)),
        children,
    )
    .map_err(internal)?;
    rows(
        schema,
        vec![
            Rc::new(UInt32Array::from(chosen.iter().map(|(id, _)| *id).collect::<Vec<_>>())),
            make_array(union.into()),
        ],
    )
}
