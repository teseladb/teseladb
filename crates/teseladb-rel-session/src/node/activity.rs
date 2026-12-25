//! Translated from utils/activity/backend_status.c and storage/ipc/procarray.c of the reference (see NOTICE): what a session
//! tells the others while it works, and who waits for the transactions of the others by what they tell. A session without
//! nodes tells nobody.

use std::rc::Rc;

use teseladb_hlc::Hlc;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::hooks::StatementContext;
use teseladb_rel_txn::stall::Whom;

use super::waits::while_so;
use super::{Activity, Answer, Ask, Command, PROGRESS, Peers, Progress, Slot, State, peers};
use crate::channel;

/// Where a session reads from while it does not know: before every mark.
pub const TAKING: Hlc = Hlc { physical: 0, logical: 0 };

/// `track_activity_query_size` when it is not set.
const QUERY_SIZE: i64 = 1024;

/// Changes what the session tells of itself.
pub fn note(s: &mut Session, change: impl FnOnce(&mut Activity)) {
    let Some(peers) = s.slot::<Slot>().0.clone() else { return };
    let Ok(channel) = channel::of(s) else { return };
    let mut change = Some(change);
    peers.note(channel.port().backend(), &mut |activity| {
        if let Some(change) = change.take() {
            change(activity);
        }
    });
}

/// The beginning of a text that has at most some bytes.
fn clip(text: &str, bytes: usize) -> &str {
    &text[..text.floor_char_boundary(bytes)]
}

/// Tells the state of the session, with its statement if it starts one: `pgstat_report_activity`.
pub(crate) fn report(s: &mut Session, state: State, query: Option<&str>) {
    if s.slot::<Slot>().0.is_none() {
        return;
    }
    if !s.guc.on("track_activities", true) {
        note(s, |a| {
            if a.state != State::Disabled {
                a.state = State::Disabled;
                (a.query, a.query_id, a.statement, a.changed) = Default::default();
            }
        });
        return;
    }
    let (now, statement) = (s.env().now(), s.env().statement_start());
    crate::stat::state(s, state, now);
    let size = s.guc.int("track_activity_query_size", QUERY_SIZE).max(1);
    let query = query.map(|q| clip(q, usize::try_from(size - 1).unwrap_or(0)).to_owned());
    let name = s.guc.get("application_name").unwrap_or_default().to_owned();
    let reads = state == State::Running || (state != State::Idle && crate::txn::keeps_snapshot(s));
    note(s, |a| {
        (a.state, a.changed, a.reads) = (state, now, reads);
        if a.application != name {
            a.application = name;
        }
        if state == State::Running {
            a.query_id = 0;
        }
        if let Some(query) = query {
            (a.query, a.statement) = (query, statement);
        }
    });
}

/// Tells the identifier of the query in course, unless it is already told: `pgstat_report_query_id`.
pub(crate) fn query_id(s: &mut Session, id: i64, force: bool) {
    if s.slot::<Slot>().0.is_none() || !s.guc.on("track_activities", true) {
        return;
    }
    note(s, |a| {
        if a.query_id == 0 || force {
            a.query_id = id;
        }
    });
}

/// Does something for a statement of this text: what it runs and who follows it look for it.
pub(crate) fn with_text<T>(
    s: &mut Session,
    text: &Rc<str>,
    run: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
    let before = s.slot::<StatementContext>().text.replace(text.clone());
    let result = run(s);
    s.slot::<StatementContext>().text = before;
    result
}

/// Tells the statement that starts.
pub(crate) fn running(s: &mut Session, query: &str) {
    s.slot::<StatementContext>().text = Some(Rc::from(query));
    report(s, State::Running, Some(query));
}

/// Tells that a transaction starts.
pub(crate) fn begin(s: &mut Session) {
    let start = s.env().transaction_start();
    note(s, |a| {
        a.transaction = start;
        a.transactions = a.transactions.wrapping_add(1);
    });
}

/// Tells that the transaction is going to take its first snapshot. One that begins within a statement has not said with its
/// state that it reads.
pub(crate) fn reads(s: &mut Session) {
    note(s, |a| (a.reads, a.reads_from) = (true, Some(TAKING)));
}

/// Tells the mark of that snapshot.
pub(crate) fn reads_from(s: &mut Session, mark: Hlc) {
    note(s, |a| a.reads_from = Some(mark));
}

/// Tells that the transaction ended.
pub(crate) fn end(s: &mut Session) {
    note(s, |a| {
        (a.transaction, a.xid, a.xmin, a.reads) = (0, 0, 0, false);
        (a.reads_from, a.progress) = (None, None);
    });
}

