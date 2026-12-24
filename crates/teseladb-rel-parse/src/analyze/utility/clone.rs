//! Translated from `generateClonedIndexStmt`, `generateClonedExtStatsStmt`, `get_collation` and `get_opclass` of
//! parser/parse_utilcmd.c of the reference (see NOTICE): the command that makes an index or some statistics like others.

use teseladb_rel_catalog::access_method::index_method;
use teseladb_rel_catalog::dependency::index_constraint;
use teseladb_rel_catalog::forms::{
    Form, PgAm, PgClass, PgCollation, PgConstraint, PgIndex, PgOpclass, PgOperator, PgStatisticExt,
};
use teseladb_rel_catalog::lsyscache::{
    get_attname, get_atttype, get_namespace_name, get_tablespace_name, get_typcollation,
};
use teseladb_rel_catalog::relcache::index_expressions;
use teseladb_rel_catalog::typcache::default_opclass;
use teseladb_rel_core::ids::CacheId;
use teseladb_rel_core::ids::pg_statistic_ext::{
    STATS_EXT_DEPENDENCIES, STATS_EXT_EXPRESSIONS, STATS_EXT_MCV, STATS_EXT_NDISTINCT,
};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::definitions::{CommandFacts, IndexClone};
use teseladb_rel_nodes::partition::map_variables;
use teseladb_rel_nodes::typing::expr_type;
use teseladb_rel_nodes::{
    CreateStatsStmt, IndexElem, IndexStmt, Node, RangeVar, SortByDir, SortByNulls, StatsElem,
};

use super::like::{attribute_row, number_at, read_tree};
use crate::grammar::build::range_var;

/// `INDOPTION_DESC`.
const DESCENDING: i16 = 1;
/// `INDOPTION_NULLS_FIRST`.
const NULLS_FIRST: i16 = 2;

fn need<F: Form>(s: &mut Session, cache: CacheId, oid: Oid, what: &str) -> SqlResult<F> {
    let row = s.lookup(cache, &[oid.into()])?;
    let missing = || SqlError::internal(format!("cache lookup failed for {what} {oid}"));
    F::of(row.ok_or_else(missing)?.as_ref())
}

/// The name of an object with its schema.
fn in_schema(s: &mut Session, schema: Oid, name: String) -> SqlResult<Vec<Node>> {
    let schema = get_namespace_name(s, schema)?.unwrap_or_default();
    Ok(vec![Node::string(schema), Node::string(name)])
}

/// `get_collation`: the name of a collation, or nothing if it is that of the type.
fn collation_name(s: &mut Session, collation: Oid, of_type: Oid) -> SqlResult<Vec<Node>> {
    if !collation.is_valid() || collation == get_typcollation(s, of_type)? {
        return Ok(Vec::new());
    }
    let form: PgCollation = need(s, CacheId::Colloid, collation, "collation")?;
    in_schema(s, form.collnamespace, form.collname)
}

/// `get_opclass`: the name of a class of operators, or nothing if it is the one the type has by default.
fn opclass_name(s: &mut Session, class: Oid, of_type: Oid) -> SqlResult<Vec<Node>> {
    let form: PgOpclass = need(s, CacheId::Claoid, class, "opclass")?;
    if default_opclass(s, of_type, form.opcmethod)? == class {
        return Ok(Vec::new());
    }
    in_schema(s, form.opcnamespace, form.opcname)
}

fn order(option: i16) -> (SortByDir, SortByNulls) {
    match (option & DESCENDING != 0, option & NULLS_FIRST != 0) {
        (true, true) => (SortByDir::SortbyDesc, SortByNulls::SortbyNullsDefault),
        (true, false) => (SortByDir::SortbyDesc, SortByNulls::SortbyNullsLast),
        (false, true) => (SortByDir::SortbyDefault, SortByNulls::SortbyNullsFirst),
        (false, false) => (SortByDir::SortbyDefault, SortByNulls::SortbyNullsDefault),
    }
}

