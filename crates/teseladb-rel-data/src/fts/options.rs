//! The options of a dictionary, and the text the catalogs keep them as. Translated from commands/tsearchcmds.c and
//! commands/define.c of the reference (see NOTICE).

use teseladb_rel_core::quote::quote_identifier;
use teseladb_rel_core::{Session, SqlError, SqlResult, states};

use crate::support::is_space;

/// What an option says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OptionValue {
    /// An integer.
    Integer(i32),
    /// Any other number, as it was written.
    Float(String),
    /// `true` or `false` without quotes.
    Boolean(bool),
    /// A text.
    Text(String),
}

/// An option.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DictOption {
    /// Its name.
    pub name: String,
    /// Its value.
    pub value: OptionValue,
}

/// The options that the function that makes a dictionary finds in `FnState::context`.
#[derive(Clone, Debug, Default)]
pub struct DictOptions(pub Vec<DictOption>);

impl DictOption {
    /// The value as text.
    pub fn text(&self) -> String {
        match &self.value {
            OptionValue::Integer(n) => n.to_string(),
            OptionValue::Float(text) | OptionValue::Text(text) => text.clone(),
            OptionValue::Boolean(b) => b.to_string(),
        }
    }

    /// The value as a boolean.
    pub fn boolean(&self) -> SqlResult<bool> {
        match &self.value {
            OptionValue::Integer(0) => return Ok(false),
            OptionValue::Integer(1) => return Ok(true),
            OptionValue::Integer(_) => {}
            _ => match self.text().to_ascii_lowercase().as_str() {
                "true" | "on" => return Ok(true),
                "false" | "off" => return Ok(false),
                _ => {}
            },
        }
        let message = format!("{} requires a Boolean value", self.name);
        Err(SqlError::new(states::SYNTAX_ERROR, message))
    }
}

/// The options as the text the catalogs keep.
pub fn serialize(s: &Session, options: &[DictOption]) -> String {
    let one = |option: &DictOption| {
        let (name, value) = (quote_identifier(s, &option.name), option.text());
        if matches!(option.value, OptionValue::Integer(_) | OptionValue::Float(_)) {
            return format!("{name} = {value}");
        }
        let escape = if value.contains('\\') { "E" } else { "" };
        format!("{name} = {escape}'{}'", value.replace('\\', "\\\\").replace('\'', "''"))
    };
    options.iter().map(one).collect::<Vec<_>>().join(", ")
}

fn value(text: String, quoted: bool) -> OptionValue {
    if quoted || text.is_empty() {
        return OptionValue::Text(text);
    }
    if let Ok(n) = text.parse() {
        return OptionValue::Integer(n);
    }
    // What the C library reads as a number, but for its hexadecimal form.
    let number = |t: &str| t.parse::<f64>().is_ok_and(|n| n.is_finite() || !ends_in_digit(t));
    if number(&text) {
        return OptionValue::Float(text);
    }
    match text.as_str() {
        "true" => OptionValue::Boolean(true),
        "false" => OptionValue::Boolean(false),
        _ => OptionValue::Text(text),
    }
}

/// Tells a number out of range from the word `infinity`.
fn ends_in_digit(text: &str) -> bool {
    text.ends_with(|c: char| c.is_ascii_digit() || c == '.')
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    WaitKey,
    Key,
    QuotedKey,
    WaitEquals,
    WaitValue,
    /// A value between quotes, single or double.
    Quoted(u8),
    Word,
}

