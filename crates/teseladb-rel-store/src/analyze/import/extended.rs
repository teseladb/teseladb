//! Translated from statistics/extended_stats_funcs.c of the reference (see NOTICE): the statistics of `CREATE STATISTICS`.

use std::rc::Rc;

use teseladb_rel_catalog::namespace::get_namespace_oid;
use teseladb_rel_core::array::Array;
use teseladb_rel_core::extended_stats::mcv::MOST_ITEMS;
use teseladb_rel_core::extended_stats::{Dependencies, Distinct, McvItem, McvList};
use teseladb_rel_core::ids::pg_type::{
    BOOLOID, CHAROID, FLOAT8ARRAYOID, INT2OID, JSONBOID, PG_DEPENDENCIESOID, PG_NDISTINCTOID,
    TEXTARRAYOID, TEXTOID,
};
use teseladb_rel_core::ids::{pg_statistic_ext as ext, pg_statistic_ext_data as made};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{
    CacheId, Datum, FnCall, Oid, Row, Session, Severity, SqlError, SqlResult, states,
};
use teseladb_rel_data::array::take_apart;
use teseladb_rel_data::support::call::IoKind;
use teseladb_rel_data::support::{Fail, Io};
use teseladb_rel_nodes::typing::describe;

use super::expressions::{self, NAME as EXPRESSIONS_NAME};
use super::{Argument, Arguments, Result, Typed, holding, seen, target, warn, warn_value};
use crate::analyze::extended::{mcv, store};
use crate::table::nodes;

const SCHEMA: usize = 0;
const RELATION: usize = 1;
const OWN_SCHEMA: usize = 2;
const NAME: usize = 3;
const INHERITED: usize = 4;
const DISTINCT: usize = 5;
const DEPENDENCIES: usize = 6;
const COMMON: usize = 7;
const FREQUENCIES: usize = 8;
const BASE_FREQUENCIES: usize = 9;
const EXPRESSIONS: usize = 10;

static KNOWN: [Argument; 11] = [
    ("schemaname", TEXTOID),
    ("relname", TEXTOID),
    ("statistics_schemaname", TEXTOID),
    ("statistics_name", TEXTOID),
    ("inherited", BOOLOID),
    ("n_distinct", PG_NDISTINCTOID),
    ("dependencies", PG_DEPENDENCIESOID),
    ("most_common_vals", TEXTARRAYOID),
    ("most_common_freqs", FLOAT8ARRAYOID),
    ("most_common_base_freqs", FLOAT8ARRAYOID),
    (EXPRESSIONS_NAME, JSONBOID),
];

fn list(value: &Datum, element: Oid) -> SqlResult<Vec<Datum>> {
    let layout = ElementLayout::builtin(element)
        .ok_or_else(|| SqlError::internal("a type has no layout"))?;
    Ok(Array::from_datum(value, layout)?.values.into_iter().flatten().collect())
}

/// Some statistics, and what is asked of them.
struct Object {
    oid: Oid,
    row: Rc<Row>,
    /// Their name with their schema, as they were given.
    name: String,
}

impl Object {
    /// The statistics the arguments name, if they are of the relation; `None` after a warning.
    fn find(
        s: &mut Session,
        args: &Arguments,
        relation: Oid,
        doing: &str,
    ) -> SqlResult<Option<Object>> {
        let (schema, own) = (args.text(OWN_SCHEMA)?, args.text(NAME)?);
        let namespace = get_namespace_oid(s, schema, true)?;
        if !namespace.is_valid() {
            warn(s, states::UNDEFINED_OBJECT, format!("could not find schema \"{schema}\""));
            return Ok(None);
        }
        let name = format!("{schema}.{own}");
        let row = s.lookup(CacheId::Statextnamensp, &[own.into(), namespace.into()])?;
        let Some(row) = row else {
            let text = format!("could not find extended statistics object \"{name}\"");
            warn(s, states::UNDEFINED_OBJECT, text);
            return Ok(None);
        };
        if row.oid(ext::STXRELID)? != relation {
            let text = format!(
                "could not {doing} extended statistics object \"{name}\": incorrect relation \"{}.{}\" specified",
                args.text(SCHEMA)?,
                args.text(RELATION)?
            );
            warn_value(s, text);
            return Ok(None);
        }
        Ok(Some(Object { oid: row.oid(ext::OID)?, row, name }))
    }

    /// Tells that a kind is not one of those the statistics have.
    fn refuse(&self, s: &mut Session, what: String) {
        let text = format!("cannot specify {what}");
        let hint = format!(
            "Extended statistics object \"{}\" does not support statistics of this type.",
            self.name
        );
        let code = states::INVALID_PARAMETER_VALUE;
        s.notice(SqlError::message(Severity::Warning, code, text).hint(hint));
    }
}

