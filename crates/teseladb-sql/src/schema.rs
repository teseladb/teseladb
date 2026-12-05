//! The SQL schema of a collection (025 FR-019, FR-021, data-model.md §3, contracts/schema-catalog.md).
//!
//! It comes from one of three origins, in this order: the one declared with `sqlSetSchema`, the `$jsonSchema` of the
//! collection's validator and a sample of its documents. Every table has, besides its columns, `_id` with the type
//! of its values and `_doc` with the whole document as BSON.

use std::fmt;

use teseladb_bson::{Document, Value};
use teseladb_columns::datatypes::{DataType, Field, Fields, Schema};
use teseladb_sqlplan::expr::logical_plan::vector_search::{VectorIndex, VectorSimilarity};

use crate::infer::merged_type;
use crate::types::{
    DECIMAL_PRECISION, has_no_column, json_schema_type, variable_vector_type, vector_type,
};

/// The column of the identifier of a document.
pub const ID_COLUMN: &str = "_id";

/// The column of the whole document, as BSON.
pub const DOC_COLUMN: &str = "_doc";

/// The type `_id` has when the schema does not say: an ObjectId, the identifier a driver gives a document.
pub const DEFAULT_ID_TYPE: DataType = DataType::FixedSizeBinary(12);

/// Where a schema came from, in the order they are taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Source {
    /// Declared with `sqlSetSchema`.
    Declared,
    /// The `$jsonSchema` of the collection's validator.
    Validator,
    /// A sample of the collection's documents.
    Sampled,
}

impl Source {
    /// The name `sqlGetSchema` answers in `source`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Declared => "declared",
            Self::Validator => "validator",
            Self::Sampled => "sampled",
        }
    }
}

/// Why a schema cannot be taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchemaError {
    /// A declared schema holds what the table of types does not have: `BadValue` (2).
    BadValue(String),
}

impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadValue(why) => write!(f, "{why}"),
        }
    }
}

impl std::error::Error for SchemaError {}

/// The schema of a table: its columns, where they came from, its version and, for a sample, when it was taken.
#[derive(Debug, Clone, PartialEq)]
pub struct SqlSchema {
    /// The columns of the collection's fields, without `_id` and `_doc` unless a field is `_id`.
    pub columns: Vec<Field>,
    /// Where it came from.
    pub source: Source,
    /// Goes up with each change; a statement uses the version visible at its timestamp.
    pub version: u64,
    /// The timestamp of the sample, in milliseconds, for a sampled schema.
    pub sampled_at: Option<u64>,
}

impl SqlSchema {
    /// A schema of these columns, at its first version.
    pub fn new(columns: Vec<Field>, source: Source) -> Self {
        Self { columns, source, version: 1, sampled_at: None }
    }

    /// The schema a `$jsonSchema` writes, as `sqlSetSchema` or the validator give it. A `bsonType` the table of types
    /// does not have is refused.
    pub fn from_json_schema(json_schema: &Document, source: Source) -> Result<Self, SchemaError> {
        Ok(Self::new(object_fields(json_schema)?, source))
    }

    /// The schema of the table: `_id` first, the columns of the fields, then `_doc`. Every document has an `_id`, and
    /// the introspection reports it as `NOT NULL` ([`reported_nullable`]), but the column may hold NULL: an `_id`
    /// that does not fit its type (a text in a collection sampled as ObjectIds) is NULL like any other value
    /// (FR-021), and a batch refuses a NULL in a column that may not hold one.
    pub fn table_schema(&self) -> Schema {
        let id = self
            .columns
            .iter()
            .find(|column| column.name() == ID_COLUMN)
            .map(|column| column.clone().with_nullable(true))
            .unwrap_or_else(|| Field::new(ID_COLUMN, DEFAULT_ID_TYPE, true));
        let mut fields = vec![id];
        // A field of the documents named `_doc` is read only through the whole document, which takes its name.
        fields.extend(
            self.columns
                .iter()
                .filter(|column| column.name() != ID_COLUMN && column.name() != DOC_COLUMN)
                .cloned(),
        );
        fields.push(Field::new(DOC_COLUMN, DataType::Binary, false));
        Schema::new(fields)
    }

    /// The same schema with the fields of `dimensions` (the path of each vector field of the collection's vector
    /// indexes, with its `numDimensions`, as [`index_vector_dimensions`] gives them) as `VECTOR(n)` (026 FR-050). A
    /// path the schema lacks becomes a column; a dotted path types the field of its subdocument when the schema has
    /// that subdocument. A declared schema keeps the type it declares for a field.
    #[must_use]
    pub fn with_vector_dimensions(mut self, dimensions: &[(String, i32)]) -> Self {
        let declared = self.source == Source::Declared;
        for (path, n) in dimensions {
            let steps: Vec<&str> = path.split('.').collect();
            set_vector(&mut self.columns, &steps, *n, declared);
        }
        self
    }
}

