//! Translated from utils/misc/guc.c of the reference (see NOTICE): the numbers of the variables, with their units.

use super::table::Unit;

/// The size of a block, of a table or of the log, in kilobytes.
const BLOCK_KB: f64 = 8.0;
const K: f64 = 1024.0;
/// The longest name of a unit.
const LONGEST: usize = 3;

/// Why a number is not good.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bad {
    /// It is not a number.
    Syntax,
    /// Its unit is not one of memory.
    Memory,
    /// Its unit is not one of time.
    Time,
    /// It does not fit.
    Range,
}

impl Bad {
    /// What the client is told to do.
    pub fn hint(self) -> Option<&'static str> {
        match self {
            Bad::Syntax => None,
            Bad::Memory => Some(
                "Valid units for this parameter are \"B\", \"kB\", \"MB\", \"GB\", and \"TB\".",
            ),
            Bad::Time => Some(
                "Valid units for this parameter are \"us\", \"ms\", \"s\", \"min\", \"h\", and \"d\".",
            ),
            Bad::Range => Some("Value exceeds integer range."),
        }
    }
}

type Conversions = &'static [(&'static str, f64)];

/// The units a value can be given in, from the greatest to the smallest, with what each one is in the unit it is kept in.
fn conversions(unit: Unit) -> Conversions {
    const BLOCKS: Conversions = &[
        ("TB", K * K * K / BLOCK_KB),
        ("GB", K * K / BLOCK_KB),
        ("MB", K / BLOCK_KB),
        ("kB", 1.0 / BLOCK_KB),
        ("B", 1.0 / (BLOCK_KB * K)),
    ];
    match unit {
        Unit::Byte => {
            &[("TB", K * K * K * K), ("GB", K * K * K), ("MB", K * K), ("kB", K), ("B", 1.0)]
        }
        Unit::Kb => &[("TB", K * K * K), ("GB", K * K), ("MB", K), ("kB", 1.0), ("B", 1.0 / K)],
        Unit::Mb => &[("TB", K * K), ("GB", K), ("MB", 1.0), ("kB", 1.0 / K), ("B", 1.0 / (K * K))],
        Unit::Blocks | Unit::XBlocks => BLOCKS,
        Unit::Ms => &[
            ("d", 86_400_000.0),
            ("h", 3_600_000.0),
            ("min", 60_000.0),
            ("s", 1000.0),
            ("ms", 1.0),
            ("us", 1.0 / 1000.0),
        ],
        Unit::S => &[
            ("d", 86_400.0),
            ("h", 3600.0),
            ("min", 60.0),
            ("s", 1.0),
            ("ms", 1.0 / 1000.0),
            ("us", 1.0 / 1_000_000.0),
        ],
        Unit::Min => &[
            ("d", 1440.0),
            ("h", 60.0),
            ("min", 1.0),
            ("s", 1.0 / 60.0),
            ("ms", 1.0 / 60_000.0),
            ("us", 1.0 / 60_000_000.0),
        ],
    }
}

/// The unit a value is kept in, for a person.
pub fn name(unit: Unit) -> &'static str {
    match unit {
        Unit::Byte => "B",
        Unit::Kb => "kB",
        Unit::Mb => "MB",
        Unit::Blocks | Unit::XBlocks => "8kB",
        Unit::Ms => "ms",
        Unit::S => "s",
        Unit::Min => "min",
    }
}

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

fn skip_spaces(text: &str) -> &str {
    text.trim_start_matches(|c: char| c.is_ascii() && is_space(c as u8))
}

fn convert(value: f64, rest: &str, unit: Unit) -> Result<f64, Bad> {
    let bad = match unit {
        Unit::Ms | Unit::S | Unit::Min => Bad::Time,
        _ => Bad::Memory,
    };
    let end = rest.bytes().take(LONGEST).take_while(|b| !is_space(*b)).count();
    let (given, rest) = rest.split_at_checked(end).ok_or(bad)?;
    if !skip_spaces(rest).is_empty() {
        return Err(bad);
    }
    let table = conversions(unit);
    let at = table.iter().position(|(name, _)| *name == given).ok_or(bad)?;
    let converted = value * table[at].1;
    // A fraction of a unit is a whole number of the next one.
    Ok(match table.get(at + 1) {
        Some((_, next)) => (converted / next).round_ties_even() * next,
        None => converted,
    })
}

