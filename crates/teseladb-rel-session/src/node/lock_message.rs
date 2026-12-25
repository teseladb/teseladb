//! The locks of the tables and those who wait for them, as bytes.

use teseladb_range::intents::TxnId;
use teseladb_rel_core::Oid;
use teseladb_rel_txn::deadlock::{Blocker, SessionView, Wait};
use teseladb_rel_txn::locks::Object;
use teseladb_rel_txn::locks::node::{Blocked, NodeAsk, Owner};
use teseladb_types::{Decoder, Encoder};

use super::message::{Decoded, bad, get_all, get_i32, put_i32};

/// A lock held: what, by whom and how.
type Lock = (Object, Owner, u8);

fn put_object(e: &mut Encoder, object: &Object) {
    match *object {
        Object::Relation { database, relation } => {
            e.u8(1).u32(database.0).u32(relation.0);
        }
        Object::Advisory { database, high, low, kind } => {
            e.u8(2).u32(database.0).u32(high).u32(low).u16(kind);
        }
        Object::Transaction { xid } => {
            e.u8(3).u64(xid);
        }
        Object::Virtual { xid: (place, n) } => {
            put_i32(e.u8(4), place);
            e.u32(n);
        }
    }
}

fn get_object(d: &mut Decoder<'_>) -> Decoded<Object> {
    Ok(match d.u8()? {
        1 => Object::Relation { database: Oid(d.u32()?), relation: Oid(d.u32()?) },
        2 => Object::Advisory {
            database: Oid(d.u32()?),
            high: d.u32()?,
            low: d.u32()?,
            kind: d.u16()?,
        },
        3 => Object::Transaction { xid: d.u64()? },
        4 => Object::Virtual { xid: (get_i32(d)?, d.u32()?) },
        _ => return bad(d),
    })
}

fn put_owner(e: &mut Encoder, owner: &Owner) {
    e.u64(owner.session).bool(owner.txn.is_some());
    if let Some(txn) = owner.txn {
        e.u128(txn.0);
    }
}

fn get_owner(d: &mut Decoder<'_>) -> Decoded<Owner> {
    let session = d.u64()?;
    let txn = if d.bool()? { Some(TxnId(d.u128()?)) } else { None };
    Ok(Owner { session, txn })
}

pub(super) fn put_ask(e: &mut Encoder, ask: &NodeAsk) {
    match ask {
        NodeAsk::Take { owner, object, mode, wait } => {
            put_owner(e.u8(1), owner);
            put_object(e, object);
            e.u8(*mode).bool(*wait);
        }
        NodeAsk::Note { owner, object, mode } => {
            put_owner(e.u8(2), owner);
            put_object(e, object);
            e.u8(*mode);
        }
        NodeAsk::Leave { session, object, mode } => {
            put_object(e.u8(3).u64(*session), object);
            e.u8(*mode);
        }
        NodeAsk::LeaveTables { session } => {
            e.u8(4).u64(*session);
        }
        NodeAsk::LeaveTxn { txn } => {
            e.u8(5).u128(txn.0);
        }
        NodeAsk::LeaveAll { session } => {
            e.u8(6).u64(*session);
        }
        NodeAsk::Before { object, first, second } => {
            put_object(e.u8(7), object);
            e.u64(*first).u64(*second);
        }
    }
}

pub(super) fn get_ask(d: &mut Decoder<'_>) -> Decoded<NodeAsk> {
    Ok(match d.u8()? {
        1 => NodeAsk::Take {
            owner: get_owner(d)?,
            object: get_object(d)?,
            mode: d.u8()?,
            wait: d.bool()?,
        },
        2 => NodeAsk::Note { owner: get_owner(d)?, object: get_object(d)?, mode: d.u8()? },
        3 => NodeAsk::Leave { session: d.u64()?, object: get_object(d)?, mode: d.u8()? },
        4 => NodeAsk::LeaveTables { session: d.u64()? },
        5 => NodeAsk::LeaveTxn { txn: TxnId(d.u128()?) },
        6 => NodeAsk::LeaveAll { session: d.u64()? },
        7 => NodeAsk::Before { object: get_object(d)?, first: d.u64()?, second: d.u64()? },
        _ => return bad(d),
    })
}