/// Types the field at `steps` of `fields` as `VECTOR(n)`, unless `keep` and the field is there.
fn set_vector(fields: &mut Vec<Field>, steps: &[&str], n: i32, keep: bool) {
    let Some((first, rest)) = steps.split_first() else { return };
    let at = fields.iter().position(|field| field.name() == first);
    match (at, rest.is_empty()) {
        (None, true) => fields.push(Field::new(*first, vector_type(n), true)),
        (Some(_), true) if keep => {}
        (Some(at), true) => fields[at] = Field::new(*first, vector_type(n), true),
        (None, false) => {}
        (Some(at), false) => {
            let DataType::Struct(children) = fields[at].data_type() else { return };
            let mut children: Vec<Field> = children.iter().map(|c| c.as_ref().clone()).collect();
            set_vector(&mut children, rest, n, keep);
            fields[at] =
                fields[at].clone().with_data_type(DataType::Struct(Fields::from(children)));
        }
    }
}

/// The path and the `numDimensions` of each `vector` field of a vector index's definition, whose vectors the
/// documents hold. An `autoEmbed` field keeps its vectors outside the documents, at a path that holds the text.
pub fn index_vector_dimensions(definition: &Document) -> Vec<(String, i32)> {
    let Some(Value::Array(fields)) = definition.get("fields") else { return Vec::new() };
    fields
        .iter()
        .filter_map(|field| {
            let Value::Document(field) = field else { return None };
            let Some(Value::String(kind)) = field.get("type") else { return None };
            let Some(Value::String(path)) = field.get("path") else { return None };
            if kind != "vector" {
                return None;
            }
            let n = whole_number(field.get("numDimensions")?)?;
            Some((path.clone(), i32::try_from(n).ok().filter(|n| *n > 0)?))
        })
        .collect()
}

/// The searches the vector index `name` of `definition` offers the planner (026 FR-053): one per `vector` field, with
/// its similarity, the paths of the index's `filter` fields, and whether it compares every vector
/// (`indexingMethod: "flat"`). An `autoEmbed` field keeps its vectors out of the documents, so no column orders by it;
/// a field with a similarity the planner does not know gives none.
pub fn index_vector_searches(name: &str, definition: &Document) -> Vec<VectorIndex> {
    let Some(Value::Array(fields)) = definition.get("fields") else { return Vec::new() };
    let fields: Vec<&Document> = fields.iter().filter_map(Value::as_document).collect();
    let text = |field: &Document, key: &str| match field.get(key) {
        Some(Value::String(value)) => Some(value.clone()),
        _ => None,
    };
    let filters: Vec<String> = fields
        .iter()
        .filter(|field| text(field, "type").as_deref() == Some("filter"))
        .filter_map(|field| text(field, "path"))
        .collect();
    fields
        .iter()
        .filter(|field| text(field, "type").as_deref() == Some("vector"))
        .filter_map(|field| {
            Some(VectorIndex {
                name: name.to_owned(),
                path: text(field, "path")?,
                similarity: VectorSimilarity::from_name(&text(field, "similarity")?)?,
                filters: filters.clone(),
                exact: text(field, "indexingMethod").as_deref() == Some("flat"),
            })
        })
        .collect()
}

/// A whole number of a definition, written as any of BSON's numbers.
fn whole_number(value: &Value) -> Option<i64> {
    match value {
        Value::Int32(n) => Some(i64::from(*n)),
        Value::Int64(n) => Some(*n),
        Value::Double(d) if d.fract() == 0.0 && d.abs() < 2e9 => Some(*d as i64),
        _ => None,
    }
}

/// The keyword of a property declared as a vector: `vector: n` is `VECTOR(n)`, `vector: true` is `VECTOR` without
/// dimensions. A property of `binData` or of `array`.
pub const VECTOR_KEYWORD: &str = "vector";

/// The type of a property with [`VECTOR_KEYWORD`], `None` when it has none.
fn declared_vector(property: &Document, names: &[String]) -> Result<Option<DataType>, SchemaError> {
    let Some(value) = property.get(VECTOR_KEYWORD) else { return Ok(None) };
    let carrier = |name: &String| name == "binData" || name == "array";
    if names.is_empty() || !names.iter().all(carrier) {
        return Err(SchemaError::BadValue(format!(
            "a vector property is a binData or an array, not {names:?}"
        )));
    }
    match value {
        Value::Boolean(true) => Ok(Some(variable_vector_type())),
        Value::Int32(_) | Value::Int64(_) => whole_number(value)
            .and_then(|n| i32::try_from(n).ok())
            .filter(|n| *n > 0)
            .map(|n| Some(vector_type(n)))
            .ok_or_else(|| {
                SchemaError::BadValue(format!(
                    "the dimensions of a vector are a positive number, not {value:?}"
                ))
            }),
        other => Err(SchemaError::BadValue(format!(
            "vector is a positive number of dimensions or true, not {other:?}"
        ))),
    }
}

