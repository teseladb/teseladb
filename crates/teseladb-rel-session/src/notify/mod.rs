//! Translated from commands/async.c of the reference (see NOTICE): `LISTEN`, `UNLISTEN` and `NOTIFY`. What a transaction
//! notifies waits in the session until the transaction commits, and goes then through the [`Bus`] of the cluster, which is
//! where the queue in shared memory of the reference was.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{
    Attribute, Datum, FnCall, HashSet, Oid, PgFn, Row, Session, Severity, SqlError, SqlResult,
    TupleDesc, states,
};
use teseladb_rel_txn::xact::block;
use teseladb_sqlwire::rel::out;

use crate::{channel, encoding};

#[cfg(test)]
mod tests;

/// The bytes a name of the catalog has with its end: the name of a channel has less.
const NAME: usize = 64;
/// The bytes the payload of a notification does not get to.
const PAYLOAD_MAX: usize = 8192 - NAME - 128;

/// A notification, on its way or just come.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Notification {
    /// Its channel.
    pub channel: Rc<str>,
    /// What it says.
    pub payload: Rc<str>,
}

/// The notifications of the database of a session in the cluster. The order in which they come is the same for every
/// session, and is the one in which their transactions committed.
pub trait Bus {
    /// Gives the session what commits in a channel from now on, before the transaction that asks for it commits: nothing
    /// is lost between both.
    fn listen(&self, s: &mut Session, channel: &str) -> SqlResult<()>;
    /// Gives it no more of a channel.
    fn unlisten(&self, channel: &str);
    /// Writes notifications as a part of the transaction in course, which is about to commit: they come to who listens
    /// only if it does. It may write even in a transaction that only reads.
    fn publish(&self, s: &mut Session, notifications: &[Notification]) -> SqlResult<()>;
    /// The transaction committed, with what it published, or was undone.
    fn ended(&self, commit: bool);
    /// What came since the last time, each with the backend that sent it. What the session itself committed is there as
    /// soon as it commits.
    fn take(&self) -> SqlResult<Vec<(i32, Notification)>>;
    /// The part of the queue that is in use, from 0 to 1.
    fn usage(&self, s: &mut Session) -> SqlResult<f64>;
}

/// What a statement asked of a channel.
#[derive(Clone, Debug)]
enum Action {
    Listen(Rc<str>),
    Unlisten(Rc<str>),
    UnlistenAll,
}

/// What a level of the transaction left for the end.
#[derive(Default)]
struct Level {
    depth: usize,
    actions: Vec<Action>,
    events: Vec<Notification>,
    /// The same, to find one that is already there.
    seen: HashSet<Notification>,
}

impl Level {
    fn add(&mut self, n: Notification) {
        if self.seen.insert(n.clone()) {
            self.events.push(n);
        }
    }
}

/// Makes the notifications of a database for the session of a backend.
pub type Make = Rc<dyn Fn(Oid, i32) -> Rc<dyn Bus>>;

#[derive(Default)]
struct State {
    bus: Option<Rc<dyn Bus>>,
    /// What makes them, for a session that is made before it is in a database.
    make: Option<Make>,
    listening: BTreeSet<Rc<str>>,
    /// Whether the session ever listened: until it does, there is nothing to stop.
    ever: bool,
    /// Whether it listens to something.
    registered: bool,
    levels: Vec<Level>,
    /// What each channel will be when the transaction commits.
    staged: BTreeMap<Rc<str>, bool>,
    /// Those the bus was asked for in this transaction.
    asked: Vec<Rc<str>>,
    /// Whether the transaction is at its end, and what comes now has to be published on its own.
    ending: bool,
    /// Whether something was given to the bus or asked of it.
    published: bool,
}

impl State {
    fn has_pending(&self) -> bool {
        self.levels.iter().any(|l| !l.actions.is_empty() || !l.events.is_empty())
    }
}

/// Gives a session the notifications of its database.
pub fn attach(s: &mut Session, bus: Rc<dyn Bus>) {
    s.slot::<State>().bus = Some(bus);
}

/// Gives a session what makes the notifications of its database, the first time it uses them.
pub(crate) fn attach_later(s: &mut Session, make: Make) {
    s.slot::<State>().make = Some(make);
}

