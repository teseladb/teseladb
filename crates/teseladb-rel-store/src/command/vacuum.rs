//! Translated from commands/vacuum.c of the reference (see NOTICE): what `VACUUM` and `ANALYZE` are asked for and on which
//! tables, each in a transaction of its own.

use std::rc::Rc;

use teseladb_rel_catalog::acl::owner_check;
use teseladb_rel_catalog::inherit::all_inheritors;
use teseladb_rel_catalog::lock;
use teseladb_rel_catalog::lsyscache::get_namespace_name;
use teseladb_rel_catalog::namespace::{Lookup, is_temp_namespace, range_var_relid};
use teseladb_rel_core::ids::{pg_class, pg_database};
use teseladb_rel_core::services::{Isolation, WaitPolicy};
use teseladb_rel_core::table_use::check_not_in_use;
use teseladb_rel_core::{CacheId, Oid, Relation, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_ddl::define;
use teseladb_rel_nodes::hooks::OutsideBlocks;
use teseladb_rel_nodes::{DefElem, Node, VacuumRelation, VacuumStmt};

use super::{
    can_maintain, columns, count, gather_indexes, info, is_of_another, is_populated,
    rebuild_indexes, unknown_option, warning,
};
use crate::analyze::{self, Options};
use crate::index::class::written;
use crate::maintenance::{Work, report};
use crate::online::alone;
use teseladb_rel_ddl::restricted::as_owner;

/// `MIN_BAS_VAC_RING_SIZE_KB` and `MAX_BAS_VAC_RING_SIZE_KB`.
const RING: std::ops::RangeInclusive<i64> = 128..=16_777_216;
/// `MAX_PARALLEL_WORKER_LIMIT`.
const MOST_WORKERS: i32 = 1024;

/// What a command is asked for.
#[derive(Clone, Debug)]
struct Asked {
    vacuum: bool,
    analyze: bool,
    verbose: bool,
    skip_locked: bool,
    full: bool,
    freeze: bool,
    /// Whether the table itself is worked on.
    main: bool,
    /// Whether the entries of the indexes are, when it was said.
    index_cleanup: Option<bool>,
    workers: i32,
    only_database: bool,
}

/// Whether one of these commands is in course, in a slot of the session: a function of an index could run another.
#[derive(Default)]
struct Running(bool);

/// The number of kilobytes of a size, or what else to say of why it is not one.
fn kilobytes(text: &str) -> Result<i64, Option<&'static str>> {
    const UNITS: &str =
        "Valid units for this parameter are \"B\", \"kB\", \"MB\", \"GB\", and \"TB\".";
    let text = text.trim();
    let end = text.find(|c: char| c.is_ascii_alphabetic() && !matches!(c, 'e' | 'E'));
    let (number, unit) = text.split_at(end.unwrap_or(text.len()));
    let number: f64 = number.trim().parse().map_err(|_| None)?;
    let times = match unit {
        "" | "kB" => 1.0,
        "B" => 1.0 / 1024.0,
        "MB" => 1024.0,
        "GB" => 1024.0 * 1024.0,
        "TB" => 1024.0 * 1024.0 * 1024.0,
        _ => return Err(Some(UNITS)),
    };
    let kilobytes = (number * times).round_ties_even();
    if !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&kilobytes) {
        return Err(Some("Value exceeds integer range."));
    }
    Ok(kilobytes as i64)
}

/// Fails for a memory a command cannot be given. Nothing here needs to be told how much it is.
fn check_buffers(s: &mut Session, option: &DefElem) -> SqlResult<()> {
    let hint = match kilobytes(&define::string(s, option)?) {
        Ok(size) if size == 0 || RING.contains(&size) => return Ok(()),
        Ok(_) => None,
        Err(hint) => hint,
    };
    let (least, most) = (RING.start(), RING.end());
    let text = format!("BUFFER_USAGE_LIMIT option must be 0 or between {least} kB and {most} kB");
    let error = SqlError::new(states::INVALID_PARAMETER_VALUE, text);
    Err(match hint {
        Some(hint) => error.hint(hint),
        None => error,
    })
}

