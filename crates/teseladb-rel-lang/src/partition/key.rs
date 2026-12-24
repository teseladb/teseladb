//! Translated from `transformPartitionSpec` and `ComputePartitionAttrs` of commands/tablecmds.c and from `StorePartitionKey`,
//! `RemovePartitionKeyByRelId` and the part of `CheckAttributeType` for them of catalog/heap.c of the reference (see NOTICE):
//! the key of a new partitioned table.

use teseladb_rel_catalog::acl::{AclResult, denied, object_check};
use teseladb_rel_catalog::dependency::{
    DependencyType, is_pinned, record, record_on_single_relation, record_unique, references_of,
};
use teseladb_rel_catalog::forms::{Form, PgPartitionedTable, Vector};
use teseladb_rel_catalog::lsyscache::{
    format_type_be, get_attname, get_base_type, get_element_type, get_multirange_range,
    get_opclass_input_type, get_range_collation, get_range_subtype, get_typtype,
    type_is_collatable,
};
use teseladb_rel_catalog::namespace::{
    by_name, find_in_path, lookup_explicit_namespace, name_list_to_string, qualified_name,
};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::typcache::{default_opclass, is_binary_coercible};
use teseladb_rel_core::ids::{
    pg_am, pg_attribute as att, pg_class, pg_collation, pg_opclass, pg_type,
};
use teseladb_rel_core::relation::Relation;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::{DefinitionPlace, DefinitionScope, Definitions};
use teseladb_rel_nodes::partition::{PARTITION_STRATEGY_HASH, PARTITION_STRATEGY_LIST};
use teseladb_rel_nodes::typing::describe;
use teseladb_rel_nodes::{
    ACL_USAGE, Node, ObjectType, PartitionElem, PartitionSpec, RTEKind, RangeTblEntry, to_text,
};
use teseladb_rel_plan::util::clauses::contain_mutable_functions;
use teseladb_rel_plan::util::const_fold::eval_const_expressions;
use teseladb_rel_plan::util::var::{FIRST_LOW_INVALID_ATTRIBUTE, pull_varattnos};

/// How many columns a key can have.
pub const PARTITION_MAX_KEYS: usize = 32;

fn wrong(message: impl Into<String>) -> SqlError {
    SqlError::new(states::INVALID_OBJECT_DEFINITION, message)
}

/// A column of a key that is being defined.
struct Column {
    attribute: i16,
    expr: Option<Node>,
    class: Oid,
    collation: Oid,
}

/// Checks the key a `CREATE TABLE … PARTITION BY` gives to a table that is there already, and keeps it.
pub fn define_key(s: &mut Session, table: Oid, spec: &PartitionSpec, text: &str) -> SqlResult<()> {
    if spec.part_params.len() > PARTITION_MAX_KEYS {
        let message = format!("cannot partition using more than {PARTITION_MAX_KEYS} columns");
        return Err(SqlError::new(states::TOO_MANY_COLUMNS, message));
    }
    let strategy = spec.strategy as u8;
    let elements = analyzed(s, table, spec, text)?;
    let relation = s.relation(table)?;
    let mut columns = Vec::with_capacity(elements.len());
    for (i, element) in elements.iter().enumerate() {
        columns.push(column(s, &relation, element, i + 1, strategy, text)?);
    }
    store_key(s, table, strategy, columns)
}

fn analyzed(
    s: &mut Session,
    table: Oid,
    spec: &PartitionSpec,
    text: &str,
) -> SqlResult<Vec<PartitionElem>> {
    if spec.strategy as u8 == PARTITION_STRATEGY_LIST && spec.part_params.len() != 1 {
        return Err(wrong("cannot use \"list\" partition strategy with more than one column"));
    }
    let mut out = Vec::with_capacity(spec.part_params.len());
    for node in &spec.part_params {
        let Node::PartitionElem(element) = node else {
            return Err(SqlError::internal(format!("a partition key holds a {}", node.tag())));
        };
        let mut element = (**element).clone();
        if let Some(expr) = &element.expr {
            let scope = DefinitionScope {
                place: DefinitionPlace::PartitionExpression,
                text: Some(text),
                relations: &[(table, None)],
                condition: None,
            };
            let define = s.slot::<Definitions>().0;
            element.expr = Some(define(s, expr, &scope)?.expr);
        }
        out.push(element);
    }
    Ok(out)
}

