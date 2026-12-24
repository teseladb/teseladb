//! The functions of `jsonb` that make a document from another with something changed.

use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult, states};

use super::build::{Builder, Tree};
use super::container::{Container, Item, Token, Walk};
use super::parts::{part, place};
use super::subscript::{assign, fetch, path_of};
use crate::array::take_apart;
use crate::json::get::{invalid, path_index};

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("jsonb_extract_path", |s, call| extract_path(s, call, false)),
        ("jsonb_extract_path_text", |s, call| extract_path(s, call, true)),
        ("jsonb_strip_nulls", strip_nulls),
        ("jsonb_concat", concat),
        ("jsonb_delete", |_, call| {
            let key = call.arg_bytes(1)?;
            delete(call, |name| name == key)
        }),
        ("jsonb_delete_array", |s, call| {
            let (keys, _) = take_apart(s, call.arg(1)?)?;
            if keys.lengths.len() > 1 {
                return Err(wrong_subscripts());
            }
            let keys = keys.values.iter().flatten().map(Datum::as_bytes);
            let keys = keys.collect::<SqlResult<Vec<_>>>()?;
            delete(call, |name| keys.contains(&name))
        }),
        ("jsonb_delete_idx", delete_place),
        ("jsonb_set", |s, call| {
            let op = if call.arg(3)?.as_bool()? { Op::CREATE } else { Op::REPLACE };
            set(s, call, op)
        }),
        ("jsonb_set_lax", set_lax),
        ("jsonb_delete_path", delete_path),
        ("jsonb_insert", |s, call| {
            let op = if call.arg(3)?.as_bool()? { Op::AFTER } else { Op::BEFORE };
            set(s, call, op)
        }),
        // What the evaluator of expressions asks for by name.
        ("jsonb_get_element", |_, call| {
            let path = path_of(call.args[1..].iter().map(Option::as_ref), false)?;
            path.map_or(Ok(None), |path| fetch(call.arg_opt(0), &path))
        }),
        ("jsonb_set_element", |_, call| {
            let path = path_of(call.args[2..].iter().map(Option::as_ref), true)?;
            assign(call.arg_opt(0), call.arg_opt(1), &path.unwrap_or_default()).map(Some)
        }),
    ]);
}

fn wrong_subscripts() -> SqlError {
    SqlError::new(states::ARRAY_SUBSCRIPT_ERROR, "wrong number of array subscripts")
}

/// What a path leads to.
pub fn get_element(
    document: &Datum,
    path: &[impl AsRef<[u8]>],
    as_text: bool,
) -> SqlResult<Option<Datum>> {
    let mut item = Container::new(document)?.as_item();
    for step in path {
        let step = step.as_ref();
        let next = match item {
            Item::Container(c) if c.is_object() => c.find(step),
            Item::Container(c) => {
                let at = path_index(step).and_then(|at| place(at, c.len()));
                at.and_then(|at| c.get(at))
            }
            _ => None,
        };
        let Some(next) = next else { return Ok(None) };
        item = next;
    }
    part(Some(item), as_text)
}

fn extract_path(s: &mut Session, call: &FnCall<'_>, as_text: bool) -> SqlResult<Option<Datum>> {
    let (path, _) = take_apart(s, call.arg(1)?)?;
    let mut steps = Vec::with_capacity(path.values.len());
    for step in &path.values {
        let Some(step) = step else { return Ok(None) };
        steps.push(step.as_bytes()?);
    }
    get_element(call.arg(0)?, &steps, as_text)
}

fn strip_nulls(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let root = Container::new(call.arg(0)?)?;
    let in_arrays = call.arg_opt(1).map_or(Ok(false), Datum::as_bool)?;
    if root.is_scalar() {
        return Ok(call.arg_opt(0).cloned());
    }
    let mut walk = Walk::new(root);
    let mut out = Builder::default();
    let mut key = None;
    while let Some(token) = walk.next(false) {
        if let Token::Key(name) = token {
            key = Some(name);
            continue;
        }
        let of_key = key.take();
        if token == Token::Item(Item::Null) && (of_key.is_some() || in_arrays) {
            continue;
        }
        if let Some(name) = of_key {
            out.key(name)?;
        }
        out.push(token)?;
    }
    out.finish().map(Some)
}

