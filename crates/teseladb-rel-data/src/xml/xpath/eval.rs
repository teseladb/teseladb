//! The evaluation of the expressions.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use teseladb_rel_core::services::Env;
use teseladb_rel_core::{Session, SqlError};

use super::errors as e;
use super::nodes::{Item, of_step, root};
use super::simple::every_node;
use super::{Axis, Done, Expr, Op, Start, Step, Test, functions, number};
use crate::xml::tree::{Document, XML_URI};

/// How many operations the reference allows one inside of another.
const DEEPEST: usize = 5000;

#[derive(Clone, Debug, PartialEq)]
pub(in crate::xml) enum Value {
    /// In the order of the document, each one once.
    Nodes(Vec<Item>),
    Bool(bool),
    Number(f64),
    Text(String),
}

/// What an expression is evaluated for: a node, its place among others and how many there are.
#[derive(Clone, Copy, Debug)]
pub(in crate::xml) struct Cx {
    pub item: Item,
    pub place: Option<(usize, usize)>,
}

/// A document whose nodes are looked for, and the prefixes the expressions can use.
pub(in crate::xml) struct Paths<'a> {
    pub document: &'a Document,
    pub prefixes: BTreeMap<String, String>,
    /// Who can stop the evaluation, and the error it stopped with.
    pub env: Option<Rc<dyn Env>>,
    pub stopped: Cell<Option<SqlError>>,
}

/// Whether a step after `//` is one with it, and not another inside of it.
fn can_take_every_node(step: &Step) -> bool {
    let is_down =
        matches!(step.axis, Axis::Child | Axis::Descendant | Axis::Own | Axis::DescendantOrSelf);
    is_down && step.filters.is_empty()
}

/// The operations of an expression that are one inside of another, counted as the reference does.
fn depth_of(expr: &Expr) -> usize {
    let deepest = |exprs: &[Expr]| exprs.iter().map(depth_of).max().unwrap_or(0);
    let sorted = |expr: &Expr| {
        depth_of(expr) + usize::from(!matches!(expr, Expr::Number(_) | Expr::Text(_)))
    };
    match expr {
        Expr::Number(_) | Expr::Text(_) | Expr::Variable(_) => 1,
        Expr::Call { args, .. } => {
            let last = args.len();
            args.iter().enumerate().map(|(n, a)| last - n + sorted(a)).max().unwrap_or(0) + 1
        }
        Expr::Sign(_, of) => 1 + depth_of(of),
        Expr::Chain(first, rest) => {
            let count = rest.len();
            let others = rest.iter().enumerate().map(|(n, (_, of))| count - n + depth_of(of));
            others.fold(count + depth_of(first), usize::max)
        }
        Expr::Filter(of, filters) => filters.len() + depth_of(of).max(1 + deepest(filters)),
        Expr::Path(start, steps) => {
            let first = if let Start::Of(of) = start { sorted(of) } else { 1 };
            let is_joined = |n: &usize| {
                *n == 0 || !(steps[n - 1] == every_node() && can_take_every_node(&steps[*n]))
            };
            let steps: Vec<&Step> = (0..steps.len()).filter(is_joined).map(|n| &steps[n]).collect();
            let filters = steps.iter().map(|s| s.filters.len() + 1 + deepest(&s.filters));
            let all = filters.enumerate().map(|(n, filters)| steps.len() - n + filters);
            all.fold(first + steps.len(), usize::max)
        }
    }
}

