//! Translated from replication/logical/sequencesync.c of the reference (see NOTICE): how the values of the sequences of a
//! subscription are copied.

use teseladb_rel_catalog::acl::{AclResult, class_check};
use teseladb_rel_catalog::lock;
use teseladb_rel_catalog::lsyscache::{get_namespace_name, get_rel_name, get_rel_namespace};
use teseladb_rel_core::ids::{pg_class, pg_sequence as q};
use teseladb_rel_core::quote::quote_literal;
use teseladb_rel_core::{
    CacheId, Datum, Oid, Session, Severity, SqlError, SqlResult, functions, states,
};
use teseladb_rel_nodes::ACL_UPDATE;
use teseladb_rel_types::ids::parse_lsn;

use super::rows::as_owner;
use super::{Step, Worker, launcher, log};
use crate::logical::subscription::publisher::Publisher;
use crate::logical::subscription::{self, Wanted};
use crate::logical::workers::{self, Job, Work};
use crate::logical::{Lsn, node, not_now};
use crate::{dispatch, guc, portal};

/// How many are asked for at a time.
const BATCH: usize = 100;
/// The version from which a publisher gives them.
const SEQUENCES: i32 = 190_000;
/// How many columns come of each one.
const COLUMNS: usize = 11;

/// A sequence to copy.
#[derive(Clone, Debug)]
struct Sequence {
    oid: Oid,
    schema: String,
    name: String,
    /// Whether the publisher said something of it.
    found: bool,
}

/// What became of one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Became {
    Done,
    /// It is not the same as there.
    Other,
    /// The owner cannot change it here.
    NoRightHere,
    /// The role of the connection cannot read it there.
    NoRightThere,
    /// Somebody dropped it.
    Dropped,
    /// It is no longer of the subscription.
    NotIts,
}

/// Those that could not be copied, each one as it is written.
#[derive(Default)]
struct Failures {
    other: Vec<String>,
    here: Vec<String>,
    there: Vec<String>,
    missing: Vec<String>,
}

fn warning(text: String) -> SqlError {
    let code = states::OBJECT_NOT_IN_PREREQUISITE_STATE;
    SqlError::message(Severity::Warning, code, text)
}

impl Failures {
    /// `report_sequence_errors`.
    fn report(self, s: &mut Session, subscription: &str, as_owner: bool) -> SqlResult<()> {
        let mut any = false;
        let mut told = |names: Vec<String>, one: &str, many: &str| {
            let is_one = names.len() == 1;
            let what = if is_one { one } else { many };
            let text = (!names.is_empty()).then(|| format!("{what} ({})", names.join(", ")));
            any |= text.is_some();
            text.map(|text| (warning(text), if is_one { "sequence" } else { "sequences" }))
        };
        let other = told(
            self.other,
            "mismatched or renamed sequence on subscriber",
            "mismatched or renamed sequences on subscriber",
        );
        let here = told(
            self.here,
            "insufficient privileges on subscriber sequence",
            "insufficient privileges on subscriber sequences",
        );
        let there = told(
            self.there,
            "insufficient privileges on publisher sequence",
            "insufficient privileges on publisher sequences",
        );
        let missing =
            told(self.missing, "missing sequence on publisher", "missing sequences on publisher");
        if !any {
            return Ok(());
        }
        let here = here.map(|(e, which)| {
            if !as_owner {
                return (e, which);
            }
            let hint =
                format!("Grant UPDATE on the {which} to the subscription owner on the subscriber.");
            (e.hint(hint), which)
        });
        let there = there.map(|(e, which)| {
            let hint = format!(
                "Grant SELECT on the {which} to the role used for the replication connection on the publisher."
            );
            (e.hint(hint), which)
        });
        for (e, _) in [other, here, there, missing].into_iter().flatten() {
            s.notice(e);
        }
        Err(not_now(format!(
            "logical replication sequence synchronization failed for subscription \"{subscription}\""
        )))
    }
}

/// What came of a sequence.
struct Row(Vec<Option<String>>);

impl Row {
    fn text(&self, at: usize) -> Option<&str> {
        self.0.get(at)?.as_deref()
    }

    fn number(&self, at: usize) -> SqlResult<i64> {
        let given = self.text(at).unwrap_or_default();
        let wrong = || SqlError::new(states::PROTOCOL_VIOLATION, "invalid query response");
        given.parse().map_err(|_| wrong())
    }

    fn is_true(&self, at: usize) -> bool {
        self.text(at) == Some("t")
    }
}