/// The number, the type and the collation of a column named in a key.
fn named(
    s: &mut Session,
    table: &Relation,
    element: &PartitionElem,
    name: &str,
    text: &str,
) -> SqlResult<(i16, Oid, Oid)> {
    let row = s.lookup(CacheId::Attname, &[table.oid.into(), name.into()])?;
    let Some(row) = row else {
        let message = format!("column \"{name}\" named in partition key does not exist");
        let error = SqlError::new(states::UNDEFINED_COLUMN, message);
        return Err(error.at(text, element.location));
    };
    let number = row.need(att::ATTNUM)?.as_i16()?;
    if number <= 0 {
        let message = format!("cannot use system column \"{name}\" in partition key");
        return Err(wrong(message).at(text, element.location));
    }
    if row.char(att::ATTGENERATED)? != 0 {
        return Err(generated(name).at(text, element.location));
    }
    Ok((number, row.oid(att::ATTTYPID)?, row.oid(att::ATTCOLLATION)?))
}

fn generated(name: &str) -> SqlError {
    wrong("cannot use generated column in partition key")
        .detail(format!("Column \"{name}\" is a generated column."))
}

fn column(
    s: &mut Session,
    table: &Relation,
    element: &PartitionElem,
    number: usize,
    strategy: u8,
    text: &str,
) -> SqlResult<Column> {
    let (attribute, expr, type_oid, mut collation) = match (&element.name, &element.expr) {
        (Some(name), _) => {
            let (attribute, type_oid, collation) = named(s, table, element, name, text)?;
            (attribute, None, type_oid, collation)
        }
        (None, Some(expr)) => {
            let typed = describe(s, expr)?;
            check_type(s, &number.to_string(), typed.oid, typed.collation, &mut Vec::new(), true)?;
            let (attribute, expr) = expression(s, table, element, expr, text)?;
            (attribute, expr, typed.oid, typed.collation)
        }
        _ => return Err(SqlError::internal("a column of a partition key has no expression")),
    };
    if !element.collation.is_empty() {
        let catalog = pg_collation::COLLATION_RELATION_ID;
        collation = by_name(s, catalog, &element.collation, false)?;
    }
    if type_is_collatable(s, type_oid)? {
        if !collation.is_valid() {
            let message = "could not determine which collation to use for partition expression";
            return Err(SqlError::new(states::INDETERMINATE_COLLATION, message)
                .hint("Use the COLLATE clause to set the collation explicitly."));
        }
    } else if collation.is_valid() {
        let name = format_type_be(s, type_oid)?;
        let message = format!("collations are not supported by type {name}");
        return Err(SqlError::new(states::DATATYPE_MISMATCH, message));
    }
    let (method, method_name) = if strategy == PARTITION_STRATEGY_HASH {
        (pg_am::HASH_AM_OID, "hash")
    } else {
        (pg_am::BTREE_AM_OID, "btree")
    };
    let class = if element.opclass.is_empty() {
        default_class(s, type_oid, method, method_name)?
    } else {
        named_class(s, &element.opclass, type_oid, method, method_name)?
    };
    Ok(Column { attribute, expr, class, collation })
}

/// Checks an expression of a key. One that is only a column is that column.
fn expression(
    s: &mut Session,
    table: &Relation,
    element: &PartitionElem,
    expr: &Node,
    text: &str,
) -> SqlResult<(i16, Option<Node>)> {
    let mut expr = expr;
    while let Node::CollateExpr(collate) = expr
        && let Some(arg) = &collate.arg
    {
        expr = arg;
    }
    let mut attributes = teseladb_rel_nodes::Bitmapset::default();
    pull_varattnos(expr, 1, &mut attributes)?;
    let mut numbers: Vec<i16> =
        attributes.iter().map(|i| (i as i32 + FIRST_LOW_INVALID_ATTRIBUTE) as i16).collect();
    // The whole row is all its columns.
    if numbers.contains(&0) {
        numbers.retain(|n| *n < 0);
        numbers.extend(1..=table.desc.len() as i16);
    }
    for number in numbers {
        if number < 0 {
            return Err(wrong("partition key expressions cannot contain system column references"));
        }
        if table.desc.attribute(number).is_some_and(|a| a.generated != 0) {
            let name = get_attname(s, table.oid, number, false)?.unwrap_or_default();
            return Err(generated(&name).at(text, element.location));
        }
    }
    if let Node::Var(var) = expr
        && var.varattno > 0
    {
        return Ok((var.varattno, None));
    }
    // What the reference keeps is the expression as it was written, and what it looks at is the one it would run.
    let planned = eval_const_expressions(s, None, None, expr.clone())?;
    if contain_mutable_functions(s, &planned)? {
        return Err(wrong("functions in partition key expression must be marked IMMUTABLE"));
    }
    if matches!(planned, Node::Const(_)) {
        return Err(wrong("cannot use constant expression as partition key"));
    }
    Ok((0, Some(expr.clone())))
}

