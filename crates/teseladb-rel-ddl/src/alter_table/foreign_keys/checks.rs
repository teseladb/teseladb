//! What a new foreign key has to meet. Translated from commands/tablecmds.c of the reference (see NOTICE).

use teseladb_rel_catalog::coercion::{
    CoercionPath, can_coerce_types, find_coercion_pathway, is_polymorphic,
};
use teseladb_rel_catalog::forms::{Form, PgAttribute, PgIndex};
use teseladb_rel_catalog::lsyscache::{
    format_type_be, get_am_name, get_base_type, get_collation_isdeterministic, get_collation_name,
    get_opclass_method, get_opclass_opfamily_and_input_type, get_opfamily_member,
    get_opfamily_name, index_am_translate_compare_type,
};
use teseladb_rel_core::ids::pg_attribute::ATTRIBUTE_GENERATED_VIRTUAL;
use teseladb_rel_core::ids::pg_class::{
    RELKIND_PARTITIONED_TABLE, RELKIND_RELATION, RELPERSISTENCE_PERMANENT, RELPERSISTENCE_TEMP,
    RELPERSISTENCE_UNLOGGED,
};
use teseladb_rel_core::ids::pg_type::{ANYMULTIRANGEOID, ANYRANGEOID};
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_lang::tables::{is_other_temp, refuse_catalog};
use teseladb_rel_nodes::{
    CoercionContext, CompareType, Constraint, FKCONSTR_ACTION_CASCADE, FKCONSTR_ACTION_RESTRICT,
    FKCONSTR_ACTION_SETDEFAULT, FKCONSTR_ACTION_SETNULL, Node,
};

use super::super::{column_named, invalid_table, not_now, wrong_kind};
use super::invalid_key;
use crate::index::operator_of_class;
use crate::rows::column;

/// The most columns a foreign key has.
const MOST_KEYS: usize = 32;

/// Fails if a table cannot have a foreign key to another.
pub(super) fn tables(
    s: &mut Session,
    of: &Relation,
    pk: &Relation,
    recurse: bool,
) -> SqlResult<()> {
    if !recurse && of.kind == RELKIND_PARTITIONED_TABLE {
        return Err(wrong_kind(format!(
            "cannot use ONLY for foreign key on partitioned table \"{}\" referencing relation \"{}\"",
            of.name, pk.name
        )));
    }
    if !matches!(pk.kind, RELKIND_RELATION | RELKIND_PARTITIONED_TABLE) {
        return Err(wrong_kind(format!("referenced relation \"{}\" is not a table", pk.name)));
    }
    refuse_catalog(s, pk)?;
    let refused = match (of.persistence, pk.persistence) {
        (RELPERSISTENCE_PERMANENT, RELPERSISTENCE_PERMANENT) => return Ok(()),
        (RELPERSISTENCE_PERMANENT, _) => {
            "constraints on permanent tables may reference only permanent tables"
        }
        (RELPERSISTENCE_UNLOGGED, RELPERSISTENCE_TEMP) => {
            "constraints on unlogged tables may reference only permanent or unlogged tables"
        }
        (RELPERSISTENCE_TEMP, RELPERSISTENCE_TEMP) => {
            if !is_other_temp(s, pk)? && !is_other_temp(s, of)? {
                return Ok(());
            }
            "constraints on temporary tables must involve temporary tables of this session"
        }
        (RELPERSISTENCE_TEMP, _) => {
            "constraints on temporary tables may reference only temporary tables"
        }
        _ => return Ok(()),
    };
    Err(invalid_table(refused))
}

/// The columns of a table with some names: `transformColumnNameList`.
pub(super) fn columns(s: &mut Session, table: Oid, names: &[Node]) -> SqlResult<Vec<PgAttribute>> {
    let mut found = Vec::with_capacity(names.len());
    for name in names {
        let name = name.as_string().unwrap_or_default();
        let column = column_named(s, table, name)?.ok_or_else(|| {
            let text =
                format!("column \"{name}\" referenced in foreign key constraint does not exist");
            SqlError::new(states::UNDEFINED_COLUMN, text)
        })?;
        if column.attnum < 0 {
            return Err(SqlError::unsupported("system columns cannot be used in foreign keys"));
        }
        if found.len() >= MOST_KEYS {
            let text = format!("cannot have more than {MOST_KEYS} keys in a foreign key");
            return Err(SqlError::new(states::TOO_MANY_COLUMNS, text));
        }
        found.push(column);
    }
    Ok(found)
}

