//! The tables of the metadata of the exchange format (`Schema.fbs` and `Message.fbs` of the format's
//! specification, version 5): the schema with its fields and types, and the message that heads a schema, a batch or
//! a dictionary, as [`flatbuf`](super::flatbuf) writes and reads them.

use std::rc::Rc;

use super::flatbuf::{Field as F, Node, Table};
use crate::error::ArrowError;
use crate::schema::{
    DataType, Field, FieldRef, Fields, IntervalUnit, Metadata, Schema, TimeUnit, UnionFields,
    UnionMode,
};

/// The version of the metadata: V5.
pub(crate) const METADATA_V5: i16 = 4;
/// How deep the fields of a schema may nest: a read that goes deeper is refused.
pub(crate) const MAX_DEPTH: usize = 64;

/// The kinds of header of a message.
pub(crate) mod header {
    /// A schema.
    pub(crate) const SCHEMA: u8 = 1;
    /// A batch of a dictionary.
    pub(crate) const DICTIONARY_BATCH: u8 = 2;
    /// A batch of records.
    pub(crate) const RECORD_BATCH: u8 = 3;
}

mod ty {
    pub(super) const NULL: u8 = 1;
    pub(super) const INT: u8 = 2;
    pub(super) const FLOATING_POINT: u8 = 3;
    pub(super) const BINARY: u8 = 4;
    pub(super) const UTF8: u8 = 5;
    pub(super) const BOOL: u8 = 6;
    pub(super) const DECIMAL: u8 = 7;
    pub(super) const DATE: u8 = 8;
    pub(super) const TIME: u8 = 9;
    pub(super) const TIMESTAMP: u8 = 10;
    pub(super) const INTERVAL: u8 = 11;
    pub(super) const LIST: u8 = 12;
    pub(super) const STRUCT: u8 = 13;
    pub(super) const FIXED_SIZE_BINARY: u8 = 15;
    pub(super) const FIXED_SIZE_LIST: u8 = 16;
    pub(super) const MAP: u8 = 17;
    pub(super) const DURATION: u8 = 18;
    pub(super) const LARGE_BINARY: u8 = 19;
    pub(super) const LARGE_UTF8: u8 = 20;
    pub(super) const LARGE_LIST: u8 = 21;
    pub(super) const UNION: u8 = 14;
    pub(super) const BINARY_VIEW: u8 = 23;
    pub(super) const UTF8_VIEW: u8 = 24;
    pub(super) const LIST_VIEW: u8 = 25;
    pub(super) const LARGE_LIST_VIEW: u8 = 26;
}

/// The batch's lengths: each node (rows and nulls), each buffer (offset and length in the body) and the number of
/// data buffers of each view column.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct BatchMeta {
    /// The rows of the batch.
    pub(crate) length: i64,
    /// Each array's rows and nulls, depth first.
    pub(crate) nodes: Vec<(i64, i64)>,
    /// Each buffer's place in the body.
    pub(crate) buffers: Vec<(i64, i64)>,
    /// The data buffers of each view array, depth first.
    pub(crate) variadic: Vec<i64>,
}

/// What a message heads.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Header {
    /// A schema, with the identifier of each dictionary field depth first.
    Schema(Schema, Vec<i64>),
    /// A batch of records.
    Batch(BatchMeta),
    /// A batch of a dictionary.
    Dictionary {
        /// Its identifier.
        id: i64,
        /// Its values.
        batch: BatchMeta,
        /// Whether it adds to the dictionary of the same identifier.
        delta: bool,
    },
}

fn unit_code(unit: TimeUnit) -> i16 {
    match unit {
        TimeUnit::Second => 0,
        TimeUnit::Millisecond => 1,
        TimeUnit::Microsecond => 2,
        TimeUnit::Nanosecond => 3,
    }
}

fn unit_of(code: i16) -> Result<TimeUnit, ArrowError> {
    Ok(match code {
        0 => TimeUnit::Second,
        1 => TimeUnit::Millisecond,
        2 => TimeUnit::Microsecond,
        3 => TimeUnit::Nanosecond,
        _ => return Err(unsupported(&format!("time unit {code}"))),
    })
}

/// A well-formed message the node has no column type for, told apart from damaged bytes.
fn unsupported(what: &str) -> ArrowError {
    ArrowError::NotYetImplemented(format!("the exchange format of the node does not read {what}"))
}

fn not_written(data_type: &DataType) -> ArrowError {
    ArrowError::NotYetImplemented(format!(
        "the exchange format of the node does not write {data_type}"
    ))
}

