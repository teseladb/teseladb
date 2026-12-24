//! Translated from statistics/relation_stats.c of the reference (see NOTICE): how large a relation is said to be.

use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::ids::pg_type::{FLOAT4OID, INT4OID, TEXTOID};
use teseladb_rel_core::{Datum, FnCall, Oid, Session, SqlResult};

use super::{Argument, Arguments, Result, seen, target, warn_value};

const SCHEMA: usize = 0;
const NAME: usize = 1;
const PAGES: usize = 2;
const TUPLES: usize = 3;
const VISIBLE: usize = 4;
const FROZEN: usize = 5;

static KNOWN: [Argument; 6] = [
    ("schemaname", TEXTOID),
    ("relname", TEXTOID),
    ("relpages", INT4OID),
    ("reltuples", FLOAT4OID),
    ("relallvisible", INT4OID),
    ("relallfrozen", INT4OID),
];

/// `relation_statistics_update`: whether all was put back.
fn update(s: &mut Session, args: &Arguments) -> SqlResult<bool> {
    let relation = target(s, args.text(SCHEMA)?, args.text(NAME)?)?;
    set(s, args, relation)
}

/// `import_relation_statistics`: how many pages and rows another place says that a table has.
pub fn import(s: &mut Session, relation: Oid, pages: u32, rows: f32) -> SqlResult<bool> {
    let values = vec![None, None, Some((pages as i32).into()), Some(rows.into()), None, None];
    set(s, &Arguments { known: &KNOWN, values }, relation)
}

/// `relation_statistics_update_internal`
fn set(s: &mut Session, args: &Arguments, relation: Oid) -> SqlResult<bool> {
    let mut good = true;
    let mut tuples = args.get(TUPLES).cloned();
    if let Some(value) = &tuples {
        let value = value.as_f32()?;
        let wrong = if !value.is_finite() {
            Some("be a finite value")
        } else {
            (value < -1.0).then_some("not be less than -1.0")
        };
        if let Some(wrong) = wrong {
            warn_value(s, format!("argument \"{}\" must {wrong}", KNOWN[TUPLES].0));
            tuples = None;
            good = false;
        }
    }
    let rel = s.relation(relation)?;
    let given = [
        (pg_class::RELPAGES, args.get(PAGES).cloned()),
        (pg_class::RELTUPLES, tuples),
        (pg_class::RELALLVISIBLE, args.get(VISIBLE).cloned()),
        (pg_class::RELALLFROZEN, args.get(FROZEN).cloned()),
    ];
    let row = given
        .into_iter()
        .filter(|(_, value)| value.is_some())
        .fold((*rel.row).clone(), |row, (column, value)| row.with(column, value));
    if row != *rel.row {
        let catalog = s.catalog();
        catalog.update(s, pg_class::RELATION_RELATION_ID, row)?;
    }
    seen(s)?;
    Ok(good)
}

/// `pg_clear_relation_stats`: leaves a relation as if it had not been analyzed.
pub fn clear(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let none = [None, None, Some(0.into()), Some((-1.0f32).into()), Some(0.into()), Some(0.into())];
    let mut args = Arguments { known: &KNOWN, values: none.into() };
    args.values[SCHEMA] = c.arg_opt(0).cloned();
    args.values[NAME] = c.arg_opt(1).cloned();
    update(s, &args)?;
    Ok(Some(Datum::text("")))
}

/// `pg_restore_relation_stats`
pub fn restore(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let (args, good) = Arguments::pairs(s, &KNOWN, c)?;
    let all = update(s, &args)?;
    Ok(Some((good && all).into()))
}
