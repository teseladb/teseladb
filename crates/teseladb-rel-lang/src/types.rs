//! What the languages ask of types and names. The texts and the searches are of the functions of other crates, called by
//! their identifier. The types of a function that is only checked are translated from
//! src/backend/utils/cache/funccache.c of the reference (see NOTICE).

use teseladb_rel_catalog::namespace::{Lookup, range_var, range_var_relid};
use teseladb_rel_core::array::Array;
use teseladb_rel_core::functions as f;
use teseladb_rel_core::ids::{pg_proc, pg_type};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::result_type::resolve_argument_types;
pub use teseladb_rel_core::result_type::{base_type, element_type, is_polymorphic};
use teseladb_rel_core::{Datum, Oid, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::Node;

/// The name of a type as the errors write it.
pub fn format_type(s: &mut Session, oid: Oid) -> SqlResult<String> {
    let name = s.call(f::F_FORMAT_TYPE, Oid::INVALID, &[Some(oid.into()), None])?;
    name.ok_or_else(|| SqlError::internal("a type has no name"))?.as_str().map(str::to_owned)
}

/// The name of a type with its modifier.
pub fn format_type_with(s: &mut Session, oid: Oid, type_mod: i32) -> SqlResult<String> {
    let args = [Some(oid.into()), Some(type_mod.into())];
    let name = s.call(f::F_FORMAT_TYPE, Oid::INVALID, &args)?;
    name.ok_or_else(|| SqlError::internal("a type has no name"))?.as_str().map(str::to_owned)
}

/// The name of a function with its arguments.
pub fn signature(s: &mut Session, function: Oid) -> SqlResult<String> {
    let name = s.call(f::F_REGPROCEDUREOUT, Oid::INVALID, &[Some(function.into())])?;
    name.ok_or_else(|| SqlError::internal("a function has no name"))?.as_str().map(str::to_owned)
}

/// A name between quotes if it needs them.
pub fn quote_identifier(s: &mut Session, name: &str) -> SqlResult<String> {
    let quoted = s.call(f::F_QUOTE_IDENT, Oid::INVALID, &[Some(name.into())])?;
    quoted.ok_or_else(|| SqlError::internal("a name has no text"))?.as_str().map(str::to_owned)
}

/// A name of several parts, always between quotes, for the functions that look it up.
pub fn quoted(names: &[String]) -> String {
    let parts: Vec<_> = names.iter().map(|n| format!("\"{}\"", n.replace('"', "\"\""))).collect();
    parts.join(".")
}

fn find(s: &mut Session, function: Oid, text: &str) -> SqlResult<Oid> {
    let found = s.call(function, Oid::INVALID, &[Some(text.into())])?;
    found.ok_or_else(|| SqlError::internal("a name was not found"))?.as_oid()
}

/// The relation of a name; an error if there is none.
pub fn relation_named(s: &mut Session, names: &[String]) -> SqlResult<Oid> {
    let names: Vec<Node> = names.iter().map(|n| Node::String(n.clone())).collect();
    range_var_relid(s, &range_var(&names)?, Lookup::default(), None)
}

/// The collation of a name; an error if there is none.
pub fn collation_named(s: &mut Session, names: &[String]) -> SqlResult<Oid> {
    find(s, f::F_REGCOLLATIONIN, &quoted(names))
}

/// The type a text names, and its modifier.
pub fn type_named(s: &mut Session, text: &str) -> SqlResult<(Oid, i32)> {
    let oid = find(s, f::F_REGTYPEIN, text)?;
    let type_mod = s.call(f::F_TO_REGTYPEMOD, Oid::INVALID, &[Some(text.into())])?;
    Ok((oid, type_mod.map_or(Ok(-1), |t| t.as_i32())?))
}

/// Whether the values of a type are rows.
pub fn is_row_type(s: &mut Session, oid: Oid) -> SqlResult<bool> {
    if oid == pg_type::RECORDOID {
        return Ok(true);
    }
    let info = s.type_info(oid)?;
    match info.kind {
        pg_type::TYPTYPE_COMPOSITE => Ok(true),
        pg_type::TYPTYPE_DOMAIN => is_row_type(s, info.base),
        _ => Ok(false),
    }
}

/// The arguments of a function as `pg_proc` has them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Arguments {
    /// The types, those of the results too.
    pub types: Vec<Oid>,
    /// The modes, `PROARGMODE_*`, one for each type.
    pub modes: Vec<u8>,
    /// The names, empty for an argument without one.
    pub names: Vec<String>,
}

/// The values of a vector or array column of a catalog.
pub fn array_column(row: &Row, column: i16, element: Oid) -> SqlResult<Option<Vec<Datum>>> {
    let Some(value) = row.get(column) else { return Ok(None) };
    let layout = ElementLayout::builtin(element)
        .ok_or_else(|| SqlError::internal("the layout of a type of the catalogs is missing"))?;
    let array = Array::from_datum(value, layout)?;
    Ok(Some(array.values.into_iter().flatten().collect()))
}

