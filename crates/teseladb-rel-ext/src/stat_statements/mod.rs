//! `pg_stat_statements`: how many times each statement ran and what it took. Translated from
//! contrib/pg_stat_statements/pg_stat_statements.c of the reference (see NOTICE).
//!
//! The statements are kept in memory, a table in each core, and their texts with them: the reference has the texts in a file
//! because its shared memory cannot grow.

mod normalize;
mod table;
mod track;

use std::rc::Rc;

use teseladb_rel_catalog::acl::has_privs_of_role;
use teseladb_rel_core::ids::pg_authid::ROLE_PG_READ_ALL_STATS;
use teseladb_rel_core::ids::pg_type::{INT8OID, TIMESTAMPTZOID};
use teseladb_rel_core::{
    Attribute, Datum, Extension, FnCall, Oid, PgFn, Row, Session, Setting, SettingKind, SqlError,
    SqlResult, TupleDesc, states,
};
use teseladb_rel_data::composite::row::anonymous;
use teseladb_rel_types::numeric::Numeric;

pub use table::{Entry, Key, Reset, Statements, Times, Which};
pub use track::{Tables, install, most};

const MAX: (&str, i32) = ("pg_stat_statements.max", 5000);
const TRACK: &str = "pg_stat_statements.track";
const TRACK_UTILITY: &str = "pg_stat_statements.track_utility";
/// Whether a server keeps the table while it is stopped.
pub const SAVE: &str = "pg_stat_statements.save";
const TRACK_PLANNING: &str = "pg_stat_statements.track_planning";

macro_rules! scripts {
    ($($version:literal)*) => {
        &[$(($version, include_str!(concat!("../../sql/pg_stat_statements/pg_stat_statements--", $version, ".sql")))),*]
    };
}

/// The extension.
pub static EXTENSION: Extension = Extension {
    name: "pg_stat_statements",
    control: include_str!("../../sql/pg_stat_statements/pg_stat_statements.control"),
    scripts: scripts!("1.4" "1.0--1.1" "1.1--1.2" "1.2--1.3" "1.3--1.4" "1.4--1.5" "1.5--1.6" "1.6--1.7" "1.7--1.8" "1.8--1.9"
        "1.9--1.10" "1.10--1.11" "1.11--1.12" "1.12--1.13"),
    library: "pg_stat_statements",
    functions: FUNCTIONS,
    settings: &[
        Setting {
            name: MAX.0,
            short: "Sets the maximum number of statements tracked by pg_stat_statements.",
            long: None,
            kind: SettingKind::Int { default: MAX.1, min: 100, max: i32::MAX / 2 },
            context: "postmaster",
        },
        Setting {
            name: TRACK,
            short: "Selects which statements are tracked by pg_stat_statements.",
            long: None,
            kind: SettingKind::Enum { default: "top", values: &["none", "top", "all"] },
            context: "superuser",
        },
        Setting {
            name: TRACK_UTILITY,
            short: "Selects whether utility commands are tracked by pg_stat_statements.",
            long: None,
            kind: SettingKind::Bool(true),
            context: "superuser",
        },
        Setting {
            name: TRACK_PLANNING,
            short: "Selects whether planning duration is tracked by pg_stat_statements.",
            long: None,
            kind: SettingKind::Bool(false),
            context: "superuser",
        },
        Setting {
            name: SAVE,
            short: "Save pg_stat_statements statistics across server shutdowns.",
            long: None,
            kind: SettingKind::Bool(true),
            context: "sighup",
        },
    ],
};

const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_stat_statements_reset", |s, _| reset(s, Which::default(), false).map(|_| Some(void()))),
    ("pg_stat_statements_reset_1_7", |s, c| {
        let which = which(c)?;
        reset(s, which, false).map(|_| Some(void()))
    }),
    ("pg_stat_statements_reset_1_11", |s, c| {
        let (which, only_ends) = (which(c)?, c.arg_bool(3)?);
        reset(s, which, only_ends).map(|at| Some(at.into()))
    }),
    ("pg_stat_statements", |s, c| read(s, c, 0)),
    ("pg_stat_statements_1_2", |s, c| read(s, c, 2)),
    ("pg_stat_statements_1_3", |s, c| read(s, c, 3)),
    ("pg_stat_statements_1_8", |s, c| read(s, c, 8)),
    ("pg_stat_statements_1_9", |s, c| read(s, c, 9)),
    ("pg_stat_statements_1_10", |s, c| read(s, c, 10)),
    ("pg_stat_statements_1_11", |s, c| read(s, c, 11)),
    ("pg_stat_statements_1_12", |s, c| read(s, c, 12)),
    ("pg_stat_statements_1_13", |s, c| read(s, c, 13)),
    ("pg_stat_statements_info", |s, _| {
        let all = tables(s)?.all(s)?;
        let column = |name, of| Attribute::new(name, of, -1, Oid(0));
        let desc =
            TupleDesc::new(vec![column("dealloc", INT8OID), column("stats_reset", TIMESTAMPTZOID)]);
        let row = Row(vec![Some(all.left.cast_signed().into()), Some(all.since.into())]);
        anonymous(s, &desc, row).map(Some)
    }),
];

