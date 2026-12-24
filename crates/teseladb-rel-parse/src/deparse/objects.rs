//! Translated from the names of the objects of utils/adt/ruleutils.c of the reference (see NOTICE): each one as it has to
//! be written for the search path of now to find it.

use teseladb_rel_catalog::forms::{Form, PgCollation, PgOpclass};
use teseladb_rel_catalog::lsyscache::{
    get_function, get_namespace_name_or_temp, get_operator, get_rel_name, get_rel_namespace,
};
use teseladb_rel_catalog::namespace::is_visible;
use teseladb_rel_catalog::typcache::default_opclass;
use teseladb_rel_core::ids::{pg_class, pg_collation, pg_opclass};
use teseladb_rel_core::quote::{quote_identifier, quote_qualified_identifier};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::Node;

use super::writer::{Writer, internal};
use crate::analyze::func::{CallShape, FuncDetail, FuncKind, function_detail};
use crate::analyze::oper::{binary_operator, prefix_operator};
use crate::analyze::state::ParseState;

/// A function and the call it is written in.
#[derive(Clone, Copy)]
pub(super) struct CalledFunction<'a> {
    pub oid: Oid,
    pub types: &'a [Oid],
    /// The names of its last arguments.
    pub names: &'a [String],
    pub variadic: bool,
    pub in_group_by: bool,
}

impl CalledFunction<'_> {
    pub fn of(oid: Oid) -> CalledFunction<'static> {
        CalledFunction { oid, types: &[], names: &[], variadic: false, in_group_by: false }
    }
}

pub(super) fn missing(what: &str, oid: Oid) -> SqlError {
    SqlError::internal(format!("cache lookup failed for {what} {oid}"))
}

/// `get_relation_name`.
pub(super) fn relation_name(s: &mut Session, oid: Oid) -> SqlResult<String> {
    get_rel_name(s, oid)?.ok_or_else(|| missing("relation", oid))
}

/// `generate_qualified_relation_name`.
pub(super) fn qualified_relation_name(s: &mut Session, oid: Oid) -> SqlResult<String> {
    let name = relation_name(s, oid)?;
    let schema = get_rel_namespace(s, oid)?;
    let schema = get_namespace_name_or_temp(s, schema)?;
    let schema = schema.ok_or_else(|| missing("namespace for relation", oid))?;
    Ok(quote_qualified_identifier(s, Some(&schema), &name))
}

/// `generate_relation_name` where no name of a WITH can be taken for it.
pub(super) fn plain_relation_name(s: &mut Session, oid: Oid) -> SqlResult<String> {
    let name = relation_name(s, oid)?;
    if is_visible(s, pg_class::RELATION_RELATION_ID, oid)? {
        return Ok(quote_identifier(s, &name));
    }
    let schema = get_rel_namespace(s, oid)?;
    let schema = get_namespace_name_or_temp(s, schema)?;
    Ok(quote_qualified_identifier(s, schema.as_deref(), &name))
}

/// `generate_collation_name`.
pub(super) fn collation_name(s: &mut Session, oid: Oid) -> SqlResult<String> {
    let row = s.lookup(CacheId::Colloid, &[oid.into()])?;
    let form = PgCollation::of(&*row.ok_or_else(|| missing("collation", oid))?)?;
    let schema = if is_visible(s, pg_collation::COLLATION_RELATION_ID, oid)? {
        None
    } else {
        get_namespace_name_or_temp(s, form.collnamespace)?
    };
    Ok(quote_qualified_identifier(s, schema.as_deref(), &form.collname))
}

/// `get_opclass_name`: a class of operators, with a space before, when it is not the one a type has by default.
pub(super) fn opclass_name(s: &mut Session, oid: Oid, of: Oid) -> SqlResult<String> {
    let row = s.lookup(CacheId::Claoid, &[oid.into()])?;
    let form = PgOpclass::of(&*row.ok_or_else(|| missing("opclass", oid))?)?;
    if of.is_valid() && default_opclass(s, of, form.opcmethod)? == oid {
        return Ok(String::new());
    }
    let schema = if is_visible(s, pg_opclass::OPERATOR_CLASS_RELATION_ID, oid)? {
        None
    } else {
        get_namespace_name_or_temp(s, form.opcnamespace)?
    };
    Ok(format!(" {}", quote_qualified_identifier(s, schema.as_deref(), &form.opcname)))
}