fn concat(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (a, b) = (Container::new(call.arg(0)?)?, Container::new(call.arg(1)?)?);
    if a.is_object() == b.is_object() {
        if a.is_empty() && !b.is_scalar() {
            return Ok(call.arg_opt(1).cloned());
        }
        if b.is_empty() && !a.is_scalar() {
            return Ok(call.arg_opt(0).cloned());
        }
    }
    let mut out = Builder::default();
    if a.is_object() && b.is_object() {
        out.begin_object();
        for (key, value) in a.pairs().chain(b.pairs()) {
            out.key(key)?;
            out.add(value.into())?;
        }
    } else {
        out.begin_array();
        for side in [a, b] {
            if side.is_object() {
                out.add(Item::Container(side).into())?;
                continue;
            }
            for item in side.elements() {
                out.add(item.into())?;
            }
        }
    }
    out.end()?;
    out.finish().map(Some)
}

/// Takes out the keys, or the strings of an array, that `wanted` says.
fn delete(call: &FnCall<'_>, wanted: impl Fn(&[u8]) -> bool) -> SqlResult<Option<Datum>> {
    let root = Container::new(call.arg(0)?)?;
    if root.is_scalar() {
        return Err(invalid("cannot delete from scalar"));
    }
    let mut out = Builder::default();
    if root.is_object() {
        out.begin_object();
        for (key, value) in root.pairs().filter(|(key, _)| !wanted(key)) {
            out.key(key)?;
            out.add(value.into())?;
        }
    } else {
        out.begin_array();
        for item in root.elements() {
            if !matches!(item, Item::String(text) if wanted(text)) {
                out.add(item.into())?;
            }
        }
    }
    out.end()?;
    out.finish().map(Some)
}

fn delete_place(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let root = Container::new(call.arg(0)?)?;
    if root.is_scalar() {
        return Err(invalid("cannot delete from scalar"));
    }
    if root.is_object() {
        return Err(invalid("cannot delete from object using integer index"));
    }
    let Some(at) = place(call.arg_i32(1)?, root.len()).filter(|at| *at < root.len()) else {
        return Ok(call.arg_opt(0).cloned());
    };
    let mut out = Builder::default();
    out.begin_array();
    for (_, item) in root.elements().enumerate().filter(|(n, _)| *n != at) {
        out.add(item.into())?;
    }
    out.end()?;
    out.finish().map(Some)
}

/// What is done where a path ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Op(u8);

impl Op {
    /// Replaces it, or makes it if it was not there.
    const CREATE: Op = Op(1);
    const DELETE: Op = Op(2);
    /// Only replaces it.
    const REPLACE: Op = Op(4);
    const BEFORE: Op = Op(8);
    const AFTER: Op = Op(16);
    const INSERT: Op = Op(8 | 16);
    const CREATE_OR_INSERT: Op = Op(1 | 8 | 16);
    /// Makes what is missing on the way.
    const FILL_GAPS: Op = Op(32);
    /// A place before the start is an error.
    const CONSISTENT: Op = Op(64);
    const ASSIGN: Op = Op(1 | 32 | 64);

    fn has(self, any: Op) -> bool {
        self.0 & any.0 != 0
    }
}

/// The document with a value where a path ends, and what was missing on the way.
pub fn set_element(document: &Datum, path: &[Vec<u8>], new: Tree<'_>) -> SqlResult<Datum> {
    let path: Vec<_> = path.iter().map(|step| Some(step.as_slice())).collect();
    Edit { path: &path, new: &new, op: Op::ASSIGN }.run(Container::new(document)?)
}

struct Edit<'p, 'a> {
    path: &'p [Option<&'a [u8]>],
    new: &'p Tree<'a>,
    op: Op,
}

