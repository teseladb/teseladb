//! Translated from utils/adt/dbsize.c of the reference (see NOTICE): how much the tables, the databases and the
//! tablespaces take, and how a size is written. A table is asked for with one question to its ranges (FR-014); it has no
//! files, so its path is the one it would have.

use std::rc::Rc;

use teseladb_keys::rel::{FORWARDS, LARGE, whole};
use teseladb_keys::space::RELATIONAL;
use teseladb_names::rel::TABLESPACE_VERSION_DIRECTORY;
use teseladb_rel_catalog::acl::{AclResult, has_privs_of_role, object_check, require};
use teseladb_rel_catalog::lsyscache::{get_database_name, get_namespace_name, get_tablespace_name};
use teseladb_rel_core::fmgr::FnCall;
use teseladb_rel_core::ids::{pg_authid, pg_class, pg_database, pg_tablespace};
use teseladb_rel_core::{
    CacheId, Datum, FnTable, Oid, Relation, Row, Session, SqlError, SqlResult, states,
};
use teseladb_rel_ddl::tablespace::{of_database, tablespace_oid};
use teseladb_rel_nodes::{ACL_CONNECT, ACL_CREATE, ObjectType};
use teseladb_rel_types::numeric::{self, Numeric};

use crate::kv::Span;
use crate::size;
use crate::store::RelStore;
use crate::table::space_of;

/// `size_pretty_units`: the name of each, up to what it is written with, whether it is rounded and its bits.
const UNITS: [(&str, u32, bool, u32); 6] = [
    ("bytes", 10 * 1024, false, 0),
    ("kB", 20 * 1024 - 1, true, 10),
    ("MB", 20 * 1024 - 1, true, 20),
    ("GB", 20 * 1024 - 1, true, 30),
    ("TB", 20 * 1024 - 1, true, 40),
    ("PB", 20 * 1024 - 1, true, 50),
];
/// The other name of the first unit.
const BYTES: &str = "B";
/// `isspace`.
const SPACES: [char; 6] = [' ', '\t', '\n', '\x0b', '\x0c', '\r'];
/// The pieces of the files of a table of the reference: only the first has something here.
const FORKS: [&str; 4] = ["main", "fsm", "vm", "init"];

type Returned = SqlResult<Option<Datum>>;

/// The bytes between two keys.
fn between(s: &mut Session, (start, end): (Vec<u8>, Vec<u8>)) -> SqlResult<u64> {
    let kv = RelStore::of(s)?.source.kv(s)?;
    let stats = kv.borrow_mut().stats(&Span { start, end })?;
    Ok(stats.bytes)
}

/// The bytes of a database, or of what all of them share, which has the number 0.
fn of_a_database(s: &mut Session, database: u32) -> SqlResult<u64> {
    let mut prefix = vec![RELATIONAL];
    prefix.extend_from_slice(&database.to_be_bytes());
    between(s, whole(prefix))
}

fn reads_all_statistics(s: &mut Session) -> SqlResult<bool> {
    let user = s.user;
    has_privs_of_role(s, user, Oid(pg_authid::ROLE_PG_READ_ALL_STATS as u32))
}

/// `calculate_database_size`.
fn database_size(s: &mut Session, database: Oid) -> Returned {
    let user = s.user;
    let allowed = object_check(s, pg_database::DATABASE_RELATION_ID, database, user, ACL_CONNECT)?;
    if allowed != AclResult::Ok && !reads_all_statistics(s)? {
        let name = get_database_name(s, database)?.unwrap_or_default();
        require(allowed, ObjectType::ObjectDatabase, &name)?;
    }
    let bytes = of_a_database(s, database.0)?;
    Ok((bytes > 0).then(|| (bytes as i64).into()))
}

/// `calculate_tablespace_size`. What a table keeps does not say its tablespace, so those of the user are added up from
/// the tables of the database of the session.
fn tablespace_size(s: &mut Session, tablespace: Oid) -> Returned {
    let user = s.user;
    if tablespace != of_database(s)? && !reads_all_statistics(s)? {
        let catalog = pg_tablespace::TABLE_SPACE_RELATION_ID;
        let allowed = object_check(s, catalog, tablespace, user, ACL_CREATE)?;
        let name = get_tablespace_name(s, tablespace)?.unwrap_or_default();
        require(allowed, ObjectType::ObjectTablespace, &name)?;
    }
    let bytes = match tablespace {
        pg_tablespace::GLOBALTABLESPACE_OID => of_a_database(s, 0)?,
        pg_tablespace::DEFAULTTABLESPACE_OID => {
            let all = between(s, whole(vec![RELATIONAL]))?;
            all.saturating_sub(of_a_database(s, 0)?).saturating_sub(in_tablespace(s, None)?)
        }
        other => in_tablespace(s, Some(other))?,
    };
    Ok(Some((bytes as i64).into()))
}

