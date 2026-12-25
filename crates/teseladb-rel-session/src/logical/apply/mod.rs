//! Translated from replication/logical/worker.c of the reference (see NOTICE): a session without a client that applies here
//! what another server publishes for a subscription.
//!
//! What is committed here is already kept, so that the publisher is told of it at once. The transactions come whole: the
//! subscription does not ask for those in course.

mod changes;
mod conflict;
pub mod launcher;
mod relation;
mod rows;
mod sequences;
pub(super) mod status;
mod stream;
mod tables;

use teseladb_rel_catalog::acl::{is_superuser, role_name};
use teseladb_rel_catalog::forms::PgSubscription;
use teseladb_rel_catalog::lock;
use teseladb_rel_catalog::lsyscache::get_rel_name;
use teseladb_rel_core::ids::pg_subscription::{
    LOGICALREP_TWOPHASE_STATE_ENABLED, LOGICALREP_TWOPHASE_STATE_PENDING,
};
use teseladb_rel_core::{Oid, Session, Severity, SqlError, SqlResult, states};

use super::subscription::publisher::Publisher;
use super::workers::{self, Applying, Job, Work};
use super::{Lsn, node, not_now, origin, subscription};
use crate::guc::{self, Action, Change, Context as Who, Source};
use crate::node::{Kind, activity};
use crate::{channel, dispatch, stat};
use changes::Context;
use relation::Tables;
use stream::Feedback;

/// Why a worker stops what it does.
#[derive(Debug)]
enum Halt {
    /// It ends well.
    Exit,
    /// It failed.
    Error(SqlError),
}

impl From<SqlError> for Halt {
    fn from(e: SqlError) -> Halt {
        Halt::Error(e)
    }
}

type Step<T> = Result<T, Halt>;

/// The places of the errors among what is counted of a subscription, where the first one is when it was last reset.
#[derive(Clone, Copy)]
enum Failed {
    Apply = 1,
    Sequences = 2,
    Table = 3,
}

/// A worker, with the subscription as it last read it.
struct Worker {
    work: Work,
    of: PgSubscription,
    conninfo: String,
    owner_is_superuser: bool,
    /// The version of the catalogs the subscription was read with.
    version: u64,
    tables: Tables,
    /// The origin of its transactions.
    origin: Oid,
    context: Context,
    /// Where the transaction that comes is committed there.
    final_lsn: Lsn,
    /// Whether a transaction is coming.
    in_transaction: bool,
    /// The transaction whose changes are not applied.
    skipping: Option<Lsn>,
    /// Whether the transaction that comes is already prepared here.
    is_prepared: bool,
    feedback: Feedback,
    syncing: tables::Syncing,
}

fn log(s: &mut Session, text: impl Into<String>) {
    s.notice(SqlError::message(Severity::Log, states::SUCCESSFUL_COMPLETION, text));
}

fn setting(s: &mut Session, name: &str, value: Option<&str>, of: (Who, Source)) -> SqlResult<()> {
    let (context, source) = of;
    guc::set(s, Change { name, value, context, source, action: Action::Set }, true)?;
    Ok(())
}

/// Makes the session one of the database, as the owner of the subscription.
fn enter(s: &mut Session, job: &Job) -> SqlResult<()> {
    (s.database, s.user, s.session_user) = (job.database, job.owner, job.owner);
    let now = s.env().now();
    activity::note(s, |a| {
        (a.database, a.user, a.kind, a.started) = (job.database, job.owner, Kind::Applier, now);
        let of = Applying { subscription: job.subscription, work: job.work, ..Applying::default() };
        a.applying.get_or_insert(of);
    });
    dispatch::in_transaction(s, |s| {
        let name = role_name(s, job.owner)?;
        guc::start(s, &name, &[])
    })?;
    let forced = (Who::Suset, Source::Override);
    setting(s, "session_replication_role", Some("replica"), forced)?;
    setting(s, "search_path", Some(""), forced)
}

/// The parameters that the subscription chooses.
fn use_settings(s: &mut Session, of: &PgSubscription) -> SqlResult<()> {
    let forced = (Who::Backend, Source::Override);
    setting(s, "synchronous_commit", Some(&of.subsynccommit), forced)?;
    let timeout = Some(of.subwalrcvtimeout.as_str()).filter(|t| *t != "-1");
    setting(s, "wal_receiver_timeout", timeout, (Who::Backend, Source::Session))
}

