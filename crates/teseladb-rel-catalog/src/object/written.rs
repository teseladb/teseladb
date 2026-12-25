//! Translated from `pg_get_object_address` of catalog/objectaddress.c of the reference (see NOTICE).

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{Datum, FnCall, Session, SqlError, SqlResult, states};
use teseladb_rel_core::{array::Array, relation::ElementLayout};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{Node, ObjectType, ObjectWithArgs, TypeName};

use super::{Search, object_address};
use crate::describe::functions::composite;

/// The types of objects as `pg_identify_object` writes them. Those without a kind cannot be found by their names.
const TYPES: &[(&str, Option<ObjectType>)] = &[
    ("table", Some(ObjectType::ObjectTable)),
    ("index", Some(ObjectType::ObjectIndex)),
    ("sequence", Some(ObjectType::ObjectSequence)),
    ("toast table", None),
    ("view", Some(ObjectType::ObjectView)),
    ("materialized view", Some(ObjectType::ObjectMatview)),
    ("composite type", None),
    ("foreign table", Some(ObjectType::ObjectForeignTable)),
    ("table column", Some(ObjectType::ObjectColumn)),
    ("index column", None),
    ("sequence column", None),
    ("toast table column", None),
    ("view column", None),
    ("materialized view column", None),
    ("composite type column", None),
    ("foreign table column", Some(ObjectType::ObjectColumn)),
    ("aggregate", Some(ObjectType::ObjectAggregate)),
    ("function", Some(ObjectType::ObjectFunction)),
    ("procedure", Some(ObjectType::ObjectProcedure)),
    ("type", Some(ObjectType::ObjectType)),
    ("cast", Some(ObjectType::ObjectCast)),
    ("collation", Some(ObjectType::ObjectCollation)),
    ("table constraint", Some(ObjectType::ObjectTabconstraint)),
    ("domain constraint", Some(ObjectType::ObjectDomconstraint)),
    ("conversion", Some(ObjectType::ObjectConversion)),
    ("default value", Some(ObjectType::ObjectDefault)),
    ("language", Some(ObjectType::ObjectLanguage)),
    ("large object", Some(ObjectType::ObjectLargeobject)),
    ("operator", Some(ObjectType::ObjectOperator)),
    ("operator class", Some(ObjectType::ObjectOpclass)),
    ("operator family", Some(ObjectType::ObjectOpfamily)),
    ("access method", Some(ObjectType::ObjectAccessMethod)),
    ("operator of access method", Some(ObjectType::ObjectAmop)),
    ("function of access method", Some(ObjectType::ObjectAmproc)),
    ("rule", Some(ObjectType::ObjectRule)),
    ("trigger", Some(ObjectType::ObjectTrigger)),
    ("schema", Some(ObjectType::ObjectSchema)),
    ("text search parser", Some(ObjectType::ObjectTsparser)),
    ("text search dictionary", Some(ObjectType::ObjectTsdictionary)),
    ("text search template", Some(ObjectType::ObjectTstemplate)),
    ("text search configuration", Some(ObjectType::ObjectTsconfiguration)),
    ("role", Some(ObjectType::ObjectRole)),
    ("role membership", None),
    ("database", Some(ObjectType::ObjectDatabase)),
    ("tablespace", Some(ObjectType::ObjectTablespace)),
    ("foreign-data wrapper", Some(ObjectType::ObjectFdw)),
    ("server", Some(ObjectType::ObjectForeignServer)),
    ("user mapping", Some(ObjectType::ObjectUserMapping)),
    ("default acl", Some(ObjectType::ObjectDefacl)),
    ("extension", Some(ObjectType::ObjectExtension)),
    ("event trigger", Some(ObjectType::ObjectEventTrigger)),
    ("parameter ACL", Some(ObjectType::ObjectParameterAcl)),
    ("policy", Some(ObjectType::ObjectPolicy)),
    ("publication", Some(ObjectType::ObjectPublication)),
    ("publication namespace", Some(ObjectType::ObjectPublicationNamespace)),
    ("publication relation", Some(ObjectType::ObjectPublicationRel)),
    ("publication excluded relation", Some(ObjectType::ObjectPublicationExcludedRel)),
    ("subscription", Some(ObjectType::ObjectSubscription)),
    ("transform", Some(ObjectType::ObjectTransform)),
    ("statistics object", Some(ObjectType::ObjectStatisticExt)),
];

fn invalid(text: impl Into<String>) -> SqlError {
    SqlError::new(states::INVALID_PARAMETER_VALUE, text)
}

fn length(list: &str, how: &str, count: usize) -> SqlError {
    invalid(format!("{list} list length must be {how} {count}"))
}

fn texts(value: &Datum) -> SqlResult<Vec<Option<String>>> {
    let layout = ElementLayout::builtin(pg_type::TEXTOID)
        .ok_or_else(|| SqlError::internal("the type text has no layout"))?;
    let values = Array::from_datum(value, layout)?.values;
    values.iter().map(|v| v.as_ref().map(|v| v.as_str().map(str::to_owned)).transpose()).collect()
}

fn strings(values: Vec<Option<String>>) -> SqlResult<Vec<Node>> {
    let nulls = || invalid("name or argument lists may not contain nulls");
    values.into_iter().map(|v| v.map(Node::String).ok_or_else(nulls)).collect()
}

