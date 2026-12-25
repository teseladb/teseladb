//! Translated from statistics/attribute_stats.c of the reference (see NOTICE): the statistics of a column.

use teseladb_rel_catalog::known::FLOAT8_LESS_OPERATOR;
use teseladb_rel_catalog::lsyscache::{get_attname, get_attnum};
use teseladb_rel_core::ids::pg_statistic as st;
use teseladb_rel_core::ids::pg_type::{
    BOOLOID, FLOAT4ARRAYOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, TEXTOID,
};
use teseladb_rel_core::{
    Datum, FnCall, Oid, Row, Session, Severity, SqlError, SqlResult, SqlState, states,
};

use super::{
    Argument, Arguments, Part, Result, Typed, Wrong, holding, put, read_list, read_or_warn, seen,
    statistics, target, warn_value,
};
use crate::analyze::column::{Stats, floats};
use teseladb_rel_data::array::take_apart;

const SCHEMA: usize = 0;
const RELATION: usize = 1;
const NAME: usize = 2;
const NUMBER: usize = 3;
const INHERITED: usize = 4;
const NULLS: usize = 5;
const WIDTH: usize = 6;
const DISTINCT: usize = 7;
const COMMON: usize = 8;
const COMMON_FREQUENCIES: usize = 9;
const BOUNDS: usize = 10;
const CORRELATION: usize = 11;
const ELEMENTS: usize = 12;
const ELEMENT_FREQUENCIES: usize = 13;
const ELEMENT_COUNTS: usize = 14;
const RANGE_LENGTHS: usize = 15;
const RANGE_EMPTY: usize = 16;
const RANGE_BOUNDS: usize = 17;

static KNOWN: [Argument; 18] = [
    ("schemaname", TEXTOID),
    ("relname", TEXTOID),
    ("attname", TEXTOID),
    ("attnum", INT2OID),
    ("inherited", BOOLOID),
    ("null_frac", FLOAT4OID),
    ("avg_width", INT4OID),
    ("n_distinct", FLOAT4OID),
    ("most_common_vals", TEXTOID),
    ("most_common_freqs", FLOAT4ARRAYOID),
    ("histogram_bounds", TEXTOID),
    ("correlation", FLOAT4OID),
    ("most_common_elems", TEXTOID),
    ("most_common_elem_freqs", FLOAT4ARRAYOID),
    ("elem_count_histogram", FLOAT4ARRAYOID),
    ("range_length_histogram", TEXTOID),
    ("range_empty_frac", FLOAT4OID),
    ("range_bounds_histogram", TEXTOID),
];

static KNOWN_TO_CLEAR: [Argument; 4] =
    [("schemaname", TEXTOID), ("relname", TEXTOID), ("attname", TEXTOID), ("inherited", BOOLOID)];

/// The names of the kinds, for the client.
const HISTOGRAM_KIND: &str = "STATISTIC_KIND_HISTOGRAM";
const CORRELATION_KIND: &str = "STATISTIC_KIND_CORRELATION";
const ELEMENTS_KIND: &str = "STATISTIC_KIND_MCELEM";
const ELEMENT_COUNTS_KIND: &str = "STATISTIC_KIND_DECHIST";
const RANGE_LENGTHS_KIND: &str = "STATISTIC_KIND_RANGE_LENGTH_HISTOGRAM";
const RANGE_BOUNDS_KIND: &str = "STATISTIC_KIND_BOUNDS_HISTOGRAM";

fn no_column(text: String) -> SqlError {
    SqlError::new(states::UNDEFINED_COLUMN, text)
}

