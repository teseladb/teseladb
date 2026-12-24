//! Translated from does_not_exist_skipping of commands/dropcmds.c of the reference (see NOTICE): what is said of an object
//! that may not be there and is not.

use teseladb_rel_catalog::namespace::{
    Lookup, lookup_namespace_no_error, name_list_to_string, range_var, range_var_relid,
};
use teseladb_rel_catalog::object::address::type_oid;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Session, SqlError, SqlResult};
use teseladb_rel_nodes::{Node, ObjectType, ObjectWithArgs, TypeName};

use crate::define::type_text;

fn missing(what: &str) -> String {
    format!("{what} does not exist, skipping")
}

/// Whether a name has a schema that is not there, and then what is said.
fn schema(s: &mut Session, names: &[Node]) -> SqlResult<Option<String>> {
    let Some(schema) = range_var(names)?.schemaname else { return Ok(None) };
    let found = lookup_namespace_no_error(s, &schema)?;
    Ok((!found.is_valid()).then(|| missing(&format!("schema \"{schema}\""))))
}

fn relation(s: &mut Session, names: &[Node]) -> SqlResult<Option<String>> {
    if let Some(text) = schema(s, names)? {
        return Ok(Some(text));
    }
    let how = Lookup { lock: 0, missing_ok: true, wait: WaitPolicy::Block };
    let found = range_var_relid(s, &range_var(names)?, how, None)?;
    let text = || missing(&format!("relation \"{}\"", name_list_to_string(names)));
    Ok((!found.is_valid()).then(text))
}

fn types(s: &mut Session, names: &[&TypeName]) -> SqlResult<Option<String>> {
    for name in names {
        if type_oid(s, name, true)?.is_valid() {
            continue;
        }
        return match schema(s, &name.names)? {
            Some(text) => Ok(Some(text)),
            None => Ok(Some(missing(&format!("type \"{}\"", type_text(s, name))))),
        };
    }
    Ok(None)
}

fn type_names(list: &[Node]) -> Vec<&TypeName> {
    let mut out = Vec::new();
    for node in list {
        if let Node::TypeName(name) = node {
            out.push(name.as_ref());
        }
    }
    out
}

fn routine(s: &mut Session, noun: &str, of: &ObjectWithArgs) -> SqlResult<String> {
    if let Some(text) = schema(s, &of.objname)? {
        return Ok(text);
    }
    let args = type_names(&of.objargs);
    if let Some(text) = types(s, &args)? {
        return Ok(text);
    }
    let name = name_list_to_string(&of.objname);
    if noun == "operator" {
        return Ok(missing(&format!("operator {name}")));
    }
    let args: Vec<String> = args.iter().map(|a| type_text(s, a)).collect();
    Ok(missing(&format!("{noun} {name}({})", args.join(","))))
}

/// Tells the client that an object is not there.
pub(crate) fn does_not_exist(s: &mut Session, kind: ObjectType, object: &Node) -> SqlResult<()> {
    let text = said(s, kind, object)?;
    s.notice(SqlError::notice(text));
    Ok(())
}

fn said(s: &mut Session, kind: ObjectType, object: &Node) -> SqlResult<String> {
    use ObjectType as K;
    let plain = |noun: &str, object: &Node| {
        missing(&format!("{noun} \"{}\"", object.as_string().unwrap_or_default()))
    };
    let unsupported =
        || Err(SqlError::internal(format!("unsupported object type: {}", kind as i32)));
    let noun = match kind {
        K::ObjectAccessMethod => return Ok(plain("access method", object)),
        K::ObjectSchema => return Ok(plain("schema", object)),
        K::ObjectExtension => return Ok(plain("extension", object)),
        K::ObjectLanguage => return Ok(plain("language", object)),
        K::ObjectEventTrigger => return Ok(plain("event trigger", object)),
        K::ObjectFdw => return Ok(plain("foreign-data wrapper", object)),
        K::ObjectForeignServer => return Ok(plain("server", object)),
        K::ObjectPublication => return Ok(plain("publication", object)),
        K::ObjectType | K::ObjectDomain => {
            let Node::TypeName(name) = object else { return unsupported() };
            return match schema(s, &name.names)? {
                Some(text) => Ok(text),
                None => Ok(missing(&format!("type \"{}\"", type_text(s, name)))),
            };
        }
        K::ObjectFunction
        | K::ObjectProcedure
        | K::ObjectRoutine
        | K::ObjectAggregate
        | K::ObjectOperator => {
            let Node::ObjectWithArgs(of) = object else { return unsupported() };
            let noun = match kind {
                K::ObjectFunction => "function",
                K::ObjectProcedure => "procedure",
                K::ObjectRoutine => "routine",
                K::ObjectAggregate => "aggregate",
                _ => "operator",
            };
            return routine(s, noun, of);
        }
        K::ObjectCollation => "collation",
        K::ObjectConversion => "conversion",
        K::ObjectStatisticExt => "statistics object",
        K::ObjectTsparser => "text search parser",
        K::ObjectTsdictionary => "text search dictionary",
        K::ObjectTstemplate => "text search template",
        K::ObjectTsconfiguration => "text search configuration",
        K::ObjectCast | K::ObjectTransform => "",
        K::ObjectTrigger => "trigger",
        K::ObjectPolicy => "policy",
        K::ObjectRule => "rule",
        K::ObjectOpclass => "operator class",
        K::ObjectOpfamily => "operator family",
        _ => return unsupported(),
    };
    let Node::List(names) = object else { return unsupported() };
    match (kind, names.as_slice()) {
        (K::ObjectCast, _) => {
            let of = type_names(names);
            if let Some(text) = types(s, &of)? {
                return Ok(text);
            }
            let [from, to] = of[..] else { return unsupported() };
            let (from, to) = (type_text(s, from), type_text(s, to));
            Ok(missing(&format!("cast from type {from} to type {to}")))
        }
        (K::ObjectTransform, [Node::TypeName(of), language]) => {
            if let Some(text) = types(s, &[of])? {
                return Ok(text);
            }
            let (of, language) = (type_text(s, of), language.as_string().unwrap_or_default());
            Ok(missing(&format!("transform for type {of} language \"{language}\"")))
        }
        (K::ObjectTrigger | K::ObjectPolicy | K::ObjectRule, [table @ .., name]) => {
            if let Some(text) = relation(s, table)? {
                return Ok(text);
            }
            let name = name.as_string().unwrap_or_default();
            let table = name_list_to_string(table);
            Ok(missing(&format!("{noun} \"{name}\" for relation \"{table}\"")))
        }
        (K::ObjectOpclass | K::ObjectOpfamily, [method, name @ ..]) => {
            if let Some(text) = schema(s, name)? {
                return Ok(text);
            }
            let name = name_list_to_string(name);
            let method = method.as_string().unwrap_or_default();
            Ok(format!("{noun} \"{name}\" does not exist for access method \"{method}\", skipping"))
        }
        _ => match schema(s, names)? {
            Some(text) => Ok(text),
            None => Ok(missing(&format!("{noun} \"{}\"", name_list_to_string(names)))),
        },
    }
}
