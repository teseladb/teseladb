//! What a transaction did that its rows do not tell: the tables it emptied, and the messages of the programs. Each is a key
//! of the cluster that the transaction writes with its changes and the next one of the session writes again. Whoever reads
//! the changes finds every version of it.

use teseladb_rel_catalog::inherit::{all_inheritors, partition_ancestors};
use teseladb_rel_catalog::namespace::{Lookup, range_var_relid};
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::{FnCall, Oid, PgFn, Relation, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{DropBehavior, Node, TruncateStmt};
use teseladb_rel_txn::client::Wants;
use teseladb_types::{DecodeError, Decoder, Encoder};

use super::node::{Shared, own, shared, write};
use super::{Value, lsn, position};
use crate::node::leases::{Part, key};
use crate::node::shared::put;

/// No lock is taken: who emptied the tables has it.
const NO_LOCK: i32 = 0;
/// The place of the messages that are of no transaction.
const ALONE: u64 = u64::MAX;

pub(crate) const FUNCTIONS: &[(&str, PgFn)] =
    &[("pg_logical_emit_message_bytea", emit), ("pg_logical_emit_message_text", emit)];

/// Something that is written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Entry {
    /// Tables that were emptied.
    Truncate {
        /// The tables.
        tables: Vec<Oid>,
        /// Whether those that point to them were too.
        cascade: bool,
        /// Whether their sequences begin again.
        restart: bool,
    },
    /// A message of a program.
    Message {
        /// Whether it is of a transaction.
        transactional: bool,
        /// Who it is for.
        prefix: String,
        /// What it says.
        content: Vec<u8>,
    },
}

const TRUNCATE: u8 = 1;
const MESSAGE: u8 = 2;

impl Entry {
    fn encode(&self) -> Vec<u8> {
        let mut e = Encoder::new();
        match self {
            Entry::Truncate { tables, cascade, restart } => {
                e.u8(TRUNCATE).bool(*cascade).bool(*restart);
                for table in tables {
                    e.u32(table.0);
                }
            }
            Entry::Message { transactional, prefix, content } => {
                e.u8(MESSAGE).bool(*transactional).str(prefix).raw(content);
            }
        }
        e.finish()
    }

    /// Reads it.
    pub(super) fn decode(bytes: &[u8]) -> SqlResult<Entry> {
        Entry::read(bytes).map_err(|_| SqlError::internal("a change that cannot be read"))
    }

    fn read(bytes: &[u8]) -> Result<Entry, DecodeError> {
        let mut d = Decoder::new(bytes);
        if d.u8()? != TRUNCATE {
            let (transactional, prefix) = (d.bool()?, d.str()?.to_owned());
            let content = d.raw(d.remaining())?.to_vec();
            return Ok(Entry::Message { transactional, prefix, content });
        }
        let (cascade, restart) = (d.bool()?, d.bool()?);
        let mut tables = Vec::new();
        while d.remaining() > 0 {
            tables.push(Oid(d.u32()?));
        }
        Ok(Entry::Truncate { tables, cascade, restart })
    }
}

/// What the session has written.
#[derive(Default)]
struct Written {
    /// The place of the next one in the transaction.
    next: u64,
    /// The most there were.
    most: u64,
    /// Whether one was of no transaction.
    alone: bool,
    /// The tables that the command in course emptied, if it is one that does.
    emptied: Option<Vec<Oid>>,
}

/// Where those of a database begin.
pub(super) fn prefix(shared: &Shared, database: Oid) -> Vec<u8> {
    key(&shared.root, Part::Log, database, &[])
}

fn place(s: &mut Session, shared: &Shared, n: u64) -> SqlResult<Vec<u8>> {
    let own = u64::from(own(s)?.cast_unsigned());
    Ok(key(&shared.root, Part::Log, s.database, &[own, n]))
}

