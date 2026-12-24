//! The bytes of the work of a worker and of its frames. Translated from the parts of executor/execParallel.c and
//! libpq/pqmq.c of the reference that write them (see NOTICE).

use teseladb_rel_core::bytes::ByteReader;
use teseladb_rel_core::error::{ErrorFields, Severity, SqlState};
use teseladb_rel_core::usage::{BlockUsage, Usage};
use teseladb_rel_core::{Oid, Row, SqlError, SqlResult};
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

numbers!(u8 u32 i32 u64);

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
        detail, hint, context, position, internal_position, internal_query, schema, table, column, data_type, constraint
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
    pub settings: Vec<(String, String)>,
    /// How many rows will be asked for at most.
    pub bound: Option<u64>,
    pub measure: Measure,
    /// Which part of the rows is its own, and of how many.
    pub part: (u32, u32),
    /// How the rows of some tables are given out.
    pub divisions: Vec<(Oid, Vec<u8>)>,
}

structs! {
    Fragment { stmt, param_types, params, given, shared, users, settings, bound, measure, part, divisions }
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
            assert_eq!(whole::<SqlError>(&bytes[1..]), Ok(error));
            assert!(whole::<SqlError>(&bytes[1..bytes.len() - 1]).is_err());
        }
        assert!(whole::<bool>(&[1, 1]).is_err());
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