fn bus(s: &mut Session) -> SqlResult<Rc<dyn Bus>> {
    if let Some(bus) = &s.slot::<State>().bus {
        return Ok(bus.clone());
    }
    let make = s.slot::<State>().make.clone().filter(|_| s.database.is_valid());
    let make = make.ok_or_else(|| SqlError::internal("the session has no notifications"))?;
    let bus = make(s.database, pid(s));
    attach(s, bus.clone());
    Ok(bus)
}

fn trace(s: &mut Session, what: impl FnOnce() -> String) {
    if s.guc.on("trace_notify", false) {
        let state = states::SUCCESSFUL_COMPLETION;
        s.notice(SqlError::message(Severity::Debug(1), state, what()));
    }
}

/// The number of the backend; 0 for a session without a client.
fn pid(s: &mut Session) -> i32 {
    channel::of(s).map_or(0, |c| c.port().backend())
}

/// The level of the transaction in course.
fn level(s: &mut Session) -> &mut Level {
    let depth = s.txn().depth(s);
    let state = s.slot::<State>();
    if state.levels.last().is_none_or(|l| l.depth < depth) {
        state.levels.push(Level { depth, ..Level::default() });
    }
    let last = state.levels.len() - 1;
    &mut state.levels[last]
}

/// One more thing to do when the transaction ends, which may be already doing them.
fn again_at_end(s: &mut Session) {
    if std::mem::take(&mut s.slot::<State>().ending) {
        before_end(s, false);
    }
}

/// `NOTIFY`.
pub fn notify(s: &mut Session, channel: &str, payload: &str) -> SqlResult<()> {
    trace(s, || format!("Async_Notify({channel})"));
    let wrong = |what: &str| Err(SqlError::new(states::INVALID_PARAMETER_VALUE, what));
    if channel.is_empty() {
        return wrong("channel name cannot be empty");
    }
    if channel.len() >= NAME {
        return wrong("channel name too long");
    }
    if payload.len() >= PAYLOAD_MAX {
        return wrong("payload string too long");
    }
    level(s).add(Notification { channel: channel.into(), payload: payload.into() });
    again_at_end(s);
    Ok(())
}

fn ask(s: &mut Session, action: Action) {
    level(s).actions.push(action);
    again_at_end(s);
}

/// `LISTEN`.
pub fn listen(s: &mut Session, channel: &str) {
    let pid = pid(s);
    trace(s, || format!("Async_Listen({channel},{pid})"));
    ask(s, Action::Listen(channel.into()));
}

/// `UNLISTEN`, of one channel or of all.
pub fn unlisten(s: &mut Session, channel: Option<&str>) {
    let pid = pid(s);
    trace(s, || match channel {
        Some(channel) => format!("Async_Unlisten({channel},{pid})"),
        None => format!("Async_UnlistenAll({pid})"),
    });
    let state = s.slot::<State>();
    if !state.ever && state.levels.iter().all(|l| l.actions.is_empty()) {
        return;
    }
    ask(s, channel.map_or(Action::UnlistenAll, |c| Action::Unlisten(c.into())));
}

/// Leaves the notifications for the last thing the transaction does before it commits, or before it is prepared.
pub(crate) fn before_end(s: &mut Session, prepares: bool) {
    let publish = move |s: &mut Session, commit: bool| match (commit, prepares) {
        (false, _) => Ok(()),
        (true, true) if s.slot::<State>().has_pending() => Err(SqlError::unsupported(
            "cannot PREPARE a transaction that has executed LISTEN, UNLISTEN, or NOTIFY",
        )),
        (true, true) => Ok(()),
        (true, false) => publish(s),
    };
    s.txn().at_end(s, Box::new(publish));
}

