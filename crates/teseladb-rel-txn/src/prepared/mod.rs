//! Translated from src/backend/access/transam/twophase.c of the reference (see NOTICE): the transactions that wait for their
//! end without a session (033 FR-011). Their record keeps what is needed to end them, so they outlive every node.

pub mod functions;

use std::rc::Rc;

use teseladb_range::intents::TxnRecord;
use teseladb_range::rows::Span;
use teseladb_range::rows::record::Prepared;
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::services::PreparedEnd;
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_types::{DecodeError, Decoder, Encoder};

use crate::client::Client;
use crate::client::attempt::busy;
use crate::client::ids::{txn_id, xid_of};
use crate::locks::node::{NodeAsk, Owner, PREPARED};
use crate::locks::{Object, codec};
use crate::port::Cluster;
use crate::service::Txns;

/// The bytes a name is shorter than.
const GID_SIZE: usize = 200;

/// What the end of a prepared transaction needs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Kept {
    /// What it read, if it is SERIALIZABLE and wrote something.
    pub reads: Vec<Span>,
    /// Its locks in the memory of the nodes.
    pub locks: Vec<(Object, u8)>,
    /// What others left for its end, by kind.
    pub kinds: Vec<(String, Vec<u8>)>,
}

impl Kept {
    /// Its bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut e = Encoder::new();
        e.var(self.reads.len() as u64);
        for (start, end) in &self.reads {
            e.bytes(start).bytes(end);
        }
        codec::put(&mut e, &self.locks);
        e.var(self.kinds.len() as u64);
        for (kind, bytes) in &self.kinds {
            e.str(kind).bytes(bytes);
        }
        e.finish()
    }

    fn decode(state: &[u8]) -> Result<Kept, DecodeError> {
        let mut kept = Kept::default();
        let d = &mut Decoder::new(state);
        for _ in 0..d.var()? {
            kept.reads.push((d.bytes()?.to_vec(), d.bytes()?.to_vec()));
        }
        kept.locks = codec::read(d)?;
        for _ in 0..d.var()? {
            kept.kinds.push((d.str()?.to_owned(), d.bytes()?.to_vec()));
        }
        Ok(kept)
    }
}

fn kept(state: &[u8]) -> SqlResult<Kept> {
    Kept::decode(state)
        .map_err(|e| SqlError::internal(format!("the state of a prepared transaction: {e:?}")))
}

/// What a prepared transaction read, if nobody may change it.
pub(crate) fn reads_of(state: &[u8]) -> SqlResult<Vec<Span>> {
    Ok(kept(state)?.reads)
}

/// Who has the locks of a prepared transaction in the nodes: a session no connection has.
fn owner(xid: u64) -> Owner {
    Owner { session: PREPARED | xid, txn: Some(txn_id(xid)) }
}

/// The prepared transactions, by name, with the number of each one.
pub fn list(cluster: &Rc<dyn Cluster>) -> SqlResult<Vec<(u64, Prepared)>> {
    let named = |r: TxnRecord| Some((xid_of(r.txn)?, r.sql?.prepared?));
    Ok(Client::new(cluster.clone()).prepared()?.into_iter().filter_map(named).collect())
}

/// The locks of the prepared transactions. A cluster that starts gives no lock before every node has them.
pub fn locks(cluster: &Rc<dyn Cluster>) -> SqlResult<Vec<NodeAsk>> {
    let mut asks = Vec::new();
    for (xid, p) in list(cluster)? {
        let owner = owner(xid);
        let note = |(object, mode)| NodeAsk::Note { owner, object, mode };
        asks.extend(kept(&p.state)?.locks.into_iter().map(note));
    }
    Ok(asks)
}

fn unsupported(message: &str) -> SqlError {
    SqlError::new(states::FEATURE_NOT_SUPPORTED, message)
}