/// The first part of `ExecVacuum`: the options.
fn asked(s: &mut Session, stmt: &VacuumStmt, text: &str) -> SqlResult<Asked> {
    let mut to = Asked {
        vacuum: stmt.is_vacuumcmd,
        analyze: !stmt.is_vacuumcmd,
        verbose: false,
        skip_locked: false,
        full: false,
        freeze: false,
        main: true,
        index_cleanup: None,
        workers: 0,
        only_database: false,
    };
    let (mut toast, mut whole_pages, mut skip_database) = (true, false, false);
    let mut buffers = false;
    for option in define::options(&stmt.options)? {
        match define::name(option) {
            "verbose" => to.verbose = define::boolean(s, option)?,
            "skip_locked" => to.skip_locked = define::boolean(s, option)?,
            "buffer_usage_limit" => {
                check_buffers(s, option)?;
                buffers = true;
            }
            other if !stmt.is_vacuumcmd => {
                return Err(unknown_option("ANALYZE", other).at(text, option.location));
            }
            "analyze" => to.analyze = define::boolean(s, option)?,
            "freeze" => to.freeze = define::boolean(s, option)?,
            "full" => to.full = define::boolean(s, option)?,
            "disable_page_skipping" => whole_pages = define::boolean(s, option)?,
            "index_cleanup" => {
                let auto = match &option.arg {
                    None => true,
                    Some(_) => define::string(s, option)?.eq_ignore_ascii_case("auto"),
                };
                to.index_cleanup = Some(auto || define::boolean(s, option)?);
            }
            "process_main" => to.main = define::boolean(s, option)?,
            "process_toast" => toast = define::boolean(s, option)?,
            "truncate" => {
                define::boolean(s, option)?;
            }
            "parallel" => {
                to.workers = define::int32(option)?;
                if !(0..=MOST_WORKERS).contains(&to.workers) {
                    let limit = format!("PARALLEL option must be between 0 and {MOST_WORKERS}");
                    let error = SqlError::new(states::SYNTAX_ERROR, limit);
                    return Err(error.at(text, option.location));
                }
            }
            "skip_database_stats" => skip_database = define::boolean(s, option)?,
            "only_database_stats" => to.only_database = define::boolean(s, option)?,
            other => return Err(unknown_option("VACUUM", other).at(text, option.location)),
        }
    }
    let others = to.analyze || to.skip_locked || to.full || to.freeze;
    let refused = if to.full && to.workers > 0 {
        "VACUUM FULL cannot be performed in parallel"
    } else if buffers && to.full && !to.analyze {
        "BUFFER_USAGE_LIMIT cannot be specified for VACUUM FULL"
    } else if !to.analyze && relations(stmt)?.iter().any(|r| !r.va_cols.is_empty()) {
        "ANALYZE option must be specified when a column list is provided"
    } else if to.full && whole_pages {
        "VACUUM option DISABLE_PAGE_SKIPPING cannot be used with FULL"
    } else if to.full && !toast {
        "PROCESS_TOAST required with VACUUM FULL"
    } else if to.only_database && !stmt.rels.is_empty() {
        "ONLY_DATABASE_STATS cannot be specified with a list of tables"
    } else if to.only_database && (others || whole_pages || skip_database) {
        "ONLY_DATABASE_STATS cannot be specified with other VACUUM options"
    } else {
        return Ok(to);
    };
    Err(SqlError::unsupported(refused))
}

fn relations(stmt: &VacuumStmt) -> SqlResult<Vec<&VacuumRelation>> {
    let nodes = stmt.rels.iter().map(|node| match node {
        Node::VacuumRelation(relation) => Ok(&**relation),
        node => Err(SqlError::internal(format!("unrecognized node type: {}", node.tag()))),
    });
    nodes.collect()
}

/// A table to work on.
struct Target {
    oid: Oid,
    /// The name it was asked for by, to tell when it cannot be.
    name: Option<String>,
    columns: Option<Vec<String>>,
}

/// `ExecVacuum`.
pub(super) fn execute(s: &mut Session, stmt: &VacuumStmt, text: &str, top: bool) -> SqlResult<()> {
    let to = asked(s, stmt, text)?;
    let command = if to.vacuum { "VACUUM" } else { "ANALYZE" };
    let prevent = s.slot::<OutsideBlocks>().0;
    let outside = prevent(s, top, command);
    let inside_block = outside.is_err();
    if to.vacuum {
        outside?;
    }
    if s.slot::<Running>().0 {
        let text = format!("{command} cannot be executed from VACUUM or ANALYZE");
        return Err(SqlError::unsupported(text));
    }
    let targets = if to.only_database {
        Vec::new()
    } else if stmt.rels.is_empty() {
        all(s, &to)?
    } else {
        let mut targets = Vec::new();
        for relation in relations(stmt)? {
            expand(s, relation, &to, &mut targets)?;
        }
        targets
    };
    s.slot::<Running>().0 = true;
    let done = if to.vacuum || !inside_block && targets.len() > 1 {
        apart(s, &targets, &to)
    } else {
        targets.iter().try_for_each(|target| {
            analyze(s, target, &to)?;
            s.txn().command_counter_increment(s)
        })
    };
    s.slot::<Running>().0 = false;
    done
}