fn default_class(s: &mut Session, type_oid: Oid, method: Oid, name: &str) -> SqlResult<Oid> {
    let class = default_opclass(s, type_oid, method)?;
    if class.is_valid() {
        return Ok(class);
    }
    let of = format_type_be(s, type_oid)?;
    let message =
        format!("data type {of} has no default operator class for access method \"{name}\"");
    Err(SqlError::new(states::UNDEFINED_OBJECT, message).hint(format!(
        "You must specify a {name} operator class or define a default {name} operator class for the data type."
    )))
}

fn named_class(
    s: &mut Session,
    names: &[Node],
    type_oid: Oid,
    method: Oid,
    method_name: &str,
) -> SqlResult<Oid> {
    let name = qualified_name(s, names)?;
    let absent = |name: &str| {
        let message =
            format!("operator class \"{name}\" does not exist for access method \"{method_name}\"");
        SqlError::new(states::UNDEFINED_OBJECT, message)
    };
    let class = match &name.schema {
        Some(schema) => {
            let schema = lookup_explicit_namespace(s, schema, false)?;
            let keys = [method.into(), name.name.as_str().into(), schema.into()];
            s.lookup(CacheId::Claamnamensp, &keys)?
                .map(|r| r.oid(pg_opclass::OID))
                .transpose()?
                .ok_or_else(|| absent(&name_list_to_string(names)))?
        }
        None => {
            let catalog = pg_opclass::OPERATOR_CLASS_RELATION_ID;
            let class = find_in_path(s, catalog, &[method.into()], &name.name)?;
            if !class.is_valid() {
                return Err(absent(&name.name));
            }
            class
        }
    };
    let input = get_opclass_input_type(s, class)?;
    if !is_binary_coercible(s, type_oid, input)? {
        let (name, of) = (name_list_to_string(names), format_type_be(s, type_oid)?);
        let message = format!("operator class \"{name}\" does not accept data type {of}");
        return Err(SqlError::new(states::DATATYPE_MISMATCH, message));
    }
    Ok(class)
}

/// That a type can be that of a column of a key, whose name is `name`, or that of a column inside its rows.
fn check_type(
    s: &mut Session,
    name: &str,
    type_oid: Oid,
    collation: Oid,
    inside: &mut Vec<Oid>,
    of_key: bool,
) -> SqlResult<()> {
    s.check_stack()?;
    let wrong = |message: String| SqlError::new(states::INVALID_TABLE_DEFINITION, message);
    let what = || match of_key {
        true => format!("partition key column {name}"),
        false => format!("column \"{name}\""),
    };
    match get_typtype(s, type_oid)? {
        pg_type::TYPTYPE_PSEUDO => {
            let of = format_type_be(s, type_oid)?;
            return Err(wrong(format!("{} has pseudo-type {of}", what())));
        }
        pg_type::TYPTYPE_DOMAIN => {
            let base = get_base_type(s, type_oid)?;
            check_type(s, name, base, collation, inside, of_key)?;
        }
        pg_type::TYPTYPE_COMPOSITE => {
            if inside.contains(&type_oid) {
                let of = format_type_be(s, type_oid)?;
                return Err(wrong(format!(
                    "composite type {of} cannot be made a member of itself"
                )));
            }
            inside.push(type_oid);
            let rows = s.type_info(type_oid)?.relation;
            let desc = s.relation(rows)?.desc.clone();
            for column in desc.attributes.iter().filter(|c| !c.dropped) {
                check_type(s, &column.name, column.type_oid, column.collation, inside, false)?;
            }
            inside.pop();
        }
        pg_type::TYPTYPE_RANGE => {
            let (of, by) = (get_range_subtype(s, type_oid)?, get_range_collation(s, type_oid)?);
            check_type(s, name, of, by, inside, of_key)?;
        }
        pg_type::TYPTYPE_MULTIRANGE => {
            let range = get_multirange_range(s, type_oid)?;
            check_type(s, name, range, Oid::INVALID, inside, of_key)?;
        }
        _ => {
            let element = get_element_type(s, type_oid)?;
            if element.is_valid() {
                check_type(s, name, element, collation, inside, of_key)?;
            }
        }
    }
    if !collation.is_valid() && type_is_collatable(s, type_oid)? {
        let of = format_type_be(s, type_oid)?;
        let message = format!("no collation was derived for {} with collatable type {of}", what());
        return Err(wrong(message).hint("Use the COLLATE clause to set the collation explicitly."));
    }
    Ok(())
}

