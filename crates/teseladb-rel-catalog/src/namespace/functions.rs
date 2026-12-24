//! The functions and the operators a name can stand for.

use std::cmp::Ordering;

use teseladb_rel_core::ids::pg_proc::{PROARGMODE_IN, PROARGMODE_INOUT, PROARGMODE_VARIADIC};
use teseladb_rel_core::{CacheId, Oid, Session, SqlResult};
use teseladb_rel_nodes::Node;

use super::{QualifiedName, is_temp_namespace, lookup_explicit_namespace, path, qualified_name};
use crate::forms::{Form, PgOperator, PgProc};
use crate::lsyscache::get_oid;

/// The name has a schema.
pub const FGC_SCHEMA_GIVEN: u32 = 0x0001;
/// And that schema exists.
pub const FGC_SCHEMA_EXISTS: u32 = 0x0002;
/// There is something with that name.
pub const FGC_NAME_EXISTS: u32 = 0x0004;
/// And it is in the schema, or in the path.
pub const FGC_NAME_VISIBLE: u32 = 0x0008;
/// One takes that number of arguments.
pub const FGC_ARGCOUNT_MATCH: u32 = 0x0010;
/// One has all the names of the arguments.
pub const FGC_ARGNAMES_MATCH: u32 = 0x0020;
/// And none is of an argument given by its place.
pub const FGC_ARGNAMES_NONDUP: u32 = 0x0040;
/// And no argument is missing.
pub const FGC_ARGNAMES_ALL: u32 = 0x0080;
/// The names of the arguments are well used.
pub const FGC_ARGNAMES_VALID: u32 = 0x0100;
/// The names of the arguments do not go with any number of them.
pub const FGC_VARIADIC_FAIL: u32 = 0x0200;

/// What a name can stand for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    /// The place of its schema in the path.
    pub path_position: usize,
    /// The function or the operator; the invalid identifier when several are as good.
    pub oid: Oid,
    /// How many arguments it is declared with.
    pub nominal: usize,
    /// How many of `args` are of the argument that stands for any number.
    pub variadic: usize,
    /// How many of `args` take their default value.
    pub defaults: usize,
    /// The place in the declaration of each argument of the call, when they have names.
    pub numbers: Option<Vec<usize>>,
    /// The types of the arguments in the order of the call.
    pub args: Vec<Oid>,
}

/// The candidates and how far the search went, for the message when there is none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Candidates {
    /// What the name can stand for.
    pub list: Vec<Candidate>,
    /// The `FGC_` bits.
    pub flags: u32,
}

/// Which functions are looked for.
#[derive(Clone, Copy, Debug, Default)]
pub struct FunctionSearch<'a> {
    /// How many arguments the call has; `None` for any number.
    pub nargs: Option<usize>,
    /// The names of the last ones.
    pub names: &'a [String],
    /// Whether the argument that stands for any number is spread.
    pub expand_variadic: bool,
    /// Whether the arguments with a default value can be missing.
    pub expand_defaults: bool,
    /// Whether the arguments of output count.
    pub include_out: bool,
    /// Whether it is no error that the schema does not exist.
    pub missing_ok: bool,
}

/// The schema of a name, if it was written; not valid if it does not exist.
fn schema_of(
    s: &mut Session,
    name: &QualifiedName,
    missing_ok: bool,
    flags: &mut u32,
) -> SqlResult<Option<Oid>> {
    let Some(schema) = &name.schema else { return Ok(None) };
    *flags |= FGC_SCHEMA_GIVEN;
    let schema = lookup_explicit_namespace(s, schema, missing_ok)?;
    if schema.is_valid() {
        *flags |= FGC_SCHEMA_EXISTS;
    }
    Ok(Some(schema))
}

/// The place in the path of the schema of a candidate, or `None` if it does not count.
fn position(s: &mut Session, schema: Option<Oid>, path: &[Oid], of: Oid) -> Option<usize> {
    match schema {
        Some(schema) => (schema == of).then_some(0),
        None if is_temp_namespace(s, of) => None,
        None => path.iter().position(|n| *n == of),
    }
}

