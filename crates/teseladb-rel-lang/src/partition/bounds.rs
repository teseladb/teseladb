//! Translated from `transformPartitionBound` and what it calls in parser/parse_utilcmd.c, and from
//! `get_range_partbound_string` of utils/adt/ruleutils.c of the reference (see NOTICE): the bound of a new partition with its
//! values of the types of the key.

use teseladb_rel_catalog::lsyscache::{format_type_be, get_attname};
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::{DefinitionPlace, DefinitionScope, Definitions};
use teseladb_rel_nodes::partition::{
    PARTITION_STRATEGY_HASH, PARTITION_STRATEGY_LIST, PARTITION_STRATEGY_RANGE, PartitionKey,
    need_partition_key,
};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::typing::expr_type;
use teseladb_rel_nodes::{
    CoercionContext, Const, Node, PartitionBoundSpec, PartitionRangeDatum, PartitionRangeDatumKind,
    expr_location,
};
use teseladb_rel_parse::analyze::coerce::{Coercion, coerce_to_target_type};
use teseladb_rel_parse::analyze::collate::assign_expr_collations;
use teseladb_rel_parse::analyze::state::ParseState;
use teseladb_rel_plan::util::const_fold::{eval_const_expressions, evaluate_expr};

use crate::cast::text_of;

/// The bound of a partition of a table as it is kept in the catalogs. The text is the one the bound was written in.
pub fn transform_bound(
    s: &mut Session,
    parent: Oid,
    spec: &PartitionBoundSpec,
    text: &str,
) -> SqlResult<PartitionBoundSpec> {
    let key = need_partition_key(s, parent)?;
    let wrong = |message: &str| SqlError::new(states::INVALID_TABLE_DEFINITION, message);
    let mut out = spec.clone();
    if spec.is_default {
        if key.strategy == PARTITION_STRATEGY_HASH {
            return Err(wrong("a hash-partitioned table may not have a default partition"));
        }
        out.strategy = key.strategy;
        return Ok(out);
    }
    if spec.strategy != key.strategy {
        let kind = match key.strategy {
            PARTITION_STRATEGY_HASH => "hash",
            PARTITION_STRATEGY_LIST => "list",
            _ => "range",
        };
        let message = format!("invalid bound specification for a {kind} partition");
        return Err(wrong(&message).at(text, spec.location));
    }
    match key.strategy {
        PARTITION_STRATEGY_HASH => {
            if spec.modulus <= 0 {
                return Err(wrong(
                    "modulus for hash partition must be an integer value greater than zero",
                ));
            }
            if spec.remainder >= spec.modulus {
                return Err(wrong("remainder for hash partition must be less than modulus"));
            }
        }
        PARTITION_STRATEGY_LIST => {
            let name = column_name(s, &key, 0)?;
            out.listdatums = Vec::with_capacity(spec.listdatums.len());
            for node in &spec.listdatums {
                let value = Node::from(bound_value(s, &key, 0, &name, node, text)?);
                if !out.listdatums.contains(&value) {
                    out.listdatums.push(value);
                }
            }
        }
        PARTITION_STRATEGY_RANGE => {
            for (clause, datums) in [("FROM", &spec.lowerdatums), ("TO", &spec.upperdatums)] {
                if datums.len() != key.columns.len() {
                    return Err(wrong(&format!(
                        "{clause} must specify exactly one value per partitioning column"
                    )));
                }
            }
            out.lowerdatums = range_datums(s, &key, &spec.lowerdatums, text)?;
            out.upperdatums = range_datums(s, &key, &spec.upperdatums, text)?;
        }
        other => {
            let text = format!("unexpected partition strategy: {other}");
            return Err(SqlError::internal(text));
        }
    }
    Ok(out)
}

/// The name the errors give to a column of the key.
fn column_name(s: &mut Session, key: &PartitionKey, at: usize) -> SqlResult<String> {
    let column = &key.columns[at];
    match &column.expr {
        Some(expr) => {
            let deparse = s.slot::<Pipeline>().deparse;
            deparse(s, expr, key.relation, false)
        }
        None => Ok(get_attname(s, key.relation, column.attribute, false)?.unwrap_or_default()),
    }
}

/// `MINVALUE` and `MAXVALUE` come as names of columns.
fn infinite(node: &Node) -> Option<PartitionRangeDatumKind> {
    let Node::ColumnRef(name) = node else { return None };
    let [field] = &name.fields[..] else { return None };
    match field.as_string()? {
        "minvalue" => Some(PartitionRangeDatumKind::PartitionRangeDatumMinvalue),
        "maxvalue" => Some(PartitionRangeDatumKind::PartitionRangeDatumMaxvalue),
        _ => None,
    }
}

