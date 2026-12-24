//! Translated from func_match_argtypes and func_select_candidate of parser/parse_func.c of the reference (see NOTICE). The
//! choice among several functions or operators of the same name.

use teseladb_rel_catalog::describe::regtypes::FUNC_MAX_ARGS;
use teseladb_rel_catalog::lsyscache::{get_base_type, get_type_category_preferred};
use teseladb_rel_catalog::namespace::Candidate;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::CoercionContext;

use crate::analyze::coerce::{ANY_CATEGORY, can_coerce_types, is_preferred_type, type_category};

const IMPLICIT: CoercionContext = CoercionContext::CoercionImplicit;

/// The error of a call with more arguments than a function can have.
pub(crate) fn too_many_arguments() -> SqlError {
    let message = format!("cannot pass more than {FUNC_MAX_ARGS} arguments to a function");
    SqlError::new(states::TOO_MANY_ARGUMENTS, message)
}

/// The candidates that take the types of the arguments, as they are or converted.
pub fn match_argument_types(
    s: &mut Session,
    given: &[Oid],
    candidates: Vec<Candidate>,
) -> SqlResult<Vec<Candidate>> {
    let mut found = Vec::new();
    for candidate in candidates {
        if can_coerce_types(s, given, &candidate.args, IMPLICIT)? {
            found.push(candidate);
        }
    }
    Ok(found)
}

/// Keeps the candidates with the most points.
fn keep_best(
    candidates: Vec<Candidate>,
    mut points: impl FnMut(&Candidate) -> SqlResult<usize>,
) -> SqlResult<Vec<Candidate>> {
    let (mut best, mut kept) = (0, Vec::new());
    for candidate in candidates {
        let own = points(&candidate)?;
        if own > best {
            best = own;
            kept.clear();
        }
        if own == best {
            kept.push(candidate);
        }
    }
    Ok(kept)
}

/// The category of an argument without a type, from what the candidates take there, and whether one takes the preferred
/// type of it. `None` when they do not agree.
fn slot(s: &mut Session, all: &[Candidate], n: usize) -> SqlResult<Option<(u8, bool)>> {
    let (mut category, mut preferred, mut conflict) = (ANY_CATEGORY, false, false);
    for candidate in all {
        let (own, own_preferred) = get_type_category_preferred(s, candidate.args[n])?;
        if category == ANY_CATEGORY || (own != category && own == t::TYPCATEGORY_STRING) {
            // A constant without a type looks like a text.
            (category, preferred) = (own, own_preferred);
        } else if own == category {
            preferred |= own_preferred;
        } else {
            conflict = true;
        }
    }
    let agreed = !conflict || category == t::TYPCATEGORY_STRING;
    Ok(agreed.then_some((category, preferred)))
}

/// The candidates that take the category of each argument without a type; all of them when none does.
fn keep_by_category(
    s: &mut Session,
    all: Vec<Candidate>,
    given: &[Oid],
) -> SqlResult<Vec<Candidate>> {
    let mut slots = Vec::new();
    for n in (0..given.len()).filter(|n| given[*n] == t::UNKNOWNOID) {
        let Some((category, preferred)) = slot(s, &all, n)? else { return Ok(all) };
        slots.push((n, category, preferred));
    }
    let mut kept = Vec::new();
    for candidate in &all {
        let mut fits = true;
        for (n, category, preferred) in &slots {
            let (own, own_preferred) = get_type_category_preferred(s, candidate.args[*n])?;
            fits &= own == *category && (own_preferred || !preferred);
        }
        if fits {
            kept.push(candidate.clone());
        }
    }
    Ok(if kept.is_empty() { all } else { kept })
}

/// The best of several candidates that take the arguments, or `None` when there is doubt. None of them takes their exact
/// types.
pub fn select_candidate(
    s: &mut Session,
    given: &[Oid],
    candidates: Vec<Candidate>,
) -> SqlResult<Option<Candidate>> {
    if given.len() > FUNC_MAX_ARGS {
        return Err(too_many_arguments());
    }
    let mut types = Vec::with_capacity(given.len());
    for oid in given {
        types.push(if *oid == t::UNKNOWNOID { *oid } else { get_base_type(s, *oid)? });
    }
    let known = |n: usize| types[n] != t::UNKNOWNOID;
    // Those that take the most arguments as they are.
    let mut left = keep_best(candidates, |c| {
        Ok((0..types.len()).filter(|n| known(*n) && c.args[*n] == types[*n]).count())
    })?;
    if left.len() == 1 {
        return Ok(left.pop());
    }
    // Those that take the most arguments as they are or as the preferred type of their category.
    let mut categories = Vec::with_capacity(types.len());
    for oid in &types {
        categories.push(type_category(s, *oid)?);
    }
    left = keep_best(left, |c| {
        let mut points = 0;
        for n in (0..types.len()).filter(|n| known(*n)) {
            if c.args[n] == types[n] || is_preferred_type(s, categories[n], c.args[n])? {
                points += 1;
            }
        }
        Ok(points)
    })?;
    if left.len() == 1 {
        return Ok(left.pop());
    }
    if types.iter().all(|oid| *oid != t::UNKNOWNOID) {
        return Ok(None);
    }
    left = keep_by_category(s, left, &types)?;
    if left.len() == 1 {
        return Ok(left.pop());
    }
    // When the known types are all the same, the others are taken as of it.
    let mut others = types.iter().filter(|oid| **oid != t::UNKNOWNOID);
    let Some(first) = others.next() else { return Ok(None) };
    if others.any(|oid| oid != first) {
        return Ok(None);
    }
    let same = vec![*first; types.len()];
    let mut found = match_argument_types(s, &same, left)?;
    Ok(if found.len() == 1 { found.pop() } else { None })
}
