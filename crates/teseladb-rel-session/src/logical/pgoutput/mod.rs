//! Translated from replication/pgoutput/pgoutput.c of the reference (see NOTICE): writes the changes of the tables of some
//! publications for a subscription. A transaction always goes whole and once it is committed, so nothing of those that are
//! sent before they end is here.

mod entry;
mod options;

use std::rc::Rc;

use teseladb_rel_catalog::forms::{Form, PgClass, PgPublication, PgReplicationOrigin};
use teseladb_rel_catalog::publication::{is_publishable, publication_by_name};
use teseladb_rel_core::ids::{pg_class, pg_replication_origin};
use teseladb_rel_core::{
    Attribute, HashMap, Oid, Relation, Row, Session, Severity, SqlError, SqlResult, states,
};
use teseladb_rel_nodes::Node;

use entry::Entry;
pub(super) use options::Options;

use super::Lsn;
use super::changes::{Commit, Event, Wanted, identity};
use super::proto::{Transaction, Writer};
use crate::encoding::Encoding;

/// The first type that is not the same in every server.
const FIRST_GENERATED: Oid = Oid(10_000);

/// Takes what is written, with where it was and the transaction.
pub(super) type Out<'a> = &'a mut dyn FnMut(Lsn, u32, Vec<u8>) -> SqlResult<()>;

/// What writes the changes of some publications.
pub(super) struct PgOutput {
    options: Options,
    encoding: Encoding,
    publications: Vec<PgPublication>,
    /// The names that no publication had the last time they were looked for.
    missing: Vec<String>,
    entries: HashMap<Oid, Rc<Entry>>,
    /// What was said of each table, so that it is said again only when it changes.
    sent: HashMap<Oid, Vec<Vec<u8>>>,
}

impl PgOutput {
    /// With the options of who reads, whose encoding this is.
    pub(super) fn new(options: Options, encoding: Encoding) -> PgOutput {
        PgOutput {
            options,
            encoding,
            publications: Vec::new(),
            missing: Vec::new(),
            entries: HashMap::default(),
            sent: HashMap::default(),
        }
    }

    fn writer(&self) -> Writer {
        Writer { encoding: self.encoding, binary: self.options.binary, ..Writer::default() }
    }

    /// `LoadPublications`: those that do not exist are left out, and are looked for again when the schema changes.
    fn load(&mut self, s: &mut Session) -> SqlResult<()> {
        let mut missing = Vec::new();
        self.publications.clear();
        for name in &self.options.publications {
            if let Some(publication) = publication_by_name(s, name, true)? {
                self.publications.push(publication);
                continue;
            }
            if !self.missing.contains(name) {
                let text = format!("skipped loading publication \"{name}\"");
                let code = states::OBJECT_NOT_IN_PREREQUISITE_STATE;
                let notice = SqlError::message(Severity::Warning, code, text)
                    .detail("The publication does not exist at this point in the WAL.")
                    .hint("Create the publication if it does not exist.");
                s.env().notice(notice);
            }
            missing.push(name.clone());
        }
        self.missing = missing;
        Ok(())
    }

    /// `get_rel_sync_entry`.
    fn entry(&mut self, s: &mut Session, table: &Rc<Relation>) -> SqlResult<Rc<Entry>> {
        if let Some(entry) = self.entries.get(&table.oid) {
            return Ok(entry.clone());
        }
        let entry = Rc::new(Entry::new(s, &self.publications, table)?);
        self.entries.insert(table.oid, entry.clone());
        Ok(entry)
    }

    /// `maybe_send_schema`: how the table is, and before it the partitioned one its changes are given as.
    fn schema(
        &mut self,
        s: &mut Session,
        table: &Rc<Relation>,
        entry: &Entry,
        out: &mut Vec<Vec<u8>>,
    ) -> SqlResult<()> {
        let own = (entry.target.oid != table.oid).then_some(table);
        let mut messages = self.relation(s, &entry.target, entry)?;
        if let Some(own) = own {
            messages.extend(self.relation(s, own, entry)?);
        }
        if self.sent.get(&table.oid) != Some(&messages) {
            out.extend_from_slice(&messages);
            self.sent.insert(table.oid, messages);
        }
        Ok(())
    }

