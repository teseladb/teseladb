//! `ANALYZE` of the tables that have changed enough, that a node runs now and then. The limits are translated from
//! postmaster/autovacuum.c of the reference (see NOTICE). Each session tells how many
//! rows of a table it has changed when they are enough, so a few of them may not be counted yet.

use std::rc::Rc;

use teseladb_keys::rel::{DESCRIPTOR, TableSpace};
use teseladb_rel_core::ids::{pg_class, pg_statistic};
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Datum, FnCall, Oid, Relation, Row, Session, SqlError, SqlResult};

use super::{Options, relation};
use crate::heap::{changes, changes_at_most};
use crate::index::class::written;
use crate::key::corrupted;
use crate::kv::{KvHandle, KvSource, ReadAt, WriteBatch};
use crate::online::alone;
use crate::store::RelStore;
use crate::table::{space_in, space_of};

/// What follows the descriptor of a table in the key of how much it had changed when it was last analyzed.
const ANALYZED: u8 = 2;
/// `ShareUpdateExclusiveLock`.
const LOCK: i32 = 4;

fn key(space: TableSpace) -> Vec<u8> {
    let mut key = space.part(DESCRIPTOR);
    key.extend_from_slice(&0u32.to_be_bytes());
    key.push(ANALYZED);
    key
}

/// Notes in the transaction that a table was analyzed when it had changed so much.
pub fn note(kv: &KvHandle, at: ReadAt, space: TableSpace, changed: u64) -> SqlResult<()> {
    let mut batch = WriteBatch { at, ..WriteBatch::default() };
    batch.put(key(space), changed.to_be_bytes().to_vec());
    kv.borrow_mut().write(batch).map(|_| ())
}

/// Notes in the transaction that the statistics of a table are those of the rows it has.
pub fn note_now(s: &mut Session, rel: &Relation) -> SqlResult<()> {
    let (source, space) = (RelStore::of(s)?.source, space_of(s, rel)?);
    let (kv, at) = (source.kv(s)?, source.at(s)?);
    let changed = changes(&kv, space)?;
    note(&kv, at, space, changed)
}

/// How much a table has changed since its statistics were worked out.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Need {
    /// `anl`: what it has changed over what it can.
    pub score: f64,
    /// Whether the statistics are old and the node may work them out.
    pub due: bool,
}

/// `relation_needs_vacanalyze` for some rows of `pg_class`, without the vacuum, which no table needs. `None` for what has no
/// statistics of its own. The rows are enough: a node asks this now and then of every table it has. With `only_due` the
/// score of one that is not due may be a little high: what they changed is read for all at once, and only one that may be
/// due is asked for its own.
fn needs(
    s: &mut Session,
    source: &dyn KvSource,
    rows: &[Rc<Row>],
    only_due: bool,
) -> SqlResult<Vec<Option<Need>>> {
    let mut out = vec![None; rows.len()];
    let mut asked = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let kind = row.need(pg_class::RELKIND)?.as_char()?;
        let persistence = row.need(pg_class::RELPERSISTENCE)?.as_char()?;
        let kept = matches!(kind, pg_class::RELKIND_RELATION | pg_class::RELKIND_MATVIEW);
        if !kept || persistence == pg_class::RELPERSISTENCE_TEMP {
            continue;
        }
        let oid = row.oid(pg_class::OID)?;
        if oid == pg_statistic::STATISTIC_RELATION_ID {
            out[i] = Some(Need::default());
        } else {
            asked.push((i, space_in(s, row, oid)?));
        }
    }
    let (kv, at) = (source.kv(s)?, source.at(s)?);
    let keys: Vec<_> = asked.iter().map(|(_, space)| key(*space)).collect();
    let before = kv.borrow_mut().get_many(&keys, at)?;
    let most = if only_due {
        let spaces: Vec<_> = asked.iter().map(|(_, space)| *space).collect();
        changes_at_most(&kv, &spaces, at)?.into_iter().map(Some).collect()
    } else {
        vec![None; asked.len()]
    };
    for (((i, space), before), most) in asked.into_iter().zip(before).zip(most) {
        s.check()?;
        let before = before.map(|value| {
            let bytes = value.bytes[..].try_into();
            bytes.map(u64::from_be_bytes).map_err(|_| corrupted("how much a table changed"))
        });
        let before = before.transpose()?.unwrap_or(0);
        if let Some(most) = most {
            let need = score(s, &rows[i], most.saturating_sub(before))?;
            if !need.due {
                out[i] = Some(need);
                continue;
            }
        }
        out[i] = Some(score(s, &rows[i], changes(&kv, space)?.saturating_sub(before))?);
    }
    Ok(out)
}

