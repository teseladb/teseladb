//! What a subscription reads of another server.

use teseladb_rel_core::{Oid, SqlError, SqlResult, states};
use teseladb_sqlwire::rel::message::Body;

use super::{CASCADE, IDENTITY, Lsn, RESTART_SEQUENCES, Transaction, message_name, tag};

/// A value of a row that came.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    /// Null.
    Null,
    /// The same as before: it is not told.
    Unchanged,
    /// As its type writes it in text.
    Text(Vec<u8>),
    /// As its type sends it.
    Binary(Vec<u8>),
}

/// A table of the other server.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoteTable {
    /// Its number there.
    pub oid: Oid,
    /// Its schema.
    pub schema: String,
    /// Its name.
    pub name: String,
    /// `relreplident`.
    pub identity: u8,
    /// `relkind`, 0 when it was not told.
    pub kind: u8,
    /// Its columns, with their types there and whether they tell the rows apart.
    pub columns: Vec<(String, Oid, bool)>,
}

/// What came of a prepared transaction.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Prepared {
    /// Where it was prepared, or committed; where its preparation ended for one that was undone.
    pub at: Lsn,
    /// What comes after.
    pub end: Lsn,
    /// When. For one that was undone, when it was prepared.
    pub time: i64,
    /// Its number.
    pub xid: u32,
    /// Its name.
    pub gid: String,
}

/// A message that came.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum Message {
    Begin(Transaction),
    Commit(Transaction),
    Origin(Lsn, String),
    Insert(Oid, Vec<Value>),
    Update(Oid, Option<Vec<Value>>, Vec<Value>),
    Delete(Oid, Vec<Value>),
    Truncate {
        tables: Vec<Oid>,
        cascade: bool,
        restart_sequences: bool,
    },
    Relation(RemoteTable),
    Type(Oid, String, String),
    /// What a program said, which a subscription does not use.
    Message,
    BeginPrepare(Prepared),
    Prepare(Prepared),
    CommitPrepared(Prepared),
    RollbackPrepared(Prepared),
}

struct Reader<'a> {
    body: Body<'a>,
    text: &'a mut dyn FnMut(&[u8]) -> SqlResult<String>,
}

fn wrong<T>(text: impl Into<String>) -> SqlResult<T> {
    Err(SqlError::internal(text.into()))
}

