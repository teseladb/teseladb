//! Conditions that join operands with `!`, `&` and `|`, as the queries of several extensions are: how they are read, what
//! they are worth and how they are written.

use teseladb_rel_core::{SqlError, SqlResult};

/// What joins the parts of a condition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operator {
    /// `!`.
    Not,
    /// `&`.
    And,
    /// `|`.
    Or,
}

impl Operator {
    pub(crate) fn symbol(self) -> char {
        match self {
            Operator::Not => '!',
            Operator::And => '&',
            Operator::Or => '|',
        }
    }
}

/// A part of a condition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Item<T> {
    Operand(T),
    Operator(Operator),
}

/// A condition: its items, the operands of an operator before it.
#[derive(Debug, PartialEq)]
pub(crate) struct Condition<T>(Vec<Item<T>>);

fn broken() -> SqlError {
    SqlError::internal("a condition is broken")
}

impl<T> Condition<T> {
    /// The condition of some items, if they make one.
    pub(crate) fn new(items: Vec<Item<T>>) -> Option<Condition<T>> {
        let mut done = 0_usize;
        for item in &items {
            done = match item {
                Item::Operand(_) => done + 1,
                Item::Operator(Operator::Not) => done.checked_sub(1)? + 1,
                Item::Operator(_) => done.checked_sub(2)? + 1,
            };
        }
        (done == 1).then_some(Condition(items))
    }

    pub(crate) fn items(&self) -> &[Item<T>] {
        &self.0
    }

    /// Where the items of what ends in each one start.
    pub(crate) fn starts(&self) -> Vec<usize> {
        let mut starts: Vec<usize> = Vec::with_capacity(self.0.len());
        for (i, item) in self.0.iter().enumerate() {
            starts.push(match item {
                Item::Operand(_) => i,
                Item::Operator(Operator::Not) => starts[i - 1],
                Item::Operator(_) => starts[starts[i - 1] - 1],
            });
        }
        starts
    }

    /// The operands, from left to right.
    pub(crate) fn operands(&self) -> impl Iterator<Item = &T> {
        self.0.iter().filter_map(|item| match item {
            Item::Operand(operand) => Some(operand),
            Item::Operator(_) => None,
        })
    }

    /// Works something out from what each operand gives, from left to right, and what each operator does with its own: the
    /// only one of `!`, or that of the left and that of the right.
    pub(crate) fn fold<R>(
        &self,
        mut operand: impl FnMut(&T) -> R,
        operator: impl Fn(Operator, R, Option<R>) -> R,
    ) -> SqlResult<R> {
        let mut done = Vec::new();
        for item in &self.0 {
            let result = match item {
                Item::Operand(v) => operand(v),
                Item::Operator(Operator::Not) => {
                    operator(Operator::Not, done.pop().ok_or_else(broken)?, None)
                }
                Item::Operator(o) => {
                    let right = done.pop().ok_or_else(broken)?;
                    operator(*o, done.pop().ok_or_else(broken)?, Some(right))
                }
            };
            done.push(result);
        }
        done.pop().ok_or_else(broken)
    }

    /// Whether the condition is met by what has some operands. When `has` can say yes to one that is not there, `!` proves
    /// nothing and `exact` is false.
    pub(crate) fn matches(&self, has: impl FnMut(&T) -> bool, exact: bool) -> SqlResult<bool> {
        self.fold(has, |operator, left, right| match operator {
            Operator::Not => !exact || !left,
            Operator::And => left && right.unwrap_or_default(),
            Operator::Or => left || right.unwrap_or_default(),
        })
    }
}

impl<T: std::fmt::Display> std::fmt::Display for Condition<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        enum Part {
            Text(&'static str),
            /// What ends in an item; with parentheses if it is an `|` that is an operand.
            Tree(usize, bool),
        }
        let starts = self.starts();
        let mut parts = Vec::new();
        parts.extend(self.0.len().checked_sub(1).map(|last| Part::Tree(last, false)));
        while let Some(part) = parts.pop() {
            let (i, operand) = match part {
                Part::Text(text) => {
                    f.write_str(text)?;
                    continue;
                }
                Part::Tree(i, operand) => (i, operand),
            };
            match &self.0[i] {
                Item::Operand(operand) => write!(f, "{operand}")?,
                Item::Operator(Operator::Not) => {
                    f.write_str("!")?;
                    if matches!(self.0[i - 1], Item::Operator(_)) {
                        parts.push(Part::Text(" )"));
                        f.write_str("( ")?;
                    }
                    parts.push(Part::Tree(i - 1, false));
                }
                Item::Operator(operator) => {
                    let or = *operator == Operator::Or;
                    if or && operand {
                        parts.push(Part::Text(" )"));
                        f.write_str("( ")?;
                    }
                    parts.push(Part::Tree(i - 1, true));
                    parts.push(Part::Text(if or { " | " } else { " & " }));
                    parts.push(Part::Tree(starts[i - 1] - 1, true));
                }
            }
        }
        Ok(())
    }
}

/// Why a condition cannot go on.
#[derive(Debug, PartialEq)]
pub(crate) enum Wrong {
    /// Too many operators wait for their operand between two parentheses.
    TooDeep,
    /// A parenthesis is not open, or stays open.
    Parentheses,
}

/// Puts the operands of a condition before their operators as it is read.
pub(crate) struct Builder<T> {
    pub items: Vec<Item<T>>,
    /// The operators that wait for their operand, a list for each parenthesis open.
    open: Vec<Vec<Operator>>,
    most_waiting: usize,
}

impl<T> Builder<T> {
    /// With the most operators that can wait for their operand between two parentheses.
    pub(crate) fn new(most_waiting: usize) -> Builder<T> {
        Builder { items: Vec::new(), open: vec![Vec::new()], most_waiting }
    }

    pub(crate) fn operand(&mut self, operand: T) {
        self.items.push(Item::Operand(operand));
        self.operand_done();
    }

    pub(crate) fn operator(&mut self, operator: Operator) -> Result<(), Wrong> {
        let waiting = self.open.last_mut().ok_or(Wrong::Parentheses)?;
        if operator == Operator::Or && !waiting.is_empty() {
            self.items.push(Item::Operator(operator));
        } else if waiting.len() == self.most_waiting {
            return Err(Wrong::TooDeep);
        } else {
            waiting.push(operator);
        }
        Ok(())
    }

    pub(crate) fn open(&mut self) {
        self.open.push(Vec::new());
    }

    pub(crate) fn close(&mut self) -> Result<(), Wrong> {
        if self.open.len() < 2 {
            return Err(Wrong::Parentheses);
        }
        self.end();
        self.operand_done();
        Ok(())
    }

    /// The items of the whole condition.
    pub(crate) fn finish(mut self) -> Result<Vec<Item<T>>, Wrong> {
        if self.open.len() != 1 {
            return Err(Wrong::Parentheses);
        }
        self.end();
        Ok(self.items)
    }

    /// Adds the operators that only waited for the operand just read.
    fn operand_done(&mut self) {
        let Some(waiting) = self.open.last_mut() else { return };
        while let Some(operator) = waiting.pop_if(|o| *o != Operator::Or) {
            self.items.push(Item::Operator(operator));
        }
    }

    fn end(&mut self) {
        let waiting = self.open.pop().unwrap_or_default();
        self.items.extend(waiting.into_iter().rev().map(Item::Operator));
    }
}