/// Checks that the columns of an item are of the statistics (`statext_ndistinct_validate`,
/// `statext_dependencies_validate`).
fn are_of<'a>(
    s: &mut Session,
    name: &str,
    mut items: impl Iterator<Item = &'a Vec<i16>>,
    (columns, expressions): (&[i16], usize),
) -> bool {
    let least = -(expressions as i64);
    let known =
        |n: &i16| if *n > 0 { columns.contains(n) } else { *n < 0 && i64::from(*n) >= least };
    let Some(wrong) = items.find_map(|item| item.iter().find(|n| !known(n))) else { return true };
    let text =
        format!("could not validate \"{name}\" object: invalid attribute number {wrong} found");
    warn(s, states::INVALID_TEXT_REPRESENTATION, text);
    false
}

/// `extended_statistics_update`: whether all was put back.
fn update(s: &mut Session, args: &Arguments) -> SqlResult<bool> {
    let (schema, relation) = (args.text(SCHEMA)?, args.text(RELATION)?);
    args.need(OWN_SCHEMA)?;
    args.need(NAME)?;
    let inherited = args.need(INHERITED)?.as_bool()?;
    let relation = target(s, schema, relation)?;
    holding(s, relation, |s| put_back(s, args, relation, inherited))
}

/// The same, with the table open.
fn put_back(s: &mut Session, args: &Arguments, relation: Oid, inherited: bool) -> SqlResult<bool> {
    let Some(object) = Object::find(s, args, relation, "restore")? else { return Ok(false) };
    let mut kinds = Vec::new();
    for kind in list(object.row.need(ext::STXKIND)?, CHAROID)? {
        kinds.push(kind.as_char()?);
    }
    let mut columns = Vec::new();
    for column in list(object.row.need(ext::STXKEYS)?, INT2OID)? {
        columns.push(column.as_i16()?);
    }
    let expressions = nodes(&object.row, ext::STXEXPRS)?;
    let mut good = true;
    // Whether an argument was given and the statistics have that kind.
    let mut takes = |s: &mut Session, n: usize, kind: u8| {
        let given = args.get(n).is_some();
        let has = kinds.contains(&kind);
        if given && !has {
            object.refuse(s, format!("parameter \"{}\"", KNOWN[n].0));
            good = false;
        }
        given && has
    };
    let distinct = takes(s, DISTINCT, ext::STATS_EXT_NDISTINCT);
    let dependencies = takes(s, DEPENDENCIES, ext::STATS_EXT_DEPENDENCIES);
    let common = takes_common(s, args, &object, kinds.contains(&ext::STATS_EXT_MCV));
    let of_expressions = takes(s, EXPRESSIONS, ext::STATS_EXT_EXPRESSIONS);
    good &= common.is_some();
    let common = common == Some(true);
    let key = [object.oid.into(), inherited.into()];
    let mut row = match s.lookup(CacheId::Statextdatastxoid, &key)? {
        Some(row) => (*row).clone(),
        None => Row(vec![None; made::NATTS_PG_STATISTIC_EXT_DATA as usize])
            .with(made::STXOID, Some(object.oid.into()))
            .with(made::STXDINHERIT, Some(inherited.into())),
    };
    let own = (columns.as_slice(), expressions.len());
    if distinct {
        let value = args.need(DISTINCT)?;
        let read = Distinct::from_datum(value)?;
        if are_of(s, "pg_ndistinct", read.0.iter().map(|item| &item.columns), own) {
            row = row.with(made::STXDNDISTINCT, Some(value.clone()));
        } else {
            good = false;
        }
    }
    if dependencies {
        let value = args.need(DEPENDENCIES)?;
        let read = Dependencies::from_datum(value)?;
        if are_of(s, "pg_dependencies", read.0.iter().map(|item| &item.columns), own) {
            row = row.with(made::STXDDEPENDENCIES, Some(value.clone()));
        } else {
            good = false;
        }
    }
    let mut types = Vec::new();
    if common || of_expressions {
        let rel = s.relation(relation)?;
        for number in &columns {
            let a = rel.desc.attribute(*number).filter(|a| !a.dropped).ok_or_else(|| {
                SqlError::internal(format!("stxkeys references nonexistent attnum {number}"))
            })?;
            types.push((a.type_oid, a.type_mod, a.collation));
        }
        for expression in &expressions {
            let typed = describe(s, expression)?;
            types.push((typed.oid, typed.modifier, typed.collation));
        }
    }
    if common {
        let read = read_common(s, args, &types)?;
        good &= read.is_some();
        if read.is_some() {
            row = row.with(made::STXDMCV, read);
        }
    }
    if of_expressions {
        let mut typed = Vec::with_capacity(expressions.len());
        for (oid, modifier, collation) in &types[columns.len()..] {
            typed.push(Typed::new(s, *oid, *modifier, *collation)?);
        }
        let read = expressions::read(s, args.need(EXPRESSIONS)?, &typed)?;
        good &= read.is_some();
        if read.is_some() {
            row = row.with(made::STXDEXPR, read);
        }
    }
    if s.lookup(CacheId::Statextoid, &[object.oid.into()])?.is_none() {
        let text = format!(
            "could not restore extended statistics object \"{}\": it was dropped during the import",
            object.name
        );
        return Err(SqlError::new(states::UNDEFINED_OBJECT, text));
    }
    store(s, row)?;
    seen(s)?;
    Ok(good)
}

