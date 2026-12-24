//! The predicates and the arithmetic of a path. A predicate may be true, false or unknown (`None`).

use teseladb_rel_core::{Datum, Session, SqlError, SqlResult, states};
use teseladb_rel_types::numeric::{self, Numeric};

use super::datetime;
use super::exec::{Exec, Outcome, Run, Sink, error};
use super::flat::Node;
use super::kind::Kind;
use super::regex::{self, Flags};
use super::value::Value;

/// What compares two items.
enum Check {
    Compare(Kind),
    StartsWith,
    Regex(Datum, Flags),
}

impl Exec<'_> {
    /// Runs an item and opens the arrays it gives, in lax mode.
    fn unwrapped(
        &mut self,
        s: &mut Session,
        node: &Node<'_>,
        value: &Value,
        found: &mut Vec<Value>,
    ) -> Run {
        if !self.lax {
            return self.item(s, node, value, Some(found));
        }
        let mut items = Vec::new();
        if self.item(s, node, value, Some(&mut items))? == Outcome::Failed {
            return Ok(Outcome::Failed);
        }
        for item in items {
            match item.array() {
                Some(array) => found.extend(array.elements().map(|e| item.inner(&e))),
                None => found.push(item),
            }
        }
        Ok(Outcome::Found)
    }

    /// Runs something without the errors of the data.
    fn quietly(&mut self, run: impl FnOnce(&mut Self) -> Run) -> Run {
        let before = std::mem::replace(&mut self.throws, false);
        let done = run(self);
        self.throws = before;
        done
    }

    /// The value of a predicate.
    pub fn test(
        &mut self,
        s: &mut Session,
        node: &Node<'_>,
        value: &Value,
        may_go_on: bool,
    ) -> SqlResult<Option<bool>> {
        s.check_stack()?;
        if !may_go_on && node.has_next() {
            return Err(SqlError::internal("boolean jsonpath item cannot have next item"));
        }
        match node.kind {
            Kind::And | Kind::Or => {
                // `false` decides an `&&`, and `true` a `||`.
                let decides = node.kind == Kind::Or;
                let (left, right) = node.args()?;
                let left = self.test(s, &left, value, false)?;
                if left == Some(decides) {
                    return Ok(left);
                }
                let right = self.test(s, &right, value, false)?;
                Ok(if right == Some(!decides) { left } else { right })
            }
            Kind::Not => Ok(self.test(s, &node.arg()?, value, false)?.map(|v| !v)),
            Kind::IsUnknown => Ok(Some(self.test(s, &node.arg()?, value, false)?.is_none())),
            Kind::Equal
            | Kind::NotEqual
            | Kind::Less
            | Kind::Greater
            | Kind::LessOrEqual
            | Kind::GreaterOrEqual => {
                let (left, right) = node.args()?;
                self.pairs(s, &left, Some((&right, true)), value, &Check::Compare(node.kind))
            }
            Kind::StartsWith => {
                let (left, right) = node.args()?;
                self.pairs(s, &left, Some((&right, false)), value, &Check::StartsWith)
            }
            Kind::LikeRegex => {
                let (expr, pattern, flags) = node.regex()?;
                let check = Check::Regex(Datum::bytes(pattern), flags);
                self.pairs(s, &expr, None, value, &check)
            }
            Kind::Exists => {
                let arg = node.arg()?;
                let mut all = Vec::new();
                // In strict mode the whole sequence is needed to know that there are no errors.
                let strict = !self.lax;
                let done = self.quietly(|e| e.item(s, &arg, value, strict.then_some(&mut all)))?;
                Ok(match done {
                    Outcome::Failed => None,
                    _ if strict => Some(!all.is_empty()),
                    done => Some(done == Outcome::Found),
                })
            }
            kind => Err(SqlError::internal(format!(
                "invalid boolean jsonpath item type: {}",
                kind as u8
            ))),
        }
    }

    /// Whether some pair of the items of two sequences passes. The second one says whether its arrays are opened.
    fn pairs(
        &mut self,
        s: &mut Session,
        left: &Node<'_>,
        right: Option<(&Node<'_>, bool)>,
        value: &Value,
        check: &Check,
    ) -> SqlResult<Option<bool>> {
        let (mut lefts, mut rights) = (Vec::new(), Vec::new());
        if self.quietly(|e| e.unwrapped(s, left, value, &mut lefts))? == Outcome::Failed {
            return Ok(None);
        }
        if let Some((right, unwrap)) = right {
            let done = self.quietly(|e| {
                if unwrap {
                    e.unwrapped(s, right, value, &mut rights)
                } else {
                    e.item(s, right, value, Some(&mut rights))
                }
            })?;
            if done == Outcome::Failed {
                return Ok(None);
            }
        } else {
            rights.push(Value::Null);
        }
        let (mut unknown, mut found) = (false, false);
        for a in &lefts {
            for b in &rights {
                match self.check(s, check, a, b)? {
                    None if !self.lax => return Ok(None),
                    None => unknown = true,
                    Some(true) if self.lax => return Ok(Some(true)),
                    Some(true) => found = true,
                    Some(false) => {}
                }
            }
        }
        Ok(if found {
            Some(true)
        } else if unknown {
            None
        } else {
            Some(false)
        })
    }

    fn check(
        &mut self,
        s: &mut Session,
        check: &Check,
        a: &Value,
        b: &Value,
    ) -> SqlResult<Option<bool>> {
        match (check, a, b) {
            (Check::Compare(kind), a, b) => compare(s, *kind, a, b, self.zoned),
            (Check::StartsWith, Value::String(a), Value::String(b)) => Ok(Some(a.starts_with(b))),
            (Check::Regex(pattern, flags), Value::String(text), _) => {
                regex::matches(s, Datum::bytes(text), pattern.clone(), *flags).map(Some)
            }
            _ => Ok(None),
        }
    }

    /// An operator between two numbers.
    pub fn arithmetic(
        &mut self,
        s: &mut Session,
        node: &Node<'_>,
        value: &Value,
        operator: fn(&Numeric, &Numeric) -> SqlResult<Numeric>,
        found: Sink<'_>,
    ) -> Run {
        let (left, right) = node.args()?;
        let (mut lefts, mut rights) = (Vec::new(), Vec::new());
        if self.unwrapped(s, &left, value, &mut lefts)? == Outcome::Failed
            || self.unwrapped(s, &right, value, &mut rights)? == Outcome::Failed
        {
            return Ok(Outcome::Failed);
        }
        let mut numbers = Vec::with_capacity(2);
        for (items, side) in [(&lefts, "left"), (&rights, "right")] {
            let number = match &items[..] {
                [item] => item.number()?,
                _ => None,
            };
            let Some(number) = number else {
                return self.fail(|| {
                    let name = node.kind.name();
                    let message = format!(
                        "{side} operand of jsonpath operator {name} is not a single numeric value"
                    );
                    error(states::SINGLETON_SQL_JSON_ITEM_REQUIRED, message)
                });
            };
            numbers.push(number);
        }
        let result = match operator(&numbers[0], &numbers[1]) {
            Ok(result) => result,
            Err(e) => return self.fail(|| e),
        };
        if !node.has_next() && found.is_none() {
            return Ok(Outcome::Found);
        }
        self.next(s, node, &result.into(), found)
    }

    /// `+` or `-` before each number of a sequence.
    pub fn sign(
        &mut self,
        s: &mut Session,
        node: &Node<'_>,
        value: &Value,
        mut found: Sink<'_>,
    ) -> Run {
        let mut items = Vec::new();
        if self.unwrapped(s, &node.arg()?, value, &mut items)? == Outcome::Failed {
            return Ok(Outcome::Failed);
        }
        let enough = found.is_none() && !node.has_next();
        let mut done = Outcome::Nothing;
        for item in items {
            let Some(number) = item.number()? else {
                if enough {
                    continue;
                }
                return self.fail(|| {
                    let name = node.kind.name();
                    let message =
                        format!("operand of unary jsonpath operator {name} is not a numeric value");
                    error(states::SQL_JSON_NUMBER_NOT_FOUND, message)
                });
            };
            if enough {
                return Ok(Outcome::Found);
            }
            let number = if node.kind == Kind::Minus { number.negated() } else { number };
            match self.next(s, node, &number.into(), found.as_deref_mut())? {
                Outcome::Failed => return Ok(Outcome::Failed),
                Outcome::Found if found.is_none() => return Ok(Outcome::Found),
                Outcome::Found => done = Outcome::Found,
                Outcome::Nothing => {}
            }
        }
        Ok(done)
    }
}