/// The columns of `ON DELETE SET … (…)`, each once.
pub(super) fn set_columns(
    s: &mut Session,
    table: Oid,
    own: &[PgAttribute],
    names: &[Node],
) -> SqlResult<Vec<i16>> {
    let mut out = Vec::new();
    for column in columns(s, table, names)? {
        if !own.iter().any(|c| c.attnum == column.attnum) {
            let text = format!(
                "column \"{}\" referenced in ON DELETE SET action must be part of foreign key",
                column.attname
            );
            return Err(SqlError::new(states::INVALID_COLUMN_REFERENCE, text));
        }
        if !out.contains(&column.attnum) {
            out.push(column.attnum);
        }
    }
    Ok(out)
}

/// The key a foreign key points to.
pub(super) struct Target {
    pub index: Oid,
    pub columns: Vec<PgAttribute>,
    pub classes: Vec<Oid>,
    /// Whether it is one `WITHOUT OVERLAPS`.
    pub overlaps: bool,
}

/// The primary key of a table.
pub(super) fn primary_key(s: &mut Session, pk: &Relation) -> SqlResult<Target> {
    for index in &pk.indexes {
        let of = s.relation(*index)?;
        let Some(info) = &of.index else { continue };
        let row = PgIndex::of(&info.row)?;
        if !row.indisprimary || !row.indisvalid {
            continue;
        }
        if !row.indimmediate {
            let text =
                format!("cannot use a deferrable primary key for referenced table \"{}\"", pk.name);
            return Err(not_now(text));
        }
        let keys = &info.columns[..info.key_columns];
        let columns = keys.iter().map(|n| column(s, pk.oid, *n)).collect::<SqlResult<_>>()?;
        let classes = info.classes.clone();
        return Ok(Target { index: *index, columns, classes, overlaps: row.indisexclusion });
    }
    let text = format!("there is no primary key for referenced table \"{}\"", pk.name);
    Err(SqlError::new(states::UNDEFINED_OBJECT, text))
}

/// The unique index over some columns, in any order.
pub(super) fn unique_key(
    s: &mut Session,
    pk: &Relation,
    columns: Vec<PgAttribute>,
    period: bool,
) -> SqlResult<Target> {
    for (i, column) in columns.iter().enumerate() {
        if columns[..i].iter().any(|c| c.attnum == column.attnum) {
            let text = "foreign key referenced-columns list must not contain duplicates";
            return Err(invalid_key(text));
        }
    }
    let mut deferrable = false;
    for index in &pk.indexes {
        let of = s.relation(*index)?;
        let Some(info) = &of.index else { continue };
        let row = PgIndex::of(&info.row)?;
        let of_kind = if period { row.indisexclusion } else { row.indisunique };
        if info.key_columns != columns.len()
            || !of_kind
            || !row.indisvalid
            || row.indpred.is_some()
            || row.indexprs.is_some()
        {
            continue;
        }
        let place =
            |c: &PgAttribute| info.columns[..info.key_columns].iter().position(|n| *n == c.attnum);
        let Some(places) = columns.iter().map(place).collect::<Option<Vec<_>>>() else { continue };
        if period && places.last().is_some_and(|p| p + 1 != columns.len()) {
            continue;
        }
        if !row.indimmediate {
            deferrable = true;
            continue;
        }
        let classes = places.iter().map(|p| info.classes[*p]).collect();
        return Ok(Target { index: *index, columns, classes, overlaps: row.indisexclusion });
    }
    if deferrable {
        return Err(not_now(format!(
            "cannot use a deferrable unique constraint for referenced table \"{}\"",
            pk.name
        )));
    }
    Err(invalid_key(format!(
        "there is no unique constraint matching given keys for referenced table \"{}\"",
        pk.name
    )))
}

