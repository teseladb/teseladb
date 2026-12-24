//! Translated from statistics/extended_stats_funcs.c of the reference (see NOTICE): the statistics of the expressions of
//! `CREATE STATISTICS`, which come as an array of objects of JSON.

use teseladb_rel_catalog::known::FLOAT8_LESS_OPERATOR;
use teseladb_rel_core::functions as f;
use teseladb_rel_core::ids::pg_statistic as st;
use teseladb_rel_core::ids::pg_type::{FLOAT4OID, FLOAT8OID};
use teseladb_rel_core::{Datum, Oid, Row, Session, Severity, SqlError, SqlResult, states};
use teseladb_rel_data::json::jsonb::{Container, Item};
use teseladb_rel_data::support::Func;

use super::{Part, Typed, Wrong, list_length, put, read_array, read_or_warn, warn_value};
use crate::analyze::column::{Stats, floats};
use crate::analyze::extended::rows_of_statistics;

/// The name of the argument.
pub const NAME: &str = "exprs";

const NULLS: usize = 0;
const WIDTH: usize = 1;
const DISTINCT: usize = 2;
const COMMON: usize = 3;
const COMMON_FREQUENCIES: usize = 4;
const BOUNDS: usize = 5;
const CORRELATION: usize = 6;
const ELEMENTS: usize = 7;
const ELEMENT_FREQUENCIES: usize = 8;
const ELEMENT_COUNTS: usize = 9;
const RANGE_LENGTHS: usize = 10;
const RANGE_EMPTY: usize = 11;
const RANGE_BOUNDS: usize = 12;

/// The keys of an object.
const KEYS: [&str; 13] = [
    "null_frac",
    "avg_width",
    "n_distinct",
    "most_common_vals",
    "most_common_freqs",
    "histogram_bounds",
    "correlation",
    "most_common_elems",
    "most_common_elem_freqs",
    "elem_count_histogram",
    "range_length_histogram",
    "range_empty_frac",
    "range_bounds_histogram",
];

/// The statistics of an expression, as texts.
struct Given {
    /// The number of the expression: -1, -2 and so on.
    number: i32,
    texts: [Option<String>; KEYS.len()],
}

/// Tells that an object is wrong.
fn refuse(s: &mut Session, number: i32, what: &str, hint: Option<String>) {
    let text = format!("could not parse \"{NAME}\": invalid {what} in expression {number}");
    let warning = SqlError::message(Severity::Warning, states::INVALID_PARAMETER_VALUE, text);
    s.notice(match hint {
        Some(hint) => warning.hint(hint),
        None => warning,
    });
}

impl Given {
    /// What an object says; `None` after a warning.
    fn read(s: &mut Session, object: Container<'_>, number: i32) -> SqlResult<Option<Given>> {
        const ELEMENT: &str = "element";
        if !object.is_object() {
            refuse(s, number, ELEMENT, None);
            return Ok(None);
        }
        let mut texts = [const { None }; KEYS.len()];
        for (text, key) in texts.iter_mut().zip(KEYS) {
            match object.find(key.as_bytes()) {
                None | Some(Item::Null) => {}
                Some(item @ Item::String(_)) => {
                    *text = Some(Datum::from(item.to_text()?).as_str()?.to_owned())
                }
                Some(_) => {
                    let hint = format!("Value of element \"{key}\" must be a null or a string.");
                    refuse(s, number, ELEMENT, Some(hint));
                    return Ok(None);
                }
            }
        }
        if object.pairs().any(|(key, _)| KEYS.iter().all(|k| k.as_bytes() != key)) {
            let text = format!("could not import element in expression {number}: invalid key name");
            warn_value(s, text);
            return Ok(None);
        }
        let pairs = [
            (COMMON, COMMON_FREQUENCIES),
            (ELEMENTS, ELEMENT_FREQUENCIES),
            (RANGE_LENGTHS, RANGE_EMPTY),
        ];
        for (a, b) in pairs {
            if texts[a].is_some() != texts[b].is_some() {
                let (a, b) = (KEYS[a], KEYS[b]);
                let hint = format!("\"{a}\" and \"{b}\" must be both either strings or nulls.");
                refuse(s, number, ELEMENT, Some(hint));
                return Ok(None);
            }
        }
        Ok(Some(Given { number, texts }))
    }

    fn has(&self, n: usize) -> bool {
        self.texts[n].is_some()
    }

    fn text(&self, n: usize) -> &str {
        self.texts[n].as_deref().unwrap_or_default()
    }