/// Whether a sequence here has the parameters of the one there.
fn is_same(s: &mut Session, of: &Sequence, row: &Row) -> SqlResult<bool> {
    let missing = || SqlError::internal(format!("cache lookup failed for sequence {}", of.oid));
    let here = s.lookup(CacheId::Seqrelid, &[of.oid.into()])?.ok_or_else(missing)?;
    let mut same = i64::from(here.oid(q::SEQTYPID)?.0) == row.number(5)?;
    for (at, column) in [(6, q::SEQSTART), (7, q::SEQINCREMENT), (8, q::SEQMIN), (9, q::SEQMAX)] {
        same &= here.need(column)?.as_i64()? == row.number(at)?;
    }
    same &= here.bool(q::SEQCYCLE)? == row.is_true(10);
    let namespace = get_rel_namespace(s, of.oid)?;
    let schema = get_namespace_name(s, namespace)?;
    let name = get_rel_name(s, of.oid)?;
    Ok(same && schema.as_deref() == Some(&*of.schema) && name.as_deref() == Some(&*of.name))
}

/// The schema and the name of a sequence that is still here, once it is locked.
fn open(s: &mut Session, oid: Oid, mode: i32) -> SqlResult<bool> {
    let txn = s.txn();
    txn.lock_table(s, oid, mode, teseladb_rel_core::services::WaitPolicy::Block)?;
    Ok(s.lookup(CacheId::Reloid, &[oid.into()])?.is_some())
}

impl Worker {
    /// Has the sequences copied, if there are some to copy: `ProcessSequencesForSync`.
    pub(super) fn starts_sequences(&mut self, s: &mut Session) -> SqlResult<()> {
        let id = self.of.oid;
        if !self.syncing.has_sequences {
            return Ok(());
        }
        let all = workers::find(s, id)?;
        if all.iter().any(|a| a.applying.as_ref().is_some_and(|w| w.work == Work::Sequences)) {
            return Ok(());
        }
        let (now, pause) = (s.env().now(), launcher::pause(s));
        if self.syncing.sequences_at.is_some_and(|at| now - at < pause)
            || !launcher::has_place(s, id)?
        {
            return Ok(());
        }
        let job = Job::of(&self.of, Work::Sequences);
        launcher::start(s, &job)?;
        self.syncing.sequences_at = Some(now);
        Ok(())
    }

    /// `LogicalRepSyncSequences`.
    pub(super) fn copy_sequences(&mut self, s: &mut Session) -> Step<()> {
        self.reread_alone(s)?;
        let id = self.of.oid;
        let mut all = dispatch::in_transaction(s, |s| {
            let mut all = Vec::new();
            for of in subscription::relations(s, id, Wanted::Sequences, true)? {
                if of.srsubstate != subscription::INIT || !open(s, of.srrelid, lock::ACCESS_SHARE)?
                {
                    continue;
                }
                let namespace = get_rel_namespace(s, of.srrelid)?;
                all.push(Sequence {
                    oid: of.srrelid,
                    schema: get_namespace_name(s, namespace)?.unwrap_or_default().to_string(),
                    name: get_rel_name(s, of.srrelid)?.unwrap_or_default().to_string(),
                    found: false,
                });
            }
            Ok(all)
        })?;
        if all.is_empty() {
            return self.finish(s);
        }
        let system = node::system_identifier(s)?;
        let name = self.of.subname.clone();
        let application = format!("pg_{id}_sequence_sync_{system}");
        let mut link = self.connect(s, &application)?.map_err(|why| {
            let text = format!(
                "sequencesync worker for subscription \"{name}\" could not connect to the publisher: {why}"
            );
            SqlError::new(states::CONNECTION_FAILURE, text)
        })?;
        if link.link.version() < SEQUENCES {
            let old = teseladb_names::rel::OLD_PUBLISHER;
            return Err(not_now(format!("cannot synchronize sequences {old}")).into());
        }
        let mut failures = Failures::default();
        for batch in all.chunks_mut(BATCH) {
            dispatch::begin(s)?;
            self.reread(s)?;
            portal::with_snapshot(s, |s| self.copy_batch(s, &mut link, batch, &mut failures))?;
            dispatch::finish(s)?;
        }
        failures.report(s, &name, self.of.subrunasowner)?;
        self.finish(s)
    }

