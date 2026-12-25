//! The bytes of the work of a worker and of its frames. Translated from the parts of executor/execParallel.c and
//! libpq/pqmq.c of the reference that write them (see NOTICE).

use teseladb_rel_core::bytes::ByteReader;
use teseladb_rel_core::error::{ErrorFields, Place, Severity, SqlState};
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::usage::{BlockUsage, Usage};
use teseladb_rel_core::{Attribute, Oid, Row, Session, SqlError, SqlResult, TupleDesc, record};
use teseladb_rel_nodes::instrument::{
    AggReport, Detail, Facts, HashReport, Measure, MemoizeReport, NodeReport, SortGroups,
    SortMethod, SortReport, Space,
};

use crate::rows;
use crate::state::SlotData;

/// What goes between sessions.
pub(crate) trait Wire: Sized {
    fn put(&self, out: &mut Vec<u8>);
    fn get(r: &mut ByteReader<'_>) -> SqlResult<Self>;
}

fn broken() -> SqlError {
    SqlError::internal("a message between sessions is not as it was written")
}

macro_rules! numbers {
    ($($type:ident)*) => {
        $(impl Wire for $type {
            fn put(&self, out: &mut Vec<u8>) {
                out.extend_from_slice(&self.to_le_bytes());
            }
            fn get(r: &mut ByteReader<'_>) -> SqlResult<Self> {
                r.$type()
            }
        })*
    };
}

numbers!(u8 u16 u32 i32 u64);

macro_rules! structs {
    ($($type:ident { $($field:ident),* })*) => {
        $(impl Wire for $type {
            fn put(&self, out: &mut Vec<u8>) {
                $(self.$field.put(out);)*
            }
            fn get(r: &mut ByteReader<'_>) -> SqlResult<Self> {
                Ok($type { $($field: Wire::get(r)?),* })
            }
        })*
    };
}

structs! {
    BlockUsage { hit, read, dirtied, written, read_time, write_time }
    Usage { shared, local, temporary, log_records, log_images, log_bytes, log_full }
    Measure { on, time, usage }
    Space { on_disk, bytes }
    SortReport { method, space }
    SortGroups { count, methods, memory, disk }
    HashReport { buckets, first_buckets, batches, first_batches, peak }
    MemoizeReport { hits, misses, evictions, overflows, peak }
    AggReport { planned, batches, peak, disk }
    Facts { filtered, second, searches, kept, detail }
    NodeReport { loops, rows, startup, total, usage, facts, workers }
    ErrorFields {
        detail, hint, context, position, internal_position, internal_query, schema, table, column, data_type, constraint,
        place, running
    }
}

/// The place is told by its name: its address is of no use in another node.
impl Wire for Place {
    fn put(&self, out: &mut Vec<u8>) {
        self.file_and_line().map(|(file, line)| (file.to_owned(), line)).put(out);
    }
    fn get(r: &mut ByteReader<'_>) -> SqlResult<Place> {
        let place: Option<(String, u32)> = Wire::get(r)?;
        Ok(place.map_or(Place::Unknown, |(file, line)| Place::There(file, line)))
    }
}

impl Wire for bool {
    fn put(&self, out: &mut Vec<u8>) {
        out.push(u8::from(*self));
    }
    fn get(r: &mut ByteReader<'_>) -> SqlResult<bool> {
        Ok(r.u8()? != 0)
    }
}

impl Wire for usize {
    fn put(&self, out: &mut Vec<u8>) {
        (*self as u64).put(out);
    }
    fn get(r: &mut ByteReader<'_>) -> SqlResult<usize> {
        usize::try_from(r.u64()?).map_err(|_| broken())
    }
}

impl Wire for Oid {
    fn put(&self, out: &mut Vec<u8>) {
        self.0.put(out);
    }
    fn get(r: &mut ByteReader<'_>) -> SqlResult<Oid> {
        r.u32().map(Oid)
    }
}

impl Wire for String {
    fn put(&self, out: &mut Vec<u8>) {
        (self.len() as u32).put(out);
        out.extend_from_slice(self.as_bytes());
    }
    fn get(r: &mut ByteReader<'_>) -> SqlResult<String> {
        let length = r.u32()? as usize;
        std::str::from_utf8(r.take(length)?).map(str::to_owned).map_err(|_| broken())
    }
}

impl<A: Wire, B: Wire> Wire for (A, B) {
    fn put(&self, out: &mut Vec<u8>) {
        self.0.put(out);
        self.1.put(out);
    }
    fn get(r: &mut ByteReader<'_>) -> SqlResult<(A, B)> {
        Ok((A::get(r)?, B::get(r)?))
    }
}

impl Wire for [u64; 2] {
    fn put(&self, out: &mut Vec<u8>) {
        self.iter().for_each(|n| n.put(out));
    }
    fn get(r: &mut ByteReader<'_>) -> SqlResult<[u64; 2]> {
        Ok([r.u64()?, r.u64()?])
    }
}

impl<T: Wire> Wire for Vec<T> {
    fn put(&self, out: &mut Vec<u8>) {
        (self.len() as u32).put(out);
        self.iter().for_each(|v| v.put(out));
    }
    fn get(r: &mut ByteReader<'_>) -> SqlResult<Vec<T>> {
        (0..r.u32()?).map(|_| T::get(r)).collect()
    }
}

impl<T: Wire> Wire for Option<T> {
    fn put(&self, out: &mut Vec<u8>) {
        self.is_some().put(out);
        if let Some(value) = self {
            value.put(out);
        }
    }
    fn get(r: &mut ByteReader<'_>) -> SqlResult<Option<T>> {
        if bool::get(r)? { T::get(r).map(Some) } else { Ok(None) }
    }
}

/// A `record` type: what tells it from the others.
impl Wire for TupleDesc {
    fn put(&self, out: &mut Vec<u8>) {
        self.type_mod.put(out);
        (self.len() as u32).put(out);
        for a in &self.attributes {
            a.name.to_string().put(out);
            a.type_oid.put(out);
            a.type_mod.put(out);
            a.collation.put(out);
            a.dimensions.cast_unsigned().put(out);
            a.dropped.put(out);
        }
    }
    fn get(r: &mut ByteReader<'_>) -> SqlResult<TupleDesc> {
        let type_mod = Wire::get(r)?;
        let mut attributes = Vec::new();
        for _ in 0..r.u32()? {
            let name = String::get(r)?;
            let mut a = Attribute::new(name, Wire::get(r)?, Wire::get(r)?, Wire::get(r)?);
            a.dimensions = r.u16()?.cast_signed();
            a.dropped = Wire::get(r)?;
            attributes.push(a);
        }
        Ok(TupleDesc { attributes, type_oid: pg_type::RECORDOID, type_mod })
    }
}

/// The `record` types a session knows of after the `told` ones, for one that has to read their values.
pub(crate) fn put_records(s: &mut Session, told: &mut usize, out: &mut Vec<u8>) {
    let new = record::known_after(s, *told);
    *told += new.len();
    (new.len() as u32).put(out);
    new.iter().for_each(|desc| desc.put(out));
}

/// Takes what [`put_records`] wrote.
pub(crate) fn learn_records(s: &mut Session, r: &mut ByteReader<'_>) -> SqlResult<()> {
    for _ in 0..r.u32()? {
        record::learn(s, Wire::get(r)?);
    }
    Ok(())
}

/// Values with their variants.
impl Wire for Row {
    fn put(&self, out: &mut Vec<u8>) {
        rows::encode(&SlotData { row: self.clone(), system: None }, out);
    }
    fn get(r: &mut ByteReader<'_>) -> SqlResult<Row> {
        Ok(rows::decode(r)?.row.clone())
    }
}

const METHODS: [SortMethod; 4] =
    [SortMethod::TopN, SortMethod::Quick, SortMethod::External, SortMethod::ExternalMerge];

impl Wire for SortMethod {
    fn put(&self, out: &mut Vec<u8>) {
        out.push(*self as u8);
    }
    fn get(r: &mut ByteReader<'_>) -> SqlResult<SortMethod> {
        METHODS.get(r.u8()? as usize).copied().ok_or_else(broken)
    }
}

impl Wire for Detail {
    fn put(&self, out: &mut Vec<u8>) {
        fn all(out: &mut Vec<u8>, tag: u8, of: &impl Wire) {
            out.push(tag);
            of.put(out);
        }
        match self {
            Detail::None => out.push(0),
            Detail::Sort(d) => all(out, 1, d),
            Detail::IncrementalSort(a, b) => all(out, 2, &(a.clone(), b.clone())),
            Detail::Hash(d) => all(out, 3, d),
            Detail::Memoize(d) => all(out, 4, d),
            Detail::Agg(d) => all(out, 5, d),
            Detail::Storage(d) => all(out, 6, d),
            Detail::Blocks(a, b) => all(out, 7, &(*a, *b)),
            Detail::Launched(d) => all(out, 8, d),
            Detail::Merge(a, b, c) => all(out, 9, &(*a, (*b, *c))),
        }
    }
    fn get(r: &mut ByteReader<'_>) -> SqlResult<Detail> {
        Ok(match r.u8()? {
            0 => Detail::None,
            1 => Detail::Sort(Wire::get(r)?),
            2 => Detail::IncrementalSort(Wire::get(r)?, Wire::get(r)?),
            3 => Detail::Hash(Wire::get(r)?),
            4 => Detail::Memoize(Wire::get(r)?),
            5 => Detail::Agg(Wire::get(r)?),
            6 => Detail::Storage(Wire::get(r)?),
            7 => Detail::Blocks(r.u64()?, r.u64()?),
            8 => Detail::Launched(r.u64()?),
            9 => Detail::Merge(r.u64()?, r.u64()?, r.u64()?),
            _ => return Err(broken()),
        })
    }
}

/// The severities after those of `Debug`, which are its numbers.
const SEVERITIES: [Severity; 6] = [
    Severity::Log,
    Severity::Info,
    Severity::Notice,
    Severity::Warning,
    Severity::Error,
    Severity::Fatal,
];
const FIRST_SEVERITY: u8 = 6;

impl Wire for SqlError {
    fn put(&self, out: &mut Vec<u8>) {
        out.push(match self.severity {
            Severity::Debug(level) => level.min(FIRST_SEVERITY - 1),
            other => {
                FIRST_SEVERITY + SEVERITIES.iter().position(|s| *s == other).unwrap_or(0) as u8
            }
        });
        out.extend_from_slice(&self.code.0);
        self.message.put(out);
        self.fields.put(out);
    }
    fn get(r: &mut ByteReader<'_>) -> SqlResult<SqlError> {
        let severity = match r.u8()? {
            level @ ..FIRST_SEVERITY => Severity::Debug(level),
            n => *SEVERITIES.get((n - FIRST_SEVERITY) as usize).ok_or_else(broken)?,
        };
        let (code, message) = (SqlState(r.array()?), Wire::get(r)?);
        Ok(SqlError { severity, code, message, fields: Box::new(Wire::get(r)?) })
    }
}

/// The work of a worker.
#[derive(Clone, Debug, Default)]
pub(crate) struct Fragment {
    /// The statement whose tree is the part of the plan, as a text.
    pub stmt: String,
    /// The types and the values of the parameters of the statement.
    pub param_types: Vec<Oid>,
    pub params: Row,
    /// The parameters the rest of the plan gives.
    pub given: (Vec<i32>, Row),
    /// The transaction and what it reads at.
    pub shared: Vec<u8>,
    /// The role and that of the connection.
    pub users: (Oid, Oid),
    /// Who its client proved to be.
    pub system_user: Option<String>,
    pub settings: Vec<(String, String)>,
    /// How many rows will be asked for at most.
    pub bound: Option<u64>,
    pub measure: Measure,
    /// Which part of the rows is its own, and of how many.
    pub part: (u32, u32),
    /// How the rows of some tables are given out.
    pub divisions: Vec<(Oid, Vec<u8>)>,
    /// The number of its first `record` type, and those the statement knows of.
    pub records: (i32, Vec<TupleDesc>),
}

structs! {
    Fragment { stmt, param_types, params, given, shared, users, system_user, settings, bound, measure, part, divisions,
        records }
}

/// What a frame is, in its first byte.
pub(crate) const ROWS: u8 = 0;
pub(crate) const END: u8 = 1;
pub(crate) const ERROR: u8 = 2;
pub(crate) const NOTICE: u8 = 3;

/// The last frame of a worker: what its nodes did and what it used.
pub(crate) type End = (Vec<(i32, NodeReport)>, Usage);

pub(crate) fn frame(kind: u8, of: &impl Wire) -> Vec<u8> {
    let mut out = vec![kind];
    of.put(&mut out);
    out
}

/// Reads all the bytes as one thing.
pub(crate) fn whole<T: Wire>(bytes: &[u8]) -> SqlResult<T> {
    let mut r = ByteReader::new(bytes);
    let value = T::get(&mut r)?;
    if r.rest().is_empty() { Ok(value) } else { Err(broken()) }
}

#[cfg(test)]
mod tests {
    use teseladb_rel_core::states;
    use teseladb_rel_testkit::Kit;