impl Arguments {
    /// The ones of a row of `pg_proc`.
    pub fn of(row: &Row) -> SqlResult<Arguments> {
        let types = match array_column(row, pg_proc::PROALLARGTYPES, pg_type::OIDOID)? {
            Some(types) => types,
            None => array_column(row, pg_proc::PROARGTYPES, pg_type::OIDOID)?.unwrap_or_default(),
        };
        let types: Vec<Oid> = types.iter().map(Datum::as_oid).collect::<SqlResult<_>>()?;
        let modes = match array_column(row, pg_proc::PROARGMODES, pg_type::CHAROID)? {
            Some(modes) => modes.iter().map(Datum::as_char).collect::<SqlResult<_>>()?,
            None => vec![pg_proc::PROARGMODE_IN; types.len()],
        };
        let names = array_column(row, pg_proc::PROARGNAMES, pg_type::TEXTOID)?;
        let mut names: Vec<String> = names
            .unwrap_or_default()
            .iter()
            .map(|n| n.as_str().map(str::to_owned))
            .collect::<SqlResult<_>>()?;
        names.resize(types.len(), String::new());
        Ok(Arguments { types, modes, names })
    }

    /// Whether the argument is given by the caller.
    pub fn is_input(&self, i: usize) -> bool {
        !matches!(self.modes[i], pg_proc::PROARGMODE_OUT | pg_proc::PROARGMODE_TABLE)
    }

    /// Whether the argument is a result.
    pub fn is_output(&self, i: usize) -> bool {
        use pg_proc::{PROARGMODE_INOUT, PROARGMODE_OUT, PROARGMODE_TABLE};
        matches!(self.modes[i], PROARGMODE_OUT | PROARGMODE_INOUT | PROARGMODE_TABLE)
    }
}

/// The type a polymorphic one stands for when a function is only checked.
pub fn stand_in(oid: Oid) -> Oid {
    use pg_type as t;
    match oid {
        t::ANYELEMENTOID
        | t::ANYNONARRAYOID
        | t::ANYENUMOID
        | t::ANYCOMPATIBLEOID
        | t::ANYCOMPATIBLENONARRAYOID => t::INT4OID,
        t::ANYARRAYOID | t::ANYCOMPATIBLEARRAYOID => t::INT4ARRAYOID,
        t::ANYRANGEOID | t::ANYCOMPATIBLERANGEOID => t::INT4RANGEOID,
        t::ANYMULTIRANGEOID | t::ANYCOMPATIBLEMULTIRANGEOID => t::INT4MULTIRANGEOID,
        other => other,
    }
}

/// Puts the types of a call in the place of the polymorphic ones. `given` are the types of the arguments of the call, those
/// of the results not counted. `None` when the call does not say one.
pub fn resolve(
    s: &mut Session,
    arguments: &Arguments,
    given: &[Oid],
) -> SqlResult<Option<Vec<Oid>>> {
    let mut types = arguments.types.clone();
    let known = resolve_argument_types(s, &mut types, Some(&arguments.modes), given)?;
    Ok(known.then_some(types))
}

/// The error of a type that cannot be known.
#[cold]
pub fn undetermined(what: &str, function: &str) -> SqlError {
    SqlError::new(
        states::FEATURE_NOT_SUPPORTED,
        format!("could not determine actual {what} type for polymorphic function \"{function}\""),
    )
}

#[cfg(test)]
mod tests {
    use teseladb_rel_testkit::Kit;

    use super::*;
    use pg_type as t;

    fn arguments(types: &[(Oid, u8)]) -> Arguments {
        Arguments {
            types: types.iter().map(|a| a.0).collect(),
            modes: types.iter().map(|a| a.1).collect(),
            names: vec![String::new(); types.len()],
        }
    }

    #[test]
    fn the_results_follow_the_arguments() {
        let mut kit = Kit::new(&[]);
        let (i, o) = (pg_proc::PROARGMODE_IN, pg_proc::PROARGMODE_OUT);
        let s = &mut kit.session;
        let of = arguments(&[(t::ANYELEMENTOID, i), (t::ANYARRAYOID, o), (t::TEXTOID, i)]);
        let found = resolve(s, &of, &[t::INT4OID, t::TEXTOID]).unwrap();
        assert_eq!(found, Some(vec![t::INT4OID, t::INT4ARRAYOID, t::TEXTOID]));
        let of = arguments(&[(t::ANYCOMPATIBLEARRAYOID, i), (t::ANYCOMPATIBLEOID, o)]);
        let found = resolve(s, &of, &[t::TEXTARRAYOID]).unwrap();
        assert_eq!(found, Some(vec![t::TEXTARRAYOID, t::TEXTOID]));
        let of = arguments(&[(t::ANYRANGEOID, i), (t::ANYMULTIRANGEOID, o), (t::ANYELEMENTOID, o)]);
        let found = resolve(s, &of, &[t::INT4RANGEOID]).unwrap();
        assert_eq!(found, Some(vec![t::INT4RANGEOID, t::INT4MULTIRANGEOID, t::INT4OID]));
        let of = arguments(&[(t::ANYELEMENTOID, i), (t::ANYARRAYOID, o)]);
        assert_eq!(resolve(s, &of, &[Oid::INVALID]).unwrap(), None);
    }
}
