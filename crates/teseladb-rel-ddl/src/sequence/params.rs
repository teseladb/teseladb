//! Translated from init_params of commands/sequence.c of the reference (see NOTICE).

use teseladb_rel_catalog::forms::PgSequence;
use teseladb_rel_catalog::lsyscache::format_type_be;
use teseladb_rel_core::ids::pg_type::{INT2OID, INT4OID, INT8OID};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{DefElem, Node};
use teseladb_rel_parse::analyze::type_name::typename_type_id_and_mod;

use crate::define;

/// Where a sequence is: its last value and whether it was given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Start {
    pub value: i64,
    pub called: bool,
}

/// What the options of a command make of a sequence.
#[derive(Debug)]
pub(super) struct Params {
    pub form: PgSequence,
    pub start: Start,
    /// Whether the numbers change.
    pub rewrite: bool,
    /// `OWNED BY`.
    pub owner: Option<Vec<Node>>,
}

fn invalid(text: String) -> SqlError {
    SqlError::new(states::INVALID_PARAMETER_VALUE, text)
}

/// The least and the greatest value of the type of a sequence.
fn limits(type_oid: Oid) -> (i64, i64) {
    match type_oid {
        INT2OID => (i16::MIN.into(), i16::MAX.into()),
        INT4OID => (i32::MIN.into(), i32::MAX.into()),
        _ => (i64::MIN, i64::MAX),
    }
}

#[derive(Default)]
struct Given<'a> {
    of_type: Option<&'a DefElem>,
    start: Option<&'a DefElem>,
    restart: Option<&'a DefElem>,
    increment: Option<&'a DefElem>,
    max: Option<&'a DefElem>,
    min: Option<&'a DefElem>,
    cache: Option<&'a DefElem>,
    cycle: Option<&'a DefElem>,
}

/// The sequence after the options of a command, from the one there was or from nothing.
pub(super) fn params(
    s: &mut Session,
    options: &[Node],
    identity: bool,
    old: Option<(PgSequence, Start)>,
    text: &str,
) -> SqlResult<Params> {
    let (mut given, mut owner, mut rewrite) = (Given::default(), None, false);
    for option in define::options(options)? {
        let place = match define::name(option) {
            "as" => &mut given.of_type,
            "increment" => &mut given.increment,
            "start" => &mut given.start,
            "restart" => &mut given.restart,
            "maxvalue" => &mut given.max,
            "minvalue" => &mut given.min,
            "cache" => &mut given.cache,
            "cycle" => &mut given.cycle,
            "owned_by" => {
                if owner.is_some() {
                    return Err(define::conflicting(option, text));
                }
                owner = Some(define::qualified_name(option)?);
                continue;
            }
            "sequence_name" => {
                let error =
                    SqlError::new(states::SYNTAX_ERROR, "invalid sequence option SEQUENCE NAME");
                return Err(error.at(text, option.location));
            }
            other => {
                return Err(SqlError::internal(format!("option \"{other}\" not recognized")));
            }
        };
        define::once(place, option, text)?;
        rewrite = true;
    }
    let new = old.is_none();
    let (form, start) = old.unwrap_or((PgSequence::default(), Start { value: 0, called: false }));
    let form = numbers(s, form, &given, identity, (new, text))?;
    let start = first(&form, start, &given, new)?;
    let form = PgSequence { seqcache: cache(&form, &given, new)?, ..form };
    Ok(Params { form, start, rewrite, owner })
}

