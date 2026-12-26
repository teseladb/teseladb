//! What the nodes ask and answer, as bytes.

use core::net::{IpAddr, SocketAddr};

use teseladb_hlc::Hlc;
use teseladb_rel_core::Oid;
use teseladb_rel_core::services::Isolation;
use teseladb_rel_ext::stat_statements::{Reset, Statements, Which};
use teseladb_rel_txn::snapshot::Exported;
use teseladb_rel_txn::xid::table::XidReport;
use teseladb_sqlwire::rel::cancel::{BackendId, CancelKey};
use teseladb_types::{DecodeError, Decoder, Encoder};

use super::activity::COMMANDS;
use super::lock_message::{
    get_ask, get_blocked, get_lock, get_view, put_ask, put_blocked, put_lock, put_view,
};
use super::lock_message::{get_blockers, put_blockers};
use super::{
    Activity, Answer, Applying, Ask, Encryption, Kind, PROGRESS, Progress, Sending, Stage, State,
    Work,
};
use crate::channel::Stop;
use crate::crew::Terms;
use crate::start::Of;
use crate::stat::table;

pub(crate) type Decoded<T> = Result<T, DecodeError>;

pub(crate) fn bad<T>(d: &Decoder<'_>) -> Decoded<T> {
    Err(DecodeError::InvalidValue { offset: d.position() })
}

fn put_mark(e: &mut Encoder, at: Hlc) {
    e.u64(at.physical).u32(at.logical);
}

fn get_mark(d: &mut Decoder<'_>) -> Decoded<Hlc> {
    Ok(Hlc { physical: d.u64()?, logical: d.u32()? })
}

pub(super) fn put_i32(e: &mut Encoder, n: i32) {
    e.u32(n.cast_unsigned());
}

pub(super) fn get_i32(d: &mut Decoder<'_>) -> Decoded<i32> {
    Ok(d.u32()?.cast_signed())
}

/// How many things follow, each of at least `size` bytes.
fn get_count(d: &mut Decoder<'_>, size: usize) -> Decoded<usize> {
    let n = d.var()?;
    match usize::try_from(n) {
        Ok(n) if n <= d.remaining() / size => Ok(n),
        _ => bad(d),
    }
}

