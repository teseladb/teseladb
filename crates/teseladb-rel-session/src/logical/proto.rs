//! Translated from replication/logical/proto.c of the reference (see NOTICE): the messages that carry the changes from one
//! server to another. Those of the transactions sent before they end are not written nor read: the changes are read once
//! they are committed, so a transaction always goes whole, and a subscription asks others for the same.

mod read;

pub use read::{Message, Prepared, RemoteTable, Value, read};

use teseladb_rel_catalog::lsyscache::{get_base_type, get_namespace_name};
use teseladb_rel_core::ids::{pg_attribute, pg_class, pg_namespace, pg_type};
use teseladb_rel_core::{
    Attribute, CacheId, Datum, Oid, Relation, Row, Session, SqlError, SqlResult,
};

use super::Lsn;
use crate::encoding::{Encoding, to_client};

/// The version of the first protocol.
pub const MIN_VERSION: u32 = 1;
/// The first one with transactions sent before they end.
pub const STREAM_VERSION: u32 = 2;
/// The first one with prepared transactions.
pub const TWO_PHASE_VERSION: u32 = 3;
/// The first one with transactions that are applied while they are sent.
pub const PARALLEL_VERSION: u32 = 4;
/// The last one.
pub const MAX_VERSION: u32 = 4;

const IDENTITY: u8 = 1;
const TRANSACTIONAL: u8 = 1;
const CASCADE: u8 = 1;
const RESTART_SEQUENCES: u8 = 2;

/// The first byte of each message.
pub mod tag {
    #![allow(missing_docs)]
    pub const BEGIN: u8 = b'B';
    pub const COMMIT: u8 = b'C';
    pub const ORIGIN: u8 = b'O';
    pub const INSERT: u8 = b'I';
    pub const UPDATE: u8 = b'U';
    pub const DELETE: u8 = b'D';
    pub const TRUNCATE: u8 = b'T';
    pub const RELATION: u8 = b'R';
    pub const TYPE: u8 = b'Y';
    pub const MESSAGE: u8 = b'M';
    pub const BEGIN_PREPARE: u8 = b'b';
    pub const PREPARE: u8 = b'P';
    pub const COMMIT_PREPARED: u8 = b'K';
    pub const ROLLBACK_PREPARED: u8 = b'r';
}

/// What a message is called in the context of an error.
#[must_use]
pub fn message_name(tag: u8) -> String {
    let name = match tag {
        tag::BEGIN => "BEGIN",
        tag::COMMIT => "COMMIT",
        tag::ORIGIN => "ORIGIN",
        tag::INSERT => "INSERT",
        tag::UPDATE => "UPDATE",
        tag::DELETE => "DELETE",
        tag::TRUNCATE => "TRUNCATE",
        tag::RELATION => "RELATION",
        tag::TYPE => "TYPE",
        tag::MESSAGE => "MESSAGE",
        tag::BEGIN_PREPARE => "BEGIN PREPARE",
        tag::PREPARE => "PREPARE",
        tag::COMMIT_PREPARED => "COMMIT PREPARED",
        tag::ROLLBACK_PREPARED => "ROLLBACK PREPARED",
        other => return format!("??? ({other})"),
    };
    name.to_owned()
}

/// A transaction that was committed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Transaction {
    /// Its number.
    pub xid: u32,
    /// Where it was committed.
    pub commit: Lsn,
    /// What comes after it.
    pub end: Lsn,
    /// When, in microseconds since 2000.
    pub time: i64,
}

/// The columns that are sent of a table.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Columns {
    /// Those of a list, by number; without one, all.
    pub list: Option<Vec<i16>>,
    /// Whether the generated ones that are stored go too.
    pub generated: bool,
}

impl Columns {
    /// Whether a column is sent.
    #[must_use]
    pub fn has(&self, number: i16, of: &Attribute) -> bool {
        if of.dropped {
            return false;
        }
        match (&self.list, of.generated) {
            (Some(list), _) => list.contains(&number),
            (None, 0) => true,
            (None, how) => self.generated && how == pg_attribute::ATTRIBUTE_GENERATED_STORED,
        }
    }