/// `PREPARE TRANSACTION`, once what the transaction left for its end has run.
pub(crate) fn prepare(txns: &Txns, s: &mut Session, gid: &str) -> SqlResult<()> {
    let client = txns.client(s)?;
    let tables = txns.tables(s)?;
    for (object, _) in &tables {
        let Object::Relation { database, relation } = *object else { continue };
        if database != s.database {
            continue;
        }
        let rel = s.catalog().relation(s, relation)?;
        if rel.is_some_and(|r| r.persistence == pg_class::RELPERSISTENCE_TEMP) {
            let message = "cannot PREPARE a transaction that has operated on temporary objects";
            return Err(unsupported(message));
        }
    }
    if txns.has_exported(s)? {
        return Err(unsupported("cannot PREPARE a transaction that has exported snapshots"));
    }
    if gid.len() >= GID_SIZE {
        let message = format!("transaction identifier \"{gid}\" is too long");
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
    }
    let most = s.guc.int("max_prepared_transactions", 0);
    let prerequisite = states::OBJECT_NOT_IN_PREREQUISITE_STATE;
    if most == 0 {
        return Err(SqlError::new(prerequisite, "prepared transactions are disabled")
            .hint("Set \"max_prepared_transactions\" to a nonzero value."));
    }
    let wrote = client.borrow().has_written();
    if !client.borrow_mut().take_name(gid)? {
        let message = format!("transaction identifier \"{gid}\" is already in use");
        return Err(SqlError::new(states::DUPLICATE_OBJECT, message));
    }
    if client.borrow().prepared()?.len() as i64 >= most {
        let hint = format!("Increase \"max_prepared_transactions\" (currently {most}).");
        let message = "maximum number of prepared transactions reached";
        return Err(SqlError::new(states::OUT_OF_MEMORY, message).hint(hint));
    }
    // One that wrote nothing is as if it had been where it read, whenever it commits.
    let mark = txns.validated_mark(s)?.filter(|_| wrote);
    let reads = match mark {
        Some(mark) => client.borrow_mut().settle(&mark)?,
        None => Vec::new(),
    };
    let advisory = txns.advisory(s, |a| a.hand(&mut client.borrow_mut()))?;
    let locks: Vec<(Object, u8)> = tables.into_iter().chain(advisory).collect();
    let xid = client.borrow_mut().xid()?;
    let state = Kept { reads, locks: locks.clone(), kinds: txns.kinds(s)? }.encode();
    let prepared = Prepared {
        gid: gid.to_owned(),
        owner: s.user.0,
        database: s.database.0,
        at: functions::timestamp(txns.cluster().now()),
        state,
        next: 0,
    };
    client.borrow_mut().leave_prepared(prepared)?;
    // Every node has them, the weak ones too: they have to outlive this one. The session has them until then.
    let owner = owner(xid);
    for (object, mode) in locks {
        txns.cluster().lock(NodeAsk::Note { owner, object, mode }, true)?;
    }
    Ok(())
}

fn run_ends(
    s: &mut Session,
    kinds: &[(String, Vec<u8>)],
    commit: bool,
    ends: &[(&str, PreparedEnd)],
) -> SqlResult<()> {
    for (kind, bytes) in kinds {
        let end = ends.iter().find(|(k, _)| k == kind).map(|(_, end)| end);
        let end = end.ok_or_else(|| {
            SqlError::internal(format!("nobody ends the {kind} of a prepared transaction"))
        })?;
        end(s, bytes, commit)?;
    }
    Ok(())
}

/// `COMMIT PREPARED` and `ROLLBACK PREPARED`.
pub(crate) fn finish(
    txns: &Txns,
    s: &mut Session,
    gid: &str,
    commit: bool,
    ends: &[(&str, PreparedEnd)],
) -> SqlResult<()> {
    let missing = || {
        let message = format!("prepared transaction with identifier \"{gid}\" does not exist");
        SqlError::new(states::UNDEFINED_OBJECT, message)
    };
    let mut client = Client::new(txns.cluster().clone());
    let record = client.prepared_as(gid)?.ok_or_else(missing)?;
    if client.is_busy(&record) {
        return Err(busy(gid));
    }
    let prepared = record.sql.as_ref().and_then(|r| r.prepared.as_ref()).ok_or_else(missing)?;
    if s.user.0 != prepared.owner && !functions::is_superuser(s)? {
        let message = "permission denied to finish prepared transaction";
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message)
            .hint("Must be superuser or the user that prepared the transaction."));
    }
    if s.database.0 != prepared.database {
        let hint = "Connect to the database where the transaction was prepared to finish it.";
        return Err(unsupported("prepared transaction belongs to another database").hint(hint));
    }
    let kinds = kept(&prepared.state)?.kinds;
    if commit && !kinds.is_empty() {
        // What they write is of the prepared transaction, which commits it with the rest.
        let Some(mut attempt) = Client::resume(txns.cluster(), &record)? else {
            return Err(if client.prepared_as(gid)?.is_some() { busy(gid) } else { missing() });
        };
        let own = txns.client(s)?;
        own.borrow_mut().exchange(&mut attempt);
        let done = run_ends(s, &kinds, commit, ends);
        own.borrow_mut().exchange(&mut attempt);
        client = attempt;
        if let Err(e) = done {
            client.give_up();
            return Err(e);
        }
    } else {
        run_ends(s, &kinds, commit, ends)?;
    }
    match client.end_prepared(&record, commit) {
        Ok(true) => {}
        Ok(false) => {
            client.give_up();
            return Err(if client.prepared_as(gid)?.is_some() { busy(gid) } else { missing() });
        }
        // It may have committed: whoever tries again finds out by its record.
        Err(e) => return Err(e),
    }
    if let Some(xid) = xid_of(record.txn) {
        txns.cluster().unlock(NodeAsk::LeaveAll { session: owner(xid).session }, true);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use teseladb_rel_core::Oid;

    use super::*;

    #[test]
    fn what_is_kept_comes_back() {
        let relation = Object::Relation { database: Oid(5), relation: Oid(16_384) };
        let advisory = Object::Advisory { database: Oid(5), high: 1, low: 2, kind: 2 };
        let all = Kept {
            reads: vec![(b"a".to_vec(), b"c".to_vec())],
            locks: vec![(relation, 3), (advisory, 7)],
            kinds: vec![("catalog".to_owned(), vec![1, 2])],
        };
        let bytes = all.encode();
        assert_eq!(Kept::decode(&bytes).unwrap(), all);
        for cut in 0..bytes.len() {
            assert!(Kept::decode(&bytes[..cut]).is_err(), "{cut}");
        }
    }
}