/// Things of at least `size` bytes, after how many they are.
pub(crate) fn get_all<T>(
    d: &mut Decoder<'_>,
    size: usize,
    one: impl Fn(&mut Decoder<'_>) -> Decoded<T>,
) -> Decoded<Vec<T>> {
    let n = get_count(d, size)?;
    (0..n).map(|_| one(d)).collect()
}

impl Ask {
    /// Its bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut e = Encoder::new();
        match self {
            Ask::Cancel(key) => {
                put_i32(e.u8(1), key.backend.0);
                e.bytes(&key.secret);
            }
            Ask::Stop(backend, why) => {
                put_i32(e.u8(2), *backend);
                e.u8(*why as u8);
            }
            Ask::Running(at) => put_mark(e.u8(3), *at),
            Ask::Exported(name) => {
                e.u8(4).str(name);
            }
            Ask::Changing(database, version) => {
                e.u8(5).u32(database.0).u64(*version);
            }
            Ask::Changed(database, version) => {
                e.u8(26).u32(database.0).u64(*version);
            }
            Ask::Told(node) => {
                e.u8(25).u64(*node);
            }
            Ask::Notified(database, at) => {
                e.u8(6).u32(database.0).u64(*at);
            }
            Ask::Listening(database) => {
                e.u8(9).u32(database.0);
            }
            Ask::Count(of) => {
                let (kind, oid) = match of {
                    Of::Role(oid) => (0, oid),
                    Of::Database(oid) => (1, oid),
                };
                e.u8(7).u8(kind).u32(oid.0);
            }
            Ask::Activity(backend) => {
                put_i32(e.u8(8).bool(backend.is_some()), backend.unwrap_or(0));
            }
            Ask::Lock(ask) => put_ask(e.u8(10), ask),
            Ask::Locks => {
                e.u8(11);
            }
            Ask::Strong => {
                e.u8(12);
            }
            Ask::Waits => {
                e.u8(13);
            }
            Ask::Ended(xid, at) => put_mark(e.u8(14).u64(*xid), *at),
            Ask::Reload => {
                e.u8(15);
            }
            Ask::Stats(ask) => table::put_ask(e.u8(16), ask),
            Ask::Statements(reset) => {
                e.u8(20).bool(reset.is_some());
                if let Some(r) = reset {
                    e.u32(r.which.user.0).u32(r.which.database.0).i64(r.which.query);
                    e.bool(r.only_ends).i64(r.at).bool(r.all);
                }
            }
            Ask::Clock => {
                e.u8(17);
            }
            Ask::LastCommit => {
                e.u8(18);
            }
            Ask::Subscriptions(at_once) => {
                e.u8(19).u32(at_once.0);
            }
            Ask::Watch(whom) => put_blockers(e.u8(21), whom),
            Ask::Over(whom) => put_blockers(e.u8(22), whom),
            Ask::Hire(terms, count) => {
                terms.put(e.u8(23).var(*count as u64));
            }
            Ask::Boxes { from: (node, shard), at: (lane, piece), bytes } => {
                e.u8(24).u64(*node).u32(*shard).u64(*lane).u64(*piece).bytes(bytes);
            }
        }
        e.finish()
    }

    /// Reads what [`Ask::encode`] wrote.
    ///
    /// # Errors
    ///
    /// The bytes are not of a question this node knows.
    pub fn decode(bytes: &[u8]) -> Decoded<Ask> {
        let mut d = Decoder::new(bytes);
        let ask = match d.u8()? {
            1 => {
                let backend = BackendId(get_i32(&mut d)?);
                Ask::Cancel(CancelKey { backend, secret: d.bytes()?.to_vec() })
            }
            2 => {
                let backend = get_i32(&mut d)?;
                let stops = [Stop::Cancel, Stop::ClientGone, Stop::Terminate];
                let code = d.u8()?;
                match stops.into_iter().find(|s| *s as u8 == code) {
                    Some(why) => Ask::Stop(backend, why),
                    None => return bad(&d),
                }
            }
            3 => Ask::Running(get_mark(&mut d)?),
            4 => Ask::Exported(d.str()?.to_owned()),
            5 => Ask::Changing(Oid(d.u32()?), d.u64()?),
            6 => Ask::Notified(Oid(d.u32()?), d.u64()?),
            9 => Ask::Listening(Oid(d.u32()?)),
            7 => match d.u8()? {
                0 => Ask::Count(Of::Role(Oid(d.u32()?))),
                1 => Ask::Count(Of::Database(Oid(d.u32()?))),
                _ => return bad(&d),
            },
            8 => {
                let one = d.bool()?;
                let backend = get_i32(&mut d)?;
                Ask::Activity(one.then_some(backend))
            }
            10 => Ask::Lock(get_ask(&mut d)?),
            11 => Ask::Locks,
            12 => Ask::Strong,
            13 => Ask::Waits,
            14 => Ask::Ended(d.u64()?, get_mark(&mut d)?),
            15 => Ask::Reload,
            16 => Ask::Stats(table::get_ask(&mut d)?),
            17 => Ask::Clock,
            18 => Ask::LastCommit,
            19 => Ask::Subscriptions(Oid(d.u32()?)),
            20 if d.bool()? => {
                let (user, database) = (Oid(d.u32()?), Oid(d.u32()?));
                let which = Which { user, database, query: d.i64()? };
                let (only_ends, at, all) = (d.bool()?, d.i64()?, d.bool()?);
                Ask::Statements(Some(Reset { which, only_ends, at, all }))
            }
            20 => Ask::Statements(None),
            21 => Ask::Watch(get_blockers(&mut d)?),
            22 => Ask::Over(get_blockers(&mut d)?),
            23 => {
                let count = usize::try_from(d.var()?).or_else(|_| bad(&d))?;
                Ask::Hire(Terms::get(&mut d)?, count)
            }
            24 => Ask::Boxes {
                from: (d.u64()?, d.u32()?),
                at: (d.u64()?, d.u64()?),
                bytes: d.bytes()?.to_vec(),
            },
            25 => Ask::Told(d.u64()?),
            26 => Ask::Changed(Oid(d.u32()?), d.u64()?),
            _ => return bad(&d),
        };
        d.finish()?;
        Ok(ask)
    }
}

fn put_exported(e: &mut Encoder, x: &Exported) {
    put_mark(e, x.at);
    e.u32(x.database.0).u8(x.isolation as u8).bool(x.read_only);
}

