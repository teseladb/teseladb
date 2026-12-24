//! The options of the classes of operators (`local_relopts`).

use teseladb_rel_core::{SqlError, SqlResult, states};

/// An option that is a number: its name, the value it has when it is not given and its bounds.
#[derive(Clone, Copy, Debug)]
pub struct Number {
    /// Its name.
    pub name: &'static str,
    /// The value without it.
    pub default: f64,
    /// The least it can be.
    pub least: f64,
    /// The most.
    pub most: f64,
    /// Whether it has no decimals.
    pub whole: bool,
}

impl Number {
    fn read(&self, text: &str) -> SqlResult<f64> {
        let wrong = |message: String| SqlError::new(states::INVALID_PARAMETER_VALUE, message);
        let Number { name, least, most, whole, .. } = *self;
        let kind = if whole { "integer" } else { "floating point" };
        let value = if whole { integer(text) } else { real(text) };
        let value = value
            .ok_or_else(|| wrong(format!("invalid value for {kind} option \"{name}\": {text}")))?;
        if value < least || value > most {
            let bounds = if whole {
                format!("Valid values are between \"{least}\" and \"{most}\".")
            } else {
                format!("Valid values are between \"{least:.6}\" and \"{most:.6}\".")
            };
            let message = format!("value {text} out of bounds for option \"{name}\"");
            return Err(wrong(message).detail(bounds));
        }
        Ok(value)
    }
}

/// A number with decimals; one that is not a number is none.
fn real(text: &str) -> Option<f64> {
    text.trim_ascii().parse::<f64>().ok().filter(|v| v.is_finite())
}

/// An integer in decimal, in octal after a 0, in hexadecimal after `0x`, or with decimals, rounded.
fn integer(text: &str) -> Option<f64> {
    let text = text.trim_ascii();
    let (sign, digits) = match text.strip_prefix('-') {
        Some(rest) => (-1.0, rest),
        None => (1.0, text.strip_prefix('+').unwrap_or(text)),
    };
    let octal = digits.len() > 1 && digits.starts_with('0');
    let value = if let Some(hex) = digits.strip_prefix("0x").or(digits.strip_prefix("0X")) {
        f64::from(u32::from_str_radix(hex, 16).ok()?)
    } else if octal && digits.bytes().all(|b| b.is_ascii_digit()) {
        f64::from(u32::from_str_radix(digits, 8).ok()?)
    } else if digits.starts_with(|c: char| c.is_ascii_digit() || c == '.') {
        digits.parse::<f64>().ok()?.round_ties_even()
    } else {
        return None;
    };
    let fits = f64::from(i32::MIN)..=f64::from(i32::MAX);
    Some(sign * value).filter(|v| fits.contains(v))
}

/// The value of each option of a class, from those given.
pub fn read<const N: usize>(
    given: &[(String, String)],
    options: [Number; N],
) -> SqlResult<[f64; N]> {
    let wrong = |message: String| SqlError::new(states::INVALID_PARAMETER_VALUE, message);
    let mut found = [None; N];
    for (name, text) in given {
        let at = options.iter().position(|o| o.name == name);
        let at = at.ok_or_else(|| wrong(format!("unrecognized parameter \"{name}\"")))?;
        if found[at].is_some() {
            return Err(wrong(format!("parameter \"{name}\" specified more than once")));
        }
        found[at] = Some(options[at].read(text)?);
    }
    let mut out = options.map(|o| o.default);
    out.iter_mut().zip(found).for_each(|(out, found)| *out = found.unwrap_or(*out));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALUES: Number =
        Number { name: "values", default: 32.0, least: 8.0, most: 256.0, whole: true };
    const RATE: Number =
        Number { name: "rate", default: 0.01, least: 0.0001, most: 0.25, whole: false };

    fn of(given: &[(&str, &str)]) -> SqlResult<[f64; 2]> {
        let given: Vec<_> = given.iter().map(|(n, v)| ((*n).into(), (*v).into())).collect();
        read(&given, [VALUES, RATE])
    }

    #[test]
    fn options_have_their_default_or_what_is_given() {
        assert_eq!(of(&[]).unwrap(), [32.0, 0.01]);
        assert_eq!(of(&[("rate", "0.1"), ("values", "16")]).unwrap(), [16.0, 0.1]);
        assert_eq!(of(&[("values", "0x10")]).unwrap()[0], 16.0);
        assert_eq!(of(&[("values", "020")]).unwrap()[0], 16.0);
        assert_eq!(of(&[("values", "16.5")]).unwrap()[0], 16.0);
    }

    #[test]
    fn a_wrong_option_says_what_is_wrong() {
        let fails = |given: &[(&str, &str)]| of(given).unwrap_err();
        let error = fails(&[("rate", "0.5")]);
        assert_eq!(error.message, "value 0.5 out of bounds for option \"rate\"");
        let detail = "Valid values are between \"0.000100\" and \"0.250000\".";
        assert_eq!(error.fields.detail.as_deref(), Some(detail));
        let error = fails(&[("values", "7")]);
        assert_eq!(
            error.fields.detail.as_deref(),
            Some("Valid values are between \"8\" and \"256\".")
        );
        let message = |given: &[(&str, &str)]| fails(given).message;
        assert_eq!(message(&[("values", "x")]), "invalid value for integer option \"values\": x");
        let text = "invalid value for floating point option \"rate\": x";
        assert_eq!(message(&[("rate", "x")]), text);
        assert_eq!(message(&[("other", "1")]), "unrecognized parameter \"other\"");
        let twice = message(&[("rate", "0.1"), ("rate", "0.1")]);
        assert_eq!(twice, "parameter \"rate\" specified more than once");
    }
}
