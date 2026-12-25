//! Translated from replication/logical/launcher.c of the reference (see NOTICE): what the workers of the subscriptions do,
//! `pg_stat_get_subscription`.

use teseladb_rel_core::{Datum, FnCall, Oid, PgFn, Row, Session};

use crate::logical::workers::{Applying, Work};
use crate::logical::{Value, rows, some_lsn, some_time};
use crate::node::{activity, peers};

pub(crate) const FUNCTIONS: &[(&str, PgFn)] = &[("pg_stat_get_subscription", all)];

fn all(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let given = call.args.first().and_then(Option::as_ref);
    let id = given.map(Datum::as_oid).transpose()?.unwrap_or(Oid::INVALID);
    let peers = peers(s)?;
    let mut out = Vec::new();
    for session in activity::all(&peers)? {
        let Some(of) = session.applying else { continue };
        if id.is_valid() && of.subscription != id {
            continue;
        }
        out.push(shown(session.backend, &of));
        // The reference tells the first worker of the one that is asked for.
        if id.is_valid() {
            break;
        }
    }
    rows(call, out)
}

fn shown(backend: i32, of: &Applying) -> Row {
    let (table, what) = match of.work {
        Work::Apply => (None, "apply"),
        Work::Table(table) => (Some(Datum::Oid(table)), "table synchronization"),
        Work::Sequences => (None, "sequence synchronization"),
    };
    Row(vec![
        Some(Datum::Oid(of.subscription)),
        table,
        Some(Datum::Int4(backend)),
        // No worker applies a part of what another one receives.
        None,
        some_lsn(of.last),
        some_time(of.sent),
        some_time(of.received),
        some_lsn(of.reply),
        some_time(of.replied),
        Some(Datum::text(what)),
    ])
}
