//! Translated from commands/define.c of the reference (see NOTICE): the values of the options of a command.

use teseladb_rel_catalog::namespace::name_list_to_string;
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{DefElem, Node, TypeName};

fn syntax(text: String) -> SqlError {
    SqlError::new(states::SYNTAX_ERROR, text)
}

/// The name of an option.
pub fn name(option: &DefElem) -> &str {
    option.defname.as_deref().unwrap_or_default()
}

fn needs(option: &DefElem, what: &str) -> SqlError {
    syntax(format!("{} requires {what}", name(option)))
}

fn given<'a>(option: &'a DefElem, what: &str) -> SqlResult<&'a Node> {
    option.arg.as_ref().ok_or_else(|| needs(option, what))
}

fn unknown(node: &Node) -> SqlError {
    SqlError::internal(format!("unrecognized node type: {}", node.tag()))
}

/// The options of a list, which holds nothing else.
pub fn options(list: &[Node]) -> SqlResult<Vec<&DefElem>> {
    let mut out = Vec::with_capacity(list.len());
    for node in list {
        let Node::DefElem(option) = node else { return Err(unknown(node)) };
        out.push(option.as_ref());
    }
    Ok(out)
}

/// The error of an option given twice, or with another it cannot go with.
pub fn conflicting(option: &DefElem, text: &str) -> SqlError {
    syntax("conflicting or redundant options".to_owned()).at(text, option.location)
}

/// Keeps an option in its place, where there can be only one.
pub fn once<'a>(place: &mut Option<&'a DefElem>, option: &'a DefElem, text: &str) -> SqlResult<()> {
    if place.is_some() {
        return Err(conflicting(option, text));
    }
    *place = Some(option);
    Ok(())
}

/// The value as a text.
pub fn string(s: &mut Session, option: &DefElem) -> SqlResult<String> {
    Ok(match given(option, "a parameter")? {
        Node::Integer(value) => value.to_string(),
        Node::Float(value) | Node::String(value) => value.clone(),
        Node::Boolean(value) => value.to_string(),
        Node::TypeName(name) => type_text(s, name),
        Node::List(names) => name_list_to_string(names),
        Node::A_Star(_) => "*".to_owned(),
        node => return Err(unknown(node)),
    })
}

/// A type as it was written.
pub fn type_text(s: &mut Session, name: &TypeName) -> String {
    (s.slot::<Pipeline>().type_text)(name)
}

/// The value as a number.
pub fn numeric(option: &DefElem) -> SqlResult<f64> {
    const WHAT: &str = "a numeric value";
    match given(option, WHAT)? {
        Node::Integer(value) => Ok((*value).into()),
        Node::Float(value) => value.parse().map_err(|_| needs(option, WHAT)),
        _ => Err(needs(option, WHAT)),
    }
}

/// The value as a condition. Without one it is true.
pub fn boolean(s: &mut Session, option: &DefElem) -> SqlResult<bool> {
    match &option.arg {
        None => return Ok(true),
        Some(Node::Integer(0)) => return Ok(false),
        Some(Node::Integer(1)) => return Ok(true),
        Some(Node::Integer(_)) => {}
        Some(_) => match string(s, option)?.to_ascii_lowercase().as_str() {
            "true" | "on" => return Ok(true),
            "false" | "off" => return Ok(false),
            _ => {}
        },
    }
    Err(needs(option, "a Boolean value"))
}

/// The value as an integer of 32 bits.
pub fn int32(option: &DefElem) -> SqlResult<i32> {
    const WHAT: &str = "an integer value";
    match given(option, WHAT)? {
        Node::Integer(value) => Ok(*value),
        _ => Err(needs(option, WHAT)),
    }
}

/// The value as an integer of 64 bits.
pub fn int64(option: &DefElem) -> SqlResult<i64> {
    const WHAT: &str = "a numeric value";
    match given(option, WHAT)? {
        Node::Integer(value) => Ok((*value).into()),
        Node::Float(value) => value.parse().map_err(|_| not_a_bigint(value)),
        _ => Err(needs(option, WHAT)),
    }
}

fn not_a_bigint(value: &str) -> SqlError {
    let digits = value.trim_start_matches(['-', '+']);
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        let text = format!("value \"{value}\" is out of range for type bigint");
        return SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, text);
    }
    let text = format!("invalid input syntax for type bigint: \"{value}\"");
    SqlError::new(states::INVALID_TEXT_REPRESENTATION, text)
}

/// The value as a name that can have a schema.
pub fn qualified_name(option: &DefElem) -> SqlResult<Vec<Node>> {
    match given(option, "a parameter")? {
        Node::TypeName(name) => Ok(name.names.clone()),
        Node::List(names) => Ok(names.clone()),
        Node::String(name) => Ok(vec![Node::string(name.clone())]),
        _ => Err(syntax(format!("argument of {} must be a name", name(option)))),
    }
}

/// The value as the name of a type.
pub fn type_name(option: &DefElem) -> SqlResult<TypeName> {
    match given(option, "a parameter")? {
        Node::TypeName(name) => Ok((**name).clone()),
        Node::String(name) => Ok(TypeName {
            names: vec![Node::string(name.clone())],
            typemod: -1,
            location: -1,
            ..TypeName::default()
        }),
        _ => Err(syntax(format!("argument of {} must be a type name", name(option)))),
    }
}

/// The value as the length of a type, -1 for a variable one.
pub fn type_length(s: &mut Session, option: &DefElem) -> SqlResult<i32> {
    let variable = |text: &str| text.eq_ignore_ascii_case("variable");
    match given(option, "a parameter")? {
        Node::Integer(value) => return Ok(*value),
        Node::Float(_) => return Err(needs(option, "an integer value")),
        Node::String(value) if variable(value) => return Ok(-1),
        Node::TypeName(name) if variable(&type_text(s, name)) => return Ok(-1),
        Node::String(_) | Node::TypeName(_) | Node::List(_) => {}
        node => return Err(unknown(node)),
    }
    let value = string(s, option)?;
    Err(syntax(format!("invalid argument for {}: \"{value}\"", name(option))))
}

/// The value as a list of texts.
pub fn string_list(option: &DefElem) -> SqlResult<Vec<String>> {
    let Node::List(list) = given(option, "a parameter")? else {
        return Err(unknown(given(option, "a parameter")?));
    };
    let text = |node: &Node| node.as_string().map(str::to_owned).ok_or_else(|| unknown(node));
    list.iter().map(text).collect()
}
