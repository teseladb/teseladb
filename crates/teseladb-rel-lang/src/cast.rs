//! Translated from src/pl/plpgsql/src/pl_exec.c of the reference (see NOTICE): the values of a type given as those of
//! another, as an assignment of the procedural language does.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type::{INTERNALOID, RECORDOID, TEXTOID, UNKNOWNOID, VARCHAROID};
use teseladb_rel_core::{Datum, HashMap, Oid, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::Coercer;
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{CoerceToDomain, CoerceViaIO, CoercionContext, CoercionForm, Node, Var};

use crate::types;

/// A value with its type.
#[derive(Clone, Debug, PartialEq)]
pub struct Val {
    /// The value.
    pub value: Option<Datum>,
    /// Its type.
    pub type_oid: Oid,
    /// The modifier of its type.
    pub type_mod: i32,
}

impl Val {
    /// A value of a type without a modifier.
    pub fn new(value: Option<Datum>, type_oid: Oid) -> Val {
        Val { value, type_oid, type_mod: -1 }
    }

    /// A null whose type is not known.
    pub fn null() -> Val {
        Val::new(None, UNKNOWNOID)
    }
}

type Key = (Oid, i32, Oid, i32);

/// The expressions of the conversions used in the session; `None` for one that changes nothing.
#[derive(Default)]
struct Casts {
    version: u64,
    known: HashMap<Key, Option<Rc<Node>>>,
}

/// The value a conversion starts from: the only column of a row.
pub fn argument(s: &mut Session, type_oid: Oid, type_mod: i32) -> SqlResult<Node> {
    let varcollid = s.type_info(type_oid)?.collation;
    let var = Var {
        varno: 1,
        varattno: 1,
        vartype: type_oid,
        vartypmod: type_mod,
        varcollid,
        ..Var::default()
    };
    Ok(Node::Var(Box::new(var)))
}

fn build(s: &mut Session, (from, from_mod, to, to_mod): Key) -> SqlResult<Option<Rc<Node>>> {
    let coercer = s.slot::<Coercer>().0;
    let source = argument(s, from, from_mod)?;
    // A `record` has no conversion of its own, and the text of an unknown value is read by the type it goes to.
    let found = if matches!(from, UNKNOWNOID | RECORDOID) {
        None
    } else {
        coercer(s, source.clone(), from, (to, to_mod), CoercionContext::CoercionPlpgsql)?
    };
    let node = match found {
        Some(node) => node,
        None => {
            if from == INTERNALOID || to == INTERNALOID {
                let (from, to) = (types::format_type(s, from)?, types::format_type(s, to)?);
                let message = format!("cannot cast type {from} to {to}");
                return Err(SqlError::new(states::CANNOT_COERCE, message));
            }
            let through_text = Node::CoerceViaIO(Box::new(CoerceViaIO {
                arg: Some(source.clone()),
                resulttype: to,
                resultcollid: Oid::INVALID,
                coerceformat: CoercionForm::CoerceImplicitCast,
                location: -1,
            }));
            if to_mod == -1 {
                through_text
            } else {
                let context = CoercionContext::CoercionAssignment;
                coercer(s, through_text.clone(), to, (to, to_mod), context)?.unwrap_or(through_text)
            }
        }
    };
    let nothing = match &node {
        Node::RelabelType(r) => r.arg.as_ref() == Some(&source),
        node => *node == source,
    };
    Ok((!nothing).then(|| Rc::new(node)))
}

/// A value as one of another type.
pub fn cast(s: &mut Session, val: Val, to: Oid, to_mod: i32) -> SqlResult<Option<Datum>> {
    if val.type_oid == to && (val.type_mod == to_mod || to_mod == -1) {
        return Ok(val.value);
    }
    // The text of an unknown value has the bytes of a `text`.
    if val.type_oid == UNKNOWNOID && matches!(to, TEXTOID | VARCHAROID) && to_mod == -1 {
        return Ok(val.value);
    }
    let version = s.catalog().version(s);
    let key = (val.type_oid, val.type_mod, to, to_mod);
    let casts = s.slot::<Casts>();
    if casts.version != version {
        *casts = Casts { version, known: HashMap::default() };
    }
    let node = match casts.known.get(&key) {
        Some(node) => node.clone(),
        None => {
            let node = build(s, key)?;
            s.slot::<Casts>().known.insert(key, node.clone());
            node
        }
    };
    let Some(node) = node else { return Ok(val.value) };
    let evaluate = s.slot::<Pipeline>().evaluate;
    evaluate(s, &node, &Row(vec![val.value]))
}

/// Fails if a value, already of the type under a domain, is not one of the domain.
pub fn check_domain(s: &mut Session, value: Option<Datum>, domain: Oid) -> SqlResult<()> {
    let base = types::base_type(s, domain)?;
    let node = Node::CoerceToDomain(Box::new(CoerceToDomain {
        arg: Some(argument(s, base, -1)?),
        resulttype: domain,
        resulttypmod: -1,
        resultcollid: s.type_info(domain)?.collation,
        coercionformat: CoercionForm::CoerceImplicitCast,
        location: -1,
    }));
    let evaluate = s.slot::<Pipeline>().evaluate;
    evaluate(s, &node, &Row(vec![value])).map(|_| ())
}

/// The text of a value, as its type writes it.
pub fn text_of(s: &mut Session, value: &Datum, type_oid: Oid) -> SqlResult<String> {
    if matches!(type_oid, TEXTOID | VARCHAROID | UNKNOWNOID) {
        return value.as_str().map(str::to_owned);
    }
    let output = s.type_info(type_oid)?.io[1];
    let text = s.call(output, Oid::INVALID, &[Some(value.clone())])?;
    text.ok_or_else(|| SqlError::internal(format!("function {output} returned NULL")))?
        .as_str()
        .map(str::to_owned)
}
