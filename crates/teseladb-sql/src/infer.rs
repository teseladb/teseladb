//! The schema of a collection taken from a sample of its documents (025 FR-019, contracts/schema-catalog.md).
//!
//! A field takes the type all its values that are not null have. Numbers of several types are `Float64`. Values
//! that mix other types are `Utf8` when all are texts or numbers; otherwise the field has no column and is read
//! through `_doc`. A field whose values are all subdocuments is a `Struct` of their fields, sampled the same way,
//! and one whose values are all arrays a `List` of their elements, taken together as the values of one field. A
//! field with no value that is not null has no type to take and has no column either. A field of BSON vectors (binary
//! subtype 9) is `VECTOR`, a list of Float32 of any length (026 FR-050).

use teseladb_bson::{Document, Value};
use teseladb_columns::datatypes::{DataType, Field, Fields};

use crate::schema::{Source, SqlSchema};
use crate::types::{VECTOR_SUBTYPE, column_type, is_number, variable_vector_type};

/// What the sample showed of one field.
#[derive(Debug, Default)]
struct Seen {
    /// The column types of its scalar values, each once.
    scalars: Vec<DataType>,
    /// Whether a value had no column type (a regular expression, a timestamp…).
    other: bool,
    /// Whether a value was a decimal: alone it is a text that keeps its digits, with other numbers a double.
    decimal: bool,
    /// The fields of its subdocuments, when it had any.
    document: Option<SeenFields>,
    /// The elements of its arrays, when it had any.
    elements: Option<Box<Seen>>,
}

/// The fields of the subdocuments of a field, in the order they first appeared.
type SeenFields = Vec<(String, Seen)>;

impl Seen {
    fn add(&mut self, value: &Value) {
        match value {
            Value::Null | Value::Undefined => {}
            Value::Document(document) => {
                add_document(self.document.get_or_insert_with(Vec::new), document)
            }
            Value::Array(elements) => {
                let seen = self.elements.get_or_insert_with(Box::default);
                elements.iter().for_each(|element| seen.add(element));
            }
            Value::Decimal128(_) => self.decimal = true,
            // 026 FR-050: a BSON vector is `VECTOR`; its dimensions come from an index or `sqlSetSchema`.
            Value::Binary { subtype: VECTOR_SUBTYPE, .. } => {
                let vector = variable_vector_type();
                if !self.scalars.contains(&vector) {
                    self.scalars.push(vector);
                }
            }
            other => match column_type(other.element_type()) {
                Some(data_type) if !self.scalars.contains(&data_type) => {
                    self.scalars.push(data_type)
                }
                Some(_) => {}
                None => self.other = true,
            },
        }
    }

    /// The column type of the field, or `None` when it has no column.
    fn data_type(&self) -> Option<DataType> {
        let kinds = usize::from(!self.scalars.is_empty() || self.other || self.decimal)
            + usize::from(self.document.is_some())
            + usize::from(self.elements.is_some());
        if kinds != 1 || self.other {
            return None;
        }
        if let Some(fields) = &self.document {
            return Some(DataType::Struct(fields_of(fields)));
        }
        if let Some(elements) = &self.elements {
            return elements.data_type().map(|element| DataType::new_list(element, true));
        }
        // A decimal is a number among numbers (several types of numbers are a double) and a text on its own or
        // among texts.
        if self.decimal {
            return match self.scalars.as_slice() {
                [] => Some(DataType::Utf8),
                numbers if numbers.iter().all(is_number) => Some(DataType::Float64),
                several if several.iter().all(|t| is_number(t) || *t == DataType::Utf8) => {
                    Some(DataType::Utf8)
                }
                _ => None,
            };
        }
        match self.scalars.as_slice() {
            [one] => Some(one.clone()),
            several if several.iter().all(is_number) => Some(DataType::Float64),
            several if several.iter().all(|t| is_number(t) || *t == DataType::Utf8) => {
                Some(DataType::Utf8)
            }
            _ => None,
        }
    }
}

fn add_document(fields: &mut SeenFields, document: &Document) {
    for (name, value) in document.iter() {
        match fields.iter_mut().find(|(known, _)| known == name) {
            Some((_, seen)) => seen.add(value),
            None => {
                let mut seen = Seen::default();
                seen.add(value);
                fields.push((name.to_string(), seen));
            }
        }
    }
}

fn fields_of(fields: &SeenFields) -> Fields {
    fields
        .iter()
        .filter_map(|(name, seen)| {
            seen.data_type().map(|data_type| Field::new(name, data_type, true))
        })
        .collect::<Vec<_>>()
        .into()
}

/// The schema a sample of documents gives.
pub fn sample_schema(samples: &[Document]) -> SqlSchema {
    let mut fields = Vec::new();
    samples.iter().for_each(|document| add_document(&mut fields, document));
    SqlSchema::new(
        fields_of(&fields).iter().map(|field| field.as_ref().clone()).collect(),
        Source::Sampled,
    )
}

/// The column type the rule of the sample gives values of these column types, and decimals when `decimal`, as a
/// property of a `$jsonSchema` with several `bsonType` does. Each column type counts once, as the sample keeps it:
/// `int` and `long` are both `Int64`, one type of number and not several.
pub(crate) fn merged_type(types: Vec<DataType>, decimal: bool) -> Option<DataType> {
    let mut scalars: Vec<DataType> = Vec::with_capacity(types.len());
    for data_type in types {
        if !scalars.contains(&data_type) {
            scalars.push(data_type);
        }
    }
    let seen = Seen { scalars, decimal, ..Seen::default() };
    seen.data_type()
}