    use super::*;

    #[test]
    fn a_message_is_read_as_it_was_written() {
        let mut error = SqlError::new(states::DIVISION_BY_ZERO, "división").detail("d").hint("h");
        error.fields.context = vec!["one".to_owned(), "two".to_owned()];
        error.fields.position = Some(7);
        let all = [Severity::Debug(3), Severity::Log, Severity::Notice, Severity::Fatal];
        for severity in all {
            let error = SqlError { severity, ..error.clone() };
            let bytes = frame(ERROR, &error);
            let read = whole::<SqlError>(&bytes[1..]).unwrap();
            assert_eq!(read.fields.place.file_and_line(), error.fields.place.file_and_line());
            assert_eq!(read, error);
            assert!(whole::<SqlError>(&bytes[1..bytes.len() - 1]).is_err());
        }
        assert!(whole::<bool>(&[1, 1]).is_err());
    }

    #[test]
    fn the_types_of_two_sessions_have_different_numbers() {
        let of = |oid| {
            let column = Attribute { dimensions: 2, ..Attribute::new("ñ", oid, 7, Oid(100)) };
            TupleDesc::new(vec![
                column,
                Attribute { dropped: true, ..Attribute::new("", oid, -1, oid) },
            ])
        };
        let (mut one, mut other) = (Kit::new(&[]).session, Kit::new(&[]).session);
        let (mut told, mut back) = (0, 1);
        let tell = |from: &mut Session, told: &mut usize, to: &mut Session| {
            let mut out = Vec::new();
            put_records(from, told, &mut out);
            let mut r = ByteReader::new(&out);
            learn_records(to, &mut r).unwrap();
            assert_eq!(r.position(), out.len());
            assert!(learn_records(to, &mut ByteReader::new(&out[..out.len() - 1])).is_err());
        };
        assert_eq!(record::bless(&mut one, &of(pg_type::TEXTOID)).type_mod, 0);
        let firsts = [record::reserve_numbers(&mut one), record::reserve_numbers(&mut one)];
        assert!(0 < firsts[0] && firsts[0] < firsts[1], "{firsts:?}");
        // What it had before is not of this work.
        record::bless(&mut other, &of(pg_type::INT4OID));
        let known = record::known_after(&mut one, 0).iter().map(|desc| (**desc).clone()).collect();
        record::begin(&mut other, firsts[0], known);
        // What it was told of keeps its number, and what it makes has one of its own.
        assert_eq!(record::bless(&mut other, &of(pg_type::TEXTOID)).type_mod, 0);
        let new = record::bless(&mut other, &of(pg_type::BOOLOID));
        assert_eq!(new.type_mod, firsts[0]);
        assert_eq!(record::bless(&mut one, &of(pg_type::INT8OID)).type_mod, 1);
        tell(&mut other, &mut back, &mut one);
        tell(&mut one, &mut told, &mut other);
        assert_eq!((told, back), (3, 2));
        assert_eq!(record::known_after(&mut other, 0).len(), 3);
        let read = |s: &mut Session, number| record::row_type(s, pg_type::RECORDOID, number);
        assert_eq!(read(&mut one, firsts[0]).unwrap(), new);
        assert!(read(&mut one, firsts[1]).is_err());
        // Said again, it is the same one.
        record::learn(&mut one, (*new).clone());
        assert_eq!(record::known_after(&mut one, 0).len(), 3);
        // The next statement gives the same numbers to other sessions.
        record::learn(&mut one, TupleDesc { type_mod: firsts[0], ..of(pg_type::INT2OID) });
        assert_ne!(read(&mut one, firsts[0]).unwrap(), new);
    }

