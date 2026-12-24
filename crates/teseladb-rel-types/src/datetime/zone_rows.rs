//! The rows of the views of the time zones.

use std::rc::Rc;

use teseladb_rel_core::{Datum, FnCall, FnTable, Row, Session, SqlError, SqlResult, record};
use teseladb_tz::tzdata;

use super::abbreviations::Meaning;
use super::{Fault, Interval, SECOND, Tm, abbreviation_offset_at, named_zone, settings, unix_time};
use crate::support::{Ret, next_of_set};

/// The longest abbreviation that is not a notice of the data.
const MAX_ABBREVIATION: usize = 31;

fn offset(east: i32) -> Datum {
    Interval { time: i64::from(east) * SECOND, days: 0, months: 0 }.into()
}

/// Gives rows as values of the type the caller expects.
fn give_rows(
    s: &mut Session,
    c: &mut FnCall<'_>,
    rows: impl FnOnce(&mut Session) -> SqlResult<Vec<Vec<Datum>>>,
) -> Ret {
    let desc = c.state.set.desc.clone();
    next_of_set(c, || {
        let desc = desc.ok_or_else(|| SqlError::internal("return type must be a row type"))?;
        let rows = rows(s)?.into_iter();
        let rows = rows.map(|r| record::form(s, &desc, Row(r.into_iter().map(Some).collect())));
        Ok(rows.collect::<SqlResult<Vec<Datum>>>()?.into_iter())
    })
}

/// The abbreviations of the zone of the session.
fn of_zone(s: &mut Session) -> SqlResult<Vec<Vec<Datum>>> {
    let zone = settings(s)?.zone.clone();
    let now = unix_time(s.env().transaction_start());
    let row = |name: Rc<str>| {
        let (east, is_dst) = zone.meaning(&name, now)?;
        Some(vec![Datum::from(&*name), offset(east), is_dst.into()])
    };
    let names = zone.abbreviations().into_iter();
    Ok(names.filter(|n| n.bytes().all(|b| b.is_ascii_uppercase())).filter_map(row).collect())
}

/// The abbreviations of the set of the session.
fn of_set(s: &mut Session) -> SqlResult<Vec<Vec<Datum>>> {
    let settings = settings(s)?;
    let now = s.env().transaction_start();
    let mut rows = vec![];
    for (word, meaning) in settings.abbreviations.entries() {
        let (east, is_dst) = match *meaning {
            Meaning::Fixed(east, is_dst) => (east, is_dst),
            Meaning::In(name) => {
                let zone = named_zone(s, name)
                    .ok_or_else(|| Fault::Abbreviation(name.into(), word.clone()).error("", ""))?;
                let (west, is_dst) = abbreviation_offset_at(now, word, &zone)?;
                (-west, is_dst)
            }
        };
        rows.push(vec![word.to_ascii_uppercase().into(), offset(east), is_dst.into()]);
    }
    Ok(rows)
}

/// All the zones there are.
fn all(s: &mut Session) -> SqlResult<Vec<Vec<Datum>>> {
    let now = s.env().transaction_start();
    let mut rows = vec![];
    for (name, _) in tzdata::NAMES {
        let Some(tm) = named_zone(s, name).and_then(|zone| Tm::at(now, &zone)) else { continue };
        let abbreviation = tm.zone.unwrap_or_default();
        if abbreviation.len() <= MAX_ABBREVIATION {
            let is_dst = tm.is_dst == Some(true);
            rows.push(vec![name.into(), (&*abbreviation).into(), offset(tm.east), is_dst.into()]);
        }
    }
    Ok(rows)
}

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("pg_timezone_abbrevs_zone", |s, c| give_rows(s, c, of_zone)),
        ("pg_timezone_abbrevs_abbrevs", |s, c| give_rows(s, c, of_set)),
        ("pg_timezone_names", |s, c| give_rows(s, c, all)),
    ]);
}