/// The number of columns of each version, by its last number.
const COLUMNS: [(u8, usize); 10] =
    [(0, 14), (1, 18), (2, 19), (3, 23), (8, 32), (9, 33), (10, 43), (11, 49), (12, 52), (13, 54)];

/// What a function that gives nothing gives.
fn void() -> Datum {
    Datum::text("")
}

fn tables(s: &mut Session) -> SqlResult<Rc<dyn Tables>> {
    track::tables(s).ok_or_else(|| {
        let message = "pg_stat_statements must be loaded via \"shared_preload_libraries\"";
        SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message)
    })
}

fn which(c: &FnCall<'_>) -> SqlResult<Which> {
    Ok(Which { user: c.arg_oid(0)?, database: c.arg_oid(1)?, query: c.arg_i64(2)? })
}

/// Forgets, and gives when.
fn reset(s: &mut Session, which: Which, only_ends: bool) -> SqlResult<i64> {
    let (tables, at) = (tables(s)?, s.env().now());
    let all = !only_ends
        && (which == Which::default() || tables.all(s)?.iter().all(|(key, _)| which.has(key)));
    tables.reset(s, &Reset { which, only_ends, at, all })?;
    Ok(at)
}

/// The rows of a version of the function.
fn read(s: &mut Session, c: &mut FnCall<'_>, version: u8) -> SqlResult<Option<Datum>> {
    let tables = tables(s)?;
    let columns = c.state.set.desc.as_ref().map(|desc| desc.len());
    let declared = COLUMNS.iter().find(|(_, count)| Some(*count) == columns).map(|(v, _)| *v);
    // The first two versions have the same function.
    let version = match (declared, version) {
        (Some(1), 0) => 1,
        (Some(declared), version) if declared == version => version,
        _ => return Err(SqlError::internal("incorrect number of output arguments")),
    };
    let with_text = version < 2 || c.arg_bool(0)?;
    let user = s.user;
    let sees_all = has_privs_of_role(s, user, Oid(ROLE_PG_READ_ALL_STATS.cast_unsigned()))?;
    let all = tables.all(s)?;
    let mut entries: Vec<_> = all.iter().filter(|(_, entry)| !entry.is_pending()).collect();
    entries.sort_by_key(|(key, _)| **key);
    let rows = entries.into_iter().map(|(key, entry)| {
        let sees = sees_all || key.user == user;
        row(key, entry, version, (sees, with_text))
    });
    c.state.set.rows = Some(rows.collect::<SqlResult<_>>()?);
    Ok(None)
}

fn times(out: &mut Vec<Option<Datum>>, times: &Times, version: u8) {
    out.push(Some(times.calls.cast_signed().into()));
    out.push(Some(times.total.into()));
    if version >= 3 {
        let more = [times.min, times.max, times.mean, times.deviation()];
        out.extend(more.map(|n| Some(n.into())));
    }
}

fn row(key: &Key, entry: &Entry, version: u8, (sees, with_text): (bool, bool)) -> SqlResult<Row> {
    let from = |least: u8| version >= least;
    let count = |n: u64| Some(Datum::from(n.cast_signed()));
    let time = |micros: u64| Some(Datum::from(micros as f64 / 1000.0));
    let mut out = vec![Some(key.user.into()), Some(key.database.into())];
    if from(9) {
        out.push(Some(key.top.into()));
    }
    if from(2) {
        out.push(sees.then(|| key.query.into()));
    }
    let text = if sees { &entry.text } else { "<insufficient privilege>" };
    out.push(with_text.then(|| Datum::text(text)));
    if from(8) {
        times(&mut out, &entry.plans, version);
    }
    times(&mut out, &entry.runs, version);
    out.push(count(entry.rows));
    let usage = &entry.usage;
    for blocks in [&usage.shared, &usage.local] {
        out.extend([count(blocks.hit), count(blocks.read)]);
        if from(1) {
            out.push(count(blocks.dirtied));
        }
        out.push(count(blocks.written));
    }
    out.extend([count(usage.temporary.read), count(usage.temporary.written)]);
    for (blocks, least) in [(&usage.shared, 1), (&usage.local, 11), (&usage.temporary, 10)] {
        if from(least) {
            out.extend([time(blocks.read_time), time(blocks.write_time)]);
        }
    }
    if from(8) {
        out.extend([count(usage.log_records), count(usage.log_images)]);
        out.push(Some(Numeric::from(usage.log_bytes).into()));
    }
    if from(12) {
        out.push(count(usage.log_full));
    }
    // Nothing is compiled while it runs: the functions, and then how many times and how long each part took.
    if from(10) {
        out.extend((0..4).flat_map(|_| [count(0), time(0)]));
    }
    if from(11) {
        out.extend([count(0), time(0)]);
    }
    if from(12) {
        // Nor is it run by several workers.
        out.extend([count(0), count(0)]);
    }
    if from(13) {
        out.extend([count(entry.generic), count(entry.custom)]);
    }
    if from(11) {
        out.extend([Some(entry.since.into()), Some(entry.ends_since.into())]);
    }
    Ok(Row(out))
}