fn get_exported(d: &mut Decoder<'_>) -> Decoded<Exported> {
    let (at, database, code) = (get_mark(d)?, Oid(d.u32()?), d.u8()?);
    let levels = [
        Isolation::ReadUncommitted,
        Isolation::ReadCommitted,
        Isolation::RepeatableRead,
        Isolation::Serializable,
    ];
    let Some(isolation) = levels.into_iter().find(|l| *l as u8 == code) else { return bad(d) };
    Ok(Exported { at, database, isolation, read_only: d.bool()? })
}

fn put_address(e: &mut Encoder, address: Option<SocketAddr>) {
    match address {
        None => e.u8(0),
        Some(SocketAddr::V4(a)) => e.u8(4).raw(&a.ip().octets()).u16(a.port()),
        Some(SocketAddr::V6(a)) => e.u8(6).raw(&a.ip().octets()).u16(a.port()),
    };
}

fn get_address(d: &mut Decoder<'_>) -> Decoded<Option<SocketAddr>> {
    fn octets<const N: usize>(d: &mut Decoder<'_>) -> Decoded<[u8; N]> {
        let mut out = [0; N];
        out.copy_from_slice(d.raw(N)?);
        Ok(out)
    }
    let ip = match d.u8()? {
        0 => return Ok(None),
        4 => IpAddr::from(octets::<4>(d)?),
        6 => IpAddr::from(octets::<16>(d)?),
        _ => return bad(d),
    };
    Ok(Some(SocketAddr::new(ip, d.u16()?)))
}

fn put_activity(e: &mut Encoder, a: &Activity) {
    put_i32(e, a.backend);
    e.u32(a.database.0).u32(a.user.0).str(&a.application).u8(a.state as u8).str(&a.query);
    e.i64(a.query_id).bool(a.wait.is_some());
    if let Some((kind, name)) = &a.wait {
        e.str(kind).str(name);
    }
    e.i64(a.started).i64(a.transaction).i64(a.statement).i64(a.changed);
    put_address(e, a.address);
    e.bool(a.encryption.is_some());
    if let Some(x) = &a.encryption {
        put_i32(e.str(&x.version).str(&x.cipher), x.bits);
        x.client.iter().for_each(|part| {
            e.str(part);
        });
    }
    e.u64(a.xid).u64(a.xmin).u32(a.transactions).bool(a.reads).u8(a.kind as u8);
    put_i32(e, a.leader);
    e.bool(a.reads_from.is_some());
    if let Some(mark) = a.reads_from {
        put_mark(e, mark);
    }
    e.bool(a.progress.is_some());
    if let Some(p) = &a.progress {
        e.u8(p.command as u8).u32(p.target.0);
        p.values.iter().for_each(|n| {
            e.i64(*n);
        });
    }
    e.bool(a.sending.is_some());
    if let Some(now) = &a.sending {
        e.u8(now.stage as u8).u64(now.sent).i64(now.replied);
        now.at.iter().for_each(|at| {
            e.u64(*at);
        });
        now.lags.iter().for_each(|lag| {
            e.i64(lag.unwrap_or(-1));
        });
    }
    e.bool(a.applying.is_some());
    if let Some(now) = &a.applying {
        put_applying(e, now);
    }
}

fn put_applying(e: &mut Encoder, now: &Applying) {
    let (work, relation) = match now.work {
        Work::Apply => (0, Oid::INVALID),
        Work::Table(relation) => (1, relation),
        Work::Sequences => (2, Oid::INVALID),
    };
    e.u32(now.subscription.0).u8(work).u32(relation.0).u64(now.last).u64(now.reply);
    [now.sent, now.received, now.replied].into_iter().for_each(|time| {
        e.u64(time.cast_unsigned());
    });
    e.u8(now.state).u64(now.at);
}

fn get_applying(d: &mut Decoder<'_>) -> Decoded<Applying> {
    let (subscription, work, relation) = (Oid(d.u32()?), d.u8()?, Oid(d.u32()?));
    let work = match work {
        0 => Work::Apply,
        1 => Work::Table(relation),
        2 => Work::Sequences,
        _ => return bad(d),
    };
    let (last, reply) = (d.u64()?, d.u64()?);
    let mut time = || d.u64().map(u64::cast_signed);
    let (sent, received, replied) = (time()?, time()?, time()?);
    let (state, at) = (d.u8()?, d.u64()?);
    Ok(Applying { subscription, work, last, sent, received, reply, replied, state, at })
}