/// The functions a name can stand for in a call.
pub fn function_candidates(
    s: &mut Session,
    names: &[Node],
    search: FunctionSearch<'_>,
) -> SqlResult<Candidates> {
    let name = qualified_name(s, names)?;
    let mut out = Candidates::default();
    let schema = schema_of(s, &name, search.missing_ok, &mut out.flags)?;
    if schema.is_some_and(|n| !n.is_valid()) {
        return Ok(out);
    }
    let path = path::active(s)?;
    // Whether two of the same schema can take the same call.
    let mut special = false;
    let rows = s.catalog().list(s, CacheId::Procnameargsnsp, &[name.name.as_str().into()])?;
    for row in rows {
        out.flags |= FGC_NAME_EXISTS;
        let proc = PgProc::of(&row)?;
        let Some(place) = position(s, schema, &path.schemas, proc.pronamespace) else { continue };
        out.flags |= FGC_NAME_VISIBLE;
        let found = candidate(&proc, place, search, &mut out.flags, &mut special);
        let Some(found) = found else { continue };
        if special || schema.is_none() {
            add(&mut out.list, found);
        } else {
            out.list.push(found);
        }
    }
    // The reference puts each one before the others.
    out.list.reverse();
    Ok(out)
}

/// How a function takes a call, if it does.
fn candidate(
    proc: &PgProc,
    path_position: usize,
    search: FunctionSearch<'_>,
    flags: &mut u32,
    special: &mut bool,
) -> Option<Candidate> {
    let types = match &proc.proallargtypes {
        Some(all) if search.include_out => all.clone(),
        _ => proc.proargtypes.0.clone(),
    };
    let declared = types.len();
    let given = search.nargs.unwrap_or(declared);
    let missing = declared.saturating_sub(given);
    let with_defaults = missing > 0 && search.expand_defaults;
    if with_defaults && missing > usize::try_from(proc.pronargdefaults).unwrap_or(0) {
        return None;
    }
    let spread = search.expand_variadic && proc.provariadic.is_valid();
    let variadic = spread && search.names.is_empty() && declared <= given;
    if declared != given && !variadic && !with_defaults {
        return None;
    }
    *flags |= FGC_ARGCOUNT_MATCH;
    let mut numbers = None;
    if !search.names.is_empty() {
        numbers = Some(match_named(proc, given, search, declared, flags)?);
        if spread {
            *flags |= FGC_VARIADIC_FAIL;
            return None;
        }
        *flags |= FGC_ARGNAMES_VALID;
    }
    *special |= variadic || with_defaults || numbers.is_some();
    let mut args: Vec<Oid> = match &numbers {
        Some(numbers) => numbers.iter().map(|n| types[*n]).collect(),
        None => types,
    };
    let total = declared.max(given);
    if variadic {
        args.truncate(declared.saturating_sub(1));
        args.resize(total, proc.provariadic);
    }
    Some(Candidate {
        path_position,
        oid: proc.oid,
        nominal: declared,
        variadic: if variadic { total + 1 - declared } else { 0 },
        defaults: if with_defaults { missing } else { 0 },
        numbers,
        args,
    })
}

/// Adds a candidate, unless one that takes the same call goes before: the one of the first schema of the path, and there
/// the one that does not stand for any number of arguments. Between two as good none is taken.
fn add(list: &mut Vec<Candidate>, new: Candidate) {
    let given = |c: &Candidate| c.args.len() - c.defaults;
    let count = given(&new);
    let same = |c: &Candidate| given(c) == count && c.args[..count] == new.args[..count];
    let Some(old) = list.iter().rposition(same) else {
        list.push(new);
        return;
    };
    let rank = |c: &Candidate| (c.path_position, c.variadic > 0);
    match rank(&new).cmp(&rank(&list[old])) {
        Ordering::Greater => {}
        Ordering::Less => {
            list.remove(old);
            list.push(new);
        }
        Ordering::Equal => list[old].oid = Oid::INVALID,
    }
}

