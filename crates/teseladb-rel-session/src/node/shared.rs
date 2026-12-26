//! What the nodes keep in the cluster apart from the catalogs, under the keys they share: the settings of the cluster and
//! which nodes are there (036 FR-003, FR-009).

use std::rc::Rc;

use teseladb_range::rows::{LockMode, Peeked};
use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_txn::client::{Client, Put, Value, Waits, Wants, Written};
use teseladb_rel_txn::port::Cluster;
use teseladb_types::{Decoder, Encoder};

use super::leases::{Part, key, number};

/// The most rows read at a time.
const PAGE: u32 = 1_000;
/// How long a write waits for another one before it looks for a circle.
const DEADLOCK_MS: u64 = 1_000;

/// The settings of the cluster by the name of their variables, in the order they were written.
pub type Settings = Vec<(String, String)>;

/// What a read of an interval gives of the keys that start with a prefix, page after page.
fn each<T>(
    cluster: &Rc<dyn Cluster>,
    prefix: &[u8],
    read: impl Fn(&mut Client, (&[u8], &[u8])) -> SqlResult<(Vec<T>, Option<Vec<u8>>)>,
) -> SqlResult<Vec<T>> {
    let (mut from, end) = teseladb_rel_store::kv::whole(prefix.to_vec());
    let mut out = Vec::new();
    loop {
        let (rows, next) = read(&mut Client::new(cluster.clone()), (&from, &end))?;
        out.extend(rows);
        match next {
            Some(at) => from = at,
            None => return Ok(out),
        }
    }
}

/// The last committed values of the keys that start with a prefix, with what follows it.
pub(super) fn all(cluster: &Rc<dyn Cluster>, prefix: &[u8]) -> SqlResult<Vec<(Vec<u8>, Vec<u8>)>> {
    let rest = |(key, v): (Vec<u8>, Value)| (key[prefix.len()..].to_vec(), v.bytes.to_vec());
    each(cluster, prefix, |client, span| {
        let (rows, next) = client.latest(span, PAGE, false)?;
        Ok((rows.into_iter().map(rest).collect(), next))
    })
}

/// What follows a prefix in the keys that start with it and have a value, and in those that someone is writing: they may have
/// one at any moment.
pub(super) fn keys(cluster: &Rc<dyn Cluster>, prefix: &[u8]) -> SqlResult<Vec<Vec<u8>>> {
    let has = |p: &Peeked| p.committed.as_ref().is_some_and(|(_, value)| value.is_some());
    each(cluster, prefix, |client, span| {
        let (rows, next) = client.peek(span, PAGE)?;
        let there = rows.into_iter().filter(|p| p.writing.is_some() || has(p));
        Ok((there.map(|p| p.key[prefix.len()..].to_vec()).collect(), next))
    })
}

/// Writes a key in a transaction of its own; whether it had what was expected.
pub(crate) fn put(
    cluster: &Rc<dyn Cluster>,
    key: Vec<u8>,
    value: Option<Vec<u8>>,
    wants: Wants,
) -> SqlResult<bool> {
    put_all(cluster, &[Put { key, value, wants, mode: LockMode::Update }])
}

/// Writes some keys in a transaction.
pub(super) fn put_all(cluster: &Rc<dyn Cluster>, puts: &[Put]) -> SqlResult<bool> {
    let mut client = Client::new(cluster.clone());
    let waits = Waits { block: true, deadlock_timeout_ms: DEADLOCK_MS, ..Waits::default() };
    let written = client.write(puts, &[], waits);
    if matches!(written, Ok(Written::Done(_))) {
        client.commit(None, false)?;
        return Ok(true);
    }
    client.abort()?;
    match written? {
        Written::Blocked { .. } => Err(SqlError::internal("a write of the node did not wait")),
        _ => Ok(false),
    }
}

/// What a node keeps while it is stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
pub enum Kept {
    /// What it counted of the tables, the functions and the databases.
    Counters = 1,
    /// What it counted of the statements.
    Statements = 2,
}

/// The most bytes of what is kept that go in a key.
const PIECE: usize = 256 * 1024;

/// Keeps something of a node in place of what it kept before.
///
/// # Errors
///
/// The range does not answer.
pub fn keep(
    cluster: &Rc<dyn Cluster>,
    root: &[u8],
    node: u64,
    what: Kept,
    bytes: &[u8],
) -> SqlResult<()> {
    let prefix = key(root, Part::Kept, Oid::INVALID, &[node, what as u64]);
    let before = all(cluster, &prefix)?.len();
    let mut pieces = bytes.chunks(PIECE);
    let mut puts = Vec::new();
    while let Some(piece) = pieces.next().map(Some).or((puts.len() < before).then_some(None)) {
        let place = (puts.len() as u64).to_be_bytes();
        puts.push(Put {
            key: [&prefix[..], &place].concat(),
            value: piece.map(<[u8]>::to_vec),
            wants: Wants::Any,
            mode: LockMode::Update,
        });
    }
    put_all(cluster, &puts).map(drop)
}