/// Works on each table in transactions of its own, and leaves the session in another as it was.
fn apart(s: &mut Session, targets: &[Target], to: &Asked) -> SqlResult<()> {
    let txn = s.txn();
    txn.commit(s)?;
    let done = targets.iter().try_for_each(|target| {
        if to.vacuum && !alone(s, |s| vacuum(s, target, to))? {
            return Ok(());
        }
        if to.analyze { alone(s, |s| analyze(s, target, to)) } else { Ok(()) }
    });
    let started = txn.begin(s, Isolation::ReadCommitted, false, false);
    done.and(started)
}

/// `vacuum_is_permitted_for_relation`.
fn is_permitted(s: &mut Session, class: &Row, vacuum: bool) -> SqlResult<bool> {
    let (user, database, table) = (s.user, s.database, class.oid(pg_class::OID)?);
    let shared = class.need(pg_class::RELISSHARED)?.as_bool()?;
    if !shared && owner_check(s, pg_database::DATABASE_RELATION_ID, database, user)?
        || can_maintain(s, table)?
    {
        return Ok(true);
    }
    let (what, name) = (if vacuum { "vacuum" } else { "analyze" }, class.need(pg_class::RELNAME)?);
    let text = format!("permission denied to {what} \"{}\", skipping it", name.as_str()?);
    s.notice(warning(states::WARNING, text));
    Ok(false)
}

fn skipped(s: &mut Session, name: Option<&str>, vacuum: bool, locked: bool) {
    let Some(name) = name else { return };
    let what = if vacuum { "vacuum" } else { "analyze" };
    let (code, why) = if locked {
        (states::LOCK_NOT_AVAILABLE, "lock not available")
    } else {
        (states::UNDEFINED_TABLE, "relation no longer exists")
    };
    s.notice(warning(code, format!("skipping {what} of \"{name}\" --- {why}")));
}

fn wait(to: &Asked) -> WaitPolicy {
    if to.skip_locked { WaitPolicy::Skip } else { WaitPolicy::Block }
}

/// `expand_vacuum_rel`: a table asked for and those made from it.
fn expand(
    s: &mut Session,
    relation: &VacuumRelation,
    to: &Asked,
    out: &mut Vec<Target>,
) -> SqlResult<()> {
    let columns = columns(&relation.va_cols);
    let Some(var) = &relation.relation else {
        out.push(Target { oid: relation.oid, name: None, columns });
        return Ok(());
    };
    let name = var.relname.clone().unwrap_or_default();
    let how = Lookup { lock: lock::ACCESS_SHARE, wait: wait(to), ..Lookup::default() };
    let oid = range_var_relid(s, var, how, None)?;
    if !oid.is_valid() {
        skipped(s, Some(&name), to.vacuum, true);
        return Ok(());
    }
    let class = s.need(CacheId::Reloid, &[oid.into()])?;
    if is_permitted(s, &class, to.vacuum)? {
        out.push(Target { oid, name: Some(name.clone()), columns: columns.clone() });
    }
    if var.inh {
        let made = all_inheritors(s, oid, 0)?.into_iter().skip(1);
        out.extend(made.map(|(oid, _)| Target { oid, name: None, columns: columns.clone() }));
    } else if to.vacuum
        && class.need(pg_class::RELKIND)?.as_char()? == pg_class::RELKIND_PARTITIONED_TABLE
    {
        let text = format!("VACUUM ONLY of partitioned table \"{name}\" has no effect");
        s.notice(warning(states::WARNING, text));
    }
    Ok(())
}

/// `get_all_vacuum_rels`: every table of the database.
fn all(s: &mut Session, to: &Asked) -> SqlResult<Vec<Target>> {
    let catalog = s.catalog();
    let mut out = Vec::new();
    for class in catalog.scan(s, pg_class::RELATION_RELATION_ID, &[])? {
        let kind = class.need(pg_class::RELKIND)?.as_char()?;
        let persistence = class.need(pg_class::RELPERSISTENCE)?.as_char()?;
        if !matches!(
            kind,
            pg_class::RELKIND_RELATION
                | pg_class::RELKIND_MATVIEW
                | pg_class::RELKIND_PARTITIONED_TABLE
        ) || persistence == pg_class::RELPERSISTENCE_TEMP
            && !is_temp_namespace(s, class.oid(pg_class::RELNAMESPACE)?)
            || !is_permitted(s, &class, to.vacuum)?
        {
            continue;
        }
        out.push(Target { oid: class.oid(pg_class::OID)?, name: None, columns: None });
    }
    Ok(out)
}