    /// Those of a table that are sent.
    fn of<'a>(&'a self, table: &'a Relation) -> impl Iterator<Item = (i16, &'a Attribute)> {
        (1i16..).zip(&table.desc.attributes).filter(|(number, a)| self.has(*number, a))
    }
}

/// Writes the messages, with their texts in the encoding of who reads them.
#[derive(Debug, Default)]
pub struct Writer {
    /// What was written.
    pub out: Vec<u8>,
    /// The encoding of who reads.
    pub encoding: Encoding,
    /// Whether the values go in binary.
    pub binary: bool,
}

impl Writer {
    fn text(&mut self, s: &mut Session, text: &str) -> SqlResult<()> {
        let text = to_client(s, &self.encoding, text)?;
        self.put(&text);
        self.put(&[0]);
        Ok(())
    }

    fn put(&mut self, bytes: &[u8]) {
        self.out.extend_from_slice(bytes);
    }

    fn start(&mut self, tag: u8, table: &Relation) {
        self.put(&[tag]);
        self.put(&table.oid.0.to_be_bytes());
    }

    /// A transaction begins.
    pub fn begin(&mut self, of: &Transaction) {
        self.put(&[tag::BEGIN]);
        self.put(&of.commit.to_be_bytes());
        self.put(&of.time.to_be_bytes());
        self.put(&of.xid.to_be_bytes());
    }

    /// It ends.
    pub fn commit(&mut self, of: &Transaction) {
        self.put(&[tag::COMMIT, 0]);
        self.put(&of.commit.to_be_bytes());
        self.put(&of.end.to_be_bytes());
        self.put(&of.time.to_be_bytes());
    }

    /// It came from another server.
    pub fn origin(&mut self, s: &mut Session, name: &str, at: Lsn) -> SqlResult<()> {
        self.put(&[tag::ORIGIN]);
        self.put(&at.to_be_bytes());
        self.text(s, name)
    }

    /// A new row.
    pub fn insert(
        &mut self,
        s: &mut Session,
        table: &Relation,
        new: &Row,
        columns: &Columns,
    ) -> SqlResult<()> {
        self.start(tag::INSERT, table);
        self.row(s, b'N', table, new, columns)
    }

    /// A row that changed. The old one goes when what tells it apart changed, or when all of it does.
    pub fn update(
        &mut self,
        s: &mut Session,
        table: &Relation,
        (old, new): (Option<&Row>, &Row),
        columns: &Columns,
    ) -> SqlResult<()> {
        self.start(tag::UPDATE, table);
        if let Some(old) = old {
            self.row(s, old_kind(table)?, table, old, columns)?;
        }
        self.row(s, b'N', table, new, columns)
    }

    /// A row that is gone.
    pub fn delete(
        &mut self,
        s: &mut Session,
        table: &Relation,
        old: &Row,
        columns: &Columns,
    ) -> SqlResult<()> {
        self.start(tag::DELETE, table);
        self.row(s, old_kind(table)?, table, old, columns)
    }

    /// Tables that were emptied.
    pub fn truncate(&mut self, tables: &[Oid], cascade: bool, restart_sequences: bool) {
        self.put(&[tag::TRUNCATE]);
        self.put(&(tables.len() as u32).to_be_bytes());
        let flags = if cascade { CASCADE } else { 0 };
        self.put(&[flags | if restart_sequences { RESTART_SEQUENCES } else { 0 }]);
        tables.iter().for_each(|t| self.put(&t.0.to_be_bytes()));
    }

    /// A message of a program.
    pub fn message(
        &mut self,
        s: &mut Session,
        (at, transactional): (Lsn, bool),
        prefix: &str,
        content: &[u8],
    ) -> SqlResult<()> {
        self.put(&[tag::MESSAGE, if transactional { TRANSACTIONAL } else { 0 }]);
        self.put(&at.to_be_bytes());
        self.text(s, prefix)?;
        self.put(&(content.len() as u32).to_be_bytes());
        self.put(content);
        Ok(())
    }

