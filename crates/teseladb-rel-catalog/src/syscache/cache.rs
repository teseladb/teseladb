//! What is kept of the catalogs.

use std::cmp::Ordering;
use std::rc::Rc;

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::relation::{Relation, TypeInfo};
use teseladb_rel_core::session::oid_vector;
use teseladb_rel_core::{CacheId, Datum, HashMap, Oid, Row};

/// Says which writes gave some rows: the numbers of the writes, which are never used twice in a catalog, one after another.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Stamp(pub u64);

impl Stamp {
    /// With the number of one more write.
    #[must_use]
    pub fn and(self, number: u64) -> Stamp {
        const ODD: u64 = 0x9e37_79b9_7f4a_7c15;
        Stamp((self.0 ^ number).wrapping_add(1).wrapping_mul(ODD).rotate_left(29))
    }
}

/// What rows are looked up by.
type Key = (CacheId, Vec<u8>);
/// A row and its write.
pub(super) type Found = (Rc<Row>, Stamp);
/// The rows of a list and their writes.
pub(super) type Listed = (Rc<[Rc<Row>]>, Stamp);

/// The rows of a version of the schema.
#[derive(Default)]
pub(super) struct Cache {
    /// The version of the catalogs of the database, and that of those all of them share.
    pub versions: (u64, u64),
    pub rows: HashMap<Key, Option<Found>>,
    pub lists: HashMap<Key, Listed>,
    pub relations: HashMap<Oid, Option<Rc<Relation>>>,
    pub types: HashMap<Oid, Option<Rc<TypeInfo>>>,
}

/// What a session has of its own.
#[derive(Default)]
pub(super) struct Local {
    /// Whether its transaction changed the schema.
    pub changed: bool,
    /// Whether it wrote since the last command.
    pub written: bool,
    /// Whether the end of the transaction is watched.
    pub hooked: bool,
    /// Whether it changed a catalog of its database, and one of all of them.
    pub changed_own: bool,
    pub changed_shared: bool,
    /// Whether nobody may stay at the version it replaces.
    pub exclusive: bool,
    /// Whether the last version asked for was inside another transaction.
    pub was_deep: bool,
    /// How many reads of a catalog are in course.
    pub reading: u32,
    /// Its changes; it never goes back.
    pub counter: u64,
    pub cache: Cache,
}

/// The bytes of a key, different for different keys.
pub(super) fn key_bytes(keys: &[Datum]) -> Vec<u8> {
    let mut out = Vec::new();
    for key in keys {
        match key {
            Datum::Bool(v) => out.push(u8::from(*v)),
            Datum::Char(v) => out.push(*v),
            Datum::Int2(v) => out.extend(v.to_le_bytes()),
            Datum::Int4(v) => out.extend(v.to_le_bytes()),
            Datum::Int8(v) => out.extend(v.to_le_bytes()),
            Datum::Oid(v) => out.extend(v.0.to_le_bytes()),
            Datum::Float4(v) => out.extend(v.to_le_bytes()),
            Datum::Float8(v) => out.extend(v.to_le_bytes()),
            Datum::Bytes(v) => {
                out.extend((v.len() as u64).to_le_bytes());
                out.extend(v.iter());
            }
        }
    }
    out
}

/// The order of two values of the same column, by number or by bytes.
pub(super) fn compare(a: &Datum, b: &Datum) -> Ordering {
    match (a, b) {
        (Datum::Bool(a), Datum::Bool(b)) => a.cmp(b),
        (Datum::Char(a), Datum::Char(b)) => a.cmp(b),
        (Datum::Int2(a), Datum::Int2(b)) => a.cmp(b),
        (Datum::Int4(a), Datum::Int4(b)) => a.cmp(b),
        (Datum::Int8(a), Datum::Int8(b)) => a.cmp(b),
        (Datum::Oid(a), Datum::Oid(b)) => a.cmp(b),
        (Datum::Bytes(a), Datum::Bytes(b)) => a.cmp(b),
        // No key of a catalog has a number with decimals, and a column has one kind of values.
        _ => Ordering::Equal,
    }
}

/// A value of a key as its type writes it.
pub(super) fn text(value: Option<&Datum>) -> String {
    match value {
        None => "null".to_owned(),
        Some(Datum::Bool(v)) => if *v { "t" } else { "f" }.to_owned(),
        Some(Datum::Char(0)) => String::new(),
        Some(Datum::Char(v)) => char::from(*v).to_string(),
        Some(Datum::Int2(v)) => v.to_string(),
        Some(Datum::Int4(v)) => v.to_string(),
        Some(Datum::Int8(v)) => v.to_string(),
        Some(Datum::Oid(v)) => v.to_string(),
        Some(Datum::Float4(v)) => v.to_string(),
        Some(Datum::Float8(v)) => v.to_string(),
        Some(Datum::Bytes(v)) => match std::str::from_utf8(v) {
            Ok(text) if !text.contains('\0') => text.to_owned(),
            // The only bytes that are not text in a key are the arguments of a function.
            _ => oid_vector(v)
                .map(|o| o.iter().map(Oid::to_string).collect::<Vec<_>>().join(" "))
                .unwrap_or_else(|_| format!("a value of type {}", pg_type::BYTEAOID)),
        },
    }
}