fn get_sending(d: &mut Decoder<'_>) -> Decoded<Sending> {
    let code = d.u8()?;
    let stages = [Stage::Startup, Stage::Catchup, Stage::Streaming];
    let Some(stage) = stages.into_iter().find(|s| *s as u8 == code) else { return bad(d) };
    let (sent, replied) = (d.u64()?, d.i64()?);
    let (mut at, mut lags) = ([0; 3], [None; 3]);
    for at in &mut at {
        *at = d.u64()?;
    }
    for lag in &mut lags {
        *lag = Some(d.i64()?).filter(|lag| *lag >= 0);
    }
    Ok(Sending { stage, sent, at, lags, replied })
}

fn get_progress(d: &mut Decoder<'_>) -> Decoded<Progress> {
    let code = d.u8()?;
    let Some((command, _)) = COMMANDS.into_iter().find(|(c, _)| *c as u8 == code) else {
        return bad(d);
    };
    let (target, mut values) = (Oid(d.u32()?), [0; PROGRESS]);
    for n in &mut values {
        *n = d.i64()?;
    }
    Ok(Progress { command, target, values })
}

fn get_activity(d: &mut Decoder<'_>) -> Decoded<Activity> {
    let text = |d: &mut Decoder<'_>| d.str().map(str::to_owned);
    let backend = get_i32(d)?;
    let (database, user, application) = (Oid(d.u32()?), Oid(d.u32()?), text(d)?);
    let states = [
        State::Starting,
        State::Idle,
        State::Running,
        State::IdleInTransaction,
        State::FastPath,
        State::IdleInTransactionAborted,
        State::Disabled,
    ];
    let code = d.u8()?;
    let Some(state) = states.into_iter().find(|s| *s as u8 == code) else { return bad(d) };
    let (query, query_id) = (text(d)?, d.i64()?);
    let wait = if d.bool()? { Some((text(d)?, text(d)?)) } else { None };
    let (started, transaction, statement, changed) = (d.i64()?, d.i64()?, d.i64()?, d.i64()?);
    let address = get_address(d)?;
    let encryption = match d.bool()? {
        true => Some(Encryption {
            version: text(d)?,
            cipher: text(d)?,
            bits: get_i32(d)?,
            client: [text(d)?, text(d)?, text(d)?],
        }),
        false => None,
    };
    let (xid, xmin, transactions) = (d.u64()?, d.u64()?, d.u32()?);
    let (reads, code) = (d.bool()?, d.u8()?);
    let kinds = [Kind::Client, Kind::Sender, Kind::Applier, Kind::Parallel];
    let Some(kind) = kinds.into_iter().find(|k| *k as u8 == code) else { return bad(d) };
    let leader = get_i32(d)?;
    let reads_from = if d.bool()? { Some(get_mark(d)?) } else { None };
    let progress = if d.bool()? { Some(get_progress(d)?) } else { None };
    let sending = if d.bool()? { Some(get_sending(d)?) } else { None };
    let applying = if d.bool()? { Some(get_applying(d)?) } else { None };
    Ok(Activity {
        backend,
        database,
        user,
        application,
        state,
        query,
        query_id,
        wait,
        started,
        transaction,
        statement,
        changed,
        address,
        encryption,
        xid,
        xmin,
        transactions,
        reads,
        reads_from,
        kind,
        leader,
        progress,
        sending,
        applying,
        counted: Vec::new(),
        statements: None,
        meter: None,
    })
}

