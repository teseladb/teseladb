//! `ANALYZE` of the tables that have changed enough, that a node runs now and then. The limits are translated from
//! postmaster/autovacuum.c of the reference (see NOTICE). Each session tells how many
//! rows of a table it has changed when they are enough, so a few of them may not be counted yet.

use teseladb_keys::rel::{DESCRIPTOR, TableSpace};
use teseladb_rel_core::ids::{pg_class, pg_statistic};
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Datum, FnCall, Oid, Relation, Row, Session, SqlError, SqlResult};

use super::{Options, relation};
use crate::heap::changes;
use crate::index::class::written;
use crate::key::corrupted;
use crate::kv::{KvHandle, KvSource, ReadAt, WriteBatch};
use crate::online::alone;
use crate::store::RelStore;
use crate::table::space_of;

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

/// How much a table has changed since its statistics were worked out.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Need {
    /// `anl`: what it has changed over what it can.
    pub score: f64,
    /// Whether the statistics are old and the node may work them out.
    pub due: bool,
}

/// `relation_needs_vacanalyze`, without the vacuum, which no table needs. `None` for what has no statistics of its own.
fn need(s: &mut Session, source: &dyn KvSource, rel: &Relation) -> SqlResult<Option<Need>> {
    let kept = matches!(rel.kind, pg_class::RELKIND_RELATION | pg_class::RELKIND_MATVIEW);
    let temporary = rel.row.need(pg_class::RELPERSISTENCE)?.as_char()?;
    if !kept || temporary == pg_class::RELPERSISTENCE_TEMP {
        return Ok(None);
    }
    if rel.oid == pg_statistic::STATISTIC_RELATION_ID {
        return Ok(Some(Need::default()));
    }
    let options = written(rel.row.get(pg_class::RELOPTIONS))?;
    let given = |name: &str| options.iter().find(|(o, _)| o == name).map(|(_, value)| &**value);
    let refused = |v: &str| matches!(v, "false" | "off" | "no" | "0");
    let enabled = s.guc.on("autovacuum", true) && !given("autovacuum_enabled").is_some_and(refused);
    let number = |name: &str| given(name).and_then(|v| v.parse::<f64>().ok()).filter(|n| *n >= 0.0);
    let base = number("autovacuum_analyze_threshold")
        .unwrap_or_else(|| s.guc.int("autovacuum_analyze_threshold", 50) as f64);
    let scale = number("autovacuum_analyze_scale_factor")
        .unwrap_or_else(|| s.guc.real("autovacuum_analyze_scale_factor", 0.1));
    let rows = f64::from(rel.row.need(pg_class::RELTUPLES)?.as_f32()?).max(0.0);
    let space = space_of(s, rel)?;
    let (kv, at) = (source.kv(s)?, source.at(s)?);
    let changed = changes(&kv, space)?;
    let before = match kv.borrow_mut().get(&key(space), at)? {
        Some(value) => {
            let bytes = value.bytes[..].try_into();
            u64::from_be_bytes(bytes.map_err(|_| corrupted("how much a table changed"))?)
        }
        None => 0,
    };
    let (changed, limit) = (changed.saturating_sub(before) as f64, base + scale * rows);
    let score = changed / limit.max(1.0) * s.guc.real("autovacuum_analyze_score_weight", 1.0);
    Ok(Some(Need { score, due: enabled && changed > limit }))
}

fn is_due(s: &mut Session, source: &dyn KvSource, rel: &Relation) -> SqlResult<bool> {
    Ok(need(s, source, rel)?.is_some_and(|n| n.due))
}

/// `pg_stat_get_autovacuum_scores`: the rows of each table have no old versions to remove and nothing to freeze.
pub fn scores(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let source = RelStore::of(s)?.source;
    let catalog = s.catalog();
    let mut rows = Vec::new();
    for row in catalog.scan(s, pg_class::RELATION_RELATION_ID, &[])? {
        s.check()?;
        let oid = row.oid(pg_class::OID)?;
        let Some(rel) = catalog.relation(s, oid)? else { continue };
        let Some(Need { score, due }) = need(s, &*source, &rel)? else { continue };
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
    let mut out = Vec::new();
    for row in catalog.scan(s, pg_class::RELATION_RELATION_ID, &[])? {
        s.check()?;
        let oid = row.oid(pg_class::OID)?;
        let Some(rel) = catalog.relation(s, oid)? else { continue };
        if is_due(s, &*source, &rel)? {
            out.push(oid);
        }
    }
    Ok(out)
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
            if !is_due(s, &*source, &rel)? {
                return Ok(());
            }
            relation(s, table, &Options { auto: true, ..Options::default() })
        });
        errors.extend(done.err());
    }
    Ok(errors)
}