impl<'a> Edit<'_, 'a> {
    fn run(&self, root: Container<'a>) -> SqlResult<Datum> {
        let mut out = Builder::default();
        if root.is_scalar() {
            self.check_scalar(0)?;
        }
        self.container(root, 0, &mut out)?;
        out.finish()
    }

    /// Fails with a value where the path goes on.
    fn check_scalar(&self, level: usize) -> SqlResult<()> {
        if self.op.has(Op::FILL_GAPS) && level < self.path.len() {
            let detail = "The path assumes key is a composite object, but it is a scalar value.";
            return Err(invalid("cannot replace existing key").detail(detail));
        }
        Ok(())
    }

    fn step(&self, level: usize) -> SqlResult<&'a [u8]> {
        self.path.get(level).copied().flatten().ok_or_else(|| {
            SqlError::new(
                states::NULL_VALUE_NOT_ALLOWED,
                format!("path element at position {} is null", level + 1),
            )
        })
    }

    fn is_last(&self, level: usize) -> bool {
        level + 1 == self.path.len()
    }

    fn item(&self, item: Item<'a>, level: usize, out: &mut Builder<'a>) -> SqlResult<()> {
        self.step(level)?;
        match item {
            Item::Container(c) => self.container(c, level, out),
            item => {
                self.check_scalar(level)?;
                out.add(item.into())
            }
        }
    }

    fn container(&self, c: Container<'a>, level: usize, out: &mut Builder<'a>) -> SqlResult<()> {
        let step = self.step(level)?;
        if c.is_object() {
            out.begin_object();
            self.object(c, step, level, out)?;
        } else {
            out.push(Token::ArrayStart(c.len(), c.is_scalar()))?;
            self.array(c, step, level, out)?;
        }
        out.end()
    }

    fn object(
        &self,
        c: Container<'a>,
        step: &'a [u8],
        level: usize,
        out: &mut Builder<'a>,
    ) -> SqlResult<()> {
        let mut done = false;
        for (key, value) in c.pairs() {
            if done || key != step {
                out.key(key)?;
                out.add(value.into())?;
                continue;
            }
            done = true;
            if !self.is_last(level) {
                out.key(key)?;
                self.item(value, level + 1, out)?;
                continue;
            }
            if self.op.has(Op::INSERT) {
                return Err(invalid("cannot replace existing key")
                    .hint("Try using the function jsonb_set to replace key value."));
            }
            if !self.op.has(Op::DELETE) {
                out.key(key)?;
                out.add(self.new.clone())?;
            }
        }
        if done {
            return Ok(());
        }
        if self.is_last(level) {
            if self.op.has(Op::CREATE_OR_INSERT) {
                out.key(step)?;
                out.add(self.new.clone())?;
            }
        } else if self.op.has(Op::FILL_GAPS) {
            out.key(step)?;
            self.missing(level, out)?;
        }
        Ok(())
    }

    /// Makes what the path asks for below a level.
    fn missing(&self, level: usize, out: &mut Builder<'a>) -> SqlResult<()> {
        let mut open = 0;
        for step in self.path[level + 1..].iter().flatten() {
            match path_index(step) {
                Some(at) => {
                    out.begin_array();
                    nulls(i64::from(at), out)?;
                }
                None => {
                    out.begin_object();
                    out.key(*step)?;
                }
            }
            open += 1;
        }
        out.add(self.new.clone())?;
        for _ in 0..open {
            out.end()?;
        }
        Ok(())
    }

    fn array(
        &self,
        c: Container<'a>,
        step: &'a [u8],
        level: usize,
        out: &mut Builder<'a>,
    ) -> SqlResult<()> {
        let count = c.len() as i64;
        let Some(at) = path_index(step) else {
            let step = String::from_utf8_lossy(step);
            return Err(SqlError::new(
                states::INVALID_TEXT_REPRESENTATION,
                format!("path element at position {} is not an integer: \"{step}\"", level + 1),
            ));
        };
        let fill = self.op.has(Op::FILL_GAPS);
        let mut at = i64::from(at);
        // `None` is before the start.
        let mut place = Some(at);
        if at < 0 {
            if -at > count && self.op.has(Op::CONSISTENT) {
                return Err(invalid(format!(
                    "path element at position {} is out of range: {at}",
                    level + 1
                )));
            }
            at += count;
            place = (at >= 0).then_some(at);
        }
        if !fill && at > count {
            at = count;
            place = Some(at);
        }
        let last = self.is_last(level);
        let creates = last && self.op.has(Op::CREATE_OR_INSERT);
        let mut done = false;
        if creates && (place.is_none() || count == 0) {
            if fill && count == 0 {
                nulls(at, out)?;
            }
            out.add(self.new.clone())?;
            done = true;
        }
        for (n, item) in c.elements().enumerate() {
            if place != Some(n as i64) {
                out.add(item.into())?;
                continue;
            }
            done = true;
            if !last {
                self.item(item, level + 1, out)?;
                continue;
            }
            if self.op.has(Op(Op::BEFORE.0 | Op::CREATE.0)) {
                out.add(self.new.clone())?;
            }
            if self.op.has(Op::INSERT) {
                out.add(item.into())?;
            }
            if self.op.has(Op(Op::AFTER.0 | Op::REPLACE.0)) {
                out.add(self.new.clone())?;
            }
        }
        if done {
            return Ok(());
        }
        if creates {
            if fill {
                nulls(at - count, out)?;
            }
            out.add(self.new.clone())?;
        } else if fill && !last {
            nulls(at - count, out)?;
            self.missing(level, out)?;
        }
        Ok(())
    }
}