fn type_name(s: &mut Session, text: &Node) -> SqlResult<Box<TypeName>> {
    let parse = s.slot::<Pipeline>().parse_type;
    parse(s, text.as_string().unwrap_or_default()).map(Box::new)
}

/// The tree a command would have for this object.
fn tree(s: &mut Session, kind: ObjectType, names: &Datum, args: &Datum) -> SqlResult<Node> {
    use ObjectType as K;
    let names = texts(names)?;
    let args = texts(args)?;
    let single = |names: &[Option<String>]| {
        if names.len() == 1 { Ok(()) } else { Err(length("name", "exactly", 1)) }
    };
    if kind == K::ObjectLargeobject {
        single(&names)?;
        let number = names.into_iter().next().flatten();
        return number.map(Node::Float).ok_or_else(|| invalid("large object OID may not be null"));
    }
    let by_type = matches!(
        kind,
        K::ObjectType
            | K::ObjectDomain
            | K::ObjectCast
            | K::ObjectTransform
            | K::ObjectDomconstraint
    );
    if by_type {
        single(&names)?;
    }
    let mut names = strings(names)?;
    let first = if by_type { Some(Node::TypeName(type_name(s, &names[0])?)) } else { None };
    if names.is_empty() {
        return Err(length("name", "at least", 1));
    }
    let typed = matches!(
        kind,
        K::ObjectAggregate
            | K::ObjectFunction
            | K::ObjectProcedure
            | K::ObjectRoutine
            | K::ObjectOperator
            | K::ObjectCast
            | K::ObjectAmop
            | K::ObjectAmproc
    );
    let mut args = strings(args)?;
    if typed {
        for arg in &mut args {
            *arg = Node::TypeName(type_name(s, arg)?);
        }
    }
    match kind {
        K::ObjectPublicationNamespace | K::ObjectUserMapping if names.len() != 1 => {
            return Err(length("name", "exactly", 1));
        }
        K::ObjectPublicationNamespace
        | K::ObjectUserMapping
        | K::ObjectDomconstraint
        | K::ObjectCast
        | K::ObjectPublicationRel
        | K::ObjectPublicationExcludedRel
        | K::ObjectDefacl
        | K::ObjectTransform
            if args.len() != 1 =>
        {
            return Err(length("argument", "exactly", 1));
        }
        K::ObjectOpfamily | K::ObjectOpclass if names.len() < 2 => {
            return Err(length("name", "at least", 2));
        }
        K::ObjectAmop | K::ObjectAmproc if names.len() < 3 => {
            return Err(length("name", "at least", 3));
        }
        K::ObjectAmop | K::ObjectAmproc | K::ObjectOperator if args.len() != 2 => {
            return Err(length("argument", "exactly", 2));
        }
        _ => {}
    }
    Ok(match kind {
        K::ObjectType | K::ObjectDomain => first.unwrap_or_default(),
        K::ObjectCast | K::ObjectDomconstraint | K::ObjectTransform => {
            Node::List(first.into_iter().chain(args).collect())
        }
        K::ObjectPublicationRel | K::ObjectPublicationExcludedRel => {
            Node::List(vec![Node::List(names), args.remove(0)])
        }
        K::ObjectPublicationNamespace | K::ObjectUserMapping => {
            Node::List(vec![names.remove(0), args.remove(0)])
        }
        K::ObjectDefacl => Node::List([args, names].concat()),
        K::ObjectAmop | K::ObjectAmproc => Node::List(vec![Node::List(names), Node::List(args)]),
        K::ObjectAggregate
        | K::ObjectFunction
        | K::ObjectProcedure
        | K::ObjectRoutine
        | K::ObjectOperator => {
            let of = ObjectWithArgs { objname: names, objargs: args, ..ObjectWithArgs::default() };
            Node::ObjectWithArgs(Box::new(of))
        }
        K::ObjectRole => one(names)?,
        _ => match super::names::catalog_of(kind) {
            Some((_, false)) => one(names)?,
            _ => Node::List(names),
        },
    })
}

fn one(mut names: Vec<Node>) -> SqlResult<Node> {
    if names.len() == 1 { Ok(names.remove(0)) } else { Err(length("name", "exactly", 1)) }
}

pub(crate) fn get_object_address(s: &mut Session, call: &mut FnCall) -> SqlResult<Option<Datum>> {
    let written = call.arg_str(0)?;
    let kind = TYPES.iter().find(|(name, _)| *name == written);
    let (_, kind) =
        kind.ok_or_else(|| invalid(format!("unrecognized object type \"{written}\"")))?;
    let kind = kind.ok_or_else(|| invalid(format!("unsupported object type \"{written}\"")))?;
    let object = tree(s, kind, call.arg(1)?, call.arg(2)?)?;
    let found = object_address(s, kind, &object, Search { lock: 1, missing_ok: false })?.address;
    let columns =
        [("classid", pg_type::OIDOID), ("objid", pg_type::OIDOID), ("objsubid", pg_type::INT4OID)];
    let values =
        vec![Some(found.catalog.into()), Some(found.object.into()), Some(found.sub.into())];
    composite(s, &columns, values).map(Some)
}