/// The column the arguments say.
fn column(s: &mut Session, args: &Arguments, relation: Oid) -> SqlResult<(String, i16)> {
    let (of, invalid) = (args.text(RELATION)?, states::INVALID_PARAMETER_VALUE);
    let (name, number) = match (args.get(NAME), args.get(NUMBER)) {
        (Some(_), Some(_)) => {
            let text = "cannot specify both \"attname\" and \"attnum\"";
            return Err(SqlError::new(invalid, text));
        }
        (Some(name), None) => {
            let name = name.as_str()?;
            let number = get_attnum(s, relation, name)?;
            if number == 0 {
                let text = format!("column \"{name}\" of relation \"{of}\" does not exist");
                return Err(no_column(text));
            }
            (name.to_owned(), number)
        }
        (None, Some(number)) => {
            let number = number.as_i16()?;
            let there = match get_attname(s, relation, number, true)? {
                Some(name) if get_attnum(s, relation, &name)? != 0 => Some(name),
                _ => None,
            };
            let text = || format!("column {number} of relation \"{of}\" does not exist");
            (there.ok_or_else(|| no_column(text()))?, number)
        }
        (None, None) => {
            let text = "must specify either \"attname\" or \"attnum\"";
            return Err(SqlError::new(invalid, text));
        }
    };
    if number < 0 {
        let text = format!("cannot modify statistics on system column \"{name}\"");
        return Err(SqlError::unsupported(text));
    }
    Ok((name, number))
}

/// Tells that two kinds of statistics do not go with a column.
fn cannot_set(s: &mut Session, code: SqlState, text: String, kinds: [&str; 2]) {
    let detail = format!("Cannot set {} or {}.", kinds[0], kinds[1]);
    s.notice(SqlError::message(Severity::Warning, code, text).detail(detail));
}

/// `statatt_build_stavalues`: the array of a text, and how many it has; `None` after a warning.
fn values(
    s: &mut Session,
    args: &Arguments,
    n: usize,
    (element, modifier): (Oid, i32),
    or_empty: bool,
) -> SqlResult<Option<(Datum, usize)>> {
    let (name, text) = (KNOWN[n].0, args.text(n)?);
    let read = read_list(s, text, (element, modifier), or_empty);
    let Some((array, length)) = read_or_warn(s, read, |e| e)? else { return Ok(None) };
    let text = match length {
        Ok(count) => return Ok(Some((array, count))),
        Err(Wrong::Dimensions) if or_empty => {
            format!("\"{name}\" must be an empty or one-dimensional array")
        }
        Err(Wrong::Dimensions) => format!("\"{name}\" must be a one-dimensional array"),
        Err(Wrong::Null) => format!("\"{name}\" array must not contain null values"),
    };
    warn_value(s, text);
    Ok(None)
}

/// Which kinds of statistics are to be put back.
struct Wanted {
    common: bool,
    bounds: bool,
    correlation: bool,
    elements: bool,
    element_counts: bool,
    range_bounds: bool,
    range_lengths: bool,
    /// Whether nothing of what was given was wrong.
    good: bool,
}

impl Wanted {
    /// Those the arguments are whole for.
    fn of(s: &mut Session, args: &Arguments) -> SqlResult<Wanted> {
        let frequencies = args.is_list(s, COMMON_FREQUENCIES)?;
        let element_frequencies = args.is_list(s, ELEMENT_FREQUENCIES)?;
        let counts = args.is_list(s, ELEMENT_COUNTS)?;
        let common = args.are_together(s, COMMON, COMMON_FREQUENCIES);
        let elements = args.are_together(s, ELEMENTS, ELEMENT_FREQUENCIES);
        let lengths = args.are_together(s, RANGE_LENGTHS, RANGE_EMPTY);
        let has = |n: usize| args.get(n).is_some();
        Ok(Wanted {
            common: has(COMMON) && frequencies && common,
            bounds: has(BOUNDS),
            correlation: has(CORRELATION),
            elements: has(ELEMENTS) && element_frequencies && elements,
            element_counts: has(ELEMENT_COUNTS) && counts,
            range_bounds: has(RANGE_BOUNDS),
            range_lengths: has(RANGE_LENGTHS) && lengths,
            good: frequencies && element_frequencies && counts && common && elements && lengths,
        })
    }
}

/// `attribute_statistics_update`: whether all was put back.
fn update(s: &mut Session, args: &Arguments) -> SqlResult<bool> {
    let relation = target(s, args.text(SCHEMA)?, args.text(RELATION)?)?;
    let (name, number) = column(s, args, relation)?;
    let inherited = args.need(INHERITED)?.as_bool()?;
    set(s, args, relation, (&name, number), inherited)
}

/// The types of what is kept of a column, from the part of its nulls on.
pub fn types_of_values() -> impl Iterator<Item = Oid> {
    KNOWN[NULLS..].iter().map(|argument| argument.1)
}