/// Whether the introspection reports a column of a table as one that may be NULL: `_id` never, as every document
/// has one, though a value that does not fit its type reads as NULL.
pub fn reported_nullable(field: &Field) -> bool {
    field.name() != ID_COLUMN && field.is_nullable()
}

/// The schema a statement uses: the declared one, else the validator's, else the sampled one.
pub fn choose(
    declared: Option<SqlSchema>,
    validator: Option<SqlSchema>,
    sampled: Option<SqlSchema>,
) -> Option<SqlSchema> {
    declared.or(validator).or(sampled)
}

fn bson_types(property: &Document) -> Result<Vec<String>, SchemaError> {
    match property.get("bsonType") {
        Some(Value::String(name)) => Ok(vec![name.clone()]),
        Some(Value::Array(names)) => names
            .iter()
            .map(|name| match name {
                Value::String(name) => Ok(name.clone()),
                other => Err(SchemaError::BadValue(format!("a bsonType is not a name: {other:?}"))),
            })
            .collect(),
        Some(other) => Err(SchemaError::BadValue(format!("bsonType is not a name: {other:?}"))),
        None => Ok(Vec::new()),
    }
}

/// The scale of a decimal property: from 0 to its precision, as the format of the archive's files writes a
/// decimal (a negative scale or one over the precision cannot be written, and the archive job would fail on
/// every file of the collection).
fn scale(property: &Document) -> Result<Option<i8>, SchemaError> {
    let scale = match property.get("scale") {
        None => return Ok(None),
        Some(Value::Int32(scale)) => i64::from(*scale),
        Some(Value::Int64(scale)) => *scale,
        Some(other) => {
            return Err(SchemaError::BadValue(format!("scale is not an integer: {other:?}")));
        }
    };
    Some(scale)
        .filter(|s| (0..=i64::from(DECIMAL_PRECISION)).contains(s))
        .and_then(|s| i8::try_from(s).ok())
        .map(Some)
        .ok_or_else(|| {
            SchemaError::BadValue(format!(
                "scale {scale} is out of range: a decimal's scale goes from 0 to {DECIMAL_PRECISION}"
            ))
        })
}

/// The fields of an object's `properties`, each with a column.
fn object_fields(object: &Document) -> Result<Vec<Field>, SchemaError> {
    let mut fields = Vec::new();
    if let Some(properties) = object.get("properties") {
        let Value::Document(properties) = properties else {
            return Err(SchemaError::BadValue("properties is not a document".to_owned()));
        };
        for (name, property) in properties.iter() {
            let Value::Document(property) = property else {
                return Err(SchemaError::BadValue(format!(
                    "the property {name} is not a document"
                )));
            };
            if let Some(data_type) = property_type(property)? {
                fields.push(Field::new(name, data_type, true));
            }
        }
    }
    Ok(fields)
}

/// The column type of a property, `None` when it has no column.
fn property_type(property: &Document) -> Result<Option<DataType>, SchemaError> {
    let names = bson_types(property)?;
    if let Some(vector) = declared_vector(property, &names)? {
        return Ok(Some(vector));
    }
    let scale = scale(property)?;
    let mut types = Vec::with_capacity(names.len());
    let mut decimal = false;
    for name in &names {
        let data_type = match name.as_str() {
            // A null is no type: the property takes those of its other values, as a sample does.
            "null" | "undefined" => continue,
            // A decimal without scale follows the rule of the sample: a text alone, a double among numbers.
            "decimal" if scale.is_none() => {
                decimal = true;
                continue;
            }
            "object" => DataType::Struct(Fields::from(object_fields(property)?)),
            "array" => match property.get("items") {
                Some(Value::Document(items)) => match property_type(items)? {
                    Some(element) => DataType::new_list(element, true),
                    None => return Ok(None),
                },
                _ => return Ok(None),
            },
            name if has_no_column(name) => return Ok(None),
            name => json_schema_type(name, scale).ok_or_else(|| {
                SchemaError::BadValue(format!("{name} is not a type of the table of types"))
            })?,
        };
        types.push(data_type);
    }
    Ok(match (types.len(), decimal) {
        (0, false) => None,
        (1, false) => types.pop(),
        _ => merged_type(types, decimal),
    })
}