fn numbers(
    s: &mut Session,
    mut form: PgSequence,
    given: &Given,
    identity: bool,
    (new, text): (bool, &str),
) -> SqlResult<PgSequence> {
    let (mut reset_max, mut reset_min) = (false, false);
    if let Some(option) = given.of_type {
        // A command that does not keep its text has no place to show.
        let text = (!text.is_empty()).then_some(text);
        let of = typename_type_id_and_mod(s, &define::type_name(option)?, text)?.0;
        if ![INT2OID, INT4OID, INT8OID].contains(&of) {
            let what = if identity { "identity column" } else { "sequence" };
            return Err(invalid(format!("{what} type must be smallint, integer, or bigint")));
        }
        if !new {
            // The limits of the old type become those of the new one.
            let (min, max) = limits(form.seqtypid);
            (reset_max, reset_min) = (form.seqmax == max, form.seqmin == min);
        }
        form.seqtypid = of;
    } else if new {
        form.seqtypid = INT8OID;
    }
    if let Some(option) = given.increment {
        form.seqincrement = define::int64(option)?;
        if form.seqincrement == 0 {
            return Err(invalid("INCREMENT must not be zero".to_owned()));
        }
    } else if new {
        form.seqincrement = 1;
    }
    if let Some(option) = given.cycle {
        form.seqcycle = matches!(option.arg, Some(Node::Boolean(true)));
    } else if new {
        form.seqcycle = false;
    }
    let (min, max) = limits(form.seqtypid);
    let outside = |value: i64| !(min..=max).contains(&value);
    match given.max.filter(|o| o.arg.is_some()) {
        Some(option) => form.seqmax = define::int64(option)?,
        None if new || given.max.is_some() || reset_max => {
            form.seqmax = if form.seqincrement > 0 || reset_max { max } else { -1 };
        }
        None => {}
    }
    if outside(form.seqmax) {
        return Err(out_of_range(s, "MAXVALUE", form.seqmax, form.seqtypid)?);
    }
    match given.min.filter(|o| o.arg.is_some()) {
        Some(option) => form.seqmin = define::int64(option)?,
        None if new || given.min.is_some() || reset_min => {
            form.seqmin = if form.seqincrement < 0 || reset_min { min } else { 1 };
        }
        None => {}
    }
    if outside(form.seqmin) {
        return Err(out_of_range(s, "MINVALUE", form.seqmin, form.seqtypid)?);
    }
    if form.seqmin >= form.seqmax {
        let (min, max) = (form.seqmin, form.seqmax);
        return Err(invalid(format!("MINVALUE ({min}) must be less than MAXVALUE ({max})")));
    }
    if let Some(option) = given.start {
        form.seqstart = define::int64(option)?;
    } else if new {
        form.seqstart = if form.seqincrement > 0 { form.seqmin } else { form.seqmax };
    }
    within(&form, "START", form.seqstart)?;
    Ok(form)
}

fn out_of_range(s: &mut Session, what: &str, value: i64, type_oid: Oid) -> SqlResult<SqlError> {
    let of = format_type_be(s, type_oid)?;
    Ok(invalid(format!("{what} ({value}) is out of range for sequence data type {of}")))
}

fn within(form: &PgSequence, what: &str, value: i64) -> SqlResult<()> {
    if value < form.seqmin {
        let min = form.seqmin;
        return Err(invalid(format!(
            "{what} value ({value}) cannot be less than MINVALUE ({min})"
        )));
    }
    if value > form.seqmax {
        let max = form.seqmax;
        let text = format!("{what} value ({value}) cannot be greater than MAXVALUE ({max})");
        return Err(invalid(text));
    }
    Ok(())
}

fn first(form: &PgSequence, old: Start, given: &Given, new: bool) -> SqlResult<Start> {
    let start = match given.restart {
        Some(option) if option.arg.is_some() => {
            Start { value: define::int64(option)?, called: false }
        }
        Some(_) => Start { value: form.seqstart, called: false },
        None if new => Start { value: form.seqstart, called: false },
        None => old,
    };
    within(form, "RESTART", start.value)?;
    Ok(start)
}

fn cache(form: &PgSequence, given: &Given, new: bool) -> SqlResult<i64> {
    let Some(option) = given.cache else {
        return Ok(if new { 1 } else { form.seqcache });
    };
    match define::int64(option)? {
        value @ 1.. => Ok(value),
        value => Err(invalid(format!("CACHE ({value}) must be greater than zero"))),
    }
}