fn nulls(count: i64, out: &mut Builder<'_>) -> SqlResult<()> {
    for _ in 0..count {
        out.add(Tree::Null)?;
    }
    Ok(())
}

/// `jsonb_set`, `jsonb_insert` and `jsonb_delete_path`, which has no new value.
fn edit(s: &mut Session, call: &FnCall<'_>, op: Op) -> SqlResult<Option<Datum>> {
    let root = Container::new(call.arg(0)?)?;
    let (path, _) = take_apart(s, call.arg(1)?)?;
    if path.lengths.len() > 1 {
        return Err(wrong_subscripts());
    }
    if root.is_scalar() {
        let what = if op == Op::DELETE { "delete path" } else { "set path" };
        return Err(invalid(format!("cannot {what} in scalar")));
    }
    let nothing_to_do = root.is_empty() && !op.has(Op::CREATE_OR_INSERT);
    if nothing_to_do || path.values.is_empty() {
        return Ok(call.arg_opt(0).cloned());
    }
    let steps = path.values.iter().map(|p| p.as_ref().map(Datum::as_bytes).transpose());
    let steps = steps.collect::<SqlResult<Vec<_>>>()?;
    let new = match op {
        Op::DELETE => Tree::Null,
        _ => Tree::from(Container::new(call.arg(2)?)?.as_item()),
    };
    Edit { path: &steps, new: &new, op }.run(root).map(Some)
}

fn set(s: &mut Session, call: &FnCall<'_>, op: Op) -> SqlResult<Option<Datum>> {
    edit(s, call, op)
}

fn delete_path(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    edit(s, call, Op::DELETE)
}

fn set_lax(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let wrong = || {
        invalid(
            "null_value_treatment must be \"delete_key\", \"return_target\", \"use_json_null\", \
             or \"raise_exception\"",
        )
    };
    let (Some(target), Some(_), Some(create)) = (call.arg_opt(0), call.arg_opt(1), call.arg_opt(3))
    else {
        return Ok(None);
    };
    let Some(treatment) = call.arg_opt(4) else { return Err(wrong()) };
    let op = if create.as_bool()? { Op::CREATE } else { Op::REPLACE };
    if call.arg_opt(2).is_some() {
        return set(s, call, op);
    }
    match treatment.as_bytes()? {
        b"raise_exception" => {
            let detail =
                "Exception was raised because null_value_treatment is \"raise_exception\".";
            let hint = "To avoid, either change the null_value_treatment argument or ensure that \
                        an SQL NULL is not passed.";
            let error =
                SqlError::new(states::NULL_VALUE_NOT_ALLOWED, "JSON value must not be null");
            Err(error.detail(detail).hint(hint))
        }
        b"use_json_null" => {
            let args = [
                call.arg_opt(0).cloned(),
                call.arg_opt(1).cloned(),
                Some(Tree::Null.to_datum()?),
                call.arg_opt(3).cloned(),
            ];
            set(s, &FnCall { args: &args, state: call.state, ..*call }, op)
        }
        b"delete_key" => edit(s, call, Op::DELETE),
        b"return_target" => Ok(Some(target.clone())),
        _ => Err(wrong()),
    }
}