    fn hint(&self, n: usize) -> String {
        format!("Element \"{}\" in expression {} could not be parsed.", KEYS[n], self.number)
    }

    /// `jbv_to_infunc_datum`: a number, by the function that reads it.
    fn number(&self, s: &mut Session, n: usize, input: Oid) -> SqlResult<Option<Datum>> {
        let args = [Some(Datum::text(self.text(n))), Some(Oid::INVALID.into()), Some((-1).into())];
        let read = Func::new(s, input)?.read(s, &args);
        read_or_warn(s, read, |e| e.hint(self.hint(n))).map(Option::flatten)
    }

    /// `array_in_safe`: an array and how many it has.
    fn array(
        &self,
        s: &mut Session,
        n: usize,
        (element, modifier): (Oid, i32),
        or_empty: bool,
    ) -> SqlResult<Option<(Datum, usize)>> {
        let read = read_array(s, self.text(n), element, modifier);
        let Some(array) = read_or_warn(s, read, |e| e.hint(self.hint(n)))? else {
            return Ok(None);
        };
        let what = match list_length(s, &array, or_empty)? {
            Ok(count) => return Ok(Some((array, count))),
            Err(Wrong::Dimensions) if or_empty => "must be an empty or one-dimensional array",
            Err(Wrong::Dimensions) => "must be a one-dimensional array",
            Err(Wrong::Null) => "null value found",
        };
        let (key, number) = (KEYS[n], self.number);
        warn_value(s, format!("could not import element \"{key}\" in expression {number}: {what}"));
        Ok(None)
    }

    /// `import_pg_statistic`: the row of the statistics; `None` after a warning.
    fn row(&self, s: &mut Session, typed: &Typed) -> SqlResult<Option<Row>> {
        let mut element = (Oid::INVALID, Oid::INVALID);
        if self.has(ELEMENTS) || self.has(ELEMENT_COUNTS) {
            let Some(found) = typed.element(s)? else {
                refuse(s, self.number, "element type", None);
                return Ok(None);
            };
            element = found;
        }
        let mut range = Oid::INVALID;
        if self.has(RANGE_LENGTHS) || self.has(RANGE_EMPTY) || self.has(RANGE_BOUNDS) {
            let Some(found) = typed.range(s)? else {
                let hint = format!(
                    "\"{}\", \"{}\", and \"{}\" can only be set for a range type.",
                    KEYS[RANGE_LENGTHS], KEYS[RANGE_EMPTY], KEYS[RANGE_BOUNDS]
                );
                refuse(s, self.number, "data", Some(hint));
                return Ok(None);
            };
            range = found;
        }
        let mut row = Stats::default().row(Oid::INVALID, 0, false)?;
        for (n, column, input) in [
            (NULLS, st::STANULLFRAC, f::F_FLOAT4IN),
            (WIDTH, st::STAWIDTH, f::F_INT4IN),
            (DISTINCT, st::STADISTINCT, f::F_FLOAT4IN),
        ] {
            if self.has(n) {
                let Some(value) = self.number(s, n, input)? else { return Ok(None) };
                row = row.with(column, Some(value));
            }
        }
        for kind in [
            st::STATISTIC_KIND_MCV,
            st::STATISTIC_KIND_HISTOGRAM,
            st::STATISTIC_KIND_CORRELATION,
            st::STATISTIC_KIND_MCELEM,
            st::STATISTIC_KIND_DECHIST,
            st::STATISTIC_KIND_BOUNDS_HISTOGRAM,
            st::STATISTIC_KIND_RANGE_LENGTH_HISTOGRAM,
        ] {
            if !self.has(key_of(kind)) {
                continue;
            }
            let Some(part) = self.part(s, kind, typed, (element, range))? else {
                return Ok(None);
            };
            row = put(row, part)?;
        }
        Ok(Some(row))
    }

