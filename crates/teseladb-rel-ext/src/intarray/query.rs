//! `query_int`: a condition on the elements of an array, such as `1 & (2 | !3)`.
//!
//! As a value it is its items, the operands of an operator before it: `kind(i16) · left(i16) · value(i32)`, where `left`
//! says how far back the operand of the left is.

use teseladb_rel_core::{Datum, SqlError, SqlResult, states};

pub use crate::condition::Operator;
use crate::condition::{Builder, Condition, Item, Wrong};

const VALUE: i16 = 2;
const OPERATOR: i16 = 3;
/// The bytes of an item.
const ITEM: usize = 8;
/// The most operators waiting for their operand between two parentheses.
const MAX_WAITING: usize = 16;
/// The most items that a value can have.
const MAX_ITEMS: usize = (0x3fff_ffff - 8) / ITEM;
/// The most characters of a number.
const MAX_DIGITS: usize = 15;

/// A query.
#[derive(Debug, PartialEq)]
pub struct Query(Condition<i32>);

fn broken() -> SqlError {
    SqlError::internal("a query_int is broken")
}

fn syntax() -> SqlError {
    SqlError::new(states::SYNTAX_ERROR, "syntax error")
}

fn wrong(wrong: Wrong) -> SqlError {
    match wrong {
        Wrong::TooDeep => SqlError::new(states::STATEMENT_TOO_COMPLEX, "statement too complex"),
        Wrong::Parentheses => syntax(),
    }
}

impl Query {
    /// Reads a query as it is written.
    pub fn parse(text: &str) -> SqlResult<Query> {
        let items = read(text.as_bytes())?;
        if items.len() > MAX_ITEMS {
            let message = format!(
                "number of query items ({}) exceeds the maximum allowed ({MAX_ITEMS})",
                items.len()
            );
            return Err(SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, message));
        }
        let condition = Condition::new(items).ok_or_else(syntax)?;
        let starts = condition.starts();
        for (i, item) in condition.items().iter().enumerate() {
            if matches!(item, Item::Operator(Operator::And | Operator::Or))
                && i - (starts[i - 1] - 1) > 1 << 15
            {
                let message = "query_int expression is too complex";
                return Err(SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, message));
            }
        }
        Ok(Query(condition))
    }

    /// Takes the query of a value.
    pub fn from_datum(value: &Datum) -> SqlResult<Query> {
        let (items, []) = value.as_bytes()?.as_chunks::<ITEM>() else { return Err(broken()) };
        let read = |item: &[u8; ITEM]| {
            let [a, b, _, _, value @ ..] = *item;
            let value = i32::from_le_bytes(value);
            match (i16::from_le_bytes([a, b]), u8::try_from(value).unwrap_or_default()) {
                (VALUE, _) => Some(Item::Operand(value)),
                (OPERATOR, b'!') => Some(Item::Operator(Operator::Not)),
                (OPERATOR, b'&') => Some(Item::Operator(Operator::And)),
                (OPERATOR, b'|') => Some(Item::Operator(Operator::Or)),
                _ => None,
            }
        };
        let items = items.iter().map(read).collect::<Option<_>>();
        items.and_then(Condition::new).map(Query).ok_or_else(broken)
    }

    /// The query as a value.
    pub fn to_datum(&self) -> Datum {
        let starts = self.0.starts();
        let mut out = Vec::with_capacity(starts.len() * ITEM);
        for (i, item) in self.0.items().iter().enumerate() {
            let (kind, left, value) = match item {
                Item::Operand(value) => (VALUE, 0, *value),
                Item::Operator(Operator::Not) => (OPERATOR, -1, '!' as i32),
                Item::Operator(operator) => {
                    let left = starts[i - 1] as i64 - 1 - i as i64;
                    (OPERATOR, left as i16, operator.symbol() as i32)
                }
            };
            out.extend_from_slice(&kind.to_le_bytes());
            out.extend_from_slice(&left.to_le_bytes());
            out.extend_from_slice(&value.to_le_bytes());
        }
        out.into()
    }

    /// The numbers it asks for, from left to right.
    pub fn values(&self) -> impl Iterator<Item = i32> {
        self.0.operands().copied()
    }

    /// Works something out from what each number gives, from left to right, and what each operator does with its
    /// operands: the only one of `!`, or that of the left and that of the right.
    pub fn fold<T>(
        &self,
        mut value: impl FnMut(i32) -> T,
        operator: impl Fn(Operator, T, Option<T>) -> T,
    ) -> SqlResult<T> {
        self.0.fold(|v| value(*v), operator)
    }

    /// Whether what has some numbers meets the query. When `has` can say yes to one that is not there, `!` proves
    /// nothing and `exact` is false.
    pub fn matches(&self, mut has: impl FnMut(i32) -> bool, exact: bool) -> SqlResult<bool> {
        self.0.matches(|v| has(*v), exact)
    }

    /// Whether what meets the query has one of its numbers for certain.
    pub fn needs_a_value(&self) -> SqlResult<bool> {
        self.fold(
            |_| true,
            |operator, left, right| match operator {
                Operator::Not => false,
                Operator::And => left || right.unwrap_or_default(),
                Operator::Or => left && right.unwrap_or_default(),
            },
        )
    }
}

impl std::fmt::Display for Query {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// The items of a query as it is written.
fn read(mut rest: &[u8]) -> SqlResult<Vec<Item<i32>>> {
    let mut query = Builder::new(MAX_WAITING);
    // Whether an operand comes next, or an operator.
    let mut operand = true;
    loop {
        let next = rest.split_off_first().copied();
        match (operand, next) {
            (_, Some(b' ')) => {}
            (true, Some(b'!')) => query.operator(Operator::Not).map_err(wrong)?,
            (true, Some(b'(')) => query.open(),
            (true, Some(first @ (b'-' | b'0'..=b'9'))) => {
                query.operand(number(first, &mut rest).ok_or_else(syntax)?);
                operand = false;
            }
            (false, Some(symbol @ (b'&' | b'|'))) => {
                let operator = if symbol == b'&' { Operator::And } else { Operator::Or };
                query.operator(operator).map_err(wrong)?;
                operand = true;
            }
            (false, Some(b')')) => query.close().map_err(wrong)?,
            (false, None) => return query.finish().map_err(wrong),
            _ => return Err(syntax()),
        }
    }
}

fn number(first: u8, rest: &mut &[u8]) -> Option<i32> {
    let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    let number = rest.split_off(..digits)?;
    let text = String::from_iter([first].iter().chain(number).map(|b| char::from(*b)));
    text.parse().ok().filter(|_| text.len() <= MAX_DIGITS)
}