/// What a node kept, nothing if it never did.
///
/// # Errors
///
/// The range does not answer.
pub fn kept(cluster: &Rc<dyn Cluster>, root: &[u8], node: u64, what: Kept) -> SqlResult<Vec<u8>> {
    let pieces = all(cluster, &key(root, Part::Kept, Oid::INVALID, &[node, what as u64]))?;
    Ok(pieces.into_iter().flat_map(|(_, bytes)| bytes).collect())
}

fn encode(settings: &Settings) -> Vec<u8> {
    let mut e = Encoder::new();
    settings.iter().for_each(|(name, value)| {
        e.str(name).str(value);
    });
    e.finish()
}

fn decode(bytes: &[u8]) -> SqlResult<Settings> {
    let mut d = Decoder::new(bytes);
    let mut out = Settings::new();
    while d.remaining() > 0 {
        let mut text = || d.str().map(str::to_owned);
        match (text(), text()) {
            (Ok(name), Ok(value)) => out.push((name, value)),
            _ => return Err(SqlError::internal("the settings of the cluster cannot be read")),
        }
    }
    Ok(out)
}

/// The settings of the cluster, as they were left last.
///
/// # Errors
///
/// Their range does not answer.
pub fn settings(cluster: &Rc<dyn Cluster>, root: &[u8]) -> SqlResult<Settings> {
    let rows = all(cluster, &key(root, Part::Settings, Oid::INVALID, &[]))?;
    let own = rows.iter().find(|(rest, _)| rest.is_empty());
    own.map_or(Ok(Settings::new()), |(_, bytes)| decode(bytes))
}

/// What follows the key of the settings in that of the time zone, which `ALTER SYSTEM RESET ALL` does not take out.
const ZONE: u64 = 1;

/// The time zone the cluster was created with. The first node that asks gives its own, and it is the one of all of them
/// from then on, whatever their systems have.
///
/// # Errors
///
/// Its range does not answer.
pub fn zone(cluster: &Rc<dyn Cluster>, root: &[u8], own: &str) -> SqlResult<String> {
    let key = key(root, Part::Settings, Oid::INVALID, &[ZONE]);
    loop {
        if let Some((_, zone)) = all(cluster, &key)?.into_iter().next() {
            let unreadable = |_| SqlError::internal("the time zone of the cluster cannot be read");
            return String::from_utf8(zone).map_err(unreadable);
        }
        if put(cluster, key.clone(), Some(own.as_bytes().to_vec()), Wants::Absent)? {
            return Ok(own.to_owned());
        }
    }
}

/// Writes a setting of the cluster, or takes it out without a value; every one of them without a name. One that is written
/// again goes to the end.
///
/// # Errors
///
/// Their range does not answer.
pub fn alter_settings(
    cluster: &Rc<dyn Cluster>,
    root: &[u8],
    name: Option<&str>,
    value: Option<&str>,
) -> SqlResult<()> {
    let key = key(root, Part::Settings, Oid::INVALID, &[]);
    let end = [&key[..], &[0]].concat();
    loop {
        let (rows, _) = Client::new(cluster.clone()).latest((&key, &end), 1, false)?;
        let (wants, mut settings) = match rows.into_iter().next() {
            Some((_, row)) => (Wants::Name(row.name), decode(&row.bytes)?),
            None => (Wants::Absent, Settings::new()),
        };
        settings.retain(|(old, _)| name.is_some_and(|name| !old.eq_ignore_ascii_case(name)));
        if let (Some(name), Some(value)) = (name, value) {
            settings.push((name.to_owned(), value.to_owned()));
        }
        // Another session wrote one in between: it is not lost.
        if put(cluster, key.clone(), Some(encode(&settings)), wants)? {
            return Ok(());
        }
    }
}

/// Says that a node is there until a time, in microseconds since 2000, or that it goes. Whoever takes a lock in every
/// node goes on without one that does not answer only when its time is over.
///
/// # Errors
///
/// The range of the nodes does not answer.
pub fn appear(
    cluster: &Rc<dyn Cluster>,
    root: &[u8],
    node: u64,
    until: Option<i64>,
) -> SqlResult<()> {
    let key = key(root, Part::Node, Oid::INVALID, &[node]);
    let until = until.map(|at| at.to_be_bytes().to_vec());
    put(cluster, key, until, Wants::Any).map(drop)
}

/// The first of the nodes that say that they are there at a moment.
///
/// # Errors
///
/// The range of the nodes does not answer.
pub fn first_there(cluster: &Rc<dyn Cluster>, root: &[u8], now: i64) -> SqlResult<Option<u64>> {
    let start = key(root, Part::Node, Oid::INVALID, &[]);
    for (key, until) in all(cluster, &start)? {
        if number(&until)?.cast_signed() > now {
            return number(&key).map(Some);
        }
    }
    Ok(None)
}

/// Until when a node said that it is there.
///
/// # Errors
///
/// The range of the nodes does not answer.
pub fn there_until(cluster: &Rc<dyn Cluster>, root: &[u8], node: u64) -> SqlResult<Option<i64>> {
    let rows = all(cluster, &key(root, Part::Node, Oid::INVALID, &[node]))?;
    rows.first().map(|(_, bytes)| number(bytes).map(u64::cast_signed)).transpose()
}
