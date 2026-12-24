//! What the executor and the store know of a type and of a relation without reading the catalogs again.

use std::rc::Rc;

use crate::datum::Oid;
use crate::ids::pg_type as t;
use crate::row::{Row, TupleDesc};

/// Which variant of `Datum` holds a value of a type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum Storage {
    Bool,
    Char,
    Int2,
    Int4,
    Int8,
    Oid,
    Float4,
    Float8,
    /// Bytes held without the zeros that fill them.
    Name,
    Bytes,
}

impl Storage {
    /// What an input function of the system gives, if it goes by value.
    fn given_by(source: &str) -> Option<Storage> {
        Some(match source {
            "boolin" => Storage::Bool,
            "charin" => Storage::Char,
            "int2in" => Storage::Int2,
            "int4in" | "date_in" => Storage::Int4,
            "int8in" | "xid8in" | "oid8in" | "cash_in" | "time_in" | "timestamp_in"
            | "timestamptz_in" | "pg_lsn_in" => Storage::Int8,
            "oidin" | "xidin" | "cidin" | "regprocin" | "regprocedurein" | "regoperin"
            | "regoperatorin" | "regclassin" | "regcollationin" | "regtypein" | "regrolein"
            | "regnamespacein" | "regconfigin" | "regdictionaryin" | "regdatabasein" => {
                Storage::Oid
            }
            "float4in" => Storage::Float4,
            "float8in" => Storage::Float8,
            _ => return None,
        })
    }

    /// The bytes of a value that goes by itself.
    fn width(self) -> Option<i16> {
        match self {
            Storage::Bool | Storage::Char => Some(1),
            Storage::Int2 => Some(2),
            Storage::Int4 | Storage::Oid | Storage::Float4 => Some(4),
            Storage::Int8 | Storage::Float8 => Some(8),
            Storage::Name | Storage::Bytes => None,
        }
    }
}

/// The layout of a type inside an array, a row or a range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ElementLayout {
    /// `typlen`: bytes, -1 for variable length and -2 for text that ends in a zero.
    pub length: i16,
    /// Bytes of its alignment.
    pub align: u8,
    /// How `Datum` holds it.
    pub storage: Storage,
}

impl ElementLayout {
    /// The layout from `typlen`, `typbyval`, `typalign` and the type, which tells the variants of one length apart.
    pub fn of(oid: Oid, length: i16, by_value: bool, align: u8) -> ElementLayout {
        let storage = match (by_value, length) {
            (true, 1) if oid == t::BOOLOID => Storage::Bool,
            (true, 1) => Storage::Char,
            (true, 2) => Storage::Int2,
            (true, 4) if oid == t::FLOAT4OID => Storage::Float4,
            (true, 4) if matches!(oid, t::INT4OID | t::DATEOID) => Storage::Int4,
            // Four bytes by value and not a number with sign: identifiers, their aliases and the values of an enumeration.
            (true, 4) => Storage::Oid,
            (true, 8) if oid == t::FLOAT8OID => Storage::Float8,
            (true, 8) => Storage::Int8,
            (false, 64) => Storage::Name,
            _ => Storage::Bytes,
        };
        let align = match align {
            b'c' => 1,
            b's' => 2,
            b'i' => 4,
            _ => 8,
        };
        ElementLayout { length, align, storage }
    }

    /// The layout of a type a user makes that goes by value, whose values are those its input function gives: `source` is the
    /// one of the system under it.
    #[must_use]
    pub fn read_by(self, source: &str) -> ElementLayout {
        let given = Storage::given_by(source).filter(|s| s.width() == Some(self.length));
        ElementLayout { storage: given.unwrap_or(self.storage), ..self }
    }

