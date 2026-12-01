//! `CommandGetXdbcTypeInfo` (025 FR-076): the data types of the node's SQL as the drivers of the BI tools list them
//! (`DatabaseMetaData.getTypeInfo`): the column types of `contracts/schema-catalog.md` a statement gives and a
//! `CAST` names, with their SQL names, sizes and literals, in the order Flight SQL asks for (data type, then name).

use std::rc::Rc;

use teseladb_columns::array::{
    ArrayRef, BooleanArray, Int32Array, ListArray, RecordBatch, StringArray,
};
use teseladb_columns::buffer::{NullBuffer, OffsetBuffer};
use teseladb_columns::schema::{DataType, Field, Schema};
use teseladb_http::grpc::Status;

use super::service::internal;

/// `XdbcDataType` and `XdbcDatetimeSubcode` of Flight SQL, as far as the node's types go.
const BIT: i32 = -7;
const BIGINT: i32 = -5;
const VARBINARY: i32 = -3;
const DECIMAL: i32 = 3;
const INTEGER: i32 = 4;
const SMALLINT: i32 = 5;
const DOUBLE: i32 = 8;
const DATETIME: i32 = 9;
const VARCHAR: i32 = 12;
const DATE: i32 = 91;
const TIMESTAMP: i32 = 93;
const SUBCODE_DATE: i32 = 1;
const SUBCODE_TIMESTAMP: i32 = 3;
/// `Nullable.NULLABILITY_NULLABLE`: every column of the node takes NULL.
const NULLABLE: i32 = 1;
/// `Searchable.SEARCHABLE_FULL` and `SEARCHABLE_BASIC` (any operator but `LIKE`).
const SEARCHABLE_FULL: i32 = 3;
const SEARCHABLE_BASIC: i32 = 2;
/// The largest precision of a decimal of the node (`Decimal128`).
const DECIMAL_PRECISION: i32 = 38;

/// A data type as `CommandGetXdbcTypeInfo` lists it.
struct TypeInfo {
    name: &'static str,
    data_type: i32,
    column_size: Option<i32>,
    literal: Option<(&'static str, &'static str)>,
    create_params: Option<&'static [&'static str]>,
    case_sensitive: bool,
    searchable: i32,
    unsigned: Option<bool>,
    scale: Option<(i32, i32)>,
    sql_data_type: i32,
    subcode: Option<i32>,
    radix: Option<i32>,
}

const fn number(name: &'static str, data_type: i32, size: i32, radix: i32) -> TypeInfo {
    TypeInfo {
        name,
        data_type,
        column_size: Some(size),
        literal: None,
        create_params: None,
        case_sensitive: false,
        searchable: SEARCHABLE_BASIC,
        unsigned: Some(false),
        scale: None,
        sql_data_type: data_type,
        subcode: None,
        radix: Some(radix),
    }
}

/// The node's types, sorted by data type and name.
const TYPES: [TypeInfo; 10] = [
    TypeInfo {
        name: "BOOLEAN",
        data_type: BIT,
        column_size: Some(1),
        literal: None,
        create_params: None,
        case_sensitive: false,
        searchable: SEARCHABLE_BASIC,
        unsigned: None,
        scale: None,
        sql_data_type: BIT,
        subcode: None,
        radix: None,
    },
    number("BIGINT", BIGINT, 19, 10),
    TypeInfo {
        name: "BYTEA",
        data_type: VARBINARY,
        column_size: None,
        literal: Some(("X'", "'")),
        create_params: None,
        case_sensitive: false,
        searchable: SEARCHABLE_BASIC,
        unsigned: None,
        scale: None,
        sql_data_type: VARBINARY,
        subcode: None,
        radix: None,
    },
    TypeInfo {
        create_params: Some(&["precision", "scale"]),
        scale: Some((0, DECIMAL_PRECISION)),
        ..number("DECIMAL", DECIMAL, DECIMAL_PRECISION, 10)
    },
    number("INTEGER", INTEGER, 10, 10),
    number("SMALLINT", SMALLINT, 5, 10),
    number("DOUBLE", DOUBLE, 53, 2),
    TypeInfo {
        name: "VARCHAR",
        data_type: VARCHAR,
        column_size: None,
        literal: Some(("'", "'")),
        create_params: None,
        case_sensitive: true,
        searchable: SEARCHABLE_FULL,
        unsigned: None,
        scale: None,
        sql_data_type: VARCHAR,
        subcode: None,
        radix: None,
    },
    TypeInfo {
        name: "DATE",
        data_type: DATE,
        column_size: Some(10),
        literal: Some(("DATE '", "'")),
        create_params: None,
        case_sensitive: false,
        searchable: SEARCHABLE_BASIC,
        unsigned: None,
        scale: None,
        sql_data_type: DATETIME,
        subcode: Some(SUBCODE_DATE),
        radix: None,
    },
    TypeInfo {
        name: "TIMESTAMP",
        data_type: TIMESTAMP,
        column_size: Some(29),
        literal: Some(("TIMESTAMP '", "'")),
        create_params: None,
        case_sensitive: false,
        searchable: SEARCHABLE_BASIC,
        unsigned: None,
        scale: None,
        sql_data_type: DATETIME,
        subcode: Some(SUBCODE_TIMESTAMP),
        radix: None,
    },
];