fn add(s: &mut Session, entry: &Entry) -> SqlResult<()> {
    let shared = shared(s)?;
    let written = s.slot::<Written>();
    let n = written.next;
    written.next += 1;
    written.most = written.most.max(written.next);
    if n == 0 {
        let begin_again = |s: &mut Session, _| {
            s.slot::<Written>().next = 0;
            Ok(())
        };
        s.txn().at_end(s, Box::new(begin_again));
    }
    let key = place(s, &shared, n)?;
    write(s, key, entry.encode())
}

/// Takes away what the session wrote: whoever still has to read it reads what there was.
pub(super) fn end_session(s: &mut Session) -> SqlResult<()> {
    let written = std::mem::take(s.slot::<Written>());
    if written.most == 0 && !written.alone {
        return Ok(());
    }
    let shared = shared(s)?;
    for n in (0..written.most).chain(written.alone.then_some(ALONE)) {
        let key = place(s, &shared, n)?;
        put(&shared.cluster, key, None, Wants::Any)?;
    }
    Ok(())
}

fn emit(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let transactional = call.arg_bool(0)?;
    let (prefix, content) = (call.arg_str(1)?.to_owned(), call.arg_bytes(2)?.to_vec());
    let entry = Entry::Message { transactional, prefix, content };
    let shared = shared(s)?;
    if transactional {
        add(s, &entry)?;
    } else {
        s.slot::<Written>().alone = true;
        let key = place(s, &shared, ALONE)?;
        put(&shared.cluster, key, Some(entry.encode()), Wants::Any)?;
    }
    Ok(Some(lsn(position(shared.cluster.now()))))
}

/// The store emptied a table.
pub(crate) fn emptied(s: &mut Session, table: &Relation) {
    if let Some(tables) = &mut s.slot::<Written>().emptied {
        tables.push(table.oid);
    }
}

/// Runs a `TRUNCATE` and writes which tables it emptied: those it names with what they are made of, and those that point to
/// them.
pub(crate) fn emptying<T>(
    s: &mut Session,
    stmt: &TruncateStmt,
    run: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
    let outer = s.slot::<Written>().emptied.replace(Vec::new());
    let done = run(s);
    let emptied = std::mem::replace(&mut s.slot::<Written>().emptied, outer).unwrap_or_default();
    let done = done?;
    let mut tables = Vec::new();
    for node in &stmt.relations {
        let Node::RangeVar(name) = node else { continue };
        let table = range_var_relid(s, name, Lookup { lock: NO_LOCK, ..Lookup::default() }, None)?;
        let all = if name.inh { all_inheritors(s, table, NO_LOCK)? } else { vec![(table, 0)] };
        all.into_iter().for_each(|(table, _)| add_new(&mut tables, table));
    }
    for table in emptied {
        if !tables.contains(&table) {
            let above = partition_ancestors(s, table)?;
            above.into_iter().rev().for_each(|table| add_new(&mut tables, table));
            add_new(&mut tables, table);
        }
    }
    let mut permanent = Vec::new();
    for table in tables {
        if s.relation(table)?.persistence == pg_class::RELPERSISTENCE_PERMANENT {
            permanent.push(table);
        }
    }
    if !permanent.is_empty() {
        let cascade = stmt.behavior == DropBehavior::DropCascade;
        add(s, &Entry::Truncate { tables: permanent, cascade, restart: stmt.restart_seqs })?;
    }
    Ok(done)
}

fn add_new(tables: &mut Vec<Oid>, table: Oid) {
    if !tables.contains(&table) {
        tables.push(table);
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_is_read() {
        let truncate =
            Entry::Truncate { tables: vec![Oid(7), Oid(9)], cascade: true, restart: false };
        let message =
            Entry::Message { transactional: true, prefix: "p".into(), content: vec![0, 255] };
        for entry in [truncate, message] {
            assert_eq!(Entry::decode(&entry.encode()).unwrap(), entry);
        }
        assert!(Entry::decode(&[]).is_err());
        assert!(Entry::decode(&[TRUNCATE, 0, 0, 1]).is_err());
    }
}