/// The commands that say how far they are, with the names that `pg_stat_get_progress_info` knows them by.
pub(crate) const COMMANDS: [(Command, &str); 6] = [
    (Command::Vacuum, "VACUUM"),
    (Command::Analyze, "ANALYZE"),
    (Command::Repack, "REPACK"),
    (Command::CreateIndex, "CREATE INDEX"),
    (Command::BaseBackup, "BASEBACKUP"),
    (Command::Copy, "COPY"),
];

/// Tells that a command starts to say how far it is: `pgstat_progress_start_command`.
pub(crate) fn progress_starts(s: &mut Session, command: Command, target: Oid) {
    if s.guc.on("track_activities", true) {
        let progress = Progress { command, target, values: [0; PROGRESS] };
        note(s, |a| a.progress = Some(progress));
    }
}

/// Tells some numbers of the command in course, by place.
pub(crate) fn progress(s: &mut Session, numbers: &[(usize, i64)]) {
    note(s, |a| {
        if let Some(progress) = &mut a.progress {
            numbers.iter().for_each(|(place, n)| progress.values[*place] = *n);
        }
    });
}

/// Tells that the command ended.
pub(crate) fn progress_ends(s: &mut Session) {
    note(s, |a| a.progress = None);
}

/// Every session, as it was the first time that the transaction asked: `pgstat_read_current_status`.
pub(crate) fn everyone(s: &mut Session) -> SqlResult<Rc<[Activity]>> {
    if let Some(all) = &crate::stat::of(s).read.sessions {
        return Ok(all.clone());
    }
    let all: Rc<[Activity]> = all(&peers(s)?)?.into();
    crate::stat::of(s).read.sessions = Some(all.clone());
    Ok(all)
}

/// One of them.
pub(crate) fn one(s: &mut Session, backend: i32) -> SqlResult<Option<Activity>> {
    Ok(everyone(s)?.iter().find(|a| a.backend == backend).cloned())
}

/// A session as it is now.
pub(crate) fn now_one(s: &mut Session, backend: i32) -> SqlResult<Option<Activity>> {
    for answer in peers(s)?.ask(&Ask::Activity(Some(backend)))? {
        if let Answer::Activity(mut found) = answer
            && let Some(found) = found.pop()
        {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// Every session of the cluster.
///
/// # Errors
///
/// The statement was cancelled, or a node did not answer.
pub fn all(peers: &Rc<dyn Peers>) -> SqlResult<Vec<Activity>> {
    let mut all = Vec::new();
    for answer in peers.ask(&Ask::Activity(None))? {
        match answer {
            Answer::Activity(of_it) => all.extend(of_it),
            other => return Err(SqlError::internal(format!("unexpected answer {other:?}"))),
        }
    }
    all.sort_unstable_by_key(|a| a.backend);
    Ok(all)
}

/// What some sessions run, for the log of the node: `pgstat_get_backend_current_activity`.
pub fn statements(peers: &dyn Peers, sessions: &[i32]) -> Vec<(i32, String)> {
    // Without an answer the log says that it is not known.
    let answers = peers.ask(&Ask::Activity(None)).unwrap_or_default();
    let told = |a| if let Answer::Activity(of_it) = a { of_it } else { Vec::new() };
    let all: Vec<Activity> = answers.into_iter().flat_map(told).collect();
    let text = |number: &i32| match all.iter().find(|a| a.backend == *number) {
        None => "<backend information not available>".to_owned(),
        Some(a) if a.query.is_empty() => "<command string not enabled>".to_owned(),
        Some(a) => a.query.clone(),
    };
    sessions.iter().map(|number| (*number, text(number))).collect()
}

/// Waits until the transactions there are now in a database that meet a condition end, or stop meeting it: as
/// `WaitForOlderSnapshots` does with the snapshots of the others.
///
/// # Errors
///
/// The statement was cancelled, or a node did not answer.
pub(crate) fn wait_for_those(
    s: &mut Session,
    database: Oid,
    meets: impl Fn(&Activity) -> bool,
) -> SqlResult<()> {
    let peers = peers(s)?;
    let me = channel::of(s)?.port().backend();
    let meets =
        |a: &Activity| a.backend != me && a.database == database && a.transaction != 0 && meets(a);
    let mut waits: Vec<(i32, u32)> =
        all(&peers)?.iter().filter(|a| meets(a)).map(|a| (a.backend, a.transactions)).collect();
    if waits.is_empty() {
        return Ok(());
    }
    let first = waits.clone();
    let mut still = |_: &mut Session| {
        let now = all(&peers)?;
        waits.retain(|w| now.iter().any(|a| (a.backend, a.transactions) == *w && meets(a)));
        Ok(!waits.is_empty())
    };
    while_so(s, Whom::Those(&|v| first.contains(&v.virtual_xid)), &mut still)
}
