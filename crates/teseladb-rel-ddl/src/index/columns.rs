//! Translated from `ComputeIndexAttrs`, `ResolveOpClass` and `GetOperatorFromCompareType` of commands/indexcmds.c of the
//! reference (see NOTICE): the columns of an index, with how each is compared.

use teseladb_rel_catalog::access_method::IndexMethod;
use teseladb_rel_catalog::describe::regtypes::format_operator;
use teseladb_rel_catalog::forms::{Form, PgAm, PgAttribute, PgOpclass};
use teseladb_rel_catalog::lsyscache::*;
use teseladb_rel_catalog::namespace::{
    by_name, find_in_path, lookup_explicit_namespace, name_list_to_string, qualified_name,
};
use teseladb_rel_catalog::typcache::{default_opclass, is_binary_coercible};
use teseladb_rel_core::ids::pg_collation::COLLATION_RELATION_ID;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::ExpressionFacts;
use teseladb_rel_nodes::typing::describe;
use teseladb_rel_nodes::{CompareType, IndexElem, Node, SortByDir, SortByNulls};
use teseladb_rel_parse::analyze::oper::compatible_operator;
use teseladb_rel_parse::analyze::state::ParseState;

use crate::reloptions;
use crate::restricted::as_owner;

/// `INDOPTION_DESC`.
const DESCENDING: i16 = 1;
/// `INDOPTION_NULLS_FIRST`.
const NULLS_FIRST: i16 = 2;

/// What an index is made of.
#[derive(Clone, Debug, Default)]
pub(super) struct Shape {
    /// The number of each column in the table; 0 for an expression.
    pub columns: Vec<i16>,
    /// How many of them are of the key; the others are only included.
    pub key: usize,
    /// The expressions, in the order of their columns.
    pub expressions: Vec<Node>,
    /// The condition of its rows: the clauses that all have to be true.
    pub predicate: Vec<Node>,
    /// The collation, the class, its options and the order of each column of the key.
    pub collations: Vec<Oid>,
    pub classes: Vec<Oid>,
    pub class_options: Vec<Vec<String>>,
    pub order: Vec<i16>,
    /// The operators two rows cannot both be true for.
    pub exclusions: Vec<Oid>,
}

/// The index whose columns are read, and who for.
#[derive(Clone, Copy)]
pub(super) struct Reading<'a> {
    pub table: Oid,
    pub owner: Oid,
    pub am: &'a PgAm,
    pub method: IndexMethod,
    pub is_constraint: bool,
    pub without_overlaps: bool,
    pub text: &'a str,
}

fn undefined(text: String) -> SqlError {
    SqlError::new(states::UNDEFINED_OBJECT, text)
}

/// Whether the result of an expression can change, which its functions decide when the planner has looked at it.
pub(super) fn is_mutable(s: &mut Session, owner: Oid, node: &Node) -> SqlResult<bool> {
    let mutable = s.slot::<ExpressionFacts>().mutable;
    as_owner(s, owner, |s| mutable(s, node))
}

/// Reads the columns: the first `key` are of the key.
pub(super) fn read_columns(
    s: &mut Session,
    of: Reading,
    columns: &[IndexElem],
    key: usize,
    operators: &[Node],
) -> SqlResult<Shape> {
    let mut shape = Shape { key, ..Shape::default() };
    for (i, column) in columns.iter().enumerate() {
        let (type_oid, collation) = source(s, of, column, i < key, &mut shape)?;
        if i >= key {
            only_included(column).map_err(|e| e.at(of.text, column.location))?;
            continue;
        }
        let collation = collate(s, of, column, type_oid, collation)?;
        shape.collations.push(collation);
        let class = resolve_class(s, &column.opclass, type_oid, of.am)?;
        shape.classes.push(class);
        if let Some(name) = operators.get(i) {
            shape.exclusions.push(exclusion(s, of, column, name, type_oid, class)?);
        } else if of.without_overlaps {
            let compare = match i + 1 == key {
                true => CompareType::CompareOverlap,
                false => CompareType::CompareEq,
            };
            shape.exclusions.push(operator_of_class(s, class, Oid::INVALID, compare)?.0);
        }
        shape.order.push(order(of, column)?);
        let options =
            reloptions::changed(s, Vec::new(), &column.opclassopts, None, &[], false, false)?;
        shape.class_options.push(options);
    }
    Ok(shape)
}