fn publish(s: &mut Session) -> SqlResult<()> {
    let state = s.slot::<State>();
    state.ending = true;
    if !state.has_pending() {
        return Ok(());
    }
    state.published = true;
    let levels = std::mem::take(&mut state.levels);
    trace(s, || "PreCommit_Notify".to_owned());
    let bus = bus(s)?;
    for action in levels.iter().flat_map(|l| &l.actions) {
        let state = s.slot::<State>();
        match action {
            Action::Listen(c) => {
                state.ever = true;
                if !std::mem::replace(&mut state.registered, true) {
                    let pid = pid(s);
                    trace(s, || format!("BecomeRegisteredListener({pid})"));
                }
                let state = s.slot::<State>();
                state.staged.insert(c.clone(), true);
                if !state.listening.contains(c) && !state.asked.contains(c) {
                    // It is noted before, so that it is taken back whatever happens.
                    state.asked.push(c.clone());
                    bus.listen(s, c)?;
                }
            }
            Action::Unlisten(c) => {
                if state.listening.contains(c) || state.asked.contains(c) {
                    state.staged.insert(c.clone(), false);
                }
            }
            Action::UnlistenAll => {
                let all = state.listening.iter().chain(&state.asked);
                let all: Vec<_> = all.map(|c| (c.clone(), false)).collect();
                state.staged.extend(all);
            }
        }
    }
    let mut events = Vec::new();
    levels.into_iter().for_each(|l| events.extend(l.events));
    if events.is_empty() { Ok(()) } else { bus.publish(s, &events) }
}

/// The transaction committed, or was undone.
pub(crate) fn ended(s: &mut Session, commit: bool) {
    if commit && std::mem::take(&mut s.slot::<State>().published) {
        trace(s, || "AtCommit_Notify".to_owned());
    }
    let state = s.slot::<State>();
    state.levels.clear();
    (state.ending, state.published) = (false, false);
    let (staged, asked) = (std::mem::take(&mut state.staged), std::mem::take(&mut state.asked));
    let Some(bus) = state.bus.clone() else { return };
    bus.ended(commit);
    if !commit {
        asked.iter().for_each(|c| bus.unlisten(c));
        state.registered = !state.listening.is_empty();
        return;
    }
    for (channel, listens) in staged {
        if listens {
            state.listening.insert(channel);
        } else {
            state.listening.remove(&channel);
            bus.unlisten(&channel);
        }
    }
    state.registered = !state.listening.is_empty();
}

/// A transaction inside another ended, which was at a depth.
pub(crate) fn sub_ended(s: &mut Session, commit: bool, depth: usize) {
    let levels = &mut s.slot::<State>().levels;
    while let Some(mut child) = levels.pop_if(|l| l.depth >= depth) {
        if !commit {
            continue;
        }
        child.depth = depth - 1;
        match levels.last_mut() {
            Some(parent) if parent.depth >= depth - 1 => {
                parent.actions.append(&mut child.actions);
                child.events.into_iter().for_each(|n| parent.add(n));
            }
            _ => {
                levels.push(child);
                return;
            }
        }
    }
}

/// Tells the client of what came, unless the session is in a transaction: then it waits for its end.
pub fn deliver(s: &mut Session) -> SqlResult<()> {
    if s.slot::<State>().listening.is_empty() || block::is_transaction_or_transaction_block(s) {
        return Ok(());
    }
    let channel = channel::of(s)?;
    for (backend, n) in bus(s)?.take()? {
        if !s.slot::<State>().listening.contains(&n.channel) {
            continue;
        }
        let encoding = channel.encoding();
        let name = encoding::to_client(s, &encoding, &n.channel)?.into_owned();
        let payload = encoding::to_client(s, &encoding, &n.payload)?.into_owned();
        channel.write(s, |out| out::notification(out, backend, &name, &payload))?;
    }
    Ok(())
}

/// The same while the session waits for its client: the server calls it when the bus has something new.
pub fn deliver_now(s: &mut Session) -> SqlResult<()> {
    deliver(s)?;
    channel::of(s)?.flush(s)
}

/// The functions, by `prosrc`.
pub const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_notify", pg_notify),
    ("pg_listening_channels", listening_channels),
    ("pg_notification_queue_usage", queue_usage),
];

fn pg_notify(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let text = |n: usize| match &call.args[n] {
        Some(value) => value.as_str().map(str::to_owned),
        None => Ok(String::new()),
    };
    let (channel, payload) = (text(0)?, text(1)?);
    notify(s, &channel, &payload)?;
    Ok(Some(Datum::text("")))
}

fn listening_channels(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let channels = s.slot::<State>().listening.iter();
    call.state.set.rows = Some(channels.map(|c| Row(vec![Some(Datum::text(&**c))])).collect());
    let column = Attribute::new("pg_listening_channels", pg_type::TEXTOID, -1, Oid::INVALID);
    call.state.set.desc = Some(Rc::new(TupleDesc::new(vec![column])));
    Ok(None)
}

fn queue_usage(s: &mut Session, _: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some(Datum::Float8(bus(s)?.usage(s)?)))
}