/// The options from the text the catalogs keep.
pub fn deserialize(text: &str) -> SqlResult<Vec<DictOption>> {
    let invalid = || {
        let message = format!("invalid parameter list format: \"{text}\"");
        SqlError::new(states::SYNTAX_ERROR, message)
    };
    let string = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let bytes = text.as_bytes();
    let mut options = Vec::new();
    let (mut key, mut word) = (Vec::new(), Vec::new());
    let mut state = State::WaitKey;
    let mut at = 0;
    while let Some(&b) = bytes.get(at) {
        let next = bytes.get(at + 1).copied();
        at += 1;
        match state {
            State::WaitKey if is_space(b) || b == b',' => {}
            State::WaitKey => {
                key.clear();
                state = if b == b'"' { State::QuotedKey } else { State::Key };
                if state == State::Key {
                    key.push(b);
                }
            }
            State::Key if is_space(b) => state = State::WaitEquals,
            State::Key if b == b'=' => state = State::WaitValue,
            State::Key => key.push(b),
            State::QuotedKey if b == b'"' && next != Some(b'"') => state = State::WaitEquals,
            State::QuotedKey => {
                key.push(b);
                at += usize::from(b == b'"');
            }
            State::WaitEquals if b == b'=' => state = State::WaitValue,
            State::WaitEquals if is_space(b) => {}
            State::WaitEquals => return Err(invalid()),
            State::WaitValue if is_space(b) => {}
            State::WaitValue => {
                word.clear();
                state = match b {
                    b'\'' | b'"' => State::Quoted(b),
                    b'E' if next == Some(b'\'') => {
                        at += 1;
                        State::Quoted(b'\'')
                    }
                    _ => {
                        word.push(b);
                        State::Word
                    }
                };
            }
            State::Quoted(quote) if b == quote && next != Some(quote) => {
                options.push(DictOption { name: string(&key), value: value(string(&word), true) });
                state = State::WaitKey;
            }
            State::Quoted(quote) => {
                word.push(b);
                let doubled = b == quote || (b == b'\\' && quote == b'\'');
                at += usize::from(doubled && next == Some(b));
            }
            State::Word if is_space(b) || b == b',' => {
                options.push(DictOption { name: string(&key), value: value(string(&word), false) });
                state = State::WaitKey;
            }
            State::Word => word.push(b),
        }
    }
    match state {
        State::Word => {
            options.push(DictOption { name: string(&key), value: value(string(&word), false) });
        }
        State::WaitKey => {}
        _ => return Err(invalid()),
    }
    Ok(options)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_come_back_from_their_text() {
        let text = "language = 'english', \"Stop\"\"W\" = E'a''b\\\\c', n = 12, f = 1.5";
        let options = deserialize(text).unwrap();
        assert_eq!(options.len(), 4);
        assert_eq!(options[1].name, "Stop\"W");
        assert_eq!(options[1].value, OptionValue::Text("a'b\\c".into()));
        assert_eq!(options[2].value, OptionValue::Integer(12));
        assert_eq!(options[3].value, OptionValue::Float("1.5".into()));
        assert_eq!(serialize(crate::testing::Test::new().s(), &options), text);
    }

    #[test]
    fn a_value_without_quotes_has_the_type_it_looks_like() {
        let options = deserialize("a=true , b=falso,c=\"x\"\"y\" d='1' e= 1e999").unwrap();
        let values: Vec<_> = options.into_iter().map(|o| o.value).collect();
        let text = |t: &str| OptionValue::Text(t.into());
        let expected =
            [OptionValue::Boolean(true), text("falso"), text("x\"y"), text("1"), text("1e999")];
        assert_eq!(values, expected);
        for bad in ["a", "a =", "a b", "a = 'x", "\"a"] {
            let message = format!("invalid parameter list format: \"{bad}\"");
            assert_eq!(deserialize(bad).unwrap_err().message, message);
        }
    }

    #[test]
    fn a_boolean_is_a_word_or_a_digit() {
        let of = |text: &str| deserialize(text).unwrap()[0].boolean();
        assert_eq!(of("a = ON"), Ok(true));
        assert_eq!(of("a = 0"), Ok(false));
        assert_eq!(of("a = 'False'"), Ok(false));
        assert_eq!(
            of("casesensitive = 2").unwrap_err().message,
            "casesensitive requires a Boolean value"
        );
        assert!(of("a = '1'").is_err());
    }
}