/// `vacuum_open_relation`: the table, locked and with the right to work on it.
fn open(
    s: &mut Session,
    target: &Target,
    to: &Asked,
    (vacuum, mode): (bool, i32),
) -> SqlResult<Option<Rc<Relation>>> {
    s.check()?;
    let locked = s.txn().lock_table(s, target.oid, mode, wait(to))?;
    let catalog = s.catalog();
    let found = if locked { catalog.relation(s, target.oid)? } else { None };
    let Some(rel) = found else {
        skipped(s, target.name.as_deref(), vacuum, !locked);
        return Ok(None);
    };
    Ok(is_permitted(s, &rel.row, vacuum)?.then_some(rel))
}

fn analyze(s: &mut Session, target: &Target, to: &Asked) -> SqlResult<()> {
    let Some(rel) = open(s, target, to, (false, lock::SHARE_UPDATE_EXCLUSIVE))? else {
        return Ok(());
    };
    if is_of_another(s, &rel)? {
        return Ok(());
    }
    let options = Options {
        columns: target.columns.clone(),
        verbose: to.verbose,
        vacuum: to.vacuum,
        auto: false,
    };
    analyze::relation(s, rel.oid, &options)
}

/// Whether the option of a table about its indexes says that they are left as they are.
fn leaves_indexes(rel: &Relation, to: &Asked) -> SqlResult<bool> {
    if let Some(cleanup) = to.index_cleanup {
        return Ok(!cleanup);
    }
    let options = written(rel.row.get(pg_class::RELOPTIONS))?;
    let given = options.iter().find(|(name, _)| name == "vacuum_index_cleanup");
    Ok(given.is_some_and(|(_, v)| matches!(&*v.to_ascii_lowercase(), "off" | "false" | "no" | "0")))
}

/// `vacuum_rel`; `false` when the table is not to be analyzed either.
fn vacuum(s: &mut Session, target: &Target, to: &Asked) -> SqlResult<bool> {
    let mode = if to.full { lock::ACCESS_EXCLUSIVE } else { lock::SHARE_UPDATE_EXCLUSIVE };
    let Some(rel) = open(s, target, to, (true, mode))? else { return Ok(false) };
    match rel.kind {
        pg_class::RELKIND_RELATION
        | pg_class::RELKIND_MATVIEW
        | pg_class::RELKIND_TOASTVALUE
        | pg_class::RELKIND_PARTITIONED_TABLE => {}
        _ => {
            let text = format!(
                "skipping \"{}\" --- cannot vacuum non-tables or special system tables",
                rel.name
            );
            s.notice(warning(states::WARNING, text));
            return Ok(false);
        }
    }
    if is_of_another(s, &rel)? {
        return Ok(false);
    }
    if rel.kind == pg_class::RELKIND_PARTITIONED_TABLE || !to.main {
        return Ok(true);
    }
    let owner = rel.row.oid(pg_class::RELOWNER)?;
    as_owner(s, owner, |s| if to.full { whole(s, &rel, to) } else { lazy(s, &rel, to) })?;
    Ok(true)
}

fn whole(s: &mut Session, rel: &Rc<Relation>, to: &Asked) -> SqlResult<()> {
    check_not_in_use(s, rel.oid, &rel.name, "VACUUM")?;
    if !is_populated(rel)? {
        return Ok(());
    }
    rebuild_indexes(s, rel, to.verbose)?;
    count(s, rel)
}

fn lazy(s: &mut Session, rel: &Rc<Relation>, to: &Asked) -> SqlResult<()> {
    if to.verbose {
        let database = s.need(CacheId::Databaseoid, &[s.database.into()])?;
        let database = database.need(pg_database::DATNAME)?.as_str()?.to_owned();
        let schema = get_namespace_name(s, rel.namespace)?.unwrap_or_default();
        let hard = if to.freeze { "aggressively " } else { "" };
        info(s, format!("{hard}vacuuming \"{database}.{schema}.{}\"", rel.name));
    }
    if !leaves_indexes(rel, to)? {
        let persistence = rel.row.need(pg_class::RELPERSISTENCE)?.as_char()?;
        if to.workers > 0 && rel.indexes.len() > 1 && persistence == pg_class::RELPERSISTENCE_TEMP {
            let text = format!(
                "disabling parallel option of vacuum on \"{}\" --- cannot vacuum temporary tables in parallel",
                rel.name
            );
            s.notice(warning(states::WARNING, text));
        }
        gather_indexes(s, rel)?;
    }
    count(s, rel)?;
    // Who is told reads how many rows there are.
    s.txn().command_counter_increment(s)?;
    report(s, rel.oid, Work::Vacuum);
    Ok(())
}