impl Answer {
    /// Its bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut e = Encoder::new();
        match self {
            Answer::Found(found) => {
                e.u8(1).bool(*found);
            }
            Answer::Running(r) => {
                e.u8(2).u64(r.completed).var(r.running.len() as u64);
                r.running.iter().for_each(|x| {
                    e.u64(*x);
                });
                e.var(r.free.len() as u64);
                r.free.iter().for_each(|x| {
                    e.u64(x.start).u64(x.end);
                });
            }
            Answer::Exported(x) => {
                e.u8(3).bool(x.is_some());
                if let Some(x) = x {
                    put_exported(&mut e, x);
                }
            }
            Answer::Count(n) => {
                e.u8(4).i64(*n);
            }
            Answer::Listening(reader) => {
                let (at, backend) = reader.unwrap_or_default();
                put_i32(e.u8(6).bool(reader.is_some()).u64(at), backend);
            }
            Answer::Activity(all) => {
                e.u8(5).var(all.len() as u64);
                all.iter().for_each(|a| put_activity(&mut e, a));
            }
            Answer::Blocked(all) => {
                e.u8(7).var(all.len() as u64);
                all.iter().for_each(|b| put_blocked(&mut e, b));
            }
            Answer::Locks(all) => {
                e.u8(8).var(all.len() as u64);
                all.iter().for_each(|l| put_lock(&mut e, l));
            }
            Answer::Strong(all) => {
                e.u8(9).var(all.len() as u64);
                all.iter().for_each(|a| put_ask(&mut e, a));
            }
            Answer::Waits(all) => {
                e.u8(10).var(all.len() as u64);
                all.iter().for_each(|v| put_view(&mut e, v));
            }
            Answer::Stats(counted) => table::put_counted(e.u8(11), counted),
            Answer::Statements(table) => {
                e.u8(14).bytes(&table.encode());
            }
            Answer::Clock(at) => put_mark(e.u8(12), *at),
            Answer::Told(hears, changes) => {
                e.u8(16).bool(*hears).var(changes.len() as u64);
                changes.iter().for_each(|(database, version)| {
                    e.u32(database.0).u64(*version);
                });
            }
            Answer::LastCommit(last) => {
                e.u8(13).bool(last.is_some());
                if let Some((xid, at)) = last {
                    put_mark(e.u64(*xid), *at);
                }
            }
            Answer::Boxes(all) => {
                e.u8(15).var(all.len() as u64);
                all.iter().for_each(|number| {
                    e.u64(*number);
                });
            }
        }
        e.finish()
    }

    /// Reads what [`Answer::encode`] wrote.
    ///
    /// # Errors
    ///
    /// The bytes are not of an answer.
    pub fn decode(bytes: &[u8]) -> Decoded<Answer> {
        let mut d = Decoder::new(bytes);
        let answer = match d.u8()? {
            1 => Answer::Found(d.bool()?),
            2 => {
                let completed = d.u64()?;
                let n = get_count(&mut d, 8)?;
                let running = (0..n).map(|_| d.u64()).collect::<Decoded<_>>()?;
                let n = get_count(&mut d, 16)?;
                let free = (0..n).map(|_| Ok(d.u64()?..d.u64()?)).collect::<Decoded<_>>()?;
                Answer::Running(XidReport { running, free, completed })
            }
            3 if d.bool()? => Answer::Exported(Some(get_exported(&mut d)?)),
            3 => Answer::Exported(None),
            4 => Answer::Count(d.i64()?),
            6 => {
                let (one, reader) = (d.bool()?, (d.u64()?, get_i32(&mut d)?));
                Answer::Listening(one.then_some(reader))
            }
            5 => {
                let n = get_count(&mut d, 66)?;
                let all = (0..n).map(|_| get_activity(&mut d)).collect::<Decoded<_>>()?;
                Answer::Activity(all)
            }
            7 => Answer::Blocked(get_all(&mut d, 10, get_blocked)?),
            8 => Answer::Locks(get_all(&mut d, 14, get_lock)?),
            9 => Answer::Strong(get_all(&mut d, 9, get_ask)?),
            10 => Answer::Waits(get_all(&mut d, 23, get_view)?),
            11 => Answer::Stats(table::get_counted(&mut d)?),
            14 => Answer::Statements(Statements::decode(d.bytes()?)?),
            12 => Answer::Clock(get_mark(&mut d)?),
            13 if d.bool()? => Answer::LastCommit(Some((d.u64()?, get_mark(&mut d)?))),
            13 => Answer::LastCommit(None),
            15 => Answer::Boxes(get_all(&mut d, 8, |d| d.u64())?),
            16 => {
                let hears = d.bool()?;
                Answer::Told(hears, get_all(&mut d, 12, |d| Ok((Oid(d.u32()?), d.u64()?)))?)
            }
            _ => return bad(&d),
        };
        d.finish()?;
        Ok(answer)
    }
}