/// Whether the most common values are to be put back; `None` after a warning.
fn takes_common(s: &mut Session, args: &Arguments, object: &Object, has: bool) -> Option<bool> {
    let all = [COMMON, FREQUENCIES, BASE_FREQUENCIES];
    let given = all.iter().filter(|n| args.get(**n).is_some()).count();
    if given == 0 {
        return Some(false);
    }
    let [a, b, c] = all.map(|n| KNOWN[n].0);
    if !has {
        object.refuse(s, format!("parameters \"{a}\", \"{b}\", or \"{c}\""));
        return None;
    }
    if given < all.len() {
        let text =
            format!("could not use \"{a}\", \"{b}\", and \"{c}\": missing one or more parameters");
        warn_value(s, text);
        return None;
    }
    Some(true)
}

/// `check_mcvlist_array`: the frequencies of so many items; `None` after a warning.
fn frequencies(
    s: &mut Session,
    args: &Arguments,
    n: usize,
    count: usize,
) -> SqlResult<Option<Vec<f64>>> {
    let (array, _) = take_apart(s, args.need(n)?)?;
    let wrong = if array.lengths.len() != 1 {
        "incorrect number of dimensions (1 required)".to_owned()
    } else if array.values.iter().any(Option::is_none) {
        "NULL value found".to_owned()
    } else if array.values.len() != count {
        format!("incorrect number of elements (same as \"{}\" required)", KNOWN[COMMON].0)
    } else {
        return array
            .values
            .iter()
            .flatten()
            .map(Datum::as_f64)
            .collect::<SqlResult<_>>()
            .map(Some);
    };
    warn_value(s, format!("could not parse array \"{}\": {wrong}", KNOWN[n].0));
    Ok(None)
}

/// `import_mcv` and `statext_mcv_import`: the list of the most common values; `None` after a warning.
fn read_common(
    s: &mut Session,
    args: &Arguments,
    types: &[(Oid, i32, Oid)],
) -> SqlResult<Option<Datum>> {
    let (array, _) = take_apart(s, args.need(COMMON)?)?;
    let width = types.len();
    let wrong = match array.lengths[..] {
        [_, found] if found as usize != width => {
            Some(format!("found {found} attributes but expected {width}"))
        }
        [count, _] if count as usize > MOST_ITEMS => {
            Some(format!("number of items ({count}) exceeds maximum ({MOST_ITEMS})"))
        }
        [_, _] => None,
        _ => Some("incorrect number of dimensions (2 required)".to_owned()),
    };
    if let Some(wrong) = wrong {
        warn_value(s, format!("could not parse array \"{}\": {wrong}", KNOWN[COMMON].0));
        return Ok(None);
    }
    let count = array.values.len() / width;
    let Some(own) = frequencies(s, args, FREQUENCIES, count)? else { return Ok(None) };
    let Some(base) = frequencies(s, args, BASE_FREQUENCIES, count)? else { return Ok(None) };
    let mut items: Vec<McvItem> = own
        .into_iter()
        .zip(base)
        .map(|(frequency, base_frequency)| McvItem {
            values: Vec::with_capacity(width),
            frequency,
            base_frequency,
        })
        .collect();
    for (j, (type_oid, modifier, _)) in types.iter().enumerate() {
        let mut input = Io::new(s, *type_oid, IoKind::Input)?;
        for (item, values) in items.iter_mut().zip(array.values.chunks(width)) {
            let Some(text) = &values[j] else {
                item.values.push(None);
                continue;
            };
            match input.read(s, Some(text.as_bytes()?), *modifier) {
                Ok(value) => item.values.push(value),
                Err(Fail::Soft(_)) => {
                    let text = text.as_str()?;
                    let text = format!("could not parse MCV element \"{text}\": incorrect value");
                    warn_value(s, text);
                    return Ok(None);
                }
                Err(Fail::Hard(error)) => return Err(error),
            }
        }
    }
    let collations: Vec<Oid> = types.iter().map(|t| t.2).collect();
    let made = McvList { types: types.iter().map(|t| t.0).collect(), items };
    mcv::to_datum(&made, s, &collations).map(Some)
}

/// `pg_restore_extended_stats`
pub fn restore(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let (args, good) = Arguments::pairs(s, &KNOWN, c)?;
    let all = update(s, &args)?;
    Ok(Some((good && all).into()))
}

/// `pg_clear_extended_stats`: takes what was worked out for some statistics away.
pub fn clear(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let args = Arguments::placed(&KNOWN, c);
    let (schema, relation) = (args.text(SCHEMA)?, args.text(RELATION)?);
    args.need(OWN_SCHEMA)?;
    args.need(NAME)?;
    let inherited = args.need(INHERITED)?.clone();
    let relation = target(s, schema, relation)?;
    if let Some(object) = Object::find(s, &args, relation, "clear")? {
        let key = [object.oid.into(), inherited];
        if let Some(row) = s.lookup(CacheId::Statextdatastxoid, &key)? {
            let catalog = s.catalog();
            catalog.delete(s, made::STATISTIC_EXT_DATA_RELATION_ID, &row)?;
        }
        seen(s)?;
    }
    Ok(Some(Datum::text("")))
}