    /// Copies some of them: a turn of `copy_sequences`.
    fn copy_batch(
        &self,
        s: &mut Session,
        link: &mut Publisher,
        batch: &mut [Sequence],
        failures: &mut Failures,
    ) -> SqlResult<()> {
        let subscription = &self.of.subname;
        let asked = batch.iter().enumerate().map(|(at, of)| {
            format!("({}, {}, {at})", quote_literal(&of.schema), quote_literal(&of.name))
        });
        let query = format!(
            "SELECT s.seqidx, has_sequence_privilege(c.oid, 'SELECT'),\n       ps.*, seq.seqtypid,\n       \
             seq.seqstart, seq.seqincrement, seq.seqmin,\n       seq.seqmax, seq.seqcycle\n\
             FROM ( VALUES {} ) AS s (schname, seqname, seqidx)\n\
             JOIN pg_namespace n ON n.nspname = s.schname\n\
             JOIN pg_class c ON c.relnamespace = n.oid AND c.relname = s.seqname\n\
             JOIN pg_sequence seq ON seq.seqrelid = c.oid\n\
             JOIN LATERAL pg_get_sequence_data(seq.seqrelid) AS ps ON true\n",
            asked.collect::<Vec<_>>().join(", ")
        );
        let failed = "could not fetch sequence information from the publisher";
        for row in link.run(s, &query)?.rows(states::CONNECTION_FAILURE, failed)? {
            s.check()?;
            guc::reload(s)?;
            let row = Row(row);
            let at = row.number(0)?;
            let of =
                usize::try_from(at).ok().and_then(|at| batch.get_mut(at)).ok_or_else(|| {
                    let text = format!("invalid sequence index {at} received from the publisher");
                    SqlError::internal(text)
                })?;
            let became = self.copy_one(s, of, &row).map_err(|e| {
                let (schema, name) = (&of.schema, &of.name);
                e.within(format!(
                    "synchronizing sequence \"{schema}.{name}\" for subscription \"{subscription}\""
                ))
            })?;
            let named = format!("\"{}.{}\"", of.schema, of.name);
            match became {
                Became::Done => {}
                Became::Other => failures.other.push(named),
                Became::NoRightHere => failures.here.push(named),
                Became::NoRightThere => failures.there.push(named),
                Became::Dropped if of.found => log(
                    s,
                    format!(
                        "skip synchronization of sequence {named} because it has been dropped concurrently"
                    ),
                ),
                Became::Dropped => {}
                Became::NotIts => log(
                    s,
                    format!(
                        "skip synchronization of sequence {named} because it is no longer part of subscription \"{subscription}\""
                    ),
                ),
            }
        }
        let missing = batch.iter().filter(|of| !of.found);
        failures.missing.extend(missing.map(|of| format!("\"{}.{}\"", of.schema, of.name)));
        Ok(())
    }

    /// `get_and_validate_seq_info` and `copy_sequence`.
    fn copy_one(&self, s: &mut Session, of: &mut Sequence, row: &Row) -> SqlResult<Became> {
        let is_here = open(s, of.oid, lock::ROW_EXCLUSIVE)?;
        if row.0.len() != COLUMNS {
            return Err(SqlError::new(states::PROTOCOL_VIOLATION, "invalid query response"));
        }
        // It was dropped there while this was asked.
        let Some(may_read) = row.text(1) else { return Ok(Became::Dropped) };
        if row.text(2).is_none() {
            if may_read == "t" {
                return Ok(Became::Dropped);
            }
            of.found = true;
            return Ok(Became::NoRightThere);
        }
        of.found = true;
        if !is_here {
            return Ok(Became::Dropped);
        }
        if !is_same(s, of, row)? {
            return Ok(Became::Other);
        }
        let (id, oid) = (self.of.oid, of.oid);
        subscription::lock_one(s, id, lock::ACCESS_SHARE)?;
        if subscription::state_of(s, id, oid)?.is_none() {
            return Ok(Became::NotIts);
        }
        let (value, is_called) = (row.number(2)?, row.is_true(3));
        let at: Lsn = parse_lsn(row.text(4).unwrap_or_default())?;
        let set = |s: &mut Session| {
            let user = s.user;
            if class_check(s, oid, user, ACL_UPDATE)? != AclResult::Ok {
                return Ok(false);
            }
            let args = [Some(oid.into()), Some(Datum::Int8(value)), Some(Datum::Bool(is_called))];
            s.call(functions::F_SETVAL_REGCLASS_INT8_BOOL, Oid::INVALID, &args)?;
            Ok(true)
        };
        let owner = s.relation(oid)?.row.oid(pg_class::RELOWNER)?;
        let done = if self.of.subrunasowner { set(s)? } else { as_owner(s, owner, set)? };
        if !done {
            return Ok(Became::NoRightHere);
        }
        subscription::set_state(s, id, oid, subscription::READY, at)?;
        Ok(Became::Done)
    }
}