/// How much some changes are for a table.
fn score(s: &mut Session, row: &Row, changed: u64) -> SqlResult<Need> {
    let options = written(row.get(pg_class::RELOPTIONS))?;
    let given = |name: &str| options.iter().find(|(o, _)| o == name).map(|(_, value)| &**value);
    let refused = |v: &str| matches!(v, "false" | "off" | "no" | "0");
    let enabled = s.guc.on("autovacuum", true) && !given("autovacuum_enabled").is_some_and(refused);
    let number = |name: &str| given(name).and_then(|v| v.parse::<f64>().ok()).filter(|n| *n >= 0.0);
    let base = number("autovacuum_analyze_threshold")
        .unwrap_or_else(|| s.guc.int("autovacuum_analyze_threshold", 50) as f64);
    let scale = number("autovacuum_analyze_scale_factor")
        .unwrap_or_else(|| s.guc.real("autovacuum_analyze_scale_factor", 0.1));
    let rows = f64::from(row.need(pg_class::RELTUPLES)?.as_f32()?).max(0.0);
    let (changed, limit) = (changed as f64, base + scale * rows);
    let score = changed / limit.max(1.0) * s.guc.real("autovacuum_analyze_score_weight", 1.0);
    Ok(Need { score, due: enabled && changed > limit })
}

/// `pg_stat_get_autovacuum_scores`: the rows of each table have no old versions to remove and nothing to freeze.
pub fn scores(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let source = RelStore::of(s)?.source;
    let catalog = s.catalog();
    let mut rows = Vec::new();
    let classes = catalog.scan(s, pg_class::RELATION_RELATION_ID, &[])?;
    for (row, need) in classes.iter().zip(needs(s, &*source, &classes, false)?) {
        let Some(Need { score, due }) = need else { continue };
        let oid = row.oid(pg_class::OID)?;
        let none = Datum::from(0.0f64);
        let values: [Datum; 10] = [
            oid.into(),
            score.into(),
            none.clone(),
            none.clone(),
            none.clone(),
            none,
            score.into(),
            false.into(),
            due.into(),
            false.into(),
        ];
        rows.push(Row(values.map(Some).to_vec()));
    }
    c.state.set.rows = Some(rows);
    Ok(None)
}

/// The tables of the database whose statistics are old.
pub fn due(s: &mut Session) -> SqlResult<Vec<Oid>> {
    let source = RelStore::of(s)?.source;
    let catalog = s.catalog();
    let classes = catalog.scan(s, pg_class::RELATION_RELATION_ID, &[])?;
    let needs = needs(s, &*source, &classes, true)?;
    let due = classes.iter().zip(needs).filter(|(_, need)| need.is_some_and(|n| n.due));
    due.map(|(row, _)| row.oid(pg_class::OID)).collect()
}

/// Analyzes those tables, each in its own transaction and outside any other, and gives the errors of those that could not
/// be. One that is locked is left for the next time.
pub fn run(s: &mut Session) -> SqlResult<Vec<SqlError>> {
    if !s.guc.on("autovacuum", true) {
        return Ok(Vec::new());
    }
    let mut errors = Vec::new();
    for table in alone(s, due)? {
        let done = alone(s, |s| {
            let txn = s.txn();
            if !txn.lock_table(s, table, LOCK, WaitPolicy::Skip)? {
                return Ok(());
            }
            let source = RelStore::of(s)?.source;
            let catalog = s.catalog();
            // It may be gone, or somebody may have done it.
            let Some(rel) = catalog.relation(s, table)? else { return Ok(()) };
            let need = needs(s, &*source, std::slice::from_ref(&rel.row), true)?;
            if !need[0].is_some_and(|n| n.due) {
                return Ok(());
            }
            relation(s, table, &Options { auto: true, ..Options::default() })
        });
        errors.extend(done.err());
    }
    Ok(errors)
}