    #[test]
    fn what_each_kind_of_node_did_goes_between_sessions() {
        let space = Space { on_disk: true, bytes: 9 };
        let mut groups = SortGroups::default();
        METHODS.into_iter().for_each(|method| groups.add(SortReport { method, space }));
        let details = [
            Detail::None,
            Detail::Sort(SortReport { method: SortMethod::External, space }),
            Detail::IncrementalSort(groups, SortGroups::default()),
            Detail::Hash(HashReport { buckets: 1, peak: 2, ..HashReport::default() }),
            Detail::Memoize(MemoizeReport { hits: 3, ..MemoizeReport::default() }),
            Detail::Agg(AggReport { disk: 4, ..AggReport::default() }),
            Detail::Storage(space),
            Detail::Blocks(5, 6),
            Detail::Launched(7),
            Detail::Merge(8, 9, 10),
        ];
        for detail in details {
            let facts =
                Facts { filtered: [1, 2], kept: Some(vec![0, 3]), detail, ..Facts::default() };
            let usage = Usage { log_bytes: 11, ..Usage::default() };
            let node = NodeReport { loops: 2, facts, usage, ..NodeReport::default() };
            let end: End = (vec![(4, node)], usage);
            assert_eq!(whole::<End>(&frame(END, &end)[1..]), Ok(end));
        }
        assert!(whole::<Detail>(&[200]).is_err());
        assert!(whole::<SortMethod>(&[9]).is_err());
    }
}