fn int(bits: i32, signed: bool) -> (u8, Node) {
    (ty::INT, Node::Table(vec![(0, F::I32(bits)), (1, F::U8(u8::from(signed)))]))
}

/// The union of a type, as its kind and its table, and the children its fields have.
fn type_node(data_type: &DataType) -> Result<(u8, Node, Vec<FieldRef>), ArrowError> {
    let empty = || Node::Table(Vec::new());
    let unit = |u: &TimeUnit| F::I16(unit_code(*u));
    Ok(match data_type {
        DataType::Null => (ty::NULL, empty(), vec![]),
        DataType::Boolean => (ty::BOOL, empty(), vec![]),
        DataType::Int8 | DataType::Int16 | DataType::Int32 | DataType::Int64 => {
            let (k, n) = int(
                i32::try_from(data_type.primitive_width().unwrap_or(8) * 8).unwrap_or(64),
                true,
            );
            (k, n, vec![])
        }
        DataType::UInt8 | DataType::UInt16 | DataType::UInt32 | DataType::UInt64 => {
            let (k, n) = int(
                i32::try_from(data_type.primitive_width().unwrap_or(8) * 8).unwrap_or(64),
                false,
            );
            (k, n, vec![])
        }
        DataType::Float32 => (ty::FLOATING_POINT, Node::Table(vec![(0, F::I16(1))]), vec![]),
        DataType::Float64 => (ty::FLOATING_POINT, Node::Table(vec![(0, F::I16(2))]), vec![]),
        DataType::Utf8 => (ty::UTF8, empty(), vec![]),
        DataType::LargeUtf8 => (ty::LARGE_UTF8, empty(), vec![]),
        DataType::Utf8View => (ty::UTF8_VIEW, empty(), vec![]),
        DataType::Binary => (ty::BINARY, empty(), vec![]),
        DataType::LargeBinary => (ty::LARGE_BINARY, empty(), vec![]),
        DataType::BinaryView => (ty::BINARY_VIEW, empty(), vec![]),
        DataType::FixedSizeBinary(w) => {
            (ty::FIXED_SIZE_BINARY, Node::Table(vec![(0, F::I32(*w))]), vec![])
        }
        DataType::Date32 => (ty::DATE, Node::Table(vec![(0, F::I16(0))]), vec![]),
        DataType::Date64 => (ty::DATE, Node::Table(vec![(0, F::I16(1))]), vec![]),
        DataType::Time32(u) => (ty::TIME, Node::Table(vec![(0, unit(u)), (1, F::I32(32))]), vec![]),
        DataType::Time64(u) => (ty::TIME, Node::Table(vec![(0, unit(u)), (1, F::I32(64))]), vec![]),
        DataType::Timestamp(u, tz) => {
            let mut fields = vec![(0, unit(u))];
            if let Some(tz) = tz {
                fields.push((1, F::Ref(Node::Str(tz.to_string()))));
            }
            (ty::TIMESTAMP, Node::Table(fields), vec![])
        }
        DataType::Duration(u) => (ty::DURATION, Node::Table(vec![(0, unit(u))]), vec![]),
        DataType::Interval(u) => {
            let code = match u {
                IntervalUnit::YearMonth => 0,
                IntervalUnit::DayTime => 1,
                IntervalUnit::MonthDayNano => 2,
            };
            (ty::INTERVAL, Node::Table(vec![(0, F::I16(code))]), vec![])
        }
        DataType::Decimal32(p, s)
        | DataType::Decimal64(p, s)
        | DataType::Decimal128(p, s)
        | DataType::Decimal256(p, s) => {
            let bits = match data_type {
                DataType::Decimal32(..) => 32,
                DataType::Decimal64(..) => 64,
                DataType::Decimal128(..) => 128,
                _ => 256,
            };
            let fields =
                vec![(0, F::I32(i32::from(*p))), (1, F::I32(i32::from(*s))), (2, F::I32(bits))];
            (ty::DECIMAL, Node::Table(fields), vec![])
        }
        DataType::List(child) => (ty::LIST, empty(), vec![child.clone()]),
        DataType::LargeList(child) => (ty::LARGE_LIST, empty(), vec![child.clone()]),
        DataType::ListView(child) => (ty::LIST_VIEW, empty(), vec![child.clone()]),
        DataType::LargeListView(child) => (ty::LARGE_LIST_VIEW, empty(), vec![child.clone()]),
        DataType::FixedSizeList(child, n) => {
            (ty::FIXED_SIZE_LIST, Node::Table(vec![(0, F::I32(*n))]), vec![child.clone()])
        }
        DataType::Map(child, sorted) => {
            (ty::MAP, Node::Table(vec![(0, F::U8(u8::from(*sorted)))]), vec![child.clone()])
        }
        DataType::Struct(fields) => (ty::STRUCT, empty(), fields.iter().cloned().collect()),
        DataType::Union(fields, mode) => {
            let mode = match mode {
                UnionMode::Sparse => 0,
                UnionMode::Dense => 1,
            };
            let ids = fields.iter().map(|(id, _)| i32::from(id)).collect();
            let table = Node::Table(vec![(0, F::I16(mode)), (1, F::Ref(Node::I32s(ids)))]);
            (ty::UNION, table, fields.iter().map(|(_, f)| f.clone()).collect())
        }
        other => return Err(not_written(other)),
    })
}

