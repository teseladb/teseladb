//! The types `widget` and `city_budget`, and the functions of points and names.

use teseladb_rel_core::fmgr::PgFn;
use teseladb_rel_core::{Datum, FnCall, Session, SqlError, SqlResult, states};
use teseladb_rel_types::float::percent_g;
use teseladb_rel_types::float::text::parse_f64_prefix;
use teseladb_rel_types::geo::{Path, Point, Segment};
use teseladb_rel_types::support::Arg;

use crate::Given;

pub(crate) const FUNCTIONS: &[(&str, PgFn)] = &[
    ("interpt_pp", crossing),
    ("widget_in", widget_in),
    ("widget_out", widget_out),
    ("pt_in_widget", is_in_widget),
    ("reverse_name", reverse_name),
    ("int44in", int44_in),
    ("int44out", int44_out),
];

/// The significant digits of `%g`.
const DIGITS: usize = 6;

/// The point where two paths cross.
fn crossing(_: &mut Session, call: &mut FnCall<'_>) -> Given {
    let [one, other] = [Path::read(call.arg(0)?)?, Path::read(call.arg(1)?)?];
    for a in one.points.windows(2) {
        for b in other.points.windows(2) {
            let [a, b] = [Segment(a[0], a[1]), Segment(b[0], b[1])];
            if let Some(point) = a.crossing(b)? {
                return Ok(Some(point.into()));
            }
        }
    }
    Ok(None)
}

/// The number at the start of a text, or zero (`atof`).
fn number(text: &str) -> f64 {
    parse_f64_prefix(text, "", text).map_or(0.0, |(value, _)| value)
}

/// `%g`.
fn shown(value: f64) -> String {
    match value {
        v if v.is_nan() => "nan".to_owned(),
        v if v.is_infinite() => if v > 0.0 { "inf" } else { "-inf" }.to_owned(),
        v => percent_g(v, DIGITS),
    }
}

fn widget_in(_: &mut Session, call: &mut FnCall<'_>) -> Given {
    let text = call.arg_str(0)?;
    let mut parts = [""; 3];
    let mut found = 0;
    for (at, c) in text.char_indices() {
        if found == parts.len() || c == ')' {
            break;
        }
        if c == ',' || c == '(' && found == 0 {
            parts[found] = &text[at + 1..];
            found += 1;
        }
    }
    // Always an error that stops the statement, also for who asked for none: the scripts try that with this type.
    if found < parts.len() {
        let message = format!("invalid input syntax for type widget: \"{text}\"");
        return Err(SqlError::new(states::INVALID_TEXT_REPRESENTATION, message));
    }
    Ok(Some(Datum::bytes(parts.map(number).map(f64::to_le_bytes).concat())))
}

/// The center and the radius.
fn widget(value: &Datum) -> SqlResult<(Point, f64)> {
    let (numbers, _) = value.as_bytes()?.as_chunks::<8>();
    match *numbers {
        [x, y, radius] => {
            let [x, y, radius] = [x, y, radius].map(f64::from_le_bytes);
            Ok((Point { x, y }, radius))
        }
        _ => Err(SqlError::internal("a widget does not have its size")),
    }
}

fn widget_out(_: &mut Session, call: &mut FnCall<'_>) -> Given {
    let (center, radius) = widget(call.arg(0)?)?;
    let [x, y, radius] = [center.x, center.y, radius].map(shown);
    Ok(Some(format!("({x},{y},{radius})").into()))
}

fn is_in_widget(_: &mut Session, call: &mut FnCall<'_>) -> Given {
    let point = Point::read(call.arg(0)?)?;
    let (center, radius) = widget(call.arg(1)?)?;
    Ok(Some((point.distance(center)? < radius).into()))
}

fn reverse_name(_: &mut Session, call: &mut FnCall<'_>) -> Given {
    let mut name = call.arg_bytes(0)?.to_vec();
    name.reverse();
    Ok(Some(name.into()))
}

/// A whole number at the start of a text, after its spaces, and what follows it (`%d` of `sscanf`).
fn whole(text: &str) -> Option<(i32, &str)> {
    let text = text.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    let rest = digits.trim_start_matches(|c: char| c.is_ascii_digit());
    let value: i64 = text[..text.len() - rest.len()].parse().ok()?;
    Some((value as i32, rest))
}

fn int44_in(_: &mut Session, call: &mut FnCall<'_>) -> Given {
    let mut rest = Some(call.arg_str(0)?);
    // What is missing is zero.
    let numbers = [(); 4].map(|()| {
        let (value, after) = rest.and_then(whole)?;
        rest = after.strip_prefix(',');
        Some(value)
    });
    let bytes = numbers.map(|n| n.unwrap_or(0).to_le_bytes());
    Ok(Some(Datum::bytes(bytes.concat())))
}

fn int44_out(_: &mut Session, call: &mut FnCall<'_>) -> Given {
    let (numbers, _) = call.arg_bytes(0)?.as_chunks::<4>();
    let numbers: Vec<_> = numbers.iter().map(|n| i32::from_le_bytes(*n).to_string()).collect();
    Ok(Some(numbers.join(",").into()))
}