/// `generate_function_name`: with its schema if the call would find another function without it.
pub(super) fn function_name(s: &mut Session, call: CalledFunction<'_>) -> SqlResult<String> {
    let form = get_function(s, call.oid)?;
    // Inside a GROUP BY these two are not functions.
    let is_grouping = call.in_group_by && matches!(form.proname.as_str(), "cube" | "rollup");
    let mut schema = None;
    if is_grouping || !finds(s, &form.proname, call)? {
        schema = get_namespace_name_or_temp(s, form.pronamespace)?;
    }
    Ok(quote_qualified_identifier(s, schema.as_deref(), &form.proname))
}

fn finds(s: &mut Session, name: &str, call: CalledFunction<'_>) -> SqlResult<bool> {
    let shape = CallShape {
        names: call.names,
        expand_variadic: !call.variadic,
        expand_defaults: true,
        include_out: false,
    };
    let found = function_detail(s, &[Node::string(name)], &mut [], call.types, shape)?;
    Ok(match found {
        FuncDetail::Found(found) => {
            let kinds = [FuncKind::Normal, FuncKind::Aggregate, FuncKind::Window];
            found.oid == call.oid && kinds.contains(&found.kind)
        }
        _ => false,
    })
}

/// `generate_operator_name`: `OPERATOR(schema.op)` if the operands would find another one without it.
pub(super) fn operator_name(s: &mut Session, oid: Oid, left: Oid, right: Oid) -> SqlResult<String> {
    let form = get_operator(s, oid)?.ok_or_else(|| missing("operator", oid))?;
    let name = [Node::string(form.oprname.as_str())];
    let p = ParseState::default();
    let found = match form.oprkind {
        b'b' => binary_operator(s, &p, &name, (left, right), true, -1)?,
        b'l' => prefix_operator(s, &p, &name, right, true, -1)?,
        other => return internal(format!("unrecognized oprkind: {other}")),
    };
    if found.is_some_and(|found| found.oid == oid) {
        return Ok(form.oprname);
    }
    let schema = get_namespace_name_or_temp(s, form.oprnamespace)?;
    let schema = quote_identifier(s, schema.as_deref().unwrap_or_default());
    Ok(format!("OPERATOR({schema}.{})", form.oprname))
}

impl Writer<'_, '_> {
    /// The name of a table. With `in_from` a query of a WITH with the same name goes before it.
    pub fn relation_name(&mut self, oid: Oid, in_from: bool) -> SqlResult<String> {
        if in_from {
            let name = relation_name(self.s, oid)?;
            let is_it = |node: &Node| matches!(node, Node::CommonTableExpr(cte) if cte.ctename.as_deref() == Some(&*name));
            if self.at.spaces.iter().any(|space| space.ctes.iter().any(is_it)) {
                return qualified_relation_name(self.s, oid);
            }
        }
        plain_relation_name(self.s, oid)
    }

    pub fn own_relation_name(&mut self, oid: Oid) -> SqlResult<String> {
        relation_name(self.s, oid)
    }

    pub fn collation_name(&mut self, oid: Oid) -> SqlResult<String> {
        collation_name(self.s, oid)
    }

    pub fn function_name(&mut self, call: CalledFunction<'_>) -> SqlResult<String> {
        function_name(self.s, call)
    }

    pub fn operator_name(&mut self, oid: Oid, left: Oid, right: Oid) -> SqlResult<String> {
        operator_name(self.s, oid, left, right)
    }

    pub fn opclass(&mut self, oid: Oid, of: Oid) -> SqlResult<()> {
        let name = opclass_name(self.s, oid, of)?;
        self.put(&name);
        Ok(())
    }
}