    /// `send_relation_and_attrs`.
    fn relation(
        &self,
        s: &mut Session,
        table: &Relation,
        entry: &Entry,
    ) -> SqlResult<Vec<Vec<u8>>> {
        let mut messages = Vec::new();
        let sent = |(n, a): &(i16, &Attribute)| entry.columns.has(*n, a);
        for (_, a) in (1i16..).zip(&table.desc.attributes).filter(sent) {
            if a.type_oid >= FIRST_GENERATED {
                let mut writer = self.writer();
                writer.type_name(s, a.type_oid)?;
                messages.push(writer.out);
            }
        }
        let mut writer = self.writer();
        let identity = identity(s, table)?;
        writer.relation(s, table, &entry.columns, &identity)?;
        messages.push(writer.out);
        Ok(messages)
    }

    /// `pgoutput_change`: the message of a change and how the table is, or nothing if it is not published.
    fn change(&mut self, s: &mut Session, at: Lsn, event: &Event) -> SqlResult<Vec<Vec<u8>>> {
        let (table, old, new) = match event {
            Event::Insert(table, new) => (table, None, Some(new)),
            Event::Update(table, old, new) => (table, old.as_ref(), Some(new)),
            Event::Delete(table, old) => (table, old.as_ref(), None),
            Event::Truncate { tables, cascade, restart } => {
                return self.truncate(s, tables, *cascade, *restart);
            }
            Event::Message { transactional, prefix, content } => {
                if !self.options.messages {
                    return Ok(Vec::new());
                }
                let mut writer = self.writer();
                writer.message(s, (at, *transactional), prefix, content)?;
                return Ok(vec![writer.out]);
            }
        };
        let entry = self.entry(s, table)?;
        let action = match event {
            Event::Insert(..) => Action::Insert,
            Event::Update(..) => Action::Update,
            _ => Action::Delete,
        };
        if !entry.publishes(action) || old.is_none() && new.is_none() {
            return Ok(Vec::new());
        }
        let (old, new) = (old.map(|row| entry.translate(row)), new.map(|row| entry.translate(row)));
        let Some(action) = filter(s, &entry, action, old.as_ref(), new.as_ref())? else {
            return Ok(Vec::new());
        };
        let mut messages = Vec::new();
        self.schema(s, table, &entry, &mut messages)?;
        let mut writer = self.writer();
        let (table, columns) = (&entry.target, &entry.columns);
        let missing = || SqlError::internal("a change without its row");
        match action {
            Action::Insert => {
                writer.insert(s, table, new.as_ref().ok_or_else(missing)?, columns)?
            }
            Action::Update => {
                let new = new.as_ref().ok_or_else(missing)?;
                writer.update(s, table, (old.as_ref(), new), columns)?;
            }
            Action::Delete | Action::Truncate => {
                writer.delete(s, table, old.as_ref().ok_or_else(missing)?, columns)?
            }
        }
        messages.push(writer.out);
        Ok(messages)
    }

    /// `pgoutput_truncate`.
    fn truncate(
        &mut self,
        s: &mut Session,
        tables: &[Rc<Relation>],
        cascade: bool,
        restart: bool,
    ) -> SqlResult<Vec<Vec<u8>>> {
        let mut messages = Vec::new();
        let mut sent = Vec::new();
        for table in tables {
            if !is_publishable(&PgClass::of(&table.row)?) {
                continue;
            }
            let entry = self.entry(s, table)?;
            // A partition is not told when only the table it is of is known there.
            if !entry.publishes(Action::Truncate) || entry.target.oid != table.oid {
                continue;
            }
            sent.push(table.oid);
            self.schema(s, table, &entry, &mut messages)?;
        }
        if !sent.is_empty() {
            let mut writer = self.writer();
            writer.truncate(&sent, cascade, restart);
            messages.push(writer.out);
        }
        Ok(messages)
    }