impl Reader<'_> {
    fn lsn(&mut self) -> SqlResult<Lsn> {
        self.body.i64().map(i64::cast_unsigned)
    }

    /// One that has to be there.
    fn some_lsn(&mut self, what: &str) -> SqlResult<Lsn> {
        match self.lsn()? {
            0 => wrong(what),
            at => Ok(at),
        }
    }

    fn oid(&mut self) -> SqlResult<Oid> {
        self.body.u32().map(Oid)
    }

    fn string(&mut self) -> SqlResult<String> {
        (self.text)(self.body.string()?)
    }

    fn schema(&mut self) -> SqlResult<String> {
        let name = self.string()?;
        Ok(if name.is_empty() { "pg_catalog".to_owned() } else { name })
    }

    fn flags(&mut self, message: &str) -> SqlResult<()> {
        match self.body.byte()? {
            0 => Ok(()),
            flags => wrong(format!("unrecognized flags {flags} in {message} message")),
        }
    }

    fn value(&mut self) -> SqlResult<Value> {
        let kind = self.body.byte()?;
        Ok(match kind {
            b'n' => Value::Null,
            b'u' => Value::Unchanged,
            b't' | b'b' => {
                let length = self.body.u32()? as usize;
                let bytes = self.body.take(length)?.to_vec();
                if kind == b't' { Value::Text(bytes) } else { Value::Binary(bytes) }
            }
            other => {
                let kind = char::from(other);
                return wrong(format!("unrecognized data representation type '{kind}'"));
            }
        })
    }

    fn row(&mut self) -> SqlResult<Vec<Value>> {
        (0..self.body.count()?).map(|_| self.value()).collect()
    }

    fn begin(&mut self) -> SqlResult<Message> {
        let commit = self.some_lsn("final_lsn not set in begin message")?;
        let time = self.body.i64()?;
        Ok(Message::Begin(Transaction { commit, time, xid: self.body.u32()?, end: 0 }))
    }

    fn commit(&mut self) -> SqlResult<Message> {
        self.flags("commit")?;
        let (commit, end) = (self.lsn()?, self.lsn()?);
        Ok(Message::Commit(Transaction { commit, end, time: self.body.i64()?, xid: 0 }))
    }

    fn insert(&mut self) -> SqlResult<Message> {
        let table = self.oid()?;
        match self.body.byte()? {
            b'N' => Ok(Message::Insert(table, self.row()?)),
            other => wrong(format!("expected new tuple but got {other}")),
        }
    }

    fn update(&mut self) -> SqlResult<Message> {
        let table = self.oid()?;
        let mut kind = self.body.byte()?;
        if !matches!(kind, b'K' | b'O' | b'N') {
            let got = char::from(kind);
            return wrong(format!("expected action 'N', 'O' or 'K', got {got}"));
        }
        let mut old = None;
        if kind != b'N' {
            old = Some(self.row()?);
            kind = self.body.byte()?;
        }
        if kind != b'N' {
            return wrong(format!("expected action 'N', got {}", char::from(kind)));
        }
        Ok(Message::Update(table, old, self.row()?))
    }

    fn delete(&mut self) -> SqlResult<Message> {
        let table = self.oid()?;
        match self.body.byte()? {
            b'K' | b'O' => Ok(Message::Delete(table, self.row()?)),
            other => wrong(format!("expected action 'O' or 'K', got {}", char::from(other))),
        }
    }

    fn truncate(&mut self) -> SqlResult<Message> {
        let count = self.body.u32()?;
        let flags = self.body.byte()?;
        Ok(Message::Truncate {
            tables: (0..count).map(|_| self.oid()).collect::<SqlResult<_>>()?,
            cascade: flags & CASCADE != 0,
            restart_sequences: flags & RESTART_SEQUENCES != 0,
        })
    }

    fn relation(&mut self) -> SqlResult<Message> {
        let oid = self.oid()?;
        let (schema, name) = (self.schema()?, self.string()?);
        let identity = self.body.byte()?;
        let mut columns = Vec::new();
        for _ in 0..self.body.count()? {
            let flags = self.body.byte()?;
            columns.push((self.string()?, self.oid()?, flags & IDENTITY != 0));
            // The modifier of the type.
            self.body.i32()?;
        }
        Ok(Message::Relation(RemoteTable { oid, schema, name, identity, kind: 0, columns }))
    }

    /// What the messages of a prepared transaction have in common.
    fn prepared(&mut self, first: &str, last: &str) -> SqlResult<Prepared> {
        Ok(Prepared {
            at: self.some_lsn(first)?,
            end: self.some_lsn(last)?,
            time: self.body.i64()?,
            xid: self.body.u32()?,
            gid: self.string()?,
        })
    }

    fn begin_prepare(&mut self) -> SqlResult<Message> {
        self.prepared(
            "prepare_lsn not set in begin prepare message",
            "end_lsn not set in begin prepare message",
        )
        .map(Message::BeginPrepare)
    }

    fn prepare(&mut self) -> SqlResult<Message> {
        self.flags("prepare")?;
        let of = self.prepared(
            "prepare_lsn is not set in prepare message",
            "end_lsn is not set in prepare message",
        )?;
        if of.xid == 0 {
            return wrong("invalid two-phase transaction ID in prepare message");
        }
        Ok(Message::Prepare(of))
    }

    fn commit_prepared(&mut self) -> SqlResult<Message> {
        self.flags("commit prepared")?;
        self.prepared(
            "commit_lsn is not set in commit prepared message",
            "end_lsn is not set in commit prepared message",
        )
        .map(Message::CommitPrepared)
    }

    fn rollback_prepared(&mut self) -> SqlResult<Message> {
        self.flags("rollback prepared")?;
        let at = self.some_lsn("prepare_end_lsn is not set in rollback prepared message")?;
        let end = self.some_lsn("rollback_end_lsn is not set in rollback prepared message")?;
        let time = self.body.i64()?;
        // When it was undone.
        self.body.i64()?;
        let (xid, gid) = (self.body.u32()?, self.string()?);
        Ok(Message::RollbackPrepared(Prepared { at, end, time, xid, gid }))
    }
}

/// Reads a message. `text` makes a name one of the server.
///
/// # Errors
///
/// It is cut, or it is not one of those that a subscription asks for.
pub fn read(bytes: &[u8], text: &mut dyn FnMut(&[u8]) -> SqlResult<String>) -> SqlResult<Message> {
    let mut r = Reader { body: Body::new(bytes), text };
    match r.body.byte()? {
        tag::BEGIN => r.begin(),
        tag::COMMIT => r.commit(),
        tag::ORIGIN => Ok(Message::Origin(r.lsn()?, r.string()?)),
        tag::INSERT => r.insert(),
        tag::UPDATE => r.update(),
        tag::DELETE => r.delete(),
        tag::TRUNCATE => r.truncate(),
        tag::RELATION => r.relation(),
        tag::TYPE => Ok(Message::Type(r.oid()?, r.schema()?, r.string()?)),
        tag::MESSAGE => Ok(Message::Message),
        tag::BEGIN_PREPARE => r.begin_prepare(),
        tag::PREPARE => r.prepare(),
        tag::COMMIT_PREPARED => r.commit_prepared(),
        tag::ROLLBACK_PREPARED => r.rollback_prepared(),
        other => {
            let what = message_name(other);
            let text = format!("invalid logical replication message type \"{what}\"");
            Err(SqlError::new(states::PROTOCOL_VIOLATION, text))
        }
    }
}