/// The bytes of the relations of a tablespace of the user, or of all of them.
fn in_tablespace(s: &mut Session, tablespace: Option<Oid>) -> SqlResult<u64> {
    let catalog = s.catalog();
    let mut total = 0;
    for class in catalog.scan(s, pg_class::RELATION_RELATION_ID, &[])? {
        let of = class.oid(pg_class::RELTABLESPACE)?;
        let is_asked = match tablespace {
            Some(asked) => of == asked,
            None => of.is_valid() && of.0 >= Oid::FIRST_NORMAL.0,
        };
        if is_asked && let Some(rel) = catalog.relation(s, class.oid(pg_class::OID)?)? {
            total += relation_size(s, &rel)?;
        }
    }
    Ok(total)
}

fn relation_size(s: &mut Session, rel: &Rc<Relation>) -> SqlResult<u64> {
    s.check()?;
    let source = RelStore::of(s)?.source;
    // A relation takes whole pages.
    Ok(size::bytes(&source, s, rel)?.next_multiple_of(size::PAGE))
}

/// `calculate_table_size`: also the values that are not in their rows and what the table keeps of itself.
fn table_size(s: &mut Session, rel: &Rc<Relation>) -> SqlResult<u64> {
    let rows = relation_size(s, rel)?;
    if rel.kind == pg_class::RELKIND_INDEX || !has_storage(rel.kind) {
        return Ok(rows);
    }
    let space = space_of(s, rel)?;
    Ok(rows + between(s, (space.part_span(FORWARDS).0, space.part_span(LARGE).1))?)
}

/// `calculate_indexes_size`. An index that is the order of the rows of its table takes nothing else.
fn indexes_size(s: &mut Session, rel: &Relation) -> SqlResult<u64> {
    let mut total = 0;
    for index in &rel.indexes {
        let index = s.relation(*index)?;
        if !size::is_the_table(s, &index)? {
            total += relation_size(s, &index)?;
        }
    }
    Ok(total)
}

/// Answers of a relation, or nothing when it is no longer there.
fn relation(
    s: &mut Session,
    call: &FnCall,
    size: impl FnOnce(&mut Session, &Rc<Relation>) -> SqlResult<u64>,
) -> Returned {
    let catalog = s.catalog();
    match catalog.relation(s, call.arg(0)?.as_oid()?)? {
        Some(rel) => Ok(Some((size(s, &rel)? as i64).into())),
        None => Ok(None),
    }
}

/// `pg_size_pretty`.
fn pretty(mut size: i64) -> String {
    for (i, (name, limit, round, bits)) in UNITS.into_iter().enumerate() {
        let next = UNITS.get(i + 1);
        if let Some(next) = next.filter(|_| size.unsigned_abs() >= limit.into()) {
            size /= 1 << (next.3 - bits - u32::from(next.2) + u32::from(round));
            continue;
        }
        if round {
            size = (size + if size < 0 { -1 } else { 1 }) / 2;
        }
        return format!("{size} {name}");
    }
    String::new()
}

/// `pg_size_pretty_numeric`.
fn pretty_numeric(mut size: Numeric) -> SqlResult<String> {
    use std::cmp::Ordering;
    let of = |value: i64| Numeric::from(value);
    for (i, (name, limit, round, bits)) in UNITS.into_iter().enumerate() {
        let is_over = numeric::compare(&size.clone().abs(), &of(limit.into())) != Ordering::Less;
        if let Some(next) = UNITS.get(i + 1).filter(|_| is_over) {
            let shift = next.3 - bits - u32::from(next.2) + u32::from(round);
            size = numeric::div_trunc(&size, &of(1 << shift))?;
            continue;
        }
        if round {
            let is_negative = numeric::compare(&size, &of(0)) == Ordering::Less;
            size = numeric::add(&size, &of(if is_negative { -1 } else { 1 }))?;
            size = numeric::div_trunc(&size, &of(2))?;
        }
        return Ok(format!("{} {name}", size.to_text()));
    }
    Ok(String::new())
}

/// How many bytes of a text are digits, from one.
fn digits(text: &[u8], from: usize) -> usize {
    text[from..].iter().take_while(|b| b.is_ascii_digit()).count()
}