/// Fails if what a key does with its rows cannot be done to its columns.
pub(super) fn actions(key: &Constraint, own: &[PgAttribute]) -> SqlResult<()> {
    let (update, delete) = (key.fk_upd_action, key.fk_del_action);
    let sets = |action| matches!(action, FKCONSTR_ACTION_SETNULL | FKCONSTR_ACTION_SETDEFAULT);
    for column in own.iter().filter(|c| c.attgenerated != 0) {
        let bad = if sets(update) || update == FKCONSTR_ACTION_CASCADE {
            "ON UPDATE"
        } else if sets(delete) {
            "ON DELETE"
        } else if column.attgenerated == ATTRIBUTE_GENERATED_VIRTUAL {
            return Err(SqlError::unsupported(
                "foreign key constraints on virtual generated columns are not supported",
            ));
        } else {
            continue;
        };
        let text =
            format!("invalid {bad} action for foreign key constraint containing generated column");
        return Err(SqlError::new(states::SYNTAX_ERROR, text));
    }
    let acts = |action| {
        sets(action) || matches!(action, FKCONSTR_ACTION_RESTRICT | FKCONSTR_ACTION_CASCADE)
    };
    if key.fk_with_period {
        for (action, name) in [(update, "ON UPDATE"), (delete, "ON DELETE")] {
            if acts(action) {
                let text =
                    format!("unsupported {name} action for foreign key constraint using PERIOD");
                return Err(SqlError::unsupported(text));
            }
        }
    }
    Ok(())
}

/// The operators of a foreign key, one of each for each column.
pub(super) struct Operators {
    /// Key equal to foreign key.
    pub to_key: Vec<Oid>,
    /// Key equal to key.
    pub of_key: Vec<Oid>,
    /// Foreign key equal to foreign key.
    pub of_own: Vec<Oid>,
    /// Whether the rows met it before the change of the types that makes it again.
    pub checked: bool,
}

/// How a column gets to the type of an operator: `findFkeyCast`.
fn cast(s: &mut Session, to: Oid, from: Oid) -> SqlResult<CoercionPath> {
    if to == from {
        return Ok(CoercionPath::Relabel);
    }
    let found = find_coercion_pathway(s, to, from, CoercionContext::CoercionImplicit)?;
    found.ok_or_else(|| SqlError::internal(format!("could not find cast from {from} to {to}")))
}

pub(super) fn operators(
    s: &mut Session,
    key: &Constraint,
    own: &[PgAttribute],
    target: &Target,
    period: bool,
    old_columns: &[PgAttribute],
) -> SqlResult<Operators> {
    let mut out = Operators {
        to_key: Vec::new(),
        of_key: Vec::new(),
        of_own: Vec::new(),
        checked: !key.old_conpfeqop.is_empty(),
    };
    for (i, (fk, pk)) in own.iter().zip(&target.columns).enumerate() {
        let compare = match period && i + 1 == own.len() {
            true => CompareType::CompareOverlap,
            false => CompareType::CompareEq,
        };
        let (to_key, of_key, of_own, right) =
            operators_of(s, key, (fk, pk), target.classes[i], compare)?;
        check_collations(s, key, fk, pk)?;
        if out.checked {
            out.checked = key.old_conpfeqop.get(i).and_then(super::write::oid_of) == Some(to_key);
        }
        if out.checked
            && let Some(old) = old_columns.iter().find(|c| c.attnum == fk.attnum)
        {
            let same_cast = cast(s, right, old.atttypid)? == cast(s, right, fk.atttypid)?;
            let same_collation = old.attcollation == fk.attcollation
                || get_collation_isdeterministic(s, old.attcollation)?
                    && get_collation_isdeterministic(s, fk.attcollation)?;
            out.checked = same_cast
                && (!is_polymorphic(right) || old.atttypid == fk.atttypid)
                && same_collation;
        }
        out.to_key.push(to_key);
        out.of_key.push(of_key);
        out.of_own.push(of_own);
    }
    Ok(out)
}

fn mismatch(key: &Constraint, code: teseladb_rel_core::SqlState) -> SqlError {
    let name = key.conname.as_deref().unwrap_or_default();
    SqlError::new(code, format!("foreign key constraint \"{name}\" cannot be implemented"))
}