impl<'a> Paths<'a> {
    pub fn new(document: &'a Document, s: &Session) -> Paths<'a> {
        let (prefixes, stopped) = Default::default();
        Paths { document, prefixes, env: Some(s.env()), stopped }
    }

    /// Lets others run, and stops if the statement was cancelled.
    fn check(&self) -> Done<()> {
        match self.env.as_ref().map_or(Ok(()), |env| env.check()) {
            Ok(()) => Ok(()),
            Err(error) => {
                self.stopped.set(Some(error));
                Err(e::NOTHING)
            }
        }
    }

    /// The value of an expression for a node.
    pub fn evaluate(&self, expr: &Expr, item: Item) -> Done<Value> {
        if 1 + depth_of(expr) > DEEPEST && !is_simple(expr) {
            return Err(e::DEEP);
        }
        self.value(expr, Cx { item, place: None })
    }

    pub(super) fn value(&self, expr: &Expr, cx: Cx) -> Done<Value> {
        match expr {
            Expr::Number(value) => Ok(Value::Number(*value)),
            Expr::Text(text) => Ok(Value::Text(text.clone())),
            Expr::Variable(prefix) => match prefix {
                Some(prefix) if self.uri(prefix).is_none() => Err(e::NOTHING),
                _ => Err(e::VARIABLE),
            },
            Expr::Call { prefix, name, args } => {
                let args = args.iter().map(|arg| self.value(arg, cx)).collect::<Done<Vec<_>>>()?;
                match prefix {
                    None => functions::call(self, name, args, cx),
                    Some(prefix) if self.uri(prefix).is_none() => Err(e::NOTHING),
                    Some(_) => Err(e::FUNCTION),
                }
            }
            Expr::Sign(is_negative, of) => {
                let value = self.number(&self.value(of, cx)?);
                Ok(Value::Number(if *is_negative { -value } else { value }))
            }
            Expr::Chain(first, rest) => {
                let mut value = self.value(first, cx)?;
                for (op, other) in rest {
                    value = self.operation(value, *op, other, cx)?;
                }
                Ok(value)
            }
            Expr::Filter(of, filters) => {
                let Value::Nodes(mut nodes) = self.value(of, cx)? else { return Err(e::TYPE) };
                for filter in filters {
                    nodes = self.filter(nodes, filter)?;
                }
                Ok(Value::Nodes(nodes))
            }
            Expr::Path(start, steps) => {
                let nodes = match start {
                    Start::Root => vec![root()],
                    Start::Here => vec![cx.item],
                    Start::Of(of) => match self.value(of, cx)? {
                        Value::Nodes(nodes) => nodes,
                        _ => return Err(e::TYPE),
                    },
                };
                self.steps(nodes, steps).map(Value::Nodes)
            }
        }
    }

    fn uri(&self, prefix: &str) -> Option<&str> {
        if prefix == "xml" {
            return Some(XML_URI);
        }
        self.prefixes.get(prefix).map(String::as_str)
    }

    fn steps(&self, mut nodes: Vec<Item>, steps: &[Step]) -> Done<Vec<Item>> {
        for step in steps {
            let uri = match &step.test {
                Test::All(Some(prefix)) | Test::Name(Some(prefix), _) => {
                    Some(self.uri(prefix).ok_or(e::PREFIX)?)
                }
                _ => None,
            };
            let mut found = Vec::new();
            for node in nodes {
                self.check()?;
                let mut some = of_step(self.document, step, uri, node);
                for filter in &step.filters {
                    some = self.filter(some, filter)?;
                }
                found.append(&mut some);
            }
            if step.axis != Axis::Own {
                found.sort_unstable();
                found.dedup();
            }
            nodes = found;
        }
        Ok(nodes)
    }

    fn filter(&self, nodes: Vec<Item>, filter: &Expr) -> Done<Vec<Item>> {
        self.check()?;
        let size = nodes.len();
        let mut kept = Vec::new();
        for (n, item) in nodes.into_iter().enumerate() {
            let value = self.value(filter, Cx { item, place: Some((n + 1, size)) })?;
            let passes = match value {
                Value::Number(number) => number == (n + 1) as f64,
                other => self.is_true(&other),
            };
            if passes {
                kept.push(item);
            }
        }
        Ok(kept)
    }

    pub fn is_true(&self, value: &Value) -> bool {
        match value {
            Value::Nodes(nodes) => !nodes.is_empty(),
            Value::Bool(value) => *value,
            Value::Number(value) => *value != 0.0 && !value.is_nan(),
            Value::Text(text) => !text.is_empty(),
        }
    }

    pub fn text(&self, value: &Value) -> String {
        match value {
            Value::Nodes(nodes) => nodes.first().map_or(String::new(), |n| n.text(self.document)),
            Value::Bool(value) => value.to_string(),
            Value::Number(value) => number::to_text(*value),
            Value::Text(text) => text.clone(),
        }
    }

    pub fn number(&self, value: &Value) -> f64 {
        match value {
            Value::Nodes(nodes) if nodes.is_empty() => f64::NAN,
            Value::Nodes(_) => number::of_text(&self.text(value)),
            Value::Bool(value) => f64::from(u8::from(*value)),
            Value::Number(value) => *value,
            Value::Text(text) => number::of_text(text),
        }
    }

    fn operation(&self, left: Value, op: Op, right: &Expr, cx: Cx) -> Done<Value> {
        match op {
            Op::Or | Op::And => {
                let left = self.is_true(&left);
                if left == (op == Op::Or) {
                    return Ok(Value::Bool(left));
                }
                return Ok(Value::Bool(self.is_true(&self.value(right, cx)?)));
            }
            _ => {}
        }
        let right = self.value(right, cx)?;
        if op == Op::Union {
            let (Value::Nodes(mut nodes), Value::Nodes(others)) = (left, right) else {
                return Err(e::TYPE);
            };
            nodes.extend(others);
            nodes.sort_unstable();
            nodes.dedup();
            return Ok(Value::Nodes(nodes));
        }
        if matches!(op, Op::Equal | Op::Unequal) {
            return Ok(Value::Bool(self.is_equal(&left, &right, op == Op::Equal)));
        }
        let is_order = matches!(op, Op::Less | Op::LessOrEqual | Op::Greater | Op::GreaterOrEqual);
        if is_order {
            return Ok(Value::Bool(self.compare(&left, op, &right)));
        }
        let (left, right) = (self.number(&left), self.number(&right));
        Ok(Value::Number(match op {
            Op::Add => left + right,
            Op::Subtract => left - right,
            Op::Multiply => left * right,
            Op::Divide => left / right,
            _ => left % right,
        }))
    }

    fn texts(&self, nodes: &[Item]) -> BTreeSet<String> {
        nodes.iter().map(|n| n.text(self.document)).collect()
    }

    /// Whether some value of each side is the same (or different) as one of the other.
    fn is_equal(&self, left: &Value, right: &Value, equal: bool) -> bool {
        let (nodes, other) = match (left, right) {
            (Value::Nodes(left), Value::Nodes(right)) => {
                let (left, right) = (self.texts(left), self.texts(right));
                if equal {
                    return left.iter().any(|text| right.contains(text));
                }
                let is_same = left.len() == 1 && left == right;
                return !left.is_empty() && !right.is_empty() && !is_same;
            }
            (Value::Nodes(nodes), other) | (other, Value::Nodes(nodes)) => (nodes, other),
            (Value::Bool(_), _) | (_, Value::Bool(_)) => {
                return (self.is_true(left) == self.is_true(right)) == equal;
            }
            (Value::Text(left), Value::Text(right)) => return (left == right) == equal,
            _ => return (self.number(left) == self.number(right)) == equal,
        };
        match other {
            Value::Bool(value) => (nodes.is_empty() != *value) == equal,
            Value::Number(value) => {
                nodes.iter().any(|n| (number::of_text(&n.text(self.document)) == *value) == equal)
            }
            _ => {
                let text = self.text(other);
                nodes.iter().any(|n| (n.text(self.document) == text) == equal)
            }
        }
    }

    /// The numbers a side of a comparison can be.
    fn numbers(&self, value: &Value, is_whole: bool) -> Vec<f64> {
        match value {
            Value::Nodes(_) if is_whole => vec![f64::from(u8::from(self.is_true(value)))],
            Value::Nodes(nodes) => {
                nodes.iter().map(|n| number::of_text(&n.text(self.document))).collect()
            }
            other => vec![self.number(other)],
        }
    }

    fn compare(&self, left: &Value, op: Op, right: &Value) -> bool {
        // With a boolean on the other side, the nodes are only whether there are any.
        let is_whole = |other: &Value| matches!(other, Value::Bool(_));
        let left_numbers = self.numbers(left, is_whole(right));
        let right_numbers = self.numbers(right, is_whole(left));
        let least = |of: &[f64]| of.iter().copied().fold(f64::NAN, f64::min);
        let most = |of: &[f64]| of.iter().copied().fold(f64::NAN, f64::max);
        match op {
            Op::Less => least(&left_numbers) < most(&right_numbers),
            Op::LessOrEqual => least(&left_numbers) <= most(&right_numbers),
            Op::Greater => most(&left_numbers) > least(&right_numbers),
            _ => most(&left_numbers) >= least(&right_numbers),
        }
    }
}

/// Whether the reference evaluates it without counting how deep it goes.
fn is_simple(expr: &Expr) -> bool {
    let is_plain = |step: &Step| {
        let has_simple_test = match &step.test {
            Test::All(prefix) | Test::Name(prefix, _) => prefix.is_none(),
            Test::Node => step.axis != Axis::Child,
            _ => false,
        };
        let is_axis = matches!(step.axis, Axis::Child | Axis::DescendantOrSelf | Axis::Descendant);
        step.filters.is_empty() && is_axis && has_simple_test
    };
    match expr {
        Expr::Path(Start::Root | Start::Here, steps) => steps.iter().all(is_plain),
        Expr::Chain(first, rest) => {
            is_simple(first) && rest.iter().all(|(op, of)| *op == Op::Union && is_simple(of))
        }
        _ => false,
    }
}