/// Where the number at the start of a text ends; `None` without a digit.
fn end_of_number(text: &[u8]) -> Option<usize> {
    let mut end = usize::from(matches!(text.first(), Some(b'-' | b'+')));
    let whole = digits(text, end);
    end += whole;
    let mut fraction = 0;
    if text.get(end) == Some(&b'.') {
        fraction = digits(text, end + 1);
        end += 1 + fraction;
    }
    if whole + fraction == 0 {
        return None;
    }
    if matches!(text.get(end), Some(b'e' | b'E')) {
        // As `strtol`, which passes over the spaces.
        let is_space = |b: &&u8| SPACES.contains(&char::from(**b));
        let mut at = end + 1 + text[end + 1..].iter().take_while(is_space).count();
        at += usize::from(matches!(text.get(at), Some(b'-' | b'+')));
        let exponent = digits(text, at);
        if exponent > 0 {
            end = at + exponent;
        }
    }
    Some(end)
}

/// `pg_size_bytes`.
fn from_text(given: &str) -> SqlResult<i64> {
    let invalid =
        || SqlError::new(states::INVALID_PARAMETER_VALUE, format!("invalid size: \"{given}\""));
    let text = given.trim_start_matches(SPACES);
    let (number, unit) = text.split_at(end_of_number(text.as_bytes()).ok_or_else(invalid)?);
    let number = numeric::parse(number, -1)?;
    let unit = unit.trim_matches(SPACES);
    if unit.is_empty() {
        return number.to_integer("bigint");
    }
    let found = UNITS.iter().find(|(name, ..)| unit.eq_ignore_ascii_case(name));
    let bits = match found {
        Some((_, _, _, bits)) => *bits,
        None if unit.eq_ignore_ascii_case(BYTES) => 0,
        None => {
            return Err(invalid().detail(format!("Invalid size unit: \"{unit}\".")).hint(
                "Valid units are \"bytes\", \"B\", \"kB\", \"MB\", \"GB\", \"TB\", and \"PB\".",
            ));
        }
    };
    numeric::mul(&Numeric::from(1i64 << bits), &number)?.to_integer("bigint")
}

/// `RELKIND_HAS_STORAGE`.
fn has_storage(kind: u8) -> bool {
    matches!(
        kind,
        pg_class::RELKIND_RELATION
            | pg_class::RELKIND_INDEX
            | pg_class::RELKIND_SEQUENCE
            | pg_class::RELKIND_TOASTVALUE
            | pg_class::RELKIND_MATVIEW
    )
}

/// The number of the storage of a relation; the catalogs that have none written keep their own.
fn filenode(class: &Row) -> SqlResult<Option<Oid>> {
    if !has_storage(class.need(pg_class::RELKIND)?.as_char()?) {
        return Ok(None);
    }
    let written = class.oid(pg_class::RELFILENODE)?;
    Ok(Some(if written.is_valid() { written } else { class.oid(pg_class::OID)? }))
}

/// `RelidByRelfilenumber`: 0 is the tablespace of the database.
fn by_filenode(s: &mut Session, tablespace: Oid, number: Oid) -> Returned {
    if !number.is_valid() {
        return Ok(None);
    }
    let own = tablespace == of_database(s)?;
    let tablespace = if own { Oid::INVALID } else { tablespace };
    let catalog = s.catalog();
    for class in catalog.scan(s, pg_class::RELATION_RELATION_ID, &[])? {
        let persistence = class.need(pg_class::RELPERSISTENCE)?.as_char()?;
        if persistence != pg_class::RELPERSISTENCE_TEMP
            && class.oid(pg_class::RELTABLESPACE)? == tablespace
            && filenode(&class)? == Some(number)
        {
            return Ok(Some(class.oid(pg_class::OID)?.into()));
        }
    }
    Ok(None)
}

/// `pg_relation_filepath`.
fn path(s: &mut Session, class: &Row) -> SqlResult<Option<String>> {
    let Some(number) = filenode(class)? else { return Ok(None) };
    let tablespace = match class.oid(pg_class::RELTABLESPACE)? {
        Oid::INVALID => of_database(s)?,
        tablespace => tablespace,
    };
    if tablespace == pg_tablespace::GLOBALTABLESPACE_OID {
        return Ok(Some(format!("global/{number}")));
    }
    let persistence = class.need(pg_class::RELPERSISTENCE)?.as_char()?;
    let session = if persistence == pg_class::RELPERSISTENCE_TEMP {
        // Its schema ends with the number of the session.
        let schema = get_namespace_name(s, class.oid(pg_class::RELNAMESPACE)?)?.unwrap_or_default();
        format!("t{}_", schema.rsplit('_').next().unwrap_or_default())
    } else {
        String::new()
    };
    let database = s.database;
    Ok(Some(if tablespace == pg_tablespace::DEFAULTTABLESPACE_OID {
        format!("base/{database}/{session}{number}")
    } else {
        let version = TABLESPACE_VERSION_DIRECTORY;
        format!("pg_tblspc/{tablespace}/{version}/{database}/{session}{number}")
    }))
}