    /// The transaction, if something of it is published. It begins with its first change.
    pub(super) fn transaction(
        &mut self,
        s: &mut Session,
        commit: &Commit,
        out: Out<'_>,
    ) -> SqlResult<()> {
        if commit.origin.is_some() && self.options.no_origin {
            return Ok(());
        }
        let at = commit.position();
        let of = Transaction { xid: commit.xid, commit: at, end: at + 1, time: commit.time() };
        let mut begun = false;
        for event in &commit.events {
            let messages = self.change(s, at, event)?;
            let is_alone = matches!(event, Event::Message { transactional: false, .. });
            if !begun && !is_alone && !messages.is_empty() {
                begun = true;
                self.begin(s, commit, &of, out)?;
            }
            messages.into_iter().try_for_each(|message| out(at, of.xid, message))?;
        }
        if begun {
            let mut writer = self.writer();
            writer.commit(&of);
            out(of.end, of.xid, writer.out)?;
        }
        Ok(())
    }

    fn begin(
        &self,
        s: &mut Session,
        commit: &Commit,
        of: &Transaction,
        out: Out<'_>,
    ) -> SqlResult<()> {
        let mut writer = self.writer();
        writer.begin(of);
        out(of.commit, of.xid, writer.out)?;
        let Some((origin, at)) = commit.origin else { return Ok(()) };
        let filter = [(pg_replication_origin::ROIDENT, origin.into())];
        let found = s.catalog().scan(s, PgReplicationOrigin::CATALOG, &filter)?;
        let Some(row) = found.first() else { return Ok(()) };
        let mut writer = self.writer();
        writer.origin(s, &PgReplicationOrigin::of(row)?.roname, at)?;
        out(of.commit, of.xid, writer.out)
    }
}

impl Wanted for PgOutput {
    fn tables(&mut self, past: &mut Session) -> SqlResult<Vec<Rc<Relation>>> {
        self.entries.clear();
        self.load(past)?;
        if self.publications.is_empty() {
            return Ok(Vec::new());
        }
        let kind = [(pg_class::RELKIND, pg_class::RELKIND_RELATION.into())];
        let mut tables = Vec::new();
        for row in past.catalog().scan(past, PgClass::CATALOG, &kind)? {
            let class = PgClass::of(&row)?;
            if !is_publishable(&class) {
                continue;
            }
            let table = past.relation(class.oid)?;
            let entry = self.entry(past, &table)?;
            if [Action::Insert, Action::Update, Action::Delete].iter().any(|a| entry.publishes(*a))
            {
                tables.push(table);
            }
        }
        Ok(tables)
    }
}

/// What is done with a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Insert,
    Update,
    Delete,
    Truncate,
}

fn passes(s: &mut Session, filter: &Node, row: &Row) -> SqlResult<bool> {
    let value = teseladb_rel_exec::evaluate(s, filter, row)?;
    value.map_or(Ok(false), |v| v.as_bool())
}

/// `pgoutput_row_filter`: whether a change is published, and as what. A row that begins to be of the publication is new for
/// who reads, and one that stops being is gone.
fn filter(
    s: &mut Session,
    entry: &Entry,
    action: Action,
    old: Option<&Row>,
    new: Option<&Row>,
) -> SqlResult<Option<Action>> {
    let Some(filter) = entry.filters.get(action as usize).and_then(Option::as_ref) else {
        return Ok(Some(action));
    };
    let (Some(old), Some(new)) = (old, new) else {
        let only = new.or(old).ok_or_else(|| SqlError::internal("a change without rows"))?;
        return Ok(passes(s, filter, only)?.then_some(action));
    };
    Ok(match (passes(s, filter, old)?, passes(s, filter, new)?) {
        (false, false) => None,
        (false, true) => Some(Action::Insert),
        (true, false) => Some(Action::Delete),
        (true, true) => Some(action),
    })
}