    /// The layout of a type of the initial catalogs that they use for their own columns.
    pub fn builtin(oid: Oid) -> Option<ElementLayout> {
        let (length, by_value, align) = match oid {
            t::BOOLOID | t::CHAROID => (1, true, b'c'),
            t::NAMEOID => (64, false, b'c'),
            t::INT2OID => (2, true, b's'),
            t::INT4OID
            | t::OIDOID
            | t::REGPROCOID
            | t::FLOAT4OID
            | t::XIDOID
            | t::CIDOID
            | t::DATEOID
            | t::REGTYPEOID => (4, true, b'i'),
            t::INT8OID | t::FLOAT8OID | t::TIMESTAMPTZOID | t::TIMESTAMPOID | t::PG_LSNOID => {
                (8, true, b'd')
            }
            t::TIDOID => (6, false, b's'),
            t::ACLITEMOID => (16, false, b'd'),
            t::TEXTOID | t::BYTEAOID | t::PG_NODE_TREEOID | t::VARCHAROID | t::BPCHAROID => {
                (-1, false, b'i')
            }
            t::CSTRINGOID => (-2, false, b'c'),
            _ => return None,
        };
        Some(ElementLayout::of(oid, length, by_value, align))
    }
}

/// A type, from `pg_type`.
#[derive(Clone, Debug)]
pub struct TypeInfo {
    /// Its identifier.
    pub oid: Oid,
    /// Its row in `pg_type`.
    pub row: Rc<Row>,
    /// Its layout.
    pub layout: ElementLayout,
    /// `typtype`.
    pub kind: u8,
    /// `typelem`.
    pub element: Oid,
    /// `typarray`.
    pub array: Oid,
    /// `typbasetype`.
    pub base: Oid,
    /// `typrelid`.
    pub relation: Oid,
    /// `typinput`, `typoutput`, `typreceive` and `typsend`.
    pub io: [Oid; 4],
    /// `typcollation`.
    pub collation: Oid,
}

/// An index, from `pg_index`.
#[derive(Clone, Debug)]
pub struct IndexInfo {
    /// Its row in `pg_index`.
    pub row: Rc<Row>,
    /// The attribute of each column, 0 for an expression; the columns only included come last.
    pub columns: Vec<i16>,
    /// How many of `columns` are of the key.
    pub key_columns: usize,
    /// The access method.
    pub method: Oid,
    /// The class of operators of each column of the key.
    pub classes: Vec<Oid>,
    /// The collation of each column of the key.
    pub collations: Vec<Oid>,
    /// `indoption` of each column of the key: 1 descending, 2 nulls first.
    pub options: Vec<i16>,
    /// Whether two rows cannot have the same key.
    pub unique: bool,
    /// Whether it is the primary key.
    pub primary: bool,
}

/// A relation, open for a statement.
#[derive(Clone, Debug)]
pub struct Relation {
    /// Its identifier.
    pub oid: Oid,
    /// Its row in `pg_class`.
    pub row: Rc<Row>,
    /// `relname`.
    pub name: String,
    /// `relnamespace`.
    pub namespace: Oid,
    /// `relkind`.
    pub kind: u8,
    /// `relpersistence`.
    pub persistence: u8,
    /// Its columns.
    pub desc: Rc<TupleDesc>,
    /// Its indexes; of an index, none.
    pub indexes: Vec<Oid>,
    /// What an index has besides.
    pub index: Option<Rc<IndexInfo>>,
    /// The table of an index.
    pub table: Oid,
    /// The columns of the primary key its rows are ordered by; none when they have a hidden identifier (D-252).
    pub primary_key: Vec<i16>,
    /// The version of the schema it was read at.
    pub version: u64,
    /// Another number after each write of its row in `pg_class`, of those of its columns or of those of its indexes, also
    /// when it leaves them as they were. Those of a catalog do not change.
    pub changes: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_type_of_a_user_holds_what_its_input_function_gives() {
        let four = ElementLayout::of(Oid::FIRST_NORMAL, 4, true, b'i');
        assert_eq!(four.storage, Storage::Oid);
        assert_eq!(four.read_by("int4in").storage, Storage::Int4);
        assert_eq!(four.read_by("float4in").storage, Storage::Float4);
        // One of other size, or one that is not of the system.
        assert_eq!(four.read_by("int8in"), four);
        assert_eq!(four.read_by("mine"), four);
        let eight = ElementLayout::of(Oid::FIRST_NORMAL, 8, true, b'd');
        assert_eq!(eight.read_by("float8in").storage, Storage::Float8);
    }
}