/// `import_attribute_statistics`: puts what is kept of a column, in the order of [`types_of_values`].
pub fn import(
    s: &mut Session,
    relation: Oid,
    number: i16,
    values: Vec<Option<Datum>>,
) -> SqlResult<bool> {
    let name = get_attname(s, relation, number, true)?;
    let name = match name {
        Some(name) if get_attnum(s, relation, &name)? != 0 => name,
        _ => {
            let table = s.relation(relation)?;
            let text = format!("column {number} of relation \"{}\" does not exist", table.name);
            return Err(no_column(text));
        }
    };
    let mut args = Arguments { known: &KNOWN, values: vec![None; NULLS] };
    args.values.extend(values);
    set(s, &args, relation, (&name, number), false)
}

/// `attribute_statistics_update_internal`
fn set(
    s: &mut Session,
    args: &Arguments,
    relation: Oid,
    (name, number): (&str, i16),
    inherited: bool,
) -> SqlResult<bool> {
    let mut wanted = Wanted::of(s, args)?;
    let typed = Typed::of_column(s, relation, number)?;
    let mut element = (Oid::INVALID, Oid::INVALID);
    if wanted.elements || wanted.element_counts {
        if let Some(found) = typed.element(s)? {
            element = found;
        } else {
            let text = format!("could not determine element type of column \"{name}\"");
            cannot_set(s, states::WARNING, text, [ELEMENTS_KIND, ELEMENT_COUNTS_KIND]);
            wanted = Wanted { elements: false, element_counts: false, good: false, ..wanted };
        }
    }
    let less = typed.cache.lt_opr;
    if (wanted.bounds || wanted.correlation) && !less.is_valid() {
        let text = format!("could not determine less-than operator for column \"{name}\"");
        let kinds = [HISTOGRAM_KIND, CORRELATION_KIND];
        cannot_set(s, states::INVALID_PARAMETER_VALUE, text, kinds);
        wanted = Wanted { bounds: false, correlation: false, good: false, ..wanted };
    }
    let mut range = Oid::INVALID;
    if wanted.range_bounds || wanted.range_lengths {
        if let Some(found) = typed.range(s)? {
            range = found;
        } else {
            let text = format!("column \"{name}\" is not a range type");
            let kinds = [RANGE_LENGTHS_KIND, RANGE_BOUNDS_KIND];
            cannot_set(s, states::INVALID_PARAMETER_VALUE, text, kinds);
            wanted = Wanted { range_bounds: false, range_lengths: false, good: false, ..wanted };
        }
    }
    let there = statistics(s, relation, number, inherited)?;
    let known = there.is_some();
    let mut row = match there {
        Some(row) => (*row).clone(),
        None => Stats::default().row(relation, number, inherited)?,
    };
    for (n, column) in
        [(NULLS, st::STANULLFRAC), (WIDTH, st::STAWIDTH), (DISTINCT, st::STADISTINCT)]
    {
        if let Some(value) = args.get(n) {
            row = row.with(column, Some(value.clone()));
        }
    }
    let own = (row, &typed);
    let (row, all) = holding(s, relation, |s| parts(s, args, &wanted, own, (element, range)))?;
    if get_attnum(s, relation, name)? == 0 {
        return Err(no_column(format!(
            "could not restore statistics for column \"{name}\": it was dropped during the import"
        )));
    }
    let catalog = s.catalog();
    if known {
        catalog.update(s, st::STATISTIC_RELATION_ID, row)?;
    } else {
        catalog.insert(s, st::STATISTIC_RELATION_ID, row)?;
    }
    seen(s)?;
    Ok(wanted.good && all)
}

