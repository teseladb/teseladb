//! The SQL schema of a collection (025 FR-019, FR-021, data-model.md §3, contracts/schema-catalog.md).
//!
//! It comes from one of three origins, in this order: the one declared with `sqlSetSchema`, the `$jsonSchema` of the
//! collection's validator and a sample of its documents. Every table has, besides its columns, `_id` with the type
//! of its values and `_doc` with the whole document as BSON.

use std::fmt;

use teseladb_bson::{Document, Value};
use teseladb_columns::datatypes::{DataType, Field, Fields, Schema};

use crate::infer::merged_type;
use crate::types::{DECIMAL_PRECISION, has_no_column, json_schema_type};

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
        let DataType::Struct(fields) = object_type(json_schema)? else {
            return Err(SchemaError::BadValue("the schema is not an object".to_owned()));
        };
        Ok(Self::new(fields.iter().map(|field| field.as_ref().clone()).collect(), source))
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

fn object_type(object: &Document) -> Result<DataType, SchemaError> {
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
    Ok(DataType::Struct(Fields::from(fields)))
}

/// The column type of a property, `None` when it has no column.
fn property_type(property: &Document) -> Result<Option<DataType>, SchemaError> {
    let names = bson_types(property)?;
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
            "object" => object_type(property)?,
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