impl Worker {
    /// Reads the subscription and says that the worker starts: `InitializeLogRepWorker`.
    fn new(s: &mut Session, job: &Job) -> Step<Worker> {
        let id = job.subscription;
        dispatch::begin(s)?;
        subscription::lock_one(s, id, lock::ACCESS_SHARE)?;
        let Some(of) = subscription::get(s, id)? else {
            log(
                s,
                format!(
                    "logical replication worker for subscription {id} will not start because the subscription was removed during startup"
                ),
            );
            return leave(s, id, job.work);
        };
        let name = of.subname.clone();
        if !of.subenabled {
            log(
                s,
                format!(
                    "logical replication worker for subscription \"{name}\" will not start because the subscription was disabled during startup"
                ),
            );
            return leave(s, id, job.work);
        }
        let conninfo = subscription::conninfo(s, &of)?;
        let version = s.catalog().version(s);
        use_settings(s, &of)?;
        let what = match job.work {
            Work::Apply => format!("apply worker for subscription \"{name}\""),
            Work::Table(table) => {
                let table = get_rel_name(s, table)?.unwrap_or_default();
                format!(
                    "table synchronization worker for subscription \"{name}\", table \"{table}\""
                )
            }
            Work::Sequences => {
                format!("sequence synchronization worker for subscription \"{name}\"")
            }
        };
        log(s, format!("logical replication {what} has started"));
        let owner_is_superuser = is_superuser(s, of.subowner)?;
        dispatch::finish(s)?;
        Ok(Worker {
            work: job.work,
            of,
            conninfo,
            owner_is_superuser,
            version,
            tables: Tables::default(),
            origin: Oid::INVALID,
            context: Context::default(),
            final_lsn: 0,
            in_transaction: false,
            skipping: None,
            is_prepared: false,
            feedback: Feedback::default(),
            syncing: tables::Syncing::default(),
        })
    }

    fn work(&mut self, s: &mut Session) -> Step<()> {
        match self.work {
            Work::Apply => self.apply(s),
            Work::Table(table) => self.guard(s, Failed::Table, |w, s| w.copy_and_follow(s, table)),
            Work::Sequences => self.guard(s, Failed::Sequences, |w, s| w.copy_sequences(s)),
        }
    }

    /// Opens the connection of the worker, whose name there is `name`.
    fn connect(&self, s: &mut Session, name: &str) -> SqlResult<Result<Publisher, String>> {
        let needs_password = self.of.subpasswordrequired && !self.owner_is_superuser;
        Publisher::connect(s, &self.conninfo, needs_password, name)
    }

    /// Runs what applies changes, and leaves the subscription disabled if it fails and wants so.
    fn guard(
        &mut self,
        s: &mut Session,
        counter: Failed,
        run: impl FnOnce(&mut Worker, &mut Session) -> Step<()>,
    ) -> Step<()> {
        let error = match run(self, s) {
            // Who ends the session does not disable its subscription.
            Err(Halt::Error(e)) if e.severity < Severity::Fatal => self.context.within(e),
            other => return other,
        };
        // What did not go on is not told as applied.
        origin::forget_transaction(s);
        let id = self.of.oid;
        if self.of.subdisableonerr {
            channel::of(s)?.port().log(&error);
        }
        dispatch::undo(s)?;
        *stat::of(s).pending.other(subscription::counted(id)).at(counter as usize) += 1;
        stat::flush(s);
        if !self.of.subdisableonerr {
            return Err(Halt::Error(error));
        }
        dispatch::in_transaction(s, |s| subscription::disable(s, id))?;
        if self.work == Work::Apply {
            workers::forget(s, id)?;
        }
        let name = &self.of.subname;
        log(s, format!("subscription \"{name}\" has been disabled because of an error"));
        Err(Halt::Exit)
    }

