//! The paths with only names, `*`, `.` and slashes. The reference evaluates them apart from the others, and there some have
//! another meaning: a path of dots after `.//` leaves out the node it starts from, one after `/.` is only the document, and
//! a `|` can be the last thing of the expression.

use super::{Axis, Expr, Op, Start, Step, Test};
use crate::xml::chars::{is_in_old_name, starts_old_name};

/// The expression of a text, if all of it is made of simple paths.
pub(super) fn parse(text: &str) -> Option<Expr> {
    if text.contains(['[', '(', '@', ':']) {
        return None;
    }
    let whole = text.strip_suffix('|').unwrap_or(text);
    let mut paths = whole.split('|').map(path).collect::<Option<Vec<_>>>()?.into_iter();
    let first = paths.next()?;
    let rest: Vec<(Op, Expr)> = paths.map(|(path, _)| (Op::Union, path)).collect();
    if rest.is_empty() {
        let (path, is_document) = first;
        return Some(if is_document { Expr::Path(Start::Root, Vec::new()) } else { path });
    }
    Some(Expr::Chain(Box::new(first.0), rest))
}

pub(super) fn every_node() -> Step {
    Step { axis: Axis::DescendantOrSelf, test: Test::Node, filters: Vec::new() }
}

fn blanks(text: &str) -> &str {
    text.trim_start_matches([' ', '\t', '\n', '\r'])
}

/// A path, and whether alone it is only the document.
fn path(text: &str) -> Option<(Expr, bool)> {
    let mut rest = blanks(text);
    let mut steps = Vec::new();
    let mut has_all = false;
    let start = if let Some(after) = rest.strip_prefix("//") {
        steps.push(every_node());
        rest = after;
        Start::Root
    } else if let Some(after) = rest.strip_prefix('/') {
        rest = after;
        Start::Root
    } else {
        Start::Here
    };
    let starts_at_all = !steps.is_empty();
    let mut only_dots = true;
    loop {
        rest = blanks(rest);
        let first = rest.chars().next()?;
        if first == '.' {
            rest = &rest[1..];
            if rest.starts_with('.') {
                return None;
            }
        } else {
            only_dots = false;
            let test = if first == '*' {
                rest = &rest[1..];
                Test::All(None)
            } else {
                if !starts_old_name(first) {
                    return None;
                }
                let end = rest.find(|c| !is_in_old_name(c)).unwrap_or(rest.len());
                let name = rest[..end].to_owned();
                rest = &rest[end..];
                Test::Name(None, name)
            };
            steps.push(Step { axis: Axis::Child, test, filters: Vec::new() });
        }
        rest = blanks(rest);
        if rest.is_empty() {
            break;
        }
        rest = rest.strip_prefix('/')?;
        if let Some(after) = rest.strip_prefix('/') {
            steps.push(every_node());
            has_all = true;
            rest = after;
        }
    }
    if only_dots && has_all && start == Start::Here {
        steps = vec![Step { axis: Axis::Descendant, test: Test::Node, filters: Vec::new() }];
    }
    let is_document = only_dots && start == Start::Root && !starts_at_all;
    Some((Expr::Path(start, steps), is_document))
}