    /// A kind of statistics.
    fn part(
        &self,
        s: &mut Session,
        kind: i32,
        typed: &Typed,
        (element, range): ((Oid, Oid), Oid),
    ) -> SqlResult<Option<Part>> {
        const NUMBERS: (Oid, i32) = (FLOAT4OID, -1);
        let (own, modifier) = ((typed.oid, typed.modifier), typed.modifier);
        let collation = typed.collation;
        let (equal, less) = (typed.cache.eq_opr, typed.cache.lt_opr);
        let part = Part { kind, collation, ..Part::default() };
        Ok(match kind {
            st::STATISTIC_KIND_MCV => {
                let values = self.array(s, COMMON, own, false)?;
                let numbers = self.array(s, COMMON_FREQUENCIES, NUMBERS, false)?;
                let Some((values, numbers)) = values.zip(numbers) else { return Ok(None) };
                if values.1 != numbers.1 {
                    let text = format!(
                        "could not parse \"{}\": incorrect number of elements (same as \"{}\" required)",
                        KEYS[COMMON], KEYS[COMMON_FREQUENCIES]
                    );
                    warn_value(s, text);
                    return Ok(None);
                }
                let (values, numbers) = (Some(values.0), Some(numbers.0));
                Some(Part { operator: equal, numbers, values, ..part })
            }
            st::STATISTIC_KIND_HISTOGRAM => {
                let read = self.array(s, BOUNDS, own, false)?;
                read.map(|(v, _)| Part { operator: less, values: Some(v), ..part })
            }
            st::STATISTIC_KIND_CORRELATION => {
                let Some(number) = self.number(s, CORRELATION, f::F_FLOAT4IN)? else {
                    return Ok(None);
                };
                let numbers = Some(floats(&[number.as_f32()?])?);
                Some(Part { operator: less, numbers, ..part })
            }
            st::STATISTIC_KIND_MCELEM => {
                let values = self.array(s, ELEMENTS, (element.0, modifier), true)?;
                let numbers = self.array(s, ELEMENT_FREQUENCIES, NUMBERS, false)?;
                values.zip(numbers).map(|((v, _), (n, _))| Part {
                    operator: element.1,
                    numbers: Some(n),
                    values: Some(v),
                    ..part
                })
            }
            st::STATISTIC_KIND_DECHIST => {
                let read = self.array(s, ELEMENT_COUNTS, NUMBERS, false)?;
                read.map(|(n, _)| Part { operator: element.1, numbers: Some(n), ..part })
            }
            st::STATISTIC_KIND_BOUNDS_HISTOGRAM => {
                let read = self.array(s, RANGE_BOUNDS, (range, modifier), false)?;
                read.map(|(v, _)| Part { values: Some(v), collation: Oid::INVALID, ..part })
            }
            _ => {
                let Some(empty) = self.number(s, RANGE_EMPTY, f::F_FLOAT4IN)? else {
                    return Ok(None);
                };
                let numbers = Some(floats(&[empty.as_f32()?])?);
                let read = self.array(s, RANGE_LENGTHS, (FLOAT8OID, -1), true)?;
                read.map(|(v, _)| Part {
                    kind,
                    operator: FLOAT8_LESS_OPERATOR,
                    collation: Oid::INVALID,
                    numbers,
                    values: Some(v),
                })
            }
        })
    }
}

/// The key that has the values of a kind.
fn key_of(kind: i32) -> usize {
    match kind {
        st::STATISTIC_KIND_MCV => COMMON,
        st::STATISTIC_KIND_HISTOGRAM => BOUNDS,
        st::STATISTIC_KIND_CORRELATION => CORRELATION,
        st::STATISTIC_KIND_MCELEM => ELEMENTS,
        st::STATISTIC_KIND_DECHIST => ELEMENT_COUNTS,
        st::STATISTIC_KIND_BOUNDS_HISTOGRAM => RANGE_BOUNDS,
        _ => RANGE_LENGTHS,
    }
}

/// `import_expressions`: the statistics of all the expressions, if they are all good.
pub fn read(s: &mut Session, value: &Datum, expressions: &[Typed]) -> SqlResult<Option<Datum>> {
    let root = Container::new(value)?;
    if !root.is_array() {
        warn_value(s, format!("could not parse \"{NAME}\": root-level array required"));
        return Ok(None);
    }
    if root.len() != expressions.len() {
        let text = format!(
            "could not parse \"{NAME}\": incorrect number of elements ({} required)",
            expressions.len()
        );
        warn_value(s, text);
        return Ok(None);
    }
    let mut rows = Vec::with_capacity(expressions.len());
    let mut good = true;
    for ((item, typed), number) in root.elements().zip(expressions).zip(1..) {
        rows.push(match item {
            Item::Null => None,
            Item::Container(object) => {
                let given = Given::read(s, object, -number)?;
                let row = match given {
                    Some(given) => given.row(s, typed)?,
                    None => None,
                };
                good &= row.is_some();
                row
            }
            _ => {
                refuse(s, -number, "element", None);
                return Ok(None);
            }
        });
    }
    if good { rows_of_statistics(s, rows).map(Some) } else { Ok(None) }
}