/// The number a text begins with, as `strtod` reads it, and the rest.
fn real_prefix(text: &str) -> Option<(f64, &str)> {
    let text = skip_spaces(text);
    let bytes = text.as_bytes();
    let sign = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    let negative = bytes.first() == Some(&b'-');
    let signed = |v: f64| if negative { -v } else { v };
    let lower = text[sign..].to_ascii_lowercase();
    for (word, value) in [("infinity", f64::INFINITY), ("inf", f64::INFINITY), ("nan", f64::NAN)] {
        if lower.starts_with(word) {
            return Some((signed(value), &text[sign + word.len()..]));
        }
    }
    if let Some(hex) = lower.strip_prefix("0x") {
        let digits = hex.bytes().take_while(u8::is_ascii_hexdigit).count();
        if digits > 0 {
            let value = hex[..digits].bytes().fold(0.0, |v, b| {
                v * 16.0 + f64::from(char::from(b).to_digit(16).unwrap_or_default())
            });
            return Some((signed(value), &text[sign + 2 + digits..]));
        }
    }
    let digits = |from: usize| bytes[from..].iter().take_while(|b| b.is_ascii_digit()).count();
    let whole = digits(sign);
    let mut end = sign + whole;
    let mut fraction = 0;
    if bytes.get(end) == Some(&b'.') {
        fraction = digits(end + 1);
        if whole + fraction > 0 {
            end += 1 + fraction;
        }
    }
    if whole + fraction == 0 {
        return None;
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let from = end + 1 + usize::from(matches!(bytes.get(end + 1), Some(b'+' | b'-')));
        let exponent = if from <= bytes.len() { digits(from) } else { 0 };
        if exponent > 0 {
            end = from + exponent;
        }
    }
    let value: f64 = text[..end].parse().ok()?;
    // One that is too great, or so small that it is lost, is not a number.
    let mantissa = text[..end].split(['e', 'E']).next().unwrap_or_default();
    let lost = value == 0.0 && mantissa.contains(|c: char| matches!(c, '1'..='9'));
    (value.is_finite() && !lost).then_some((value, &text[end..]))
}

/// The whole number a text begins with, as `strtol` reads it in any base; `Err` if it is too great.
fn int_prefix(text: &str) -> Option<(Result<i64, ()>, &str)> {
    let text = skip_spaces(text);
    let sign = usize::from(text.starts_with(['+', '-']));
    let digits = &text[sign..];
    let (radix, skip) = match digits.as_bytes() {
        [b'0', b'x' | b'X', d, ..] if d.is_ascii_hexdigit() => (16, 2),
        [b'0', ..] => (8, 0),
        _ => (10, 0),
    };
    let from = sign + skip;
    let count = text[from..].chars().take_while(|c| c.is_digit(radix)).count();
    if count == 0 {
        return None;
    }
    let value = i64::from_str_radix(&text[from..from + count], radix).map_err(|_| ());
    let value = value.map(|v| if text.starts_with('-') { -v } else { v });
    Some((value, &text[from + count..]))
}

/// Reads a whole number, which may have a unit if the variable has one.
pub fn parse_int(text: &str, unit: Option<Unit>) -> Result<i32, Bad> {
    let (value, rest) = match int_prefix(text) {
        Some((Ok(value), rest)) if !rest.starts_with(['.', 'e', 'E']) => (value as f64, rest),
        None if !text.starts_with('.') => return Err(Bad::Syntax),
        _ => real_prefix(text).ok_or(Bad::Syntax)?,
    };
    let value = finish(value, rest, unit)?.round_ties_even();
    if value > f64::from(i32::MAX) || value < f64::from(i32::MIN) {
        return Err(Bad::Range);
    }
    Ok(value as i32)
}

/// Reads a real number, which may have a unit if the variable has one.
pub fn parse_real(text: &str, unit: Option<Unit>) -> Result<f64, Bad> {
    let (value, rest) = real_prefix(text).ok_or(Bad::Syntax)?;
    if value.is_nan() {
        return Err(Bad::Syntax);
    }
    finish(value, rest, unit)
}

fn finish(value: f64, rest: &str, unit: Option<Unit>) -> Result<f64, Bad> {
    let rest = skip_spaces(rest);
    match unit {
        _ if rest.is_empty() => Ok(value),
        Some(unit) => convert(value, rest, unit),
        None => Err(Bad::Syntax),
    }
}

/// A whole number in the greatest unit that has no fraction.
pub fn show_int(value: i32, unit: Option<Unit>) -> String {
    let Some(unit) = unit.filter(|_| value > 0) else { return value.to_string() };
    let value = i64::from(value);
    let fits = |by: f64| by <= 1.0 || value % (by as i64) == 0;
    match conversions(unit).iter().find(|(_, by)| fits(*by)) {
        Some((name, by)) => format!("{}{name}", (value as f64 / by).round_ties_even() as i64),
        None => value.to_string(),
    }
}