/// Compares two items. Those of different kinds, the arrays and the objects are not comparable.
fn compare(
    s: &mut Session,
    kind: Kind,
    a: &Value,
    b: &Value,
    zoned: bool,
) -> SqlResult<Option<bool>> {
    let order = match (a, b) {
        (Value::Null, Value::Null) => std::cmp::Ordering::Equal,
        (Value::Null, _) | (_, Value::Null) => return Ok(Some(kind == Kind::NotEqual)),
        (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
        (Value::Number(a), Value::Number(b)) => {
            numeric::compare(&Numeric::from_bytes(a)?, &Numeric::from_bytes(b)?)
        }
        // The order of the bytes of UTF-8 is that of the characters.
        (Value::String(a), Value::String(b)) => a[..].cmp(&b[..]),
        (Value::Moment(a), Value::Moment(b)) => match datetime::compare(s, a, b, zoned)? {
            Some(order) => order,
            None => return Ok(None),
        },
        _ => return Ok(None),
    };
    Ok(Some(match kind {
        Kind::Equal => order.is_eq(),
        Kind::NotEqual => order.is_ne(),
        Kind::Less => order.is_lt(),
        Kind::Greater => order.is_gt(),
        Kind::LessOrEqual => order.is_le(),
        _ => order.is_ge(),
    }))
}
