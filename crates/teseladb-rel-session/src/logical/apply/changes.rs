//! What a worker does with each message of its publisher (see NOTICE).

use std::rc::Rc;

use teseladb_rel_catalog::increment;
use teseladb_rel_core::{Session, Severity, SqlError, SqlResult, states};
use teseladb_rel_txn::prepared;
use teseladb_rel_txn::xact::block;

use super::relation::Entry;
use super::{Step, Worker, log};
use crate::encoding::{self, Encoding};
use crate::logical::origin::{SessionOrigin, TransactionOrigin};
use crate::logical::proto::{self, Message, Prepared, RemoteTable, Transaction};
use crate::logical::subscription::publisher::Publisher;
use crate::logical::workers::{Work, prepared_name};
use crate::logical::{Lsn, node, shown, subscription};
use crate::node::{State, activity};
use crate::{channel, dispatch, portal, stat};

/// What the errors say of where they were: `ApplyErrorCallbackArg`.
#[derive(Default)]
pub(super) struct Context {
    /// The name of the origin.
    pub origin: String,
    /// The message in course.
    pub command: Option<u8>,
    /// The table of the change.
    pub relation: Option<Rc<RemoteTable>>,
    /// The column that is being read.
    pub column: Option<usize>,
    /// The transaction there.
    pub xid: u32,
    /// Where it ends.
    pub finish: Lsn,
}

impl Context {
    fn text(&self) -> Option<String> {
        let message = proto::message_name(self.command?);
        let mut out = format!(
            "processing remote data for replication origin \"{}\" during message type \"{message}\"",
            self.origin
        );
        if let Some(table) = &self.relation {
            out += &format!(" for replication target relation \"{}.{}\"", table.schema, table.name);
            if let Some((name, ..)) = self.column.and_then(|at| table.columns.get(at)) {
                out += &format!(" column \"{name}\"");
            }
        } else if self.xid == 0 {
            return Some(out);
        }
        out += &format!(" in transaction {}", self.xid);
        if self.finish != 0 {
            out += &format!(", finished at {}", shown(self.finish));
        }
        Some(out)
    }

    /// Says of something where it was.
    pub fn within(&self, e: SqlError) -> SqlError {
        match self.text() {
            Some(text) => e.within(text),
            None => e,
        }
    }
}

fn wrong(text: impl Into<String>) -> SqlError {
    SqlError::new(states::PROTOCOL_VIOLATION, text)
}

/// Whether a transaction is prepared under a name: `LookupGXact`.
fn is_prepared(s: &mut Session, name: &str) -> SqlResult<bool> {
    let all = prepared::list(&node::shared(s)?.cluster)?;
    Ok(all.iter().any(|(_, p)| p.gid == name))
}

impl Worker {
    /// Whether the changes of a table are for this worker: `should_apply_changes_for_rel`.
    pub(super) fn applies_to(&self, entry: &Entry) -> bool {
        match self.work {
            Work::Table(table) => table == entry.local.oid,
            Work::Apply => {
                let (state, at) = entry.state.get();
                state == subscription::READY
                    || (state == subscription::SYNCDONE && at <= self.final_lsn)
            }
            Work::Sequences => false,
        }
    }

    /// Does a part of a transaction that comes, in one of its own here, and lets the next one see it.
    fn step<T>(
        &mut self,
        s: &mut Session,
        run: impl FnOnce(&mut Worker, &mut Session) -> SqlResult<T>,
    ) -> Step<T> {
        channel::of(s)?.statement_started();
        let is_new = !dispatch::is_started(s);
        dispatch::begin(s)?;
        if is_new {
            self.reread(s)?;
        }
        let value = portal::with_snapshot(s, |s| run(self, s))?;
        increment(s)?;
        Ok(value)
    }