pub(super) fn put_blocked(e: &mut Encoder, b: &Blocked) {
    put_owner(e, &b.owner);
    e.bool(b.soft);
}

pub(super) fn get_blocked(d: &mut Decoder<'_>) -> Decoded<Blocked> {
    Ok(Blocked { owner: get_owner(d)?, soft: d.bool()? })
}

pub(super) fn put_lock(e: &mut Encoder, (object, owner, mode): &Lock) {
    put_object(e, object);
    put_owner(e, owner);
    e.u8(*mode);
}

pub(super) fn get_lock(d: &mut Decoder<'_>) -> Decoded<Lock> {
    Ok((get_object(d)?, get_owner(d)?, d.u8()?))
}

fn put_blocker(e: &mut Encoder, blocker: &Blocker) {
    match blocker {
        Blocker::Xid(xid) => e.u8(1).u64(*xid),
        Blocker::Session(session) => e.u8(2).u64(*session),
    };
}

fn get_blocker(d: &mut Decoder<'_>) -> Decoded<Blocker> {
    match d.u8()? {
        1 => Ok(Blocker::Xid(d.u64()?)),
        2 => Ok(Blocker::Session(d.u64()?)),
        _ => bad(d),
    }
}

pub(super) fn put_blockers(e: &mut Encoder, all: &[Blocker]) {
    e.var(all.len() as u64);
    all.iter().for_each(|b| put_blocker(e, b));
}

pub(super) fn get_blockers(d: &mut Decoder<'_>) -> Decoded<Vec<Blocker>> {
    get_all(d, 9, get_blocker)
}

fn put_wait(e: &mut Encoder, w: &Wait) {
    put_object(e, &w.object);
    e.u8(w.mode).var(w.on.len() as u64);
    for (blocker, soft) in &w.on {
        put_blocker(e, blocker);
        e.bool(*soft);
    }
    e.u64(w.since_ms).bool(w.dying).bool(w.older.is_some());
    if let Some(older) = w.older {
        put_version(e, older);
    }
}

fn get_wait(d: &mut Decoder<'_>) -> Decoded<Wait> {
    let blocker = |d: &mut Decoder<'_>| Ok((get_blocker(d)?, d.bool()?));
    Ok(Wait {
        object: get_object(d)?,
        mode: d.u8()?,
        on: get_all(d, 10, blocker)?,
        since_ms: d.u64()?,
        dying: d.bool()?,
        older: if d.bool()? { Some(get_version(d)?) } else { None },
    })
}

fn put_version(e: &mut Encoder, (database, version): (Oid, u64)) {
    e.u32(database.0).u64(version);
}

fn get_version(d: &mut Decoder<'_>) -> Decoded<(Oid, u64)> {
    Ok((Oid(d.u32()?), d.u64()?))
}

pub(super) fn put_view(e: &mut Encoder, v: &SessionView) {
    put_i32(e.u64(v.session), v.pid);
    e.u64(v.xid.unwrap_or(0));
    put_i32(e, v.virtual_xid.0);
    e.u32(v.virtual_xid.1).bool(v.in_transaction).bool(v.wait.is_some());
    if let Some(wait) = &v.wait {
        put_wait(e, wait);
    }
    e.var(v.schema.len() as u64);
    v.schema.iter().for_each(|of| put_version(e, *of));
}

pub(super) fn get_view(d: &mut Decoder<'_>) -> Decoded<SessionView> {
    let (session, pid, xid) = (d.u64()?, get_i32(d)?, d.u64()?);
    let virtual_xid = (get_i32(d)?, d.u32()?);
    let in_transaction = d.bool()?;
    let wait = if d.bool()? { Some(get_wait(d)?) } else { None };
    Ok(SessionView {
        session,
        pid,
        xid: (xid != 0).then_some(xid),
        virtual_xid,
        in_transaction,
        wait,
        schema: get_all(d, 12, get_version)?,
    })
}