    /// Follows the publisher from where it left it: `run_apply_worker`.
    fn apply(&mut self, s: &mut Session) -> Step<()> {
        let Some(slot) = self.of.subslotname.clone() else {
            return Err(not_now("subscription has no replication slot set").into());
        };
        let (id, name) = (self.of.oid, self.of.subname.clone());
        let origin_name = subscription::origin_name(id, Oid::INVALID);
        let (origin, start) = dispatch::in_transaction(s, |s| {
            let mut found = origin::by_name(s, &origin_name, true)?;
            if !found.is_valid() {
                found = origin::create_named(s, &origin_name)?;
            }
            origin::follow(s, found)?;
            Ok((found, node::progress(s, found)?.0))
        })?;
        self.origin = origin;
        let mut link = self.connect(s, &name)?.map_err(|why| {
            let text = format!(
                "apply worker for subscription \"{name}\" could not connect to the publisher: {why}"
            );
            SqlError::new(states::CONNECTION_FAILURE, text)
        })?;
        link.identify(s)?;
        self.context.origin = origin_name;
        let two_phase = self.of.subtwophasestate == LOGICALREP_TWOPHASE_STATE_PENDING
            && dispatch::in_transaction(s, |s| subscription::are_ready(s, id))?;
        link.start(s, &slot, start, &self.of, two_phase)?;
        if two_phase {
            self.of.subtwophasestate = LOGICALREP_TWOPHASE_STATE_ENABLED;
            let state = self.of.subtwophasestate;
            dispatch::in_transaction(s, |s| subscription::set_two_phase(s, id, state))?;
        }
        self.guard(s, Failed::Apply, |w, s| w.follow(s, &mut link, start))
    }

    /// Reads the subscription again if something changed, and ends when it is not to go on as it is. It is in a
    /// transaction: `maybe_reread_subscription`.
    fn reread(&mut self, s: &mut Session) -> Step<()> {
        let version = s.catalog().version(s);
        if version == self.version {
            return Ok(());
        }
        let (id, name) = (self.of.oid, self.of.subname.clone());
        let ends = |s: &mut Session, why: &str| {
            log(s, format!("logical replication worker for subscription \"{name}\" {why}"));
        };
        let Some(new) = subscription::get(s, id)? else {
            ends(s, "will stop because the subscription was removed");
            return leave(s, id, self.work);
        };
        if !new.subenabled {
            ends(s, "will stop because the subscription was disabled");
            return leave(s, id, self.work);
        }
        let conninfo = subscription::conninfo(s, &new)?;
        let owner_is_superuser = is_superuser(s, new.subowner)?;
        let of = |c: &PgSubscription| {
            (
                (c.subname.clone(), c.subslotname.clone(), c.subbinary, c.substream),
                (c.subpasswordrequired, c.suborigin.clone(), c.subowner),
                c.subpublications.clone(),
            )
        };
        if conninfo != self.conninfo || of(&new) != of(&self.of) {
            ends(s, "will restart because of a parameter change");
            return leave(s, id, self.work);
        }
        if !owner_is_superuser && self.owner_is_superuser {
            ends(
                s,
                "will restart because the subscription owner's superuser privileges have been revoked",
            );
            return leave(s, id, self.work);
        }
        if new.subdbid != self.of.subdbid {
            let text = format!("subscription {id} changed unexpectedly");
            return Err(SqlError::internal(text).into());
        }
        use_settings(s, &new)?;
        (self.of, self.conninfo, self.version) = (new, conninfo, version);
        self.owner_is_superuser = owner_is_superuser;
        Ok(())
    }
}

/// Ends the worker, which can start again at once: `apply_worker_exit`.
fn leave<T>(s: &mut Session, id: Oid, work: Work) -> Step<T> {
    if work == Work::Apply {
        workers::forget(s, id)?;
    }
    Err(Halt::Exit)
}

/// Does the work of a worker, from its start to its end. Its errors are left in the log.
pub fn run(s: &mut Session, job: &Job) {
    let entered = enter(s, job).map_err(Halt::from);
    let done = entered.and_then(|()| Worker::new(s, job)).and_then(|mut w| w.work(s));
    if let Err(Halt::Error(e)) = done
        && let Ok(channel) = channel::of(s)
    {
        channel.port().log(&e);
    }
    let left = dispatch::end(s);
    stat::flush(s);
    if let (Err(e), Ok(channel)) = (left, channel::of(s)) {
        channel.port().log(&e);
    }
}