fn metadata_node(metadata: &Metadata) -> Option<F> {
    (!metadata.is_empty()).then(|| {
        F::Ref(Node::Vector(
            metadata
                .iter()
                .map(|(k, v)| {
                    Node::Table(vec![
                        (0, F::Ref(Node::Str(k.clone()))),
                        (1, F::Ref(Node::Str(v.clone()))),
                    ])
                })
                .collect(),
        ))
    })
}

/// A field of the schema; dictionary fields take the next identifier of `next_id`.
fn field_node(field: &Field, next_id: &mut i64, ids: &mut Vec<i64>) -> Result<Node, ArrowError> {
    let (value_type, dictionary) = match field.data_type() {
        DataType::Dictionary(key, value) => {
            let id = *next_id;
            *next_id += 1;
            ids.push(id);
            let (bits, signed) = match key.as_ref() {
                DataType::Int8 => (8, true),
                DataType::Int16 => (16, true),
                DataType::Int32 => (32, true),
                DataType::Int64 => (64, true),
                DataType::UInt8 => (8, false),
                DataType::UInt16 => (16, false),
                DataType::UInt32 => (32, false),
                DataType::UInt64 => (64, false),
                other => return Err(not_written(other)),
            };
            let index = int(bits, signed).1;
            let ordered = u8::from(field.dict_is_ordered().unwrap_or(false));
            let encoding =
                Node::Table(vec![(0, F::I64(id)), (1, F::Ref(index)), (2, F::U8(ordered))]);
            (value.as_ref(), Some(encoding))
        }
        other => (other, None),
    };
    let (kind, type_table, children) = type_node(value_type)?;
    let children =
        children.iter().map(|c| field_node(c, next_id, ids)).collect::<Result<Vec<_>, _>>()?;
    let mut fields = vec![
        (0, F::Ref(Node::Str(field.name().clone()))),
        (1, F::U8(u8::from(field.is_nullable()))),
        (2, F::U8(kind)),
        (3, F::Ref(type_table)),
        (5, F::Ref(Node::Vector(children))),
    ];
    if let Some(encoding) = dictionary {
        fields.push((4, F::Ref(encoding)));
    }
    if let Some(meta) = metadata_node(field.metadata()) {
        fields.push((6, meta));
    }
    Ok(Node::Table(fields))
}

/// The table of a schema and the identifiers its dictionary fields get, depth first.
pub(crate) fn schema_node(schema: &Schema) -> Result<(Node, Vec<i64>), ArrowError> {
    let mut next_id = 0;
    let mut ids = Vec::new();
    let fields = schema
        .fields
        .iter()
        .map(|f| field_node(f, &mut next_id, &mut ids))
        .collect::<Result<Vec<_>, _>>()?;
    let mut table = vec![(0, F::I16(0)), (1, F::Ref(Node::Vector(fields)))];
    if let Some(meta) = metadata_node(&schema.metadata) {
        table.push((2, meta));
    }
    Ok((Node::Table(table), ids))
}

/// The table of a batch's lengths.
pub(crate) fn batch_node(meta: &BatchMeta) -> Node {
    let mut fields = vec![
        (0, F::I64(meta.length)),
        (1, F::Ref(Node::Pairs(meta.nodes.clone()))),
        (2, F::Ref(Node::Pairs(meta.buffers.clone()))),
    ];
    if !meta.variadic.is_empty() {
        fields.push((4, F::Ref(Node::I64s(meta.variadic.clone()))));
    }
    Node::Table(fields)
}

/// The message that heads a body of `body_len` bytes.
pub(crate) fn message(kind: u8, header: Node, body_len: i64) -> Node {
    Node::Table(vec![
        (0, F::I16(METADATA_V5)),
        (1, F::U8(kind)),
        (2, F::Ref(header)),
        (3, F::I64(body_len)),
    ])
}

