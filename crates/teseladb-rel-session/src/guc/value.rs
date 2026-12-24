//! Translated from `parse_and_validate_value` of utils/misc/guc.c of the reference (see NOTICE): a text as the value of a
//! variable.

use std::borrow::Cow;
use std::rc::Rc;

use teseladb_names::rel as names;
use teseladb_rel_core::{SqlError, SqlResult, states};
use teseladb_sqlwire::rel::start::parse_bool;

use super::table::{Choice, Kind, Variable, flag, text};
use super::units;

/// The bytes of a name.
const NAME_BYTES: usize = 63;

pub(super) fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

/// The name of a choice, by its position: the first one that means the same.
fn choice(choices: &[Choice], at: usize) -> Option<Rc<str>> {
    let first = choices.get(choices.get(at)?.value).or(choices.get(at))?;
    Some(Rc::from(&*text(first.name)))
}

/// The value a variable has before anybody changes it.
pub(super) fn boot(v: &Variable) -> Option<Rc<str>> {
    match v.kind {
        Kind::Bool(on) => Some(Rc::from(on_off(on))),
        Kind::Int(value, ..) => Some(Rc::from(value.to_string())),
        Kind::Real(value, ..) => Some(Rc::from(value.to_string())),
        Kind::Text(value) => match &*v.name {
            "server_version" => Some(Rc::from(names::VERSION)),
            _ => value.map(|t| Rc::from(&*text(t))),
        },
        Kind::Enum(at, choices) => choice(choices, at),
        Kind::Named(value, _) => Some(Rc::from(value)),
    }
}

fn invalid(message: String) -> SqlError {
    SqlError::new(states::INVALID_PARAMETER_VALUE, message)
}

fn out_of_range(v: &Variable, value: &str, min: &str, max: &str) -> SqlError {
    let unit = v.unit.map(|u| format!(" {}", units::name(u))).unwrap_or_default();
    invalid(format!(
        "{value}{unit} is outside the valid range for parameter \"{}\" ({min}{unit} .. {max}{unit})",
        v.name
    ))
}

/// The error of a value that is not good for a variable.
pub(super) fn wrong(v: &Variable, given: &str) -> SqlError {
    invalid(format!("invalid value for parameter \"{}\": \"{given}\"", v.name))
}

fn wrong_number(v: &Variable, given: &str, why: units::Bad) -> SqlError {
    match why.hint() {
        Some(hint) => wrong(v, given).hint(hint),
        None => wrong(v, given),
    }
}

/// Cuts a name to the bytes one has.
fn cut(name: &str) -> &str {
    let mut end = name.len().min(NAME_BYTES);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

fn wrong_choice(v: &Variable, given: &str, names: &[Cow<'static, str>]) -> SqlError {
    wrong(v, given).hint(format!("Available values: {}.", names.join(", ")))
}

/// The text a value is kept as: a number in the unit of the variable, `on` or `off`, or the name of the choice.
pub(super) fn parse(v: &Variable, given: &str) -> SqlResult<Rc<str>> {
    match v.kind {
        Kind::Bool(_) => {
            let message = || format!("parameter \"{}\" requires a Boolean value", v.name);
            let on = parse_bool(given).ok_or_else(|| invalid(message()))?;
            Ok(Rc::from(on_off(on)))
        }
        Kind::Int(_, min, max) => {
            let value =
                units::parse_int(given, v.unit).map_err(|why| wrong_number(v, given, why))?;
            if value < min || value > max {
                let [value, min, max] = [value, min, max].map(|n| n.to_string());
                return Err(out_of_range(v, &value, &min, &max));
            }
            Ok(Rc::from(value.to_string()))
        }
        Kind::Real(_, min, max) => {
            let value =
                units::parse_real(given, v.unit).map_err(|why| wrong_number(v, given, why))?;
            if value < min || value > max {
                let [value, min, max] = [value, min, max].map(units::general);
                return Err(out_of_range(v, &value, &min, &max));
            }
            Ok(Rc::from(value.to_string()))
        }
        Kind::Text(_) if v.has(flag::IS_NAME) => Ok(Rc::from(cut(given))),
        Kind::Text(_) => Ok(Rc::from(given)),
        Kind::Enum(_, choices) => {
            let at = choices.iter().position(|c| text(c.name).eq_ignore_ascii_case(given));
            at.and_then(|at| choice(choices, at)).ok_or_else(|| {
                let shown = choices.iter().filter(|c| !c.hidden).map(|c| text(c.name));
                wrong_choice(v, given, &shown.collect::<Vec<_>>())
            })
        }
        Kind::Named(_, names) => {
            let name = names.iter().find(|n| n.eq_ignore_ascii_case(given));
            name.map(|n| Rc::from(*n)).ok_or_else(|| {
                let names: Vec<_> = names.iter().map(|n| Cow::Borrowed(*n)).collect();
                wrong_choice(v, given, &names)
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::state::known;
    use super::*;

    fn parsed(name: &str, given: &str) -> Result<String, (String, Option<String>)> {
        let v = known(name).unwrap_or_else(|| panic!("no variable {name}"));
        parse(v, given).map(|t| t.to_string()).map_err(|e| (e.message, e.fields.hint))
    }

    #[test]
    fn values_are_kept_in_one_form() {
        assert_eq!(parsed("enable_sort", "of").as_deref(), Ok("off"));
        assert_eq!(parsed("enable_sort", "T").as_deref(), Ok("on"));
        assert_eq!(parsed("backslash_quote", "true").as_deref(), Ok("on"));
        assert_eq!(parsed("client_min_messages", "DEBUG").as_deref(), Ok("debug2"));
        assert_eq!(parsed("sort_mem", "1MB").as_deref(), Ok("1024"));
    }

    /// The messages are those the reference gives.
    #[test]
    fn a_wrong_value_is_told_as_in_the_reference() {
        let cases = [
            ("enable_sort", "o", "parameter \"enable_sort\" requires a Boolean value", None),
            (
                "bytea_output",
                "other",
                "invalid value for parameter \"bytea_output\": \"other\"",
                Some("Available values: escape, hex."),
            ),
            (
                "backslash_quote",
                "x",
                "invalid value for parameter \"backslash_quote\": \"x\"",
                Some("Available values: safe_encoding, on, off."),
            ),
            (
                "work_mem",
                "1",
                "1 kB is outside the valid range for parameter \"work_mem\" (64 kB .. 2147483647 kB)",
                None,
            ),
            (
                "temp_buffers",
                "80kB",
                "10 8kB is outside the valid range for parameter \"temp_buffers\" (100 8kB .. 1073741823 8kB)",
                None,
            ),
            (
                "seq_page_cost",
                "-1",
                "-1 is outside the valid range for parameter \"seq_page_cost\" (0 .. 1.79769e+308)",
                None,
            ),
            (
                "vacuum_cost_delay",
                "101ms",
                "101 ms is outside the valid range for parameter \"vacuum_cost_delay\" (0 ms .. 100 ms)",
                None,
            ),
        ];
        for (name, given, message, hint) in cases {
            let expected = Err((message.to_owned(), hint.map(str::to_owned)));
            assert_eq!(parsed(name, given), expected);
        }
    }

    #[test]
    fn a_name_is_cut_between_letters() {
        let long = format!("{}\u{f1}", "a".repeat(62));
        assert_eq!(cut(&long).len(), 62);
    }
}