fn class_of(s: &mut Session, call: &FnCall) -> SqlResult<Option<Rc<Row>>> {
    s.lookup(CacheId::Reloid, &[call.arg(0)?.clone()])
}

fn need_oid(s: &mut Session, cache: CacheId, oid: Oid, what: &str) -> SqlResult<Oid> {
    if s.lookup(cache, &[oid.into()])?.is_none() {
        let text = format!("{what} with OID {oid} does not exist");
        return Err(SqlError::new(states::UNDEFINED_OBJECT, text));
    }
    Ok(oid)
}

/// `get_database_oid`.
fn database_oid(s: &mut Session, name: &str) -> SqlResult<Oid> {
    let catalog = s.catalog();
    let key = [(pg_database::DATNAME, name.into())];
    match catalog.scan(s, pg_database::DATABASE_RELATION_ID, &key)?.first() {
        Some(row) => row.oid(pg_database::OID),
        None => {
            let text = format!("database \"{name}\" does not exist");
            Err(SqlError::new(states::UNDEFINED_DATABASE, text))
        }
    }
}

/// Registers the functions of the sizes.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("pg_database_size_oid", |s, c| {
            let given = c.arg(0)?.as_oid()?;
            let database = need_oid(s, CacheId::Databaseoid, given, "database")?;
            database_size(s, database)
        }),
        ("pg_database_size_name", |s, c| {
            let database = database_oid(s, c.arg(0)?.as_str()?)?;
            database_size(s, database)
        }),
        ("pg_tablespace_size_oid", |s, c| {
            let given = c.arg(0)?.as_oid()?;
            let tablespace = need_oid(s, CacheId::Tablespaceoid, given, "tablespace")?;
            tablespace_size(s, tablespace)
        }),
        ("pg_tablespace_size_name", |s, c| {
            let tablespace = tablespace_oid(s, c.arg(0)?.as_str()?, false)?;
            tablespace_size(s, tablespace)
        }),
        ("pg_relation_size", |s, c| {
            let fork = c.arg(1)?.as_str()?;
            let is_main = fork == FORKS[0];
            relation(s, c, |s, rel| {
                if !FORKS.contains(&fork) {
                    let error = SqlError::new(states::INVALID_PARAMETER_VALUE, "invalid fork name");
                    return Err(
                        error.hint("Valid fork names are \"main\", \"fsm\", \"vm\", and \"init\".")
                    );
                }
                if is_main { relation_size(s, rel) } else { Ok(0) }
            })
        }),
        ("pg_table_size", |s, c| relation(s, c, table_size)),
        ("pg_indexes_size", |s, c| relation(s, c, |s, rel| indexes_size(s, rel))),
        ("pg_total_relation_size", |s, c| {
            relation(s, c, |s, rel| Ok(table_size(s, rel)? + indexes_size(s, rel)?))
        }),
        ("pg_size_pretty", |_, c| Ok(Some(Datum::text(&*pretty(c.arg(0)?.as_i64()?))))),
        ("pg_size_pretty_numeric", |_, c| {
            let size = Numeric::from_bytes(c.arg(0)?.as_bytes()?)?;
            Ok(Some(Datum::text(&*pretty_numeric(size)?)))
        }),
        ("pg_size_bytes", |_, c| Ok(Some(from_text(c.arg(0)?.as_str()?)?.into()))),
        ("pg_relation_filenode", |s, c| match class_of(s, c)? {
            Some(class) => Ok(filenode(&class)?.map(Datum::from)),
            None => Ok(None),
        }),
        ("pg_filenode_relation", |s, c| by_filenode(s, c.arg(0)?.as_oid()?, c.arg(1)?.as_oid()?)),
        ("pg_relation_filepath", |s, c| match class_of(s, c)? {
            Some(class) => Ok(path(s, &class)?.map(|path| Datum::text(&*path))),
            None => Ok(None),
        }),
    ]);
}

#[cfg(test)]
mod tests;