/// Where a column takes its values from, with their type and their collation.
fn source(
    s: &mut Session,
    of: Reading,
    column: &IndexElem,
    of_key: bool,
    shape: &mut Shape,
) -> SqlResult<(Oid, Oid)> {
    if let Some(name) = &column.name {
        let Some(row) = get_attribute_by_name(s, of.table, name)? else {
            let named = if of.is_constraint { " named in key" } else { "" };
            let text = format!("column \"{name}\"{named} does not exist");
            return Err(SqlError::new(states::UNDEFINED_COLUMN, text).at(of.text, column.location));
        };
        let form = PgAttribute::of(&row)?;
        shape.columns.push(form.attnum);
        return Ok((form.atttypid, form.attcollation));
    }
    let mut node = column
        .expr
        .as_ref()
        .ok_or_else(|| SqlError::internal("a column of an index has no expression"))?;
    if !of_key {
        let text = "expressions are not supported in included columns";
        return Err(SqlError::unsupported(text).at(of.text, column.location));
    }
    let typed = describe(s, node)?;
    while let Node::CollateExpr(clause) = node
        && let Some(arg) = &clause.arg
    {
        node = arg;
    }
    if let Node::Var(var) = node
        && var.varattno != 0
    {
        shape.columns.push(var.varattno);
        return Ok((typed.oid, typed.collation));
    }
    shape.columns.push(0);
    shape.expressions.push(node.clone());
    if is_mutable(s, of.owner, node)? {
        let text = "functions in index expression must be marked IMMUTABLE";
        let error = SqlError::new(states::INVALID_OBJECT_DEFINITION, text);
        return Err(error.at(of.text, column.location));
    }
    Ok((typed.oid, typed.collation))
}

/// Fails if a column that is not of the key has something only those of the key have.
fn only_included(column: &IndexElem) -> SqlResult<()> {
    let what = if !column.collation.is_empty() {
        "a collation"
    } else if !column.opclass.is_empty() {
        "an operator class"
    } else if column.ordering != SortByDir::SortbyDefault {
        "ASC/DESC options"
    } else if column.nulls_ordering != SortByNulls::SortbyNullsDefault {
        "NULLS FIRST/LAST options"
    } else {
        return Ok(());
    };
    let text = format!("including column does not support {what}");
    Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, text))
}

fn collate(
    s: &mut Session,
    of: Reading,
    column: &IndexElem,
    type_oid: Oid,
    own: Oid,
) -> SqlResult<Oid> {
    let collation = match column.collation.is_empty() {
        true => own,
        false => by_name(s, COLLATION_RELATION_ID, &column.collation, false)?,
    };
    if type_is_collatable(s, type_oid)? {
        if !collation.is_valid() {
            let text = "could not determine which collation to use for index expression";
            return Err(SqlError::new(states::INDETERMINATE_COLLATION, text)
                .hint("Use the COLLATE clause to set the collation explicitly.")
                .at(of.text, column.location));
        }
    } else if collation.is_valid() {
        let name = as_owner(s, of.owner, |s| format_type_be(s, type_oid))?;
        let text = format!("collations are not supported by type {name}");
        return Err(SqlError::new(states::DATATYPE_MISMATCH, text).at(of.text, column.location));
    }
    Ok(collation)
}

/// The class of operators with a name, or the one a type has when there is no name.
pub fn resolve_class(s: &mut Session, names: &[Node], type_oid: Oid, am: &PgAm) -> SqlResult<Oid> {
    let method = &am.amname;
    if names.is_empty() {
        let class = default_opclass(s, type_oid, am.oid)?;
        if !class.is_valid() {
            let name = format_type_be(s, type_oid)?;
            return Err(undefined(format!(
                "data type {name} has no default operator class for access method \"{method}\""
            ))
            .hint("You must specify an operator class for the index or define a default operator class for the data type."));
        }
        return Ok(class);
    }
    let name = qualified_name(s, names)?;
    let class = match &name.schema {
        Some(schema) => {
            let schema = lookup_explicit_namespace(s, schema, false)?;
            let keys = [am.oid.into(), name.name.as_str().into(), schema.into()];
            get_oid(s, CacheId::Claamnamensp, &keys)?
        }
        None => find_in_path(s, PgOpclass::CATALOG, &[am.oid.into()], &name.name)?,
    };
    let written = name_list_to_string(names);
    if !class.is_valid() {
        return Err(undefined(format!(
            "operator class \"{written}\" does not exist for access method \"{method}\""
        )));
    }
    let input = get_opclass_input_type(s, class)?;
    if !is_binary_coercible(s, type_oid, input)? {
        let name = format_type_be(s, type_oid)?;
        let text = format!("operator class \"{written}\" does not accept data type {name}");
        return Err(SqlError::new(states::DATATYPE_MISMATCH, text));
    }
    Ok(class)
}