fn range_datums(
    s: &mut Session,
    key: &PartitionKey,
    datums: &[Node],
    text: &str,
) -> SqlResult<Vec<Node>> {
    let mut out: Vec<PartitionRangeDatum> = Vec::with_capacity(datums.len());
    for (i, node) in datums.iter().enumerate() {
        let (kind, value) = match infinite(node) {
            Some(kind) => (kind, None),
            None => {
                let name = column_name(s, key, i)?;
                let value = bound_value(s, key, i, &name, node, text)?;
                if value.constvalue.is_none() {
                    return Err(SqlError::new(
                        states::INVALID_OBJECT_DEFINITION,
                        "cannot specify NULL in range bound",
                    ));
                }
                (PartitionRangeDatumKind::PartitionRangeDatumValue, Some(Node::from(value)))
            }
        };
        out.push(PartitionRangeDatum { kind, value, location: expr_location(node) });
    }
    check_infinite(&out, text)?;
    Ok(out.into_iter().map(Node::from).collect())
}

/// After an infinite value there can only be others like it.
fn check_infinite(datums: &[PartitionRangeDatum], text: &str) -> SqlResult<()> {
    use PartitionRangeDatumKind::{PartitionRangeDatumMaxvalue, PartitionRangeDatumValue};
    let mut kind = PartitionRangeDatumValue;
    for datum in datums {
        if datum.kind == kind {
            continue;
        }
        if kind != PartitionRangeDatumValue {
            let name = if kind == PartitionRangeDatumMaxvalue { "MAXVALUE" } else { "MINVALUE" };
            let message = format!("every bound following {name} must also be {name}");
            // The position is that of the value, when it has one.
            let location = match &datum.value {
                Some(value) => first_location(expr_location(value), datum.location),
                None => datum.location,
            };
            return Err(SqlError::new(states::DATATYPE_MISMATCH, message).at(text, location));
        }
        kind = datum.kind;
    }
    Ok(())
}

fn first_location(a: i32, b: i32) -> i32 {
    if a < 0 || b >= 0 && b < a { b } else { a }
}

/// A value of a bound, of the type of its column.
fn bound_value(
    s: &mut Session,
    key: &PartitionKey,
    at: usize,
    column: &str,
    node: &Node,
    text: &str,
) -> SqlResult<Const> {
    let typed = key.columns[at].typed;
    let location = expr_location(node);
    let scope = DefinitionScope {
        place: DefinitionPlace::PartitionBound,
        text: Some(text),
        relations: &[],
        condition: None,
    };
    let define = s.slot::<Definitions>().0;
    let expr = define(s, node, &scope)?.expr;
    let from = expr_type(s, &expr)?;
    let mut state = ParseState { text: Some(text), ..ParseState::default() };
    let how = Coercion::unwritten(CoercionContext::CoercionAssignment, typed.modifier);
    let Some(mut value) = coerce_to_target_type(s, &mut state, expr, from, typed.oid, how)? else {
        let name = format_type_be(s, typed.oid)?;
        let message =
            format!("specified value cannot be cast to type {name} for column \"{column}\"");
        return Err(SqlError::new(states::DATATYPE_MISMATCH, message).at(text, location));
    };
    if let Node::Const(value) = value {
        return Ok(Const { constcollid: typed.collation, location, ..*value });
    }
    assign_expr_collations(s, &state, &mut value)?;
    let value = eval_const_expressions(s, None, None, value)?;
    match evaluate_expr(s, value, typed.oid, typed.modifier, typed.collation)? {
        Node::Const(value) => Ok(Const { location, ..*value }),
        other => Err(SqlError::internal(format!("a value of a bound is a {}", other.tag()))),
    }
}

/// A range bound as the messages write it: `(1, MAXVALUE)`.
pub fn range_bound_text(s: &mut Session, datums: &[Node]) -> SqlResult<String> {
    let mut parts = Vec::with_capacity(datums.len());
    for node in datums {
        let Node::PartitionRangeDatum(datum) = node else {
            return Err(SqlError::internal(format!("a bound holds a {}", node.tag())));
        };
        parts.push(match (&datum.kind, &datum.value) {
            (PartitionRangeDatumKind::PartitionRangeDatumMinvalue, _) => "MINVALUE".to_owned(),
            (PartitionRangeDatumKind::PartitionRangeDatumMaxvalue, _) => "MAXVALUE".to_owned(),
            (_, Some(Node::Const(value))) => literal(s, value)?,
            _ => return Err(SqlError::internal("invalid range bound datum")),
        });
    }
    Ok(format!("({})", parts.join(", ")))
}

/// A constant without its type.
fn literal(s: &mut Session, value: &Const) -> SqlResult<String> {
    let Some(datum) = &value.constvalue else { return Ok("NULL".to_owned()) };
    let text = text_of(s, datum, value.consttype)?;
    let plain = match value.consttype {
        pg_type::BOOLOID => return Ok(if text == "t" { "true" } else { "false" }.to_owned()),
        pg_type::INT4OID => !text.starts_with('-'),
        pg_type::NUMERICOID => {
            text.starts_with(|c: char| c.is_ascii_digit()) && text.contains(['e', 'E', '.'])
        }
        _ => false,
    };
    Ok(if plain { text } else { format!("'{}'", text.replace('\'', "''")) })
}