/// A real number in the greatest unit that has no fraction, or in the smallest one.
pub fn show_real(value: f64, unit: Option<Unit>) -> String {
    let Some(unit) = unit.filter(|_| value > 0.0) else { return general(value) };
    let table = conversions(unit);
    let whole = |by: f64| {
        let shown = value / by;
        shown > 0.0 && (shown.round_ties_even() / shown - 1.0).abs() <= 1e-8
    };
    match table.iter().find(|(_, by)| whole(*by)).or(table.last()) {
        Some((name, by)) => format!("{}{name}", general(value / by)),
        None => general(value),
    }
}

/// A number as `%g` writes it: six digits, without the zeros at the end.
pub fn general(value: f64) -> String {
    const DIGITS: i32 = 6;
    if value == 0.0 {
        return if value.is_sign_negative() { "-0" } else { "0" }.to_owned();
    }
    if !value.is_finite() {
        let name = if value.is_nan() { "NaN" } else { "Infinity" };
        return format!("{}{name}", if value < 0.0 { "-" } else { "" });
    }
    let written = format!("{:.*e}", (DIGITS - 1) as usize, value);
    let (mantissa, exponent) = written.split_once('e').unwrap_or((&written, "0"));
    let exponent: i32 = exponent.parse().unwrap_or_default();
    let trimmed = |text: &str| {
        if text.contains('.') {
            text.trim_end_matches('0').trim_end_matches('.').to_owned()
        } else {
            text.to_owned()
        }
    };
    if (-4..DIGITS).contains(&exponent) {
        return trimmed(&format!("{:.*}", (DIGITS - 1 - exponent) as usize, value));
    }
    let sign = if exponent < 0 { '-' } else { '+' };
    format!("{}e{sign}{:02}", trimmed(mantissa), exponent.abs())
}

#[cfg(test)]
mod tests {
    use super::*;

    const KB: Option<Unit> = Some(Unit::Kb);
    const MS: Option<Unit> = Some(Unit::Ms);

    /// The values and what the reference shows for them.
    #[test]
    fn whole_numbers_are_as_in_the_reference() {
        let good = [
            ("64", KB, "64kB"),
            ("1.5MB", KB, "1536kB"),
            ("1GB", KB, "1GB"),
            (" 100 kB ", KB, "100kB"),
            ("0x100", KB, "256kB"),
            ("0100", KB, "64kB"),
            ("100000B", KB, "98kB"),
            ("1min", MS, "1min"),
            ("90s", MS, "90s"),
            ("1500us", MS, "2ms"),
            ("1.5h", MS, "90min"),
            ("2d", MS, "2d"),
            ("1GB", Some(Unit::Blocks), "1GB"),
            ("9kB", Some(Unit::Blocks), "8kB"),
            ("2.5", None, "2"),
            ("3.5", None, "4"),
        ];
        for (text, unit, shown) in good {
            assert_eq!(
                parse_int(text, unit).map(|v| show_int(v, unit)).as_deref(),
                Ok(shown),
                "{text}"
            );
        }
    }

    #[test]
    fn what_is_not_a_whole_number_is_told_as_in_the_reference() {
        let bad = [
            ("64KB", KB, Bad::Memory),
            ("3TB", KB, Bad::Range),
            ("9999999999", KB, Bad::Range),
            ("", KB, Bad::Syntax),
            ("1 day", MS, Bad::Time),
            ("1kB", None, Bad::Syntax),
            ("inf", KB, Bad::Syntax),
            ("nan", KB, Bad::Syntax),
            ("1e400", KB, Bad::Syntax),
            ("08", KB, Bad::Memory),
            ("99999999999999999999", KB, Bad::Range),
        ];
        for (text, unit, why) in bad {
            assert_eq!(parse_int(text, unit), Err(why), "{text}");
        }
    }

    #[test]
    fn real_numbers_are_as_in_the_reference() {
        let good = [
            ("2.5ms", MS, "2500us"),
            ("100us", MS, "100us"),
            ("1e3", None, "1000"),
            ("0x10", None, "16"),
            ("inf", None, "Infinity"),
            ("1.23456789", None, "1.23457"),
        ];
        for (text, unit, shown) in good {
            assert_eq!(
                parse_real(text, unit).map(|v| show_real(v, unit)).as_deref(),
                Ok(shown),
                "{text}"
            );
        }
        assert_eq!(parse_real("NaN", None), Err(Bad::Syntax));
        assert_eq!(general(f64::MAX), "1.79769e+308");
    }
}