    /// Does what a message says: `apply_dispatch`.
    pub(super) fn dispatch(
        &mut self,
        s: &mut Session,
        link: &mut Publisher,
        bytes: &[u8],
    ) -> Step<()> {
        let before = self.context.command;
        self.context.command = bytes.first().copied();
        let mut text = |bytes: &[u8]| {
            encoding::to_server(s, Encoding::default(), bytes).map(|text| text.into_owned())
        };
        let message = proto::read(bytes, &mut text)?;
        match message {
            Message::Begin(of) => self.begins(s, of.xid, of.commit)?,
            Message::Commit(of) => self.commits(s, link, &of)?,
            Message::BeginPrepare(of) => self.begins_prepared(s, &of)?,
            Message::Prepare(of) => self.prepares(s, link, &of)?,
            Message::CommitPrepared(of) => self.ends_prepared(s, link, &of, true)?,
            Message::RollbackPrepared(of) => self.ends_prepared(s, link, &of, false)?,
            Message::Origin(..) => {
                let has_written = dispatch::is_started(s) && self.work == Work::Apply;
                if !self.in_transaction || has_written {
                    return Err(wrong("ORIGIN message sent out of order").into());
                }
            }
            Message::Relation(table) => self.tables.tell(table),
            Message::Type(..) | Message::Message => {}
            _ if self.skipping.is_some() || self.is_prepared => {}
            Message::Insert(table, new) => {
                self.step(s, |w, s| w.insert(s, table, &new))?;
            }
            Message::Update(table, old, new) => {
                self.step(s, |w, s| w.update(s, table, old.as_deref(), &new))?;
            }
            Message::Delete(table, old) => {
                self.step(s, |w, s| w.delete(s, table, &old))?;
            }
            // Those that are emptied because others are come in the list too.
            Message::Truncate { tables, restart_sequences, .. } => {
                self.step(s, |w, s| w.truncate(s, &tables, restart_sequences))?;
            }
        }
        self.context.command = before;
        Ok(())
    }

    fn begins(&mut self, s: &mut Session, xid: u32, at: Lsn) -> SqlResult<()> {
        (self.context.xid, self.context.finish) = (xid, at);
        self.final_lsn = at;
        if at != 0 && self.of.subskiplsn.cast_unsigned() == at {
            self.skipping = Some(at);
            let at = shown(at);
            log(s, format!("logical replication starts skipping transaction at LSN {at}"));
        }
        self.in_transaction = true;
        activity::report(s, State::Running, None);
        Ok(())
    }

    /// `stop_skipping_changes`; whether it was skipping.
    fn stops_skipping(&mut self, s: &mut Session) -> bool {
        let Some(at) = self.skipping.take() else { return false };
        let at = shown(at);
        log(s, format!("logical replication completed skipping transaction at LSN {at}"));
        true
    }

    /// What every end of a transaction does.
    fn ended(&mut self, s: &mut Session, link: &mut Publisher, end: Lsn) -> Step<()> {
        self.in_transaction = false;
        self.process(s, link, end)
    }

    fn rests(&mut self, s: &mut Session) {
        activity::report(s, State::Idle, None);
        (self.context.xid, self.context.finish) = (0, 0);
    }

    fn commits(&mut self, s: &mut Session, link: &mut Publisher, of: &Transaction) -> Step<()> {
        if of.commit != self.final_lsn {
            return Err(wrong(format!(
                "incorrect commit LSN {} in commit message (expected {})",
                shown(of.commit),
                shown(self.final_lsn)
            ))
            .into());
        }
        if self.stops_skipping(s) {
            dispatch::begin(s)?;
        }
        if dispatch::is_started(s) {
            self.clear_skip(s, of.commit)?;
            comes_from(s, of.end, of.time);
            dispatch::finish(s)?;
            stat::flush(s);
        } else {
            self.reread_alone(s)?;
        }
        self.ended(s, link, of.end)?;
        self.rests(s);
        Ok(())
    }

    fn begins_prepared(&mut self, s: &mut Session, of: &Prepared) -> SqlResult<()> {
        if matches!(self.work, Work::Table(_)) {
            return Err(wrong("tablesync worker received a BEGIN PREPARE message"));
        }
        self.begins(s, of.xid, of.at)?;
        // It comes again when the node went away before it told that it had it.
        self.is_prepared = is_prepared(s, &prepared_name(self.of.oid, of.xid))?;
        Ok(())
    }

    fn prepares(&mut self, s: &mut Session, link: &mut Publisher, of: &Prepared) -> Step<()> {
        if of.at != self.final_lsn {
            return Err(wrong(format!(
                "incorrect prepare LSN {} in prepare message (expected {})",
                shown(of.at),
                shown(self.final_lsn)
            ))
            .into());
        }
        if !std::mem::take(&mut self.is_prepared) {
            let name = prepared_name(self.of.oid, of.xid);
            self.step(s, |_, s| {
                if !block::is_transaction_block(s) {
                    block::begin_transaction_block(s)?;
                    // This ends the command that began it.
                    block::commit_transaction_command(s)?;
                }
                comes_from(s, of.end, of.time);
                block::prepare_transaction_block(s, &name).map(|_| ())
            })?;
            dispatch::finish(s)?;
        }
        self.advances(s, of.end)?;
        self.ended(s, link, of.end)?;
        self.stops_skipping(s);
        self.clear_skip_alone(s, of.at)?;
        self.rests(s);
        Ok(())
    }