fn read_metadata(table: &Table<'_>, slot: u16) -> Result<Metadata, ArrowError> {
    table
        .tables(slot)?
        .iter()
        .map(|kv| {
            Ok((
                kv.str(0)?.unwrap_or_default().to_owned(),
                kv.str(1)?.unwrap_or_default().to_owned(),
            ))
        })
        .collect()
}

fn read_int(table: &Table<'_>) -> Result<DataType, ArrowError> {
    Ok(match (table.i32(0, 0)?, table.bool(1, false)?) {
        (8, true) => DataType::Int8,
        (16, true) => DataType::Int16,
        (32, true) => DataType::Int32,
        (64, true) => DataType::Int64,
        (8, false) => DataType::UInt8,
        (16, false) => DataType::UInt16,
        (32, false) => DataType::UInt32,
        (64, false) => DataType::UInt64,
        (bits, _) => return Err(unsupported(&format!("an integer of {bits} bits"))),
    })
}

fn read_type(kind: u8, t: &Table<'_>, children: Vec<FieldRef>) -> Result<DataType, ArrowError> {
    let one_child = |children: Vec<FieldRef>| -> Result<FieldRef, ArrowError> {
        match <[FieldRef; 1]>::try_from(children) {
            Ok([c]) => Ok(c),
            Err(_) => Err(unsupported("a list without exactly one child")),
        }
    };
    let leaf = |children: &Vec<FieldRef>| -> Result<(), ArrowError> {
        if children.is_empty() {
            Ok(())
        } else {
            Err(unsupported("children of a type that has none"))
        }
    };
    if !matches!(
        kind,
        ty::LIST
            | ty::LARGE_LIST
            | ty::LIST_VIEW
            | ty::LARGE_LIST_VIEW
            | ty::FIXED_SIZE_LIST
            | ty::MAP
            | ty::STRUCT
            | ty::UNION
    ) {
        leaf(&children)?;
    }
    Ok(match kind {
        ty::NULL => DataType::Null,
        ty::BOOL => DataType::Boolean,
        ty::INT => read_int(t)?,
        ty::FLOATING_POINT => match t.i16(0, 0)? {
            1 => DataType::Float32,
            2 => DataType::Float64,
            p => return Err(unsupported(&format!("floating point precision {p}"))),
        },
        ty::UTF8 => DataType::Utf8,
        ty::LARGE_UTF8 => DataType::LargeUtf8,
        ty::UTF8_VIEW => DataType::Utf8View,
        ty::BINARY => DataType::Binary,
        ty::LARGE_BINARY => DataType::LargeBinary,
        ty::BINARY_VIEW => DataType::BinaryView,
        ty::FIXED_SIZE_BINARY => DataType::FixedSizeBinary(t.i32(0, 0)?),
        ty::DATE => match t.i16(0, 1)? {
            0 => DataType::Date32,
            1 => DataType::Date64,
            u => return Err(unsupported(&format!("date unit {u}"))),
        },
        ty::TIME => match (unit_of(t.i16(0, 1)?)?, t.i32(1, 32)?) {
            (u @ (TimeUnit::Second | TimeUnit::Millisecond), 32) => DataType::Time32(u),
            (u @ (TimeUnit::Microsecond | TimeUnit::Nanosecond), 64) => DataType::Time64(u),
            _ => return Err(unsupported("a time of that unit and width")),
        },
        ty::TIMESTAMP => DataType::Timestamp(unit_of(t.i16(0, 0)?)?, t.str(1)?.map(Rc::from)),
        ty::DURATION => DataType::Duration(unit_of(t.i16(0, 1)?)?),
        ty::INTERVAL => DataType::Interval(match t.i16(0, 0)? {
            0 => IntervalUnit::YearMonth,
            1 => IntervalUnit::DayTime,
            2 => IntervalUnit::MonthDayNano,
            u => return Err(unsupported(&format!("interval unit {u}"))),
        }),
        ty::DECIMAL => {
            let precision =
                u8::try_from(t.i32(0, 0)?).map_err(|_| unsupported("a decimal precision"))?;
            let scale = i8::try_from(t.i32(1, 0)?).map_err(|_| unsupported("a decimal scale"))?;
            match t.i32(2, 128)? {
                32 => DataType::Decimal32(precision, scale),
                64 => DataType::Decimal64(precision, scale),
                128 => DataType::Decimal128(precision, scale),
                256 => DataType::Decimal256(precision, scale),
                w => return Err(unsupported(&format!("a decimal of {w} bits"))),
            }
        }
        ty::LIST => DataType::List(one_child(children)?),
        ty::LARGE_LIST => DataType::LargeList(one_child(children)?),
        ty::LIST_VIEW => DataType::ListView(one_child(children)?),
        ty::LARGE_LIST_VIEW => DataType::LargeListView(one_child(children)?),
        ty::FIXED_SIZE_LIST => DataType::FixedSizeList(one_child(children)?, t.i32(0, 0)?),
        ty::MAP => DataType::Map(one_child(children)?, t.bool(0, false)?),
        ty::STRUCT => DataType::Struct(Fields::from(children)),
        ty::UNION => {
            let mode = match t.i16(0, 0)? {
                0 => UnionMode::Sparse,
                1 => UnionMode::Dense,
                m => return Err(unsupported(&format!("union mode {m}"))),
            };
            let ids = t.i32s(1)?;
            let ids: Vec<i8> = if ids.is_empty() {
                (0..children.len()).map(|i| i8::try_from(i).unwrap_or(i8::MAX)).collect()
            } else {
                ids.into_iter()
                    .map(|i| i8::try_from(i).map_err(|_| unsupported("a union type id over 127")))
                    .collect::<Result<_, _>>()?
            };
            DataType::Union(UnionFields::try_new(ids, children)?, mode)
        }
        other => return Err(unsupported(&format!("type {other}"))),
    })
}

