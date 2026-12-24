//! The functions every expression can use.

use super::Done;
use super::errors as e;
use super::eval::{Cx, Paths, Value};
use super::nodes::{Item, language};

/// The nearest whole number; of two, the greater.
fn round(value: f64) -> f64 {
    if (-0.5..0.5).contains(&value) {
        // It keeps the sign of the zero.
        return value * 0.0;
    }
    let floor = value.floor();
    if value - floor >= 0.5 { floor + 1.0 } else { floor }
}

fn arity(args: &[Value], from: usize, to: usize) -> Done<()> {
    if (from..=to).contains(&args.len()) { Ok(()) } else { Err(e::ARITY) }
}

/// The nodes of the first argument, or the one the expression is evaluated for.
fn nodes_or_here(args: Vec<Value>, cx: Cx) -> Done<Vec<Item>> {
    arity(&args, 0, 1)?;
    match args.into_iter().next() {
        None => Ok(vec![cx.item]),
        Some(Value::Nodes(nodes)) => Ok(nodes),
        Some(_) => Err(e::TYPE),
    }
}

/// The text of the first argument, or that of the node the expression is evaluated for.
fn text_or_here(paths: &Paths<'_>, args: &[Value], cx: Cx) -> Done<String> {
    arity(args, 0, 1)?;
    Ok(match args.first() {
        Some(value) => paths.text(value),
        None => cx.item.text(paths.document),
    })
}

/// The number of the only argument.
fn one_number(paths: &Paths<'_>, args: &[Value]) -> Done<f64> {
    arity(args, 1, 1)?;
    Ok(paths.number(&args[0]))
}

fn two_texts(paths: &Paths<'_>, args: &[Value]) -> Done<(String, String)> {
    arity(args, 2, 2)?;
    Ok((paths.text(&args[0]), paths.text(&args[1])))
}

fn only_nodes(args: Vec<Value>) -> Done<Vec<Item>> {
    arity(&args, 1, 1)?;
    match args.into_iter().next() {
        Some(Value::Nodes(nodes)) => Ok(nodes),
        _ => Err(e::TYPE),
    }
}

fn substring(paths: &Paths<'_>, args: &[Value]) -> Done<String> {
    arity(args, 2, 3)?;
    let start = {
        let start = paths.number(&args[1]);
        let floor = start.floor();
        if start - floor >= 0.5 { floor + 1.0 } else { floor }
    };
    let end = args.get(2).map_or(f64::INFINITY, |length| {
        let length = paths.number(length);
        let floor = length.floor();
        start + if length - floor >= 0.5 { floor + 1.0 } else { floor }
    });
    let text = paths.text(&args[0]);
    let places = text.chars().enumerate().filter(|(n, _)| {
        let place = (n + 1) as f64;
        place >= start && place < end
    });
    Ok(places.map(|(_, c)| c).collect())
}

fn is_language(found: &str, wanted: &str) -> bool {
    let is_start =
        found.get(..wanted.len()).is_some_and(|start| start.eq_ignore_ascii_case(wanted));
    is_start && matches!(found.as_bytes().get(wanted.len()), None | Some(b'-'))
}

pub(super) fn call(paths: &Paths<'_>, name: &str, args: Vec<Value>, cx: Cx) -> Done<Value> {
    let document = paths.document;
    let first_name = |args, name: fn(Item, &_) -> String| {
        let nodes = nodes_or_here(args, cx)?;
        Ok(Value::Text(nodes.first().map_or(String::new(), |node| name(*node, document))))
    };
    Ok(match name {
        "last" => {
            arity(&args, 0, 0)?;
            Value::Number(cx.place.ok_or(e::SIZE)?.1 as f64)
        }
        "position" => {
            arity(&args, 0, 0)?;
            Value::Number(cx.place.ok_or(e::POSITION)?.0 as f64)
        }
        "count" => Value::Number(only_nodes(args)?.len() as f64),
        "id" => {
            arity(&args, 1, 1)?;
            let texts = match &args[0] {
                Value::Nodes(nodes) => nodes.iter().map(|n| n.text(document)).collect(),
                other => vec![paths.text(other)],
            };
            let words = texts.iter().flat_map(|t| t.split([' ', '\t', '\n', '\r']));
            let mut nodes: Vec<Item> =
                words.filter_map(|word| document.ids.get(word)).map(|id| Item::new(*id)).collect();
            nodes.sort_unstable();
            nodes.dedup();
            Value::Nodes(nodes)
        }
        "local-name" => first_name(args, Item::local_name)?,
        "namespace-uri" => first_name(args, Item::uri)?,
        "name" => first_name(args, Item::name)?,
        "string" => Value::Text(text_or_here(paths, &args, cx)?),
        "concat" => {
            arity(&args, 2, usize::MAX)?;
            Value::Text(args.iter().map(|arg| paths.text(arg)).collect())
        }
        "starts-with" => {
            let (text, start) = two_texts(paths, &args)?;
            Value::Bool(text.starts_with(&start))
        }
        "contains" => {
            let (text, part) = two_texts(paths, &args)?;
            Value::Bool(text.contains(&part))
        }
        "substring-before" => {
            let (text, part) = two_texts(paths, &args)?;
            Value::Text(text.split_once(&*part).map_or("", |(before, _)| before).to_owned())
        }
        "substring-after" => {
            let (text, part) = two_texts(paths, &args)?;
            Value::Text(text.split_once(&*part).map_or("", |(_, after)| after).to_owned())
        }
        "substring" => Value::Text(substring(paths, &args)?),
        "string-length" => Value::Number(text_or_here(paths, &args, cx)?.chars().count() as f64),
        "normalize-space" => {
            let text = text_or_here(paths, &args, cx)?;
            let words = text.split([' ', '\t', '\n', '\r']).filter(|word| !word.is_empty());
            Value::Text(words.collect::<Vec<_>>().join(" "))
        }
        "translate" => {
            arity(&args, 3, 3)?;
            let [text, from, to] = [0, 1, 2].map(|n| paths.text(&args[n]));
            let to: Vec<char> = to.chars().collect();
            let change = |c: char| match from.chars().position(|f| f == c) {
                None => Some(c),
                Some(at) => to.get(at).copied(),
            };
            Value::Text(text.chars().filter_map(change).collect())
        }
        "boolean" => {
            arity(&args, 1, 1)?;
            Value::Bool(paths.is_true(&args[0]))
        }
        "not" => {
            arity(&args, 1, 1)?;
            Value::Bool(!paths.is_true(&args[0]))
        }
        "true" | "false" => {
            arity(&args, 0, 0)?;
            Value::Bool(name == "true")
        }
        "lang" => {
            arity(&args, 1, 1)?;
            let wanted = paths.text(&args[0]);
            Value::Bool(language(document, cx.item).is_some_and(|l| is_language(&l, &wanted)))
        }
        "number" => {
            arity(&args, 0, 1)?;
            Value::Number(match args.first() {
                Some(value) => paths.number(value),
                None => paths.number(&Value::Text(cx.item.text(document))),
            })
        }
        "sum" => {
            let nodes = only_nodes(args)?;
            let numbers = nodes.iter().map(|n| super::number::of_text(&n.text(document)));
            Value::Number(numbers.fold(0.0, |sum, value| sum + value))
        }
        "floor" => Value::Number(one_number(paths, &args)?.floor()),
        "ceiling" => Value::Number(one_number(paths, &args)?.ceil()),
        "round" => Value::Number(round(one_number(paths, &args)?)),
        _ => return Err(e::FUNCTION),
    })
}
