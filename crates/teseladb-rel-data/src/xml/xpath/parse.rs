//! The analysis of an expression. It takes what the reference does, which is not always what the grammar says.

use super::errors as e;
use super::number;
use super::simple::{self, every_node};
use super::{Axis, Done, Expr, Op, Start, Step, Test};
use crate::xml::chars::{is_blank, is_in_old_name, starts_old_name};

/// How many expressions can be one inside of another.
const DEEPEST: usize = 500;

/// The expression of a text.
pub(in crate::xml) fn compile(text: &str) -> Done<Expr> {
    if let Some(expr) = simple::parse(text) {
        return Ok(expr);
    }
    let mut parser = Parser { rest: text, depth: 0 };
    let expr = parser.expression()?;
    if parser.rest.is_empty() { Ok(expr) } else { Err(e::EXPRESSION) }
}

struct Parser<'a> {
    rest: &'a str,
    depth: usize,
}

/// How tight the operators of a level hold what is around them.
fn level(op: Op) -> u8 {
    match op {
        Op::Or => 0,
        Op::And => 1,
        Op::Equal | Op::Unequal => 2,
        Op::Less | Op::LessOrEqual | Op::Greater | Op::GreaterOrEqual => 3,
        Op::Add | Op::Subtract => 4,
        Op::Multiply | Op::Divide | Op::Remainder => 5,
        Op::Union => 6,
    }
}

const OPERATORS: [(&str, Op); 13] = [
    ("or", Op::Or),
    ("and", Op::And),
    ("=", Op::Equal),
    ("!=", Op::Unequal),
    ("<=", Op::LessOrEqual),
    ("<", Op::Less),
    (">=", Op::GreaterOrEqual),
    (">", Op::Greater),
    ("+", Op::Add),
    ("-", Op::Subtract),
    ("*", Op::Multiply),
    ("div", Op::Divide),
    ("mod", Op::Remainder),
];

const AXES: [(&str, Axis); 13] = [
    ("ancestor", Axis::Ancestor),
    ("ancestor-or-self", Axis::AncestorOrSelf),
    ("attribute", Axis::Attribute),
    ("child", Axis::Child),
    ("descendant", Axis::Descendant),
    ("descendant-or-self", Axis::DescendantOrSelf),
    ("following", Axis::Following),
    ("following-sibling", Axis::FollowingSibling),
    ("namespace", Axis::Namespace),
    ("parent", Axis::Parent),
    ("preceding", Axis::Preceding),
    ("preceding-sibling", Axis::PrecedingSibling),
    ("self", Axis::Own),
];

fn is_kind_of_node(name: &str) -> bool {
    matches!(name, "node" | "text" | "comment" | "processing-instruction")
}

impl<'a> Parser<'a> {
    fn blanks(&mut self) {
        self.rest = self.rest.trim_start_matches([' ', '\t', '\n', '\r']);
    }

    fn take(&mut self, word: &str) -> bool {
        match self.rest.strip_prefix(word) {
            Some(rest) => {
                self.rest = rest;
                true
            }
            None => false,
        }
    }

    fn char(&self) -> char {
        self.rest.chars().next().unwrap_or('\0')
    }

