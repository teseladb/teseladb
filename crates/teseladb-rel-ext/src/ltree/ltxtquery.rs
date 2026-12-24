//! `ltxtquery`: a condition on the labels of a path wherever they are, such as `Europe & Russia*@ & !Transportation`. As a
//! value it is its text.

use teseladb_rel_core::{SqlError, SqlResult, states};
use teseladb_rel_types::collation::Locale;

use super::label::{self, Modifiers, Wanted};
use crate::condition::{Builder, Condition, Item, Operator, Wrong};

/// The most operators waiting for their operand between two parentheses.
const MAX_WAITING: usize = 32;
/// The most items between an operator and the operand of its left.
const MAX_DISTANCE: usize = i16::MAX as usize;
/// The most bytes of a label.
const MAX_LABEL: usize = 0xff;
/// The most bytes before a label, with one more for each.
const MAX_BEFORE: usize = 0xffff;

fn syntax(message: &str) -> SqlError {
    SqlError::new(states::SYNTAX_ERROR, message)
}

fn wrong(wrong: Wrong) -> SqlError {
    match wrong {
        Wrong::TooDeep => SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, "ltxtquery is too complex"),
        Wrong::Parentheses => syntax("syntax error"),
    }
}

/// Reads a condition as it is written.
pub(super) fn parse(locale: &Locale, text: &str) -> SqlResult<Condition<Wanted>> {
    let mut query = Builder::new(MAX_WAITING);
    let mut rest = text;
    // Whether an operand comes next, or an operator.
    let mut operand = true;
    let mut before = 0;
    let items = loop {
        let next = rest.chars().next();
        let after = next.map_or("", |c| &rest[c.len_utf8()..]);
        match (operand, next) {
            (true, Some('!')) => query.operator(Operator::Not).map_err(wrong)?,
            (true, Some('(')) => query.open(),
            (true, Some(c)) if label::is_part(locale, c) => {
                let (label, modifiers, after) = read_label(locale, rest)?;
                check(label.len(), before)?;
                before += label.len() + 1;
                query.operand(Wanted::new(locale, label, modifiers));
                (operand, rest) = (false, after);
                continue;
            }
            (true, Some(' ' | '\t'..='\r')) | (false, Some(' ')) => {}
            (true, _) => return Err(syntax("operand syntax error")),
            (false, Some(symbol @ ('&' | '|'))) => {
                let operator = if symbol == '&' { Operator::And } else { Operator::Or };
                query.operator(operator).map_err(wrong)?;
                operand = true;
            }
            (false, Some(')')) => query.close().map_err(wrong)?,
            (false, None) => break query.finish().map_err(wrong)?,
            _ => return Err(syntax("syntax error")),
        }
        rest = after;
    };
    let condition = Condition::new(items).ok_or_else(|| syntax("syntax error"))?;
    let starts = condition.starts();
    let far = |(i, item): (usize, &Item<Wanted>)| {
        matches!(item, Item::Operator(Operator::And | Operator::Or))
            && i + 1 - starts[i - 1] > MAX_DISTANCE
    };
    if condition.items().iter().enumerate().any(far) {
        return Err(SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, "ltxtquery is too large"));
    }
    Ok(condition)
}

/// A label with its modifiers, and what follows it.
fn read_label<'a>(locale: &Locale, text: &'a str) -> SqlResult<(&'a str, Modifiers, &'a str)> {
    let end = text.find(|c| !label::is_part(locale, c)).unwrap_or(text.len());
    let (label, rest) = text.split_at(end);
    let mut modifiers = Modifiers::default();
    let end = rest.find(|c| !modifiers.add(c)).unwrap_or(rest.len());
    let rest = &rest[end..];
    if rest.starts_with(|c| label::is_part(locale, c)) {
        return Err(syntax("modifiers syntax error"));
    }
    Ok((label, modifiers, rest))
}

fn check(length: usize, before: usize) -> SqlResult<()> {
    let message = if length > 0xffff {
        "word is too long"
    } else if before > MAX_BEFORE {
        "value is too big"
    } else if length > MAX_LABEL {
        "operand is too long"
    } else {
        return Ok(());
    };
    Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message))
}