/// The operator of a column of an exclusion constraint.
fn exclusion(
    s: &mut Session,
    of: Reading,
    column: &IndexElem,
    name: &Node,
    type_oid: Oid,
    class: Oid,
) -> SqlResult<Oid> {
    let Node::List(name) = name else {
        return Err(SqlError::internal("the name of an operator is not a list"));
    };
    let p = ParseState::default();
    let found = compatible_operator(s, &p, name, (type_oid, type_oid), false, -1)?;
    let operator = found.ok_or_else(|| SqlError::internal("an operator is missing"))?;
    let refused = |text: String, detail: &str| {
        let error = SqlError::new(states::WRONG_OBJECT_TYPE, text).detail(detail);
        Err(error.at(of.text, column.location))
    };
    if operator.oprcom != operator.oid {
        let name = as_owner(s, of.owner, |s| format_operator(s, operator.oid))?;
        return refused(
            format!("operator {name} is not commutative"),
            "Only commutative operators can be used in exclusion constraints.",
        );
    }
    let family = get_opclass_family(s, class)?;
    if get_op_opfamily_strategy(s, operator.oid, family)? == 0 {
        let name = as_owner(s, of.owner, |s| format_operator(s, operator.oid))?;
        let family = get_opfamily_name(s, family)?.unwrap_or_default();
        return refused(
            format!("operator {name} is not a member of operator family \"{family}\""),
            "The exclusion operator must be related to the index operator class for the constraint.",
        );
    }
    Ok(operator.oid)
}

/// The operator of a class that compares its type with another, or with itself when it is 0, and the number it has there.
pub fn operator_of_class(
    s: &mut Session,
    class: Oid,
    right: Oid,
    compare: CompareType,
) -> SqlResult<(Oid, i16)> {
    let (family, input) = get_opclass_opfamily_and_input_type(s, class)?
        .ok_or_else(|| SqlError::internal(format!("cache lookup failed for opclass {class}")))?;
    let method = get_opclass_method(s, class)?;
    let strategy = index_am_translate_compare_type(s, compare, method, family)?;
    let right = if right.is_valid() { right } else { input };
    let operator = match strategy {
        0 => Oid::INVALID,
        strategy => get_opfamily_member(s, family, input, right, strategy)?,
    };
    if operator.is_valid() {
        return Ok((operator, strategy));
    }
    let what = match compare {
        CompareType::CompareOverlap => "an overlaps",
        CompareType::CompareContainedBy => "a contained-by",
        _ => "an equality",
    };
    let name = format_type_be(s, input)?;
    let family = get_opfamily_name(s, family)?.unwrap_or_default();
    let method = get_am_name(s, method)?.unwrap_or_default();
    let detail = match strategy {
        0 => format!(
            "Could not translate compare type {} for operator family \"{family}\" of access method \"{method}\".",
            compare as i32
        ),
        _ => format!(
            "There is no suitable operator in operator family \"{family}\" for access method \"{method}\"."
        ),
    };
    let text = format!("could not identify {what} operator for type {name}");
    Err(undefined(text).detail(detail))
}

fn order(of: Reading, column: &IndexElem) -> SqlResult<i16> {
    let descending = column.ordering == SortByDir::SortbyDesc;
    let nulls = column.nulls_ordering;
    if of.method.ordered {
        let first = match nulls {
            SortByNulls::SortbyNullsDefault => descending,
            nulls => nulls == SortByNulls::SortbyNullsFirst,
        };
        return Ok(if descending { DESCENDING } else { 0 } | if first { NULLS_FIRST } else { 0 });
    }
    let what = if column.ordering != SortByDir::SortbyDefault {
        "ASC/DESC"
    } else if nulls != SortByNulls::SortbyNullsDefault {
        "NULLS FIRST/LAST"
    } else {
        return Ok(0);
    };
    let method = &of.am.amname;
    let text = format!("access method \"{method}\" does not support {what} options");
    Err(SqlError::unsupported(text).at(of.text, column.location))
}
