//! How far each connection of replication is: `pg_stat_get_wal_senders`.

use teseladb_rel_catalog::acl::has_privs_of_role;
use teseladb_rel_core::ids::pg_authid;
use teseladb_rel_core::{Datum, FnCall, Oid, PgFn, Row, Session};
use teseladb_rel_types::datetime::Interval;

use crate::logical::{Lsn, Value, rows, some_lsn, some_time};
use crate::node::{Answer, Ask, activity, peers};

pub(crate) const FUNCTIONS: &[(&str, PgFn)] = &[("pg_stat_get_wal_senders", all)];

/// What a sender does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Stage {
    /// It waits for a command.
    #[default]
    Startup = 0,
    /// It sends what was there before.
    Catchup = 1,
    /// It sends what there is as it comes.
    Streaming = 2,
}

/// How far a connection of replication is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sending {
    /// What it does.
    pub stage: Stage,
    /// Up to where it sent.
    pub sent: Lsn,
    /// Up to where the client wrote, kept and replayed it.
    pub at: [Lsn; 3],
    /// How long it took to do each, in microseconds.
    pub lags: [Option<i64>; 3],
    /// When the client said so, by its clock.
    pub replied: i64,
}

/// Says how far the session is.
pub(crate) fn set(s: &mut Session, sending: Option<Sending>) {
    activity::note(s, |a| a.sending = sending);
}

/// Changes what it says.
pub(super) fn change(s: &mut Session, with: impl FnOnce(&mut Sending)) {
    activity::note(s, |a| with(a.sending.get_or_insert_default()));
}

fn all(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let user = s.user;
    let sees = has_privs_of_role(s, user, Oid(pg_authid::ROLE_PG_READ_ALL_STATS as u32))?;
    let mut out = Vec::new();
    for answer in peers(s)?.ask(&Ask::Activity(None))? {
        let Answer::Activity(sessions) = answer else { continue };
        for (backend, now) in sessions.into_iter().filter_map(|a| Some((a.backend, a.sending?))) {
            let mut row = vec![Some(Datum::Int4(backend))];
            if sees {
                row.extend(shown(&now));
            }
            row.resize(12, None);
            out.push(Row(row));
        }
    }
    rows(call, out)
}

fn shown(now: &Sending) -> Vec<Option<Datum>> {
    let stage = match now.stage {
        Stage::Startup => "startup",
        Stage::Catchup => "catchup",
        Stage::Streaming => "streaming",
    };
    let mut row = vec![Some(Datum::text(stage)), some_lsn(now.sent)];
    row.extend(now.at.map(some_lsn));
    row.extend(
        now.lags.map(|lag| lag.map(|time| Datum::from(Interval { time, days: 0, months: 0 }))),
    );
    // Nobody waits for a client before a transaction ends.
    row.extend([Some(Datum::Int4(0)), Some(Datum::text("async")), some_time(now.replied)]);
    row
}