/// Puts each kind of statistics in the row, and says whether they were all good.
fn parts(
    s: &mut Session,
    args: &Arguments,
    wanted: &Wanted,
    (mut row, typed): (Row, &Typed),
    (element, range): ((Oid, Oid), Oid),
) -> SqlResult<(Row, bool)> {
    let own = (typed.oid, typed.modifier);
    let collation = typed.collation;
    let less = typed.cache.lt_opr;
    let mut good = true;
    if wanted.common {
        let frequencies = args.need(COMMON_FREQUENCIES)?.clone();
        let read = values(s, args, COMMON, own, false)?;
        let expected = take_apart(s, &frequencies)?.0.values.len();
        match read {
            Some((array, count)) if count == expected => {
                let part = Part {
                    kind: st::STATISTIC_KIND_MCV,
                    operator: typed.cache.eq_opr,
                    collation,
                    numbers: Some(frequencies),
                    values: Some(array),
                };
                row = put(row, part)?;
            }
            Some(_) => {
                let text = format!(
                    "could not parse \"{}\": incorrect number of elements (same as \"{}\" required)",
                    KNOWN[COMMON].0, KNOWN[COMMON_FREQUENCIES].0
                );
                warn_value(s, text);
                good = false;
            }
            None => good = false,
        }
    }
    if wanted.bounds {
        let read = values(s, args, BOUNDS, own, false)?;
        good &= read.is_some();
        if let Some((array, _)) = read {
            let kind = st::STATISTIC_KIND_HISTOGRAM;
            let values = Some(array);
            row = put(row, Part { kind, operator: less, collation, values, numbers: None })?;
        }
    }
    if wanted.correlation {
        let numbers = Some(floats(&[args.need(CORRELATION)?.as_f32()?])?);
        let kind = st::STATISTIC_KIND_CORRELATION;
        row = put(row, Part { kind, operator: less, collation, numbers, values: None })?;
    }
    if wanted.elements {
        let read = values(s, args, ELEMENTS, (element.0, typed.modifier), true)?;
        good &= read.is_some();
        if let Some((array, _)) = read {
            let part = Part {
                kind: st::STATISTIC_KIND_MCELEM,
                operator: element.1,
                collation,
                numbers: args.get(ELEMENT_FREQUENCIES).cloned(),
                values: Some(array),
            };
            row = put(row, part)?;
        }
    }
    if wanted.element_counts {
        let numbers = args.get(ELEMENT_COUNTS).cloned();
        let kind = st::STATISTIC_KIND_DECHIST;
        row = put(row, Part { kind, operator: element.1, collation, numbers, values: None })?;
    }
    if wanted.range_bounds {
        let read = values(s, args, RANGE_BOUNDS, (range, typed.modifier), false)?;
        good &= read.is_some();
        if let Some((array, _)) = read {
            let kind = st::STATISTIC_KIND_BOUNDS_HISTOGRAM;
            row = put(row, Part { kind, values: Some(array), ..Part::default() })?;
        }
    }
    if wanted.range_lengths {
        let empty = floats(&[args.need(RANGE_EMPTY)?.as_f32()?])?;
        let read = values(s, args, RANGE_LENGTHS, (FLOAT8OID, 0), true)?;
        good &= read.is_some();
        if let Some((array, _)) = read {
            let part = Part {
                kind: st::STATISTIC_KIND_RANGE_LENGTH_HISTOGRAM,
                operator: FLOAT8_LESS_OPERATOR,
                collation: Oid::INVALID,
                numbers: Some(empty),
                values: Some(array),
            };
            row = put(row, part)?;
        }
    }
    Ok((row, good))
}

/// `pg_restore_attribute_stats`
pub fn restore(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let (args, good) = Arguments::pairs(s, &KNOWN, c)?;
    let all = update(s, &args)?;
    Ok(Some((good && all).into()))
}

/// `pg_clear_attribute_stats`: takes the statistics of a column away.
pub fn clear(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let args = Arguments::placed(&KNOWN_TO_CLEAR, c);
    let (schema, of) = (args.text(0)?, args.text(1)?);
    let name = args.text(2)?;
    let inherited = args.need(3)?.as_bool()?;
    let relation = target(s, schema, of)?;
    let number = get_attnum(s, relation, name)?;
    if number < 0 {
        let text = format!("cannot clear statistics on system column \"{name}\"");
        return Err(SqlError::unsupported(text));
    }
    if number == 0 {
        let text = format!("column \"{name}\" of relation \"{of}\" does not exist");
        return Err(no_column(text));
    }
    delete(s, relation, number, inherited)?;
    Ok(Some(Datum::text("")))
}

/// `delete_attribute_statistics`
pub fn delete(s: &mut Session, relation: Oid, number: i16, inherited: bool) -> SqlResult<()> {
    if let Some(row) = statistics(s, relation, number, inherited)? {
        let catalog = s.catalog();
        catalog.delete(s, st::STATISTIC_RELATION_ID, &row)?;
    }
    seen(s)
}