    /// The name that comes next, without going over it.
    fn seen_name(&self, has_colons: bool) -> Option<&'a str> {
        let is_right = |c: char| has_colons || c != ':';
        self.rest.chars().next().filter(|c| starts_old_name(*c) && is_right(*c))?;
        let end = self.rest.find(|c| !(is_in_old_name(c) && is_right(c)));
        Some(&self.rest[..end.unwrap_or(self.rest.len())])
    }

    fn name(&mut self) -> Option<&'a str> {
        let name = self.seen_name(false)?;
        self.rest = &self.rest[name.len()..];
        Some(name)
    }

    /// A name that can have a prefix.
    fn qualified(&mut self) -> Option<(Option<String>, String)> {
        let first = self.name()?;
        if !self.take(":") {
            return Some((None, first.to_owned()));
        }
        Some((Some(first.to_owned()), self.name()?.to_owned()))
    }

    fn expression(&mut self) -> Done<Expr> {
        if self.depth >= DEEPEST {
            return Err(e::DEEP);
        }
        self.depth += 1;
        self.blanks();
        let expr = self.binary(0);
        self.depth -= 1;
        expr
    }

    /// Values and the operators between them that hold as much as `lowest`.
    fn binary(&mut self, lowest: u8) -> Done<Expr> {
        let mut left = self.signed()?;
        let mut rest = Vec::new();
        let mut current = 0;
        loop {
            self.blanks();
            let found = OPERATORS.iter().find(|(word, _)| self.rest.starts_with(word));
            let Some((word, op)) = found.filter(|(_, op)| level(*op) >= lowest) else { break };
            if level(*op) != current && !rest.is_empty() {
                left = Expr::Chain(Box::new(left), std::mem::take(&mut rest));
            }
            current = level(*op);
            self.take(word);
            self.blanks();
            rest.push((*op, self.binary(current + 1)?));
        }
        Ok(if rest.is_empty() { left } else { Expr::Chain(Box::new(left), rest) })
    }

    fn signed(&mut self) -> Done<Expr> {
        let (mut has_sign, mut is_negative) = (false, false);
        self.blanks();
        while self.take("-") {
            (has_sign, is_negative) = (true, !is_negative);
            self.blanks();
        }
        let first = self.path()?;
        let mut rest = Vec::new();
        while self.take("|") {
            self.blanks();
            rest.push((Op::Union, self.path()?));
        }
        let value = if rest.is_empty() { first } else { Expr::Chain(Box::new(first), rest) };
        Ok(if has_sign { Expr::Sign(is_negative, Box::new(value)) } else { value })
    }

    /// Whether a name starts a function and not a step.
    fn is_call(&self) -> Done<bool> {
        let name = self.seen_name(true).ok_or(e::EXPRESSION)?;
        let after = self.rest[name.len()..].trim_start_matches([' ', '\t', '\n', '\r']);
        Ok(!name.contains("::") && after.starts_with('(') && !is_kind_of_node(name))
    }

    fn path(&mut self) -> Done<Expr> {
        self.blanks();
        let first = self.char();
        let second = self.rest.as_bytes().get(1).copied().unwrap_or(0);
        let is_step = match first {
            '$' | '(' | '\'' | '"' | '0'..='9' => false,
            '.' => !second.is_ascii_digit(),
            '*' | '/' | '@' => true,
            _ => !self.is_call()?,
        };
        let path = if is_step { self.location()? } else { self.filtered()? };
        self.blanks();
        Ok(path)
    }

    fn location(&mut self) -> Done<Expr> {
        let mut steps = Vec::new();
        if !self.rest.starts_with('/') {
            self.steps(&mut steps)?;
            return Ok(Expr::Path(Start::Here, steps));
        }
        while self.rest.starts_with('/') {
            if self.take("//") {
                self.blanks();
                steps.push(every_node());
                self.steps(&mut steps)?;
            } else {
                self.take("/");
                self.blanks();
                let next = self.char();
                if matches!(next, '.' | '@' | '*') || (starts_old_name(next) && next != ':') {
                    self.steps(&mut steps)?;
                }
            }
        }
        Ok(Expr::Path(Start::Root, steps))
    }

    /// The slash between two steps, and whether there is one.
    fn slash(&mut self, steps: &mut Vec<Step>) -> bool {
        if self.take("//") {
            steps.push(every_node());
        } else if !self.take("/") {
            return false;
        }
        self.blanks();
        true
    }

    fn steps(&mut self, steps: &mut Vec<Step>) -> Done<()> {
        self.blanks();
        self.slash(steps);
        loop {
            self.step(steps)?;
            self.blanks();
            if !self.slash(steps) {
                return Ok(());
            }
        }
    }

    fn step(&mut self, steps: &mut Vec<Step>) -> Done<()> {
        self.blanks();
        if self.take("..") {
            steps.push(Step { axis: Axis::Parent, test: Test::Node, filters: Vec::new() });
            return Ok(());
        }
        if self.take(".") {
            // The nodes themselves, which still have to be nodes.
            steps.push(Step { axis: Axis::Own, test: Test::Node, filters: Vec::new() });
            return Ok(());
        }
        let mut axis = Axis::Child;
        let mut name = None;
        if self.char() != '*' {
            name = self.name();
            if let Some(word) = name {
                if let Some((_, found)) = AXES.iter().find(|(name, _)| *name == word) {
                    self.blanks();
                    if self.take("::") {
                        (axis, name) = (*found, None);
                    }
                }
            } else if self.take("@") {
                axis = Axis::Attribute;
            }
        }
        let test = self.test(name)?;
        self.blanks();
        let mut filters = Vec::new();
        while self.rest.starts_with('[') {
            filters.push(self.filter()?);
        }
        steps.push(Step { axis, test, filters });
        Ok(())
    }

    fn test(&mut self, name: Option<&'a str>) -> Done<Test> {
        self.blanks();
        if name.is_none() && self.take("*") {
            return Ok(Test::All(None));
        }
        let name = name.or_else(|| self.name()).ok_or(e::EXPRESSION)?;
        let is_apart = self.rest.bytes().next().is_some_and(is_blank);
        self.blanks();
        if self.take("(") {
            let test = match name {
                "node" => Test::Node,
                "text" => Test::Text,
                "comment" => Test::Comment,
                "processing-instruction" => {
                    self.blanks();
                    let name = if self.rest.starts_with(')') {
                        None
                    } else {
                        let name = self.literal().map_err(|error| match error {
                            e::UNFINISHED => e::UNFINISHED_IN_STEP,
                            _ => e::LITERAL,
                        })?;
                        Some(name)
                    };
                    Test::Instruction(name)
                }
                _ => return Err(e::EXPRESSION),
            };
            self.blanks();
            return if self.take(")") { Ok(test) } else { Err(e::UNCLOSED) };
        }
        if is_apart || !self.take(":") {
            return Ok(Test::Name(None, name.to_owned()));
        }
        let prefix = Some(name.to_owned());
        if self.take("*") {
            return Ok(Test::All(prefix));
        }
        let name = self.name().ok_or(e::EXPRESSION)?;
        Ok(Test::Name(prefix, name.to_owned()))
    }

    /// `[…]`
    fn filter(&mut self) -> Done<Expr> {
        self.take("[");
        let filter = self.expression()?;
        if !self.take("]") {
            return Err(e::PREDICATE);
        }
        self.blanks();
        Ok(filter)
    }

    fn literal(&mut self) -> Done<String> {
        let quote = self.char();
        if quote != '"' && quote != '\'' {
            return Err(e::LITERAL);
        }
        let (text, rest) = self.rest[1..].split_once(quote).ok_or(e::UNFINISHED)?;
        self.rest = rest;
        Ok(text.to_owned())
    }

    /// A value that is not a path, with its filters and the steps after it.
    fn filtered(&mut self) -> Done<Expr> {
        let mut value = self.primary()?;
        self.blanks();
        let mut filters = Vec::new();
        while self.rest.starts_with('[') {
            filters.push(self.filter()?);
        }
        if !filters.is_empty() {
            value = Expr::Filter(Box::new(value), filters);
        }
        if !self.rest.starts_with('/') {
            return Ok(value);
        }
        let mut steps = Vec::new();
        self.steps(&mut steps)?;
        Ok(Expr::Path(Start::Of(Box::new(value)), steps))
    }

    fn primary(&mut self) -> Done<Expr> {
        match self.char() {
            '$' => {
                self.take("$");
                let (prefix, _) = self.qualified().ok_or(e::DOLLAR)?;
                Ok(Expr::Variable(prefix))
            }
            '(' => {
                self.take("(");
                let value = self.expression()?;
                if self.take(")") { Ok(value) } else { Err(e::EXPRESSION) }
            }
            '\'' | '"' => self.literal().map(Expr::Text),
            '0'..='9' | '.' => {
                let (value, length) = number::scan(self.rest).ok_or(e::EXPRESSION)?;
                self.rest = &self.rest[length..];
                Ok(Expr::Number(value))
            }
            _ => self.call(),
        }
    }

    fn call(&mut self) -> Done<Expr> {
        let (prefix, name) = self.qualified().ok_or(e::EXPRESSION)?;
        self.blanks();
        if !self.take("(") {
            return Err(e::EXPRESSION);
        }
        self.blanks();
        let mut args = Vec::new();
        // The end of the text also ends the arguments.
        while !self.rest.is_empty() && !self.rest.starts_with(')') {
            args.push(self.expression()?);
            if self.rest.starts_with(')') {
                break;
            }
            if !self.take(",") {
                return Err(e::EXPRESSION);
            }
            self.blanks();
            if self.rest.starts_with(')') {
                return Err(e::EXPRESSION);
            }
        }
        self.take(")");
        Ok(Expr::Call { prefix, name, args })
    }
}