/// The three operators of a column, and the type the first one takes on its right.
fn operators_of(
    s: &mut Session,
    key: &Constraint,
    (fk, pk): (&PgAttribute, &PgAttribute),
    class: Oid,
    compare: CompareType,
) -> SqlResult<(Oid, Oid, Oid, Oid)> {
    let (family, input) = get_opclass_opfamily_and_input_type(s, class)?
        .ok_or_else(|| SqlError::internal(format!("cache lookup failed for opclass {class}")))?;
    let method = get_opclass_method(s, class)?;
    let strategy = index_am_translate_compare_type(s, compare, method, family)?;
    if strategy == 0 {
        let what = match compare {
            CompareType::CompareOverlap => "an overlaps",
            _ => "an equality",
        };
        let family = get_opfamily_name(s, family)?.unwrap_or_default();
        let method = get_am_name(s, method)?.unwrap_or_default();
        let text = format!("could not identify {what} operator for foreign key");
        return Err(SqlError::new(states::UNDEFINED_OBJECT, text).detail(format!(
            "Could not translate compare type {} for operator family \"{family}\" of access method \"{method}\".",
            compare as i32
        )));
    }
    let of_key = get_opfamily_member(s, family, input, input, strategy)?;
    if !of_key.is_valid() {
        return Err(SqlError::internal(format!(
            "missing operator {strategy}({input},{input}) in opfamily {family}"
        )));
    }
    let given = get_base_type(s, fk.atttypid)?;
    let to_key = get_opfamily_member(s, family, input, given, strategy)?;
    if to_key.is_valid() {
        let of_own = get_opfamily_member(s, family, given, given, strategy)?;
        if of_own.is_valid() {
            return Ok((to_key, of_key, of_own, given));
        }
    }
    // The column can be of a type that is converted to that of the class.
    let from = [pk.atttypid, fk.atttypid];
    if can_coerce_types(s, &from, &[input, input], CoercionContext::CoercionImplicit)? {
        return Ok((of_key, of_key, of_key, input));
    }
    let (of_fk, of_pk) = (format_type_be(s, fk.atttypid)?, format_type_be(s, pk.atttypid)?);
    Err(mismatch(key, states::DATATYPE_MISMATCH).detail(format!(
        "Key columns \"{}\" of the referencing table and \"{}\" of the referenced table are of incompatible types: {of_fk} and {of_pk}.",
        fk.attname, pk.attname
    )))
}

fn check_collations(
    s: &mut Session,
    key: &Constraint,
    fk: &PgAttribute,
    pk: &PgAttribute,
) -> SqlResult<()> {
    let (theirs, own) = (pk.attcollation, fk.attcollation);
    if theirs.is_valid() != own.is_valid() {
        return Err(SqlError::internal("key columns are not both collatable"));
    }
    if theirs == own
        || get_collation_isdeterministic(s, theirs)? && get_collation_isdeterministic(s, own)?
    {
        return Ok(());
    }
    let own = get_collation_name(s, own)?.unwrap_or_default();
    let theirs = get_collation_name(s, theirs)?.unwrap_or_default();
    Err(mismatch(key, states::COLLATION_MISMATCH).detail(format!(
        "Key columns \"{}\" of the referencing table and \"{}\" of the referenced table have incompatible collations: \"{own}\" and \"{theirs}\".  If either collation is nondeterministic, then both collations have to be the same.",
        fk.attname, pk.attname
    )))
}

/// Fails if the class of a period lacks an operator the triggers use: `FindFKPeriodOpers`.
pub(super) fn period_operators(s: &mut Session, class: Oid) -> SqlResult<()> {
    let (_, input) = get_opclass_opfamily_and_input_type(s, class)?
        .ok_or_else(|| SqlError::internal(format!("cache lookup failed for opclass {class}")))?;
    if input != ANYRANGEOID && input != ANYMULTIRANGEOID {
        return Err(SqlError::unsupported("invalid type for PERIOD part of foreign key")
            .detail("Only range and multirange are supported."));
    }
    let how = CompareType::CompareContainedBy;
    operator_of_class(s, class, Oid::INVALID, how)?;
    operator_of_class(s, class, ANYMULTIRANGEOID, how)?;
    Ok(())
}
