//! `readAt` of `$vectorSearch`, `$search` and `$searchMeta` (026 FR-043, D-221, `contracts/embed-index.md`): with
//! `readAt: "indexed"` the whole statement reads at the lowest mark up to which the search indexes it uses already
//! embedded, a coherent snapshot read with no wait, and a `$lookup` of the same pipeline reads that snapshot too. With
//! `"latest"`, the default, the search waits for its index to embed what its read sees (FR-042).
//!
//! The option is refused with 263 `OperationNotSupportedInTransaction` inside a transaction and with `BadValue` beside
//! a `readConcern` of level `linearizable` or `snapshot`. In a causal session it prevails over `afterClusterTime`, and
//! the reply's `operationTime` is the mark it read.

use std::cell::Cell;

use teseladb_bson::{Document, Value};
use teseladb_hlc::Hlc;
use teseladb_meta::catalog::Namespace;
use teseladb_sql::vars::{VECTOR_READ_AT_INDEXED, VECTOR_READ_AT_VALUES};

use super::{Backend, Ctx};
use crate::error::{BAD_VALUE, CommandError, OPERATION_NOT_SUPPORTED_IN_TRANSACTION};

/// The option of the search stages.
pub const READ_AT: &str = "readAt";
/// The stages that take [`READ_AT`].
pub const SEARCH_STAGES: [&str; 3] = ["$vectorSearch", "$search", "$searchMeta"];
/// The index a `$search` or `$searchMeta` without `index` reads.
const DEFAULT_INDEX: &str = "default";
/// The read concern levels [`READ_AT`] refuses.
const REFUSED_LEVELS: [&str; 2] = ["linearizable", "snapshot"];

thread_local! {
    /// The mark the command running on this thread read at under `readAt: "indexed"`, for its reply's `operationTime`.
    static READ: Cell<Option<Hlc>> = const { Cell::new(None) };
}

/// The mark the last command of this thread read at under `readAt: "indexed"`, taken.
pub fn take_read_mark() -> Option<Hlc> {
    READ.with(Cell::take)
}

/// An `aggregate` command with the [`READ_AT`] of its search stages taken out, and the indexes whose stage asked for
/// `"indexed"`.
#[derive(Clone, Debug, PartialEq)]
pub struct Stripped {
    /// The command without the option, which the stages' parsers do not know.
    pub cmd: Document,
    /// The indexes read at their embedded mark; empty when every stage asked for `"latest"`.
    pub indexed: Vec<String>,
}

/// `cmd` without the [`READ_AT`] of the search stages of its pipeline; `None` when no stage has one.
///
/// # Errors
///
/// `BadValue` for a value that is not one of [`VECTOR_READ_AT_VALUES`].
pub fn strip(cmd: &Document) -> Result<Option<Stripped>, CommandError> {
    let Some(Value::Array(stages)) = cmd.get("pipeline") else { return Ok(None) };
    let mut indexed = Vec::new();
    let mut found = false;
    let mut out = Vec::with_capacity(stages.len());
    for stage in stages {
        let Some((name, spec)) = search_stage(stage) else {
            out.push(stage.clone());
            continue;
        };
        let Some(value) = spec.get(READ_AT) else {
            out.push(stage.clone());
            continue;
        };
        found = true;
        let value = match value {
            Value::String(s) if VECTOR_READ_AT_VALUES.contains(&s.as_str()) => s.as_str(),
            other => {
                return Err(CommandError::new(
                    BAD_VALUE,
                    format!(
                        "{name}.{READ_AT} must be one of {VECTOR_READ_AT_VALUES:?}, not {other:?}"
                    ),
                ));
            }
        };
        if value == VECTOR_READ_AT_INDEXED {
            let index = match spec.get("index") {
                Some(Value::String(i)) => i.clone(),
                _ => DEFAULT_INDEX.to_owned(),
            };
            indexed.push(index);
        }
        let kept = spec
            .iter()
            .filter(|(k, _)| *k != READ_AT)
            .fold(Document::new(), |d, (k, v)| d.with(k, v.clone()));
        out.push(Value::Document(Document::new().with(name, kept)));
    }
    if !found {
        return Ok(None);
    }
    let cmd = cmd.iter().fold(Document::new(), |d, (k, v)| match k {
        "pipeline" => d.with(k, Value::Array(out.clone())),
        _ => d.with(k, v.clone()),
    });
    Ok(Some(Stripped { cmd, indexed }))
}

/// The name and the specification of `stage` when it is one of [`SEARCH_STAGES`].
fn search_stage(stage: &Value) -> Option<(&str, &Document)> {
    let Value::Document(d) = stage else { return None };
    match d.iter().next() {
        Some((name, Value::Document(spec))) if SEARCH_STAGES.contains(&name) => Some((name, spec)),
        _ => None,
    }
}

/// Checks that `cmd`, whose stages asked for `"indexed"`, may read at the embedded mark.
///
/// # Errors
///
/// 263 inside a transaction, `BadValue` with a `readConcern` of level `linearizable` or `snapshot`.
pub fn check(cmd: &Document) -> Result<(), CommandError> {
    if matches!(super::txn::fields("aggregate", cmd), Ok(Some(_))) {
        return Err(CommandError::new(
            OPERATION_NOT_SUPPORTED_IN_TRANSACTION,
            format!("{READ_AT}: \"{VECTOR_READ_AT_INDEXED}\" cannot run in a transaction"),
        ));
    }
    let level = match cmd.get("readConcern") {
        Some(Value::Document(rc)) => match rc.get("level") {
            Some(Value::String(l)) => Some(l.as_str()),
            _ => None,
        },
        _ => None,
    };
    if let Some(level) = level.filter(|l| REFUSED_LEVELS.contains(l)) {
        return Err(CommandError::new(
            BAD_VALUE,
            format!(
                "{READ_AT}: \"{VECTOR_READ_AT_INDEXED}\" cannot be used with readConcern level {level}"
            ),
        ));
    }
    Ok(())
}

/// Makes the command of `ctx` read at the lowest mark up to which this node's segments of the indexes `indexed` of
/// its collection embedded every write, instead of the mark its read concern gave, and keeps that mark for the reply's
/// `operationTime`. Without segments of any of them, the read keeps its mark.
pub fn read_at_indexed<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>, indexed: &[String]) {
    let Some(Value::String(coll)) = ctx.cmd.iter().next().map(|(_, v)| v) else { return };
    let ns = Namespace { db: ctx.db.to_owned(), coll: coll.clone() };
    let mark = indexed
        .iter()
        .filter_map(|index| {
            super::search_ops::embedded_mark(&mut *ctx.backend, ctx.shared, &ns, index)
        })
        .min();
    let Some(at) = mark else { return };
    let given = ctx.backend.read_mark();
    let mark = teseladb_txn::causal::ReadMark { at, learned: false, uncertain_to: None };
    ctx.backend
        .set_read_mark(Some(given.map_or(mark, |g| teseladb_txn::causal::ReadMark { at, ..g })));
    READ.with(|r| r.set(Some(at)));
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