fn read_field(t: &Table<'_>, depth: usize, ids: &mut Vec<i64>) -> Result<Field, ArrowError> {
    if depth > MAX_DEPTH {
        return Err(unsupported("fields nested deeper than 64"));
    }
    let name = t.str(0)?.unwrap_or_default();
    let nullable = t.bool(1, false)?;
    let kind = t.u8(2, 0)?;
    let type_table = t.table(3)?.ok_or_else(|| unsupported("a field without its type"))?;
    let dictionary = t.table(4)?;
    if let Some(d) = &dictionary {
        ids.push(d.i64(0, 0)?);
    }
    let children = t
        .tables(5)?
        .iter()
        .map(|c| read_field(c, depth + 1, ids).map(Rc::new))
        .collect::<Result<Vec<_>, _>>()?;
    let value_type = read_type(kind, &type_table, children)?;
    let data_type = match &dictionary {
        Some(d) => {
            let index = match d.table(1)? {
                Some(index) => read_int(&index)?,
                None => DataType::Int32,
            };
            DataType::Dictionary(Box::new(index), Box::new(value_type))
        }
        None => value_type,
    };
    let mut field = Field::new(name, data_type, nullable);
    if let Some(d) = &dictionary {
        field = field.with_dict_is_ordered(d.bool(2, false)?);
    }
    let metadata = read_metadata(t, 6)?;
    if !metadata.is_empty() {
        field = field.with_metadata(metadata);
    }
    Ok(field)
}

fn read_batch(t: &Table<'_>) -> Result<BatchMeta, ArrowError> {
    if t.table(3)?.is_some() {
        return Err(unsupported("compressed bodies"));
    }
    Ok(BatchMeta {
        length: t.i64(0, 0)?,
        nodes: t.pairs(1)?,
        buffers: t.pairs(2)?,
        variadic: t.i64s(4)?,
    })
}

/// The header and the body length of a message.
pub(crate) fn read_message(buf: &[u8]) -> Result<(Header, i64), ArrowError> {
    let m = super::flatbuf::root(buf)?;
    let version = m.i16(0, 0)?;
    if version != METADATA_V5 {
        return Err(unsupported(&format!("metadata version {version}")));
    }
    let header_table = m.table(2)?.ok_or_else(|| unsupported("a message without its header"))?;
    let body = m.i64(3, 0)?;
    let header = match m.u8(1, 0)? {
        header::SCHEMA => {
            let mut ids = Vec::new();
            let fields = header_table
                .tables(1)?
                .iter()
                .map(|f| read_field(f, 0, &mut ids).map(Rc::new))
                .collect::<Result<Vec<_>, _>>()?;
            if header_table.i16(0, 0)? != 0 {
                return Err(unsupported("big-endian data"));
            }
            let schema =
                Schema::new_with_metadata(Fields::from(fields), read_metadata(&header_table, 2)?);
            Header::Schema(schema, ids)
        }
        header::RECORD_BATCH => Header::Batch(read_batch(&header_table)?),
        header::DICTIONARY_BATCH => {
            let data = header_table
                .table(1)?
                .ok_or_else(|| unsupported("a dictionary without its batch"))?;
            Header::Dictionary {
                id: header_table.i64(0, 0)?,
                batch: read_batch(&data)?,
                delta: header_table.bool(2, false)?,
            }
        }
        other => return Err(unsupported(&format!("message header {other}"))),
    };
    Ok((header, body))
}