fn create_params_item() -> Field {
    Field::new("item", DataType::Utf8, false)
}

/// The schema Flight SQL gives the rows of `CommandGetXdbcTypeInfo`.
#[must_use]
pub fn fields() -> Vec<Field> {
    let int = |name: &str, nullable: bool| Field::new(name, DataType::Int32, nullable);
    let text = |name: &str, nullable: bool| Field::new(name, DataType::Utf8, nullable);
    let flag = |name: &str, nullable: bool| Field::new(name, DataType::Boolean, nullable);
    vec![
        text("type_name", false),
        int("data_type", false),
        int("column_size", true),
        text("literal_prefix", true),
        text("literal_suffix", true),
        Field::new("create_params", DataType::List(Rc::new(create_params_item())), true),
        int("nullable", false),
        flag("case_sensitive", false),
        int("searchable", false),
        flag("unsigned_attribute", true),
        flag("fixed_prec_scale", false),
        flag("auto_increment", true),
        text("local_type_name", true),
        int("minimum_scale", true),
        int("maximum_scale", true),
        int("sql_data_type", false),
        int("datetime_subcode", true),
        int("num_prec_radix", true),
        int("interval_precision", true),
    ]
}

/// The rows of `CommandGetXdbcTypeInfo`: every type, or those of `data_type`.
///
/// # Errors
///
/// `INTERNAL` if the batch does not make (a defect).
pub fn batch(data_type: Option<i32>) -> Result<RecordBatch, Status> {
    let types: Vec<&TypeInfo> =
        TYPES.iter().filter(|t| data_type.is_none_or(|d| d == t.data_type)).collect();
    let texts = |f: &dyn Fn(&TypeInfo) -> Option<&'static str>| -> ArrayRef {
        Rc::new(StringArray::from(types.iter().map(|t| f(t)).collect::<Vec<_>>()))
    };
    let ints = |f: &dyn Fn(&TypeInfo) -> Option<i32>| -> ArrayRef {
        Rc::new(Int32Array::from(types.iter().map(|t| f(t)).collect::<Vec<_>>()))
    };
    let flags = |f: &dyn Fn(&TypeInfo) -> Option<bool>| -> ArrayRef {
        Rc::new(BooleanArray::from(types.iter().map(|t| f(t)).collect::<Vec<_>>()))
    };
    let columns: Vec<ArrayRef> = vec![
        texts(&|t| Some(t.name)),
        ints(&|t| Some(t.data_type)),
        ints(&|t| t.column_size),
        texts(&|t| t.literal.map(|l| l.0)),
        texts(&|t| t.literal.map(|l| l.1)),
        create_params(&types)?,
        ints(&|_| Some(NULLABLE)),
        flags(&|t| Some(t.case_sensitive)),
        ints(&|t| Some(t.searchable)),
        flags(&|t| t.unsigned),
        // No type has a precision and scale fixed by the node: a decimal takes the ones its definition gives.
        flags(&|_| Some(false)),
        flags(&|t| t.radix.map(|_| false)),
        texts(&|t| Some(t.name)),
        ints(&|t| t.scale.map(|s| s.0)),
        ints(&|t| t.scale.map(|s| s.1)),
        ints(&|t| Some(t.sql_data_type)),
        ints(&|t| t.subcode),
        ints(&|t| t.radix),
        ints(&|_| None),
    ];
    RecordBatch::try_new(Rc::new(Schema::new(fields())), columns).map_err(internal)
}

/// The column `create_params`: the keywords of each type's definition, NULL for a type without.
fn create_params(types: &[&TypeInfo]) -> Result<ArrayRef, Status> {
    let mut lengths = Vec::with_capacity(types.len());
    let mut values = Vec::new();
    for t in types {
        let params = t.create_params.unwrap_or(&[]);
        lengths.push(params.len());
        values.extend_from_slice(params);
    }
    let valid: Vec<bool> = types.iter().map(|t| t.create_params.is_some()).collect();
    let list = ListArray::try_new(
        Rc::new(create_params_item()),
        OffsetBuffer::from_lengths(lengths),
        Rc::new(StringArray::from(values)),
        Some(NullBuffer::from(valid)),
    )
    .map_err(internal)?;
    Ok(Rc::new(list))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    /// A number type is signed, searchable with any operator but `LIKE`, case blind, and its SQL data type is its
    /// data type, with the size and radix it is given and no literal, parameters or scale.
    #[test]
    fn a_number_type_is_signed_and_searchable_with_its_size_and_radix() {
        let t = number("INTEGER", INTEGER, 10, 10);
        assert_eq!((t.name, t.data_type, t.sql_data_type), ("INTEGER", INTEGER, INTEGER));
        assert_eq!((t.column_size, t.radix, t.unsigned), (Some(10), Some(10), Some(false)));
        assert_eq!((t.searchable, t.case_sensitive), (SEARCHABLE_BASIC, false));
        assert!(t.literal.is_none() && t.create_params.is_none() && t.scale.is_none());
        assert!(t.subcode.is_none());
        let double = number("DOUBLE", DOUBLE, 53, 2);
        assert_eq!((double.column_size, double.radix), (Some(53), Some(2)));
    }
}
