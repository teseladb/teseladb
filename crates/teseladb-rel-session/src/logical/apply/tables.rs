//! Translated from replication/logical/tablesync.c and part of syncutils.c of the reference (see NOTICE): how the tables of a
//! subscription are copied, each one by a worker of its own that then follows the changes until it is where the worker
//! that applies those of the others is.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_catalog::lock;
use teseladb_rel_catalog::lsyscache::{get_namespace_name, get_rel_name};
use teseladb_rel_core::ids::pg_class::{RELKIND_PARTITIONED_TABLE, RELKIND_RELATION};
use teseladb_rel_core::ids::pg_subscription::LOGICALREP_TWOPHASE_STATE_PENDING;
use teseladb_rel_core::quote::{quote_identifier, quote_literal, quote_qualified_identifier};
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{HashMap, Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::ACL_INSERT;

use super::rows::{as_owner, check_privileges, owner};
use super::{Halt, Step, Worker, launcher, log};
use crate::logical::proto::RemoteTable;
use crate::logical::subscription::publisher::{Gave, Publisher, SlotSnapshot};
use crate::logical::subscription::{self, Wanted, literals};
use crate::logical::workers::{self, Applying, Job, Work};
use crate::logical::{Lsn, node, origin};
use crate::node::{activity, peers};
use crate::{copy, dispatch, portal, stat};

/// How long to sleep between two looks at what another worker does, in microseconds: at first and at most.
const FIRST_LOOK: u64 = 10_000;
const LOOK: u64 = 100_000;

/// The versions from which a publisher takes or has something.
const LISTS_OF_COLUMNS: i32 = 150_000;
const BINARY_COPY: i32 = 160_000;
const GENERATED: i32 = 180_000;
/// It copies a partitioned table by its name, and gives the tables of some publications only for one of them.
const WHOLE_COPY: i32 = 190_000;

/// What the worker that applies knows of those that copy.
#[derive(Default)]
pub(super) struct Syncing {
    /// The version of the catalogs in which the relations were read.
    version: Option<u64>,
    /// The tables that are not ready, with the state and the place of each one.
    waiting: Vec<(Oid, u8, Lsn)>,
    /// Whether the subscription has tables.
    pub has_tables: bool,
    /// Whether it has sequences to copy.
    pub has_sequences: bool,
    /// When the copy of each table was last started.
    starts: HashMap<Oid, i64>,
    /// And that of the sequences.
    pub sequences_at: Option<i64>,
}

/// What the publisher says of a table.
struct Told {
    table: RemoteTable,
    /// The conditions its rows have to meet, any of them.
    filters: Vec<String>,
    /// Whether it publishes a generated column.
    has_generated: bool,
}

fn lost(text: String) -> SqlError {
    SqlError::new(states::CONNECTION_FAILURE, text)
}

/// Leaves for the others in what state the copy is.
fn tell(s: &mut Session, state: u8, at: Lsn) {
    activity::note(s, |a| {
        if let Some(of) = &mut a.applying {
            (of.state, of.at) = (state, at);
        }
    });
}

/// The state of the copy, which the worker that applies changes too.
fn told(s: &mut Session) -> (u8, Lsn) {
    let mut found = (0, 0);
    activity::note(s, |a| found = a.applying.as_ref().map_or(found, |of| (of.state, of.at)));
    found
}

/// The worker that does something for a subscription, by the number of its session.
fn worker(s: &mut Session, id: Oid, work: Work) -> SqlResult<Option<(i32, Applying)>> {
    let all = workers::find(s, id)?;
    let its = |a: crate::node::Activity| Some((a.backend, a.applying.filter(|w| w.work == work)?));
    Ok(all.into_iter().find_map(its))
}

/// Looks at something until it says what it found, each time later.
fn until<T>(
    s: &mut Session,
    mut look: impl FnMut(&mut Session) -> SqlResult<Option<T>>,
) -> SqlResult<T> {
    let mut pause = FIRST_LOOK;
    loop {
        s.check()?;
        if let Some(found) = look(s)? {
            return Ok(found);
        }
        s.env().sleep(pause)?;
        pause = (pause * 2).min(LOOK);
    }
}

fn number(text: Option<&String>) -> Oid {
    Oid(text.and_then(|t| t.parse().ok()).unwrap_or(0))
}

fn letter(text: Option<&String>) -> u8 {
    text.and_then(|t| t.bytes().next()).unwrap_or(0)
}

/// What the publisher has to say of a table before its copy: `fetch_remote_table_info`.
fn ask(
    s: &mut Session,
    link: &mut Publisher,
    (schema, name): (String, String),
    publications: &str,
) -> SqlResult<Told> {
    let version = link.link.version();
    let code = states::CONNECTION_FAILURE;
    let failed = format!("could not fetch table info for table \"{schema}.{name}\" from publisher");
    let query = format!(
        "SELECT c.oid, c.relreplident, c.relkind  FROM pg_catalog.pg_class c  \
         INNER JOIN pg_catalog.pg_namespace n        ON (c.relnamespace = n.oid) \
         WHERE n.nspname = {}   AND c.relname = {}",
        quote_literal(&schema),
        quote_literal(&name)
    );
    let rows = link.run(s, &query)?.rows(code, &failed)?;
    let Some([oid, identity, kind]) = rows.first().map(Vec::as_slice) else {
        let text = format!("table \"{schema}.{name}\" not found on publisher");
        return Err(SqlError::new(states::UNDEFINED_OBJECT, text));
    };
    let oid = number(oid.as_ref());
    let (identity, kind) = (letter(identity.as_ref()), letter(kind.as_ref()));
    let mut listed: Option<Vec<String>> = None;
    if version >= LISTS_OF_COLUMNS {
        let lists = "SELECT DISTINCT  (CASE WHEN (array_length(gpt.attrs, 1) = c.relnatts)   \
                     THEN NULL ELSE gpt.attrs END)";
        let query = if version >= WHOLE_COPY {
            format!(
                "{lists}  FROM pg_get_publication_tables(ARRAY[{publications}], {oid}) gpt,  \
                 pg_class c WHERE c.oid = gpt.relid"
            )
        } else {
            format!(
                "{lists}  FROM pg_publication p,  \
                 LATERAL pg_get_publication_tables(p.pubname) gpt,  pg_class c \
                 WHERE gpt.relid = {oid} AND c.oid = gpt.relid   AND p.pubname IN ( {publications} )"
            )
        };
        let failed = format!(
            "could not fetch column list info for table \"{schema}.{name}\" from publisher"
        );
        let mut rows = link.run(s, &query)?.rows(code, &failed)?;
        if rows.len() > 1 {
            return Err(SqlError::unsupported(format!(
                "cannot use different column lists for table \"{schema}.{name}\" in different publications"
            )));
        }
        let list = rows.pop().and_then(|mut row| row.pop().flatten());
        listed = list.map(|l| l.split_ascii_whitespace().map(str::to_owned).collect());
    }
    let generated = if version >= GENERATED { ", a.attgenerated != ''" } else { "" };
    let only = if version < GENERATED { "AND a.attgenerated = ''" } else { "" };
    let query = format!(
        "SELECT a.attnum,       a.attname,       a.atttypid,       a.attnum = ANY(i.indkey){generated}  \
         FROM pg_catalog.pg_attribute a  LEFT JOIN pg_catalog.pg_index i       \
         ON (i.indexrelid = pg_get_replica_identity_index({oid})) \
         WHERE a.attnum > 0::pg_catalog.int2   AND NOT a.attisdropped {only}   \
         AND a.attrelid = {oid} ORDER BY a.attnum"
    );
    let (mut columns, mut has_generated) = (Vec::new(), false);
    for row in link.run(s, &query)?.rows(code, &failed)? {
        let place = row.first().cloned().flatten().unwrap_or_default();
        if listed.as_ref().is_some_and(|l| !l.contains(&place)) {
            continue;
        }
        let is_true = |at: usize| row.get(at).is_some_and(|v| v.as_deref() == Some("t"));
        let name = row.get(1).cloned().flatten().unwrap_or_default();
        columns.push((name, number(row.get(2).and_then(Option::as_ref)), is_true(3)));
        has_generated |= is_true(4);
    }
    let mut filters = Vec::new();
    if version >= LISTS_OF_COLUMNS {
        let query = if version >= WHOLE_COPY {
            format!(
                "SELECT DISTINCT pg_get_expr(gpt.qual, gpt.relid)  \
                 FROM pg_get_publication_tables(ARRAY[{publications}], {oid}) gpt"
            )
        } else {
            format!(
                "SELECT DISTINCT pg_get_expr(gpt.qual, gpt.relid)  FROM pg_publication p,  \
                 LATERAL pg_get_publication_tables(p.pubname) gpt \
                 WHERE gpt.relid = {oid}   AND p.pubname IN ( {publications} )"
            )
        };
        let failed = format!(
            "could not fetch table WHERE clause info for table \"{schema}.{name}\" from publisher"
        );
        let rows = link.run(s, &query)?.rows(states::INTERNAL_ERROR, &failed)?;
        // A publication without a condition gives every row.
        let all: Option<Vec<String>> =
            rows.into_iter().map(|mut row| row.pop().flatten()).collect();
        filters = all.unwrap_or_default();
    }
    let table = RemoteTable { oid, schema, name, identity, kind, columns };
    Ok(Told { table, filters, has_generated })
}

/// The statement that has the publisher send the rows of a table.
fn copy_command(s: &Session, of: &Told, version: i32, binary: bool) -> String {
    let table = &of.table;
    let named = quote_qualified_identifier(s, Some(&table.schema), &table.name);
    let columns = table.columns.iter().map(|(name, ..)| quote_identifier(s, name));
    let columns = columns.collect::<Vec<_>>().join(", ");
    let is_whole = table.kind == RELKIND_RELATION
        || table.kind == RELKIND_PARTITIONED_TABLE && version >= WHOLE_COPY;
    let mut command = if is_whole && of.filters.is_empty() && !of.has_generated {
        let list = if columns.is_empty() { columns } else { format!(" ({columns})") };
        format!("COPY {named}{list} TO STDOUT")
    } else {
        // A table does not bring the rows of those that inherit from it, which are copied on their own.
        let only = if table.kind == RELKIND_RELATION { "ONLY " } else { "" };
        let which = if of.filters.is_empty() { "" } else { " WHERE " };
        format!(
            "COPY (SELECT {columns} FROM {only}{named}{which}{}) TO STDOUT",
            of.filters.join(" OR ")
        )
    };
    if binary {
        command += " WITH (FORMAT binary)";
    }
    command
}

impl Worker {
    /// Reads which relations are not ready, if something changed: `FetchRelationStates`.
    fn read_states(&mut self, s: &mut Session) -> SqlResult<()> {
        let version = s.catalog().version(s);
        if self.syncing.version == Some(version) {
            return Ok(());
        }
        let id = self.of.oid;
        dispatch::in_transaction(s, |s| {
            let tables = subscription::relations(s, id, Wanted::Tables, false)?;
            let sequences = subscription::relations(s, id, Wanted::Sequences, true)?;
            let waiting = tables.iter().filter(|t| t.srsubstate != subscription::READY);
            let place = |at: Option<i64>| at.unwrap_or(0).cast_unsigned();
            let of = &mut self.syncing;
            of.waiting = waiting.map(|t| (t.srrelid, t.srsubstate, place(t.srsublsn))).collect();
            (of.has_tables, of.has_sequences) = (!tables.is_empty(), !sequences.is_empty());
            of.version = Some(s.catalog().version(s));
            Ok(())
        })
    }

    /// Starts the copies there are to do, and takes the changes of the tables whose copy ended:
    /// `ProcessSyncingTablesForApply`.
    pub(super) fn starts_copies(&mut self, s: &mut Session, at: Lsn) -> Step<()> {
        self.read_states(s)?;
        let id = self.of.oid;
        if self.syncing.waiting.is_empty() {
            self.syncing.starts = HashMap::default();
        }
        for (table, state, place) in self.syncing.waiting.clone() {
            if state == subscription::SYNCDONE {
                if at >= place {
                    dispatch::in_transaction(s, |s| {
                        subscription::lock_one(s, id, lock::ACCESS_SHARE)?;
                        // It is only here when the worker went away before it dropped it.
                        origin::drop_named(s, &subscription::origin_name(id, table), true)?;
                        subscription::set_state(s, id, table, subscription::READY, at)
                    })?;
                    stat::flush(s);
                }
                continue;
            }
            let Some((backend, copying)) = worker(s, id, Work::Table(table))? else {
                self.starts_copy(s, table)?;
                continue;
            };
            if copying.state == subscription::SYNCWAIT {
                // It goes on until it is where this one is.
                peers(s)?.note(backend, &mut |a| {
                    if let Some(of) = &mut a.applying {
                        (of.state, of.at) = (subscription::CATCHUP, of.at.max(at));
                    }
                });
                self.waits_copy(s, table)?;
            }
        }
        if self.of.subtwophasestate == LOGICALREP_TWOPHASE_STATE_PENDING {
            self.read_states(s)?;
            if self.syncing.has_tables && self.syncing.waiting.is_empty() {
                let name = &self.of.subname;
                log(
                    s,
                    format!(
                        "logical replication apply worker for subscription \"{name}\" will restart so that two_phase can be enabled"
                    ),
                );
                return super::leave(s, id, self.work);
            }
        }
        Ok(())
    }

    fn starts_copy(&mut self, s: &mut Session, table: Oid) -> SqlResult<()> {
        let (now, pause) = (s.env().now(), launcher::pause(s));
        if self.syncing.starts.get(&table).is_some_and(|at| now - at < pause) {
            return Ok(());
        }
        let job = Job::of(&self.of, Work::Table(table));
        if launcher::has_place(s, self.of.oid)? {
            launcher::start(s, &job)?;
            // Also when it did not start, not to try again at once.
            self.syncing.starts.insert(table, now);
        }
        Ok(())
    }

    /// Waits until a copy is where this worker is, or ends without that: `wait_for_table_state_change`.
    fn waits_copy(&self, s: &mut Session, table: Oid) -> SqlResult<()> {
        let id = self.of.oid;
        until(s, |s| {
            let (state, _) = dispatch::in_transaction(s, |s| subscription::place_of(s, id, table))?;
            let ended = state == 0
                || state == subscription::SYNCDONE
                || worker(s, id, Work::Table(table))?.is_none();
            Ok(ended.then_some(()))
        })
    }

    /// Ends the copy of a table when it is where the worker that applies was: `ProcessSyncingTablesForSync`.
    pub(super) fn ends_copy(
        &mut self,
        s: &mut Session,
        link: &mut Publisher,
        table: Oid,
        at: Lsn,
    ) -> Step<()> {
        let (state, end) = told(s);
        if state != subscription::CATCHUP || at < end {
            return Ok(());
        }
        let id = self.of.oid;
        tell(s, subscription::SYNCDONE, at);
        dispatch::in_transaction(s, |s| {
            subscription::set_state(s, id, table, subscription::SYNCDONE, at)?;
            link.end(s)?;
            let slot = subscription::slot_name(s, id, table)?;
            link.drop_slot(s, &slot, false)
        })?;
        stat::flush(s);
        dispatch::in_transaction(s, |s| {
            origin::unfollow(s)?;
            origin::drop_named(s, &subscription::origin_name(id, table), true)
        })?;
        self.finish(s)
    }

    /// Ends the worker once its work is done: `FinishSyncWorker`.
    pub(super) fn finish(&self, s: &mut Session) -> Step<()> {
        let name = self.of.subname.clone();
        let work = self.work;
        let what = dispatch::in_transaction(s, |s| match work {
            Work::Table(table) => {
                let table = get_rel_name(s, table)?.unwrap_or_default();
                Ok(format!(
                    "table synchronization worker for subscription \"{name}\", table \"{table}\""
                ))
            }
            _ => Ok(format!("sequence synchronization worker for subscription \"{name}\"")),
        })?;
        log(s, format!("logical replication {what} has finished"));
        Err(Halt::Exit)
    }

    /// Copies a table and then follows its changes: `run_tablesync_worker`.
    pub(super) fn copy_and_follow(&mut self, s: &mut Session, table: Oid) -> Step<()> {
        let id = self.of.oid;
        let (state, place) = dispatch::in_transaction(s, |s| subscription::place_of(s, id, table))?;
        tell(s, state, place);
        if [0, subscription::SYNCDONE, subscription::READY].contains(&state) {
            return self.finish(s);
        }
        let (slot, name) = (subscription::slot_name(s, id, table)?, self.of.subname.clone());
        let mut link = self.connect(s, &slot)?.map_err(|why| {
            lost(format!(
                "table synchronization worker for subscription \"{name}\" could not connect to the publisher: {why}"
            ))
        })?;
        let origin_name = subscription::origin_name(id, table);
        let start;
        if state == subscription::FINISHEDCOPY {
            // The rows are here already, and maybe some of the changes too.
            start = dispatch::in_transaction(s, |s| {
                self.origin = origin::by_name(s, &origin_name, false)?;
                origin::follow(s, self.origin)?;
                Ok(node::progress(s, self.origin)?.0)
            })?;
        } else {
            if state == subscription::DATASYNC {
                // Its slot may be there, with a snapshot nobody has any more.
                link.drop_slot(s, &slot, true)?;
            }
            tell(s, subscription::DATASYNC, 0);
            self.origin = dispatch::in_transaction(s, |s| {
                subscription::set_state(s, id, table, subscription::DATASYNC, 0)?;
                let found = origin::by_name(s, &origin_name, true)?;
                if found.is_valid() { Ok(found) } else { origin::create_named(s, &origin_name) }
            })?;
            stat::flush(s);
            (link, start) = self.copies(s, link, table, &slot)?;
        }
        // The one that applies says up to where this one has to go.
        tell(s, subscription::SYNCWAIT, start);
        self.waits_turn(s)?;
        self.context.origin = origin_name;
        let of = self.of.clone();
        link.start(s, &slot, start, &of, false)?;
        self.follow(s, &mut link, start)?;
        self.finish(s)
    }

    /// Waits for the worker that applies, and ends if it did: `wait_for_worker_state_change`.
    fn waits_turn(&self, s: &mut Session) -> Step<()> {
        let id = self.of.oid;
        let goes_on = until(s, |s| {
            if told(s).0 == subscription::CATCHUP {
                return Ok(Some(true));
            }
            Ok(worker(s, id, Work::Apply)?.is_none().then_some(false))
        })?;
        if goes_on { Ok(()) } else { Err(Halt::Exit) }
    }

    /// Copies the rows of a table with a transaction of the publisher that sees what the new slot does not give.
    fn copies(
        &mut self,
        s: &mut Session,
        mut link: Publisher,
        table: Oid,
        slot: &str,
    ) -> SqlResult<(Publisher, Lsn)> {
        dispatch::in_transaction(s, |s| {
            let txn = s.txn();
            txn.lock_table(s, table, lock::ROW_EXCLUSIVE, WaitPolicy::Block)?;
            let rel = s.relation(table)?;
            let failed = |what: &str, gave: Gave| {
                let why = if let Gave::Failed(_, why) = gave { why } else { String::new() };
                lost(format!("table copy could not {what} transaction on publisher: {why}"))
            };
            match link.run(s, "BEGIN READ ONLY ISOLATION LEVEL REPEATABLE READ")? {
                Gave::Done => {}
                other => return Err(failed("start", other)),
            }
            let failover = self.of.subfailover;
            let start = link.create_slot(s, slot, false, failover, SlotSnapshot::Use)?;
            origin::advance(s, self.origin, start, 0, true)?;
            origin::follow(s, self.origin)?;
            let mut copied = None;
            let runs_as_owner = self.of.subrunasowner;
            let run = |s: &mut Session| {
                check_privileges(s, &rel, ACL_INSERT)?;
                let mut link = portal::with_snapshot(s, |s| self.copy_rows(s, link, &rel))?;
                match link.run(s, "COMMIT")? {
                    Gave::Done => copied = Some(link),
                    other => return Err(failed("finish", other)),
                }
                Ok(())
            };
            if runs_as_owner {
                run(s)?
            } else {
                as_owner(s, owner(&rel)?, run)?
            }
            let id = self.of.oid;
            subscription::set_state(s, id, table, subscription::FINISHEDCOPY, 0)?;
            let link = copied.ok_or_else(|| SqlError::internal("the copy lost its connection"))?;
            Ok((link, start))
        })
    }

    /// `copy_table`.
    fn copy_rows(
        &mut self,
        s: &mut Session,
        mut link: Publisher,
        rel: &Rc<Relation>,
    ) -> SqlResult<Publisher> {
        let schema = get_namespace_name(s, rel.namespace)?.unwrap_or_default();
        let names = literals(&self.of.subpublications);
        let of = ask(s, &mut link, (schema, rel.name.to_string()), &names)?;
        self.tables.tell(of.table.clone());
        // This checks the columns.
        self.tables.open(s, self.of.oid, of.table.oid, 0)?;
        let version = link.link.version();
        let binary = self.of.subbinary && version >= BINARY_COPY;
        let command = copy_command(s, &of, version, binary);
        match link.run(s, &command)? {
            Gave::CopyOut => {}
            other => {
                let why = if let Gave::Failed(_, why) = other { why } else { String::new() };
                let (schema, name) = (&of.table.schema, &of.table.name);
                return Err(lost(format!(
                    "could not start initial contents copy for table \"{schema}.{name}\": {why}"
                )));
            }
        }
        let columns = of.table.columns.into_iter().map(|(name, ..)| name).collect();
        let link = Rc::new(RefCell::new(link));
        let from = link.clone();
        let give = move |s: &mut Session| Ok(from.borrow_mut().receive(s, true)?.flatten());
        copy::from_server(s, rel, columns, binary, Box::new(give))?;
        Rc::into_inner(link)
            .map(RefCell::into_inner)
            .ok_or_else(|| SqlError::internal("the copy did not end"))
    }
}