    /// How a table is. `identity` are the columns that tell its rows apart.
    pub fn relation(
        &mut self,
        s: &mut Session,
        table: &Relation,
        columns: &Columns,
        identity: &[i16],
    ) -> SqlResult<()> {
        self.start(tag::RELATION, table);
        self.schema(s, table.namespace)?;
        self.text(s, &table.name)?;
        let how = table.row.char(pg_class::RELREPLIDENT)?;
        self.put(&[how]);
        self.put(&(columns.of(table).count() as u16).to_be_bytes());
        let full = how == pg_class::REPLICA_IDENTITY_FULL;
        for (number, a) in columns.of(table) {
            self.put(&[if full || identity.contains(&number) { IDENTITY } else { 0 }]);
            self.text(s, &a.name)?;
            self.put(&a.type_oid.0.to_be_bytes());
            self.put(&a.type_mod.to_be_bytes());
        }
        Ok(())
    }

    /// A type that is not of every server.
    pub fn type_name(&mut self, s: &mut Session, type_oid: Oid) -> SqlResult<()> {
        let base = get_base_type(s, type_oid)?;
        let row = s
            .lookup(CacheId::Typeoid, &[base.into()])?
            .ok_or_else(|| SqlError::internal(format!("cache lookup failed for type {base}")))?;
        self.put(&[tag::TYPE]);
        self.put(&type_oid.0.to_be_bytes());
        self.schema(s, row.oid(pg_type::TYPNAMESPACE)?)?;
        self.text(s, row.str(pg_type::TYPNAME)?)
    }

    /// That of the catalogs goes without a name.
    fn schema(&mut self, s: &mut Session, schema: Oid) -> SqlResult<()> {
        if schema == Oid(pg_namespace::PG_CATALOG_NAMESPACE as u32) {
            self.put(&[0]);
            return Ok(());
        }
        let name = get_namespace_name(s, schema)?;
        let name = name.ok_or_else(|| {
            SqlError::internal(format!("cache lookup failed for namespace {schema}"))
        })?;
        self.text(s, &name)
    }

    fn row(
        &mut self,
        s: &mut Session,
        kind: u8,
        table: &Relation,
        row: &Row,
        columns: &Columns,
    ) -> SqlResult<()> {
        self.put(&[kind]);
        self.put(&(columns.of(table).count() as u16).to_be_bytes());
        for (number, a) in columns.of(table) {
            match row.get(number) {
                Some(value) => self.value(s, a.type_oid, value.clone())?,
                None => self.put(b"n"),
            }
        }
        Ok(())
    }

    fn value(&mut self, s: &mut Session, type_oid: Oid, value: Datum) -> SqlResult<()> {
        let io = s.type_info(type_oid)?.io;
        let binary = self.binary && io[3].is_valid();
        let written = s
            .call(io[if binary { 3 } else { 1 }], Oid::INVALID, &[Some(value)])?
            .ok_or_else(|| SqlError::internal("the output of a type gave null"))?;
        if binary {
            let bytes = written.as_bytes()?;
            self.put(b"b");
            self.put(&(bytes.len() as u32).to_be_bytes());
            self.put(bytes);
        } else {
            let text = to_client(s, &self.encoding, written.as_str()?)?;
            self.put(b"t");
            self.put(&(text.len() as u32).to_be_bytes());
            self.put(&text);
        }
        Ok(())
    }
}

/// Whether what goes of an old row is all of it or only what tells it apart.
fn old_kind(table: &Relation) -> SqlResult<u8> {
    let full = table.row.char(pg_class::RELREPLIDENT)? == pg_class::REPLICA_IDENTITY_FULL;
    Ok(if full { b'O' } else { b'K' })
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