/// The place in the declaration of each argument of a call with names, those with their default value at the end.
fn match_named(
    proc: &PgProc,
    given: usize,
    search: FunctionSearch<'_>,
    declared: usize,
    flags: &mut u32,
) -> Option<Vec<usize>> {
    let positional = given.checked_sub(search.names.len())?;
    let names = proc.proargnames.as_ref()?;
    let modes = proc.proargmodes.as_ref();
    let is_input = |i: usize| {
        search.include_out
            || modes
                .and_then(|m| m.get(i))
                .is_none_or(|m| [PROARGMODE_IN, PROARGMODE_INOUT, PROARGMODE_VARIADIC].contains(m))
    };
    let inputs: Vec<&String> =
        names.iter().enumerate().filter(|(i, _)| is_input(*i)).map(|(_, n)| n).collect();
    let mut numbers: Vec<usize> = (0..positional).collect();
    let mut twice = false;
    for name in search.names {
        let place = inputs.iter().position(|n| *n == name).filter(|p| *p < declared)?;
        twice |= numbers.contains(&place);
        numbers.push(place);
    }
    *flags |= FGC_ARGNAMES_MATCH;
    if twice {
        return None;
    }
    *flags |= FGC_ARGNAMES_NONDUP;
    let defaults = usize::try_from(proc.pronargdefaults).unwrap_or(0);
    let left: Vec<usize> = (positional..declared).filter(|p| !numbers.contains(p)).collect();
    if left.iter().any(|p| *p < declared.saturating_sub(defaults)) {
        return None;
    }
    numbers.extend(left);
    *flags |= FGC_ARGNAMES_ALL;
    Some(numbers)
}

/// The operator of a name that takes exactly these types, or the invalid identifier. The left one is not valid for an
/// operator of one operand.
pub fn operator_by_types(s: &mut Session, names: &[Node], left: Oid, right: Oid) -> SqlResult<Oid> {
    let name = qualified_name(s, names)?;
    let schemas = match &name.schema {
        Some(schema) => vec![lookup_explicit_namespace(s, schema, true)?],
        None => path::active(s)?.schemas.clone(),
    };
    for schema in schemas {
        if !schema.is_valid() || (name.schema.is_none() && is_temp_namespace(s, schema)) {
            continue;
        }
        let keys = [name.name.as_str().into(), left.into(), right.into(), schema.into()];
        let oid = get_oid(s, CacheId::Opernamensp, &keys)?;
        if oid.is_valid() {
            return Ok(oid);
        }
    }
    Ok(Oid::INVALID)
}

/// The operators a name can stand for; `kind` is `oprkind`, or 0 for any.
pub fn operator_candidates(
    s: &mut Session,
    names: &[Node],
    kind: u8,
    missing_ok: bool,
) -> SqlResult<Candidates> {
    let name = qualified_name(s, names)?;
    let mut out = Candidates::default();
    let schema = schema_of(s, &name, missing_ok, &mut out.flags)?;
    if schema.is_some_and(|n| !n.is_valid()) {
        return Ok(out);
    }
    let path = path::active(s)?;
    for row in s.catalog().list(s, CacheId::Opernamensp, &[name.name.as_str().into()])? {
        let op = PgOperator::of(&row)?;
        if kind != 0 && op.oprkind != kind {
            continue;
        }
        out.flags |= FGC_NAME_EXISTS;
        let Some(path_position) = position(s, schema, &path.schemas, op.oprnamespace) else {
            continue;
        };
        out.flags |= FGC_NAME_VISIBLE;
        let args = vec![op.oprleft, op.oprright];
        match out.list.iter_mut().find(|c| c.args == args) {
            Some(old) if old.path_position > path_position => {
                (old.path_position, old.oid) = (path_position, op.oid);
            }
            Some(_) => {}
            None => out.list.push(Candidate {
                path_position,
                oid: op.oid,
                nominal: 2,
                variadic: 0,
                defaults: 0,
                numbers: None,
                args,
            }),
        }
    }
    out.list.reverse();
    Ok(out)
}