/// The command that makes an index like another, and the constraint of that one, for `Definitions::clone_index`.
pub(super) fn clone_index(s: &mut Session, clone: &IndexClone) -> SqlResult<(IndexStmt, Oid)> {
    let source = s.relation(clone.source)?;
    let class = PgClass::of(&source.row)?;
    let info = source.index.clone();
    let info = info.ok_or_else(|| {
        SqlError::internal(format!("cache lookup failed for index {}", clone.source))
    })?;
    let form = PgIndex::of(&info.row)?;
    let method: PgAm = need(s, CacheId::Amoid, class.relam, "access method")?;
    let written_options = s.slot::<CommandFacts>().written_options;
    let mut index = IndexStmt {
        relation: named(s, clone.table)?.map(Box::new),
        access_method: Some(method.amname),
        unique: form.indisunique,
        nulls_not_distinct: form.indnullsnotdistinct,
        primary: form.indisprimary,
        iswithoutoverlaps: (form.indisprimary || form.indisunique) && form.indisexclusion,
        transformed: true,
        ..IndexStmt::default()
    };
    if class.reltablespace.is_valid() {
        index.table_space = get_tablespace_name(s, class.reltablespace)?;
    }
    let mut constraint = Oid::INVALID;
    if index.primary || index.unique || form.indisexclusion {
        constraint = index_constraint(s, clone.source)?;
    }
    if constraint.is_valid() {
        let kept: PgConstraint = need(s, CacheId::Constroid, constraint, "constraint")?;
        index.isconstraint = true;
        index.deferrable = kept.condeferrable;
        index.initdeferred = kept.condeferred;
        if form.indisexclusion {
            for operator in kept.conexclop.unwrap_or_default() {
                let operator: PgOperator = need(s, CacheId::Operoid, operator, "operator")?;
                let name = in_schema(s, operator.oprnamespace, operator.oprname)?;
                index.exclude_op_names.push(Node::List(name));
            }
        }
    }
    let whole_row = || {
        SqlError::unsupported("cannot convert whole-row table reference")
            .detail(format!("Index \"{}\" contains a whole-row table reference.", source.name))
    };
    let ordered = index_method(s, method.amhandler)?.ordered;
    let mut expressions = index_expressions(&info)?.into_iter();
    for (i, number) in info.columns.iter().enumerate() {
        let own = source.desc.attributes.get(i).map(|a| a.name.to_string());
        let mut param = IndexElem { indexcolname: own, location: -1, ..IndexElem::default() };
        let is_key = i < info.key_columns;
        let of_type = if *number != 0 {
            param.name = get_attname(s, form.indrelid, *number, false)?;
            get_atttype(s, form.indrelid, *number)?
        } else if !is_key {
            let message = "expressions are not supported in included columns";
            return Err(SqlError::unsupported(message));
        } else {
            let next = expressions.next();
            let mut expr =
                next.ok_or_else(|| SqlError::internal("too few entries in indexprs list"))?;
            if map_variables(&mut expr, 1, clone.columns, Oid::INVALID)? {
                return Err(whole_row());
            }
            let of_type = expr_type(s, &expr)?;
            param.expr = Some(expr);
            of_type
        };
        if !is_key {
            index.index_including_params.push(param.into());
            continue;
        }
        param.collation = collation_name(s, info.collations[i], of_type)?;
        param.opclass = opclass_name(s, info.classes[i], of_type)?;
        if let Some(options) = attribute_row(s, clone.source, number_at(i)?)?.attoptions {
            param.opclassopts = written_options(&options)?.into_iter().map(Node::from).collect();
        }
        if ordered {
            (param.ordering, param.nulls_ordering) = order(info.options[i]);
        }
        index.index_params.push(param.into());
    }
    if let Some(options) = &class.reloptions {
        index.options = written_options(options)?.into_iter().map(Node::from).collect();
    }
    if let Some(predicate) = &form.indpred {
        let mut predicate = read_tree(predicate)?;
        if map_variables(&mut predicate, 1, clone.columns, Oid::INVALID)? {
            return Err(whole_row());
        }
        index.where_clause = Some(predicate);
    }
    Ok((index, constraint))
}

/// The name of a table that is there.
fn named(s: &mut Session, table: Oid) -> SqlResult<Option<RangeVar>> {
    if !table.is_valid() {
        return Ok(None);
    }
    let table = s.relation(table)?;
    let schema = get_namespace_name(s, table.namespace)?;
    Ok(Some(range_var(schema, Some(table.name.clone()), -1)))
}

/// `generateClonedExtStatsStmt`: the command that makes some statistics like others, over the table `name`.
pub(super) fn clone_statistics(
    s: &mut Session,
    name: &RangeVar,
    table: Oid,
    source: Oid,
    columns: &[i16],
) -> SqlResult<CreateStatsStmt> {
    let form: PgStatisticExt = need(s, CacheId::Statextoid, source, "statistics object")?;
    let mut kinds = Vec::new();
    for kind in form.stxkind {
        kinds.push(Node::string(match kind {
            STATS_EXT_NDISTINCT => "ndistinct",
            STATS_EXT_DEPENDENCIES => "dependencies",
            STATS_EXT_MCV => "mcv",
            // Those of the expressions come with them.
            STATS_EXT_EXPRESSIONS => continue,
            other => {
                let message = format!("unrecognized statistics kind {}", char::from(other));
                return Err(SqlError::internal(message));
            }
        }));
    }
    let mut exprs = Vec::new();
    for number in &form.stxkeys.0 {
        let place = usize::try_from(*number - 1).ok().and_then(|i| columns.get(i)).copied();
        let place = place.ok_or_else(|| {
            SqlError::internal(format!("invalid column {number} of statistics object {source}"))
        })?;
        exprs.push(StatsElem { name: get_attname(s, table, place, false)?, expr: None }.into());
    }
    if let Some(kept) = &form.stxexprs {
        let Node::List(kept) = read_tree(kept)? else {
            return Err(SqlError::internal("the expressions of some statistics are not a list"));
        };
        for mut expr in kept {
            map_variables(&mut expr, 1, columns, Oid::INVALID)?;
            exprs.push(StatsElem { name: None, expr: Some(expr) }.into());
        }
    }
    Ok(CreateStatsStmt {
        stat_types: kinds,
        exprs,
        relations: vec![name.clone().into()],
        transformed: true,
        ..CreateStatsStmt::default()
    })
}