fn store_key(s: &mut Session, table: Oid, strategy: u8, columns: Vec<Column>) -> SqlResult<()> {
    let exprs: Vec<Node> = columns.iter().filter_map(|c| c.expr.clone()).collect();
    let row = PgPartitionedTable {
        partrelid: table,
        partstrat: strategy,
        partnatts: columns.len() as i16,
        partdefid: Oid::INVALID,
        partattrs: Vector(columns.iter().map(|c| c.attribute).collect()),
        partclass: Vector(columns.iter().map(|c| c.class).collect()),
        partcollation: Vector(columns.iter().map(|c| c.collation).collect()),
        partexprs: (!exprs.is_empty()).then(|| to_text(&Node::List(exprs.clone()))),
    };
    s.catalog().insert(s, PgPartitionedTable::CATALOG, row.row())?;
    let itself = ObjectAddress::new(pg_class::RELATION_RELATION_ID, table);
    let mut on = Vec::new();
    for column in &columns {
        on.push(ObjectAddress::new(pg_opclass::OPERATOR_CLASS_RELATION_ID, column.class));
        if column.collation.is_valid() && column.collation != pg_collation::DEFAULT_COLLATION_OID {
            on.push(ObjectAddress::new(pg_collation::COLLATION_RELATION_ID, column.collation));
        }
    }
    record_unique(s, itself, on, DependencyType::Normal)?;
    // A column of the key cannot be dropped alone.
    for column in columns.iter().filter(|c| c.attribute != 0) {
        let of = ObjectAddress::column(table, column.attribute);
        record(s, of, itself, DependencyType::Internal)?;
    }
    if !exprs.is_empty() {
        let exprs = Node::List(exprs);
        let entry = RangeTblEntry {
            rtekind: RTEKind::RteRelation,
            relid: table,
            relkind: s.relation(table)?.kind,
            ..RangeTblEntry::default()
        };
        check_usage_of_types(s, &exprs, &[entry.into()])?;
        let (how, own) = (DependencyType::Normal, DependencyType::Internal);
        record_on_single_relation(s, itself, &exprs, table, how, own, true)?;
    }
    Ok(())
}

/// That the user can use the types in an expression over the columns of some tables.
pub fn check_usage_of_types(s: &mut Session, expr: &Node, tables: &[Node]) -> SqlResult<()> {
    let user = s.user;
    let types = pg_type::TYPE_RELATION_ID;
    let used = references_of(s, expr, tables)?;
    // Nothing is recorded on the pinned types, so they are not checked either.
    for object in used.iter().filter(|o| o.catalog == types && !is_pinned(types, o.object)) {
        let result = object_check(s, types, object.object, user, ACL_USAGE)?;
        if result != AclResult::Ok {
            let element = get_element_type(s, object.object)?;
            let of = if element.is_valid() { element } else { object.object };
            let name = format_type_be(s, of)?;
            return Err(denied(result, ObjectType::ObjectType, &name));
        }
    }
    Ok(())
}

/// Forgets the key of a partitioned table that is being dropped.
pub fn remove_key(s: &mut Session, table: Oid) -> SqlResult<()> {
    let Some(row) = s.lookup(CacheId::Partrelid, &[table.into()])? else {
        return Err(SqlError::internal(format!(
            "cache lookup failed for partition key of relation {table}"
        )));
    };
    s.catalog().delete(s, PgPartitionedTable::CATALOG, &row)
}