    fn ends_prepared(
        &mut self,
        s: &mut Session,
        link: &mut Publisher,
        of: &Prepared,
        commits: bool,
    ) -> Step<()> {
        let end = of.end;
        (self.context.xid, self.context.finish) = (of.xid, if commits { of.at } else { end });
        let name = prepared_name(self.of.oid, of.xid);
        // It may not have come here, or have ended already before the node went away.
        let is_there = is_prepared(s, &name)?;
        if is_there {
            self.step(s, |_, s| {
                comes_from(s, end, of.time);
                s.txn().finish_prepared(s, &name, commits)
            })?;
            dispatch::finish(s)?;
        }
        self.advances(s, end)?;
        self.ended(s, link, end)?;
        if commits || is_there {
            self.clear_skip_alone(s, end)?;
        }
        self.rests(s);
        Ok(())
    }

    /// Notes how far the origin is when no transaction leaves it written.
    fn advances(&mut self, s: &mut Session, to: Lsn) -> SqlResult<()> {
        let here = node::end_of_log(s)?;
        node::set_progress(s, self.origin, Some((to, here)))
    }

    /// Forgets the transaction that was to be skipped: `clear_subscription_skip_lsn`.
    fn clear_skip(&mut self, s: &mut Session, finish: Lsn) -> SqlResult<()> {
        let skip = self.of.subskiplsn;
        if skip == 0 {
            return Ok(());
        }
        let name = &self.of.subname;
        if !subscription::clear_skip(s, self.of.oid, skip)? {
            return Ok(());
        }
        let skip = skip.cast_unsigned();
        if skip != finish {
            let text = format!("skip-LSN of subscription \"{name}\" cleared");
            let code = states::WARNING;
            s.notice(SqlError::message(Severity::Warning, code, text).detail(format!(
                "Remote transaction's finish WAL location (LSN) {} did not match skip-LSN {}.",
                shown(finish),
                shown(skip)
            )));
        }
        Ok(())
    }

    fn clear_skip_alone(&mut self, s: &mut Session, finish: Lsn) -> SqlResult<()> {
        if self.of.subskiplsn == 0 {
            return Ok(());
        }
        dispatch::in_transaction(s, |s| self.clear_skip(s, finish))
    }

    /// Reads the subscription again with no transaction in course.
    pub(super) fn reread_alone(&mut self, s: &mut Session) -> Step<()> {
        dispatch::begin(s)?;
        self.reread(s)?;
        dispatch::finish(s)?;
        Ok(())
    }
}

/// Says of the transaction in course where it comes from.
fn comes_from(s: &mut Session, at: Lsn, time: i64) {
    s.slot::<SessionOrigin>().transaction = TransactionOrigin { at, time };
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_rel_core::Oid;

    use super::*;

    #[test]
    fn an_error_says_what_was_being_applied() {
        let of = |context: Context| context.within(SqlError::internal("x")).fields.context.concat();
        let origin = || "pg_16390".to_owned();
        assert_eq!(of(Context { origin: origin(), ..Context::default() }), "");
        let command = Some(b'B');
        assert_eq!(
            of(Context { origin: origin(), command, ..Context::default() }),
            "processing remote data for replication origin \"pg_16390\" during message type \"BEGIN\""
        );
        let columns = vec![("a".to_owned(), Oid(23), true)];
        let table = RemoteTable {
            schema: "public".into(),
            name: "t".into(),
            columns,
            ..RemoteTable::default()
        };
        let context = Context {
            origin: origin(),
            command: Some(b'I'),
            relation: Some(Rc::new(table)),
            column: Some(0),
            xid: 739,
            finish: 0x14C_0378,
        };
        assert_eq!(
            of(context),
            "processing remote data for replication origin \"pg_16390\" during message type \"INSERT\" for replication target relation \"public.t\" column \"a\" in transaction 739, finished at 0/014C0378"
        );
    }
}
