//! Translated from `refresh_by_match_merge` of commands/matview.c of the reference (see NOTICE): the refresh that lets others read, which only writes the rows that are not the same.

use teseladb_rel_catalog::forms::{Form, PgIndex};
use teseladb_rel_catalog::lsyscache::{
    get_namespace_name, get_opclass_family, get_opclass_input_type,
    get_opfamily_member_for_cmptype, quote_qualified_identifier,
};
use teseladb_rel_core::relation::Relation;
use teseladb_rel_core::security::SecurityContext;
use teseladb_rel_core::services::SpiResult;
use teseladb_rel_core::table_use::ViewMaintenance;
use teseladb_rel_core::{HashMap, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::CompareType;

use super::refresh::is_usable_unique_index;
use crate::cast::text_of;
use crate::operator_text::operator_clause;

fn run(s: &mut Session, text: &str, limit: u64) -> SqlResult<SpiResult> {
    let spi = s.spi();
    let plan = spi.prepare(s, text, &[])?;
    spi.execute(s, &plan, &[], false, limit)
}

fn full_name(s: &mut Session, relation: &Relation, suffix: &str) -> SqlResult<String> {
    let schema = get_namespace_name(s, relation.namespace)?;
    let name = format!("{}{suffix}", relation.name);
    Ok(quote_qualified_identifier(s, schema.as_deref(), &name))
}

/// The conditions that make two rows the same one: that the columns of the unique indexes are equal.
fn conditions(s: &mut Session, view: &Relation) -> SqlResult<Vec<String>> {
    // The last operator each column was compared by: two indexes over a column ask for one condition.
    let mut used: HashMap<i16, Oid> = HashMap::default();
    let mut all = Vec::new();
    for index in &view.indexes {
        let index = s.relation(*index)?;
        let Some(info) = &index.index else { continue };
        if !is_usable_unique_index(s, &index)? {
            continue;
        }
        let of = PgIndex::of(&info.row)?;
        let keys = of.indkey.0.iter().zip(&of.indclass.0).take(of.indnkeyatts as usize);
        for (&column, &class) in keys {
            let family = get_opclass_family(s, class)?;
            let taken = get_opclass_input_type(s, class)?;
            let equal = CompareType::CompareEq;
            let operator = get_opfamily_member_for_cmptype(s, family, taken, taken, equal)?;
            if !operator.is_valid() {
                return Err(SqlError::internal(format!(
                    "missing equality operator for ({taken},{taken}) in opfamily {family}"
                )));
            }
            if used.insert(column, operator) == Some(operator) {
                continue;
            }
            let of = view.desc.attribute(column).ok_or_else(|| {
                SqlError::internal(format!("an index is over the column {column}"))
            })?;
            let new = quote_qualified_identifier(s, Some("newdata"), &of.name);
            let old = quote_qualified_identifier(s, Some("mv"), &of.name);
            all.push(operator_clause(s, (&new, of.type_oid), operator, (&old, of.type_oid))?);
        }
    }
    Ok(all)
}

/// Fails if a row without nulls is twice among the new ones: the match cannot tell them apart.
fn check_duplicates(s: &mut Session, view: &Relation, new: &str) -> SqlResult<()> {
    let text = format!(
        "SELECT newdata.*::{new} FROM {new} newdata WHERE newdata.* IS NOT NULL AND EXISTS \
         (SELECT 1 FROM {new} newdata2 WHERE newdata2.* IS NOT NULL \
         AND newdata2.* OPERATOR(pg_catalog.*=) newdata.* \
         AND newdata2.ctid OPERATOR(pg_catalog.<>) newdata.ctid)"
    );
    let found = run(s, &text, 1)?;
    let Some(row) = found.rows.first() else { return Ok(()) };
    let written = match (row.get(1), found.desc.attributes.first()) {
        (Some(value), Some(of)) => text_of(s, value, of.type_oid)?,
        _ => String::new(),
    };
    let message = format!(
        "new data for materialized view \"{}\" contains duplicate rows without any null columns",
        view.name
    );
    Err(SqlError::new(states::CARDINALITY_VIOLATION, message).detail(format!("Row: {written}")))
}

/// Puts in a materialized view the changes between its rows and those of a table with the new ones, and drops the table.
/// `outside` is what the command could not do before it ran as the owner.
pub(super) fn refresh_by_match(
    s: &mut Session,
    view: Oid,
    table: Oid,
    outside: SecurityContext,
) -> SqlResult<()> {
    let view = s.relation(view)?;
    let table = s.relation(table)?;
    let name = full_name(s, &view, "")?;
    let new = full_name(s, &table, "")?;
    let diff = full_name(s, &table, "_2")?;
    run(s, &format!("ANALYZE {new}"), 0)?;
    check_duplicates(s, &view, &new)?;

    // A temporary table cannot be made in a restricted operation. The column of a type of others is added inside again.
    let restricted = *s.slot::<SecurityContext>();
    *s.slot::<SecurityContext>() = SecurityContext { local_user: true, ..outside };
    let made = run(s, &format!("CREATE TEMP TABLE {diff} (tid pg_catalog.tid)"), 0);
    *s.slot::<SecurityContext>() = restricted;
    made?;
    run(s, &format!("ALTER TABLE {diff} ADD COLUMN newdata {new}"), 0)?;

    let conditions = conditions(s, &view)?;
    if conditions.is_empty() {
        let name = &view.name;
        return Err(SqlError::unsupported(format!(
            "could not find suitable unique index on materialized view \"{name}\""
        )));
    }
    let text = format!(
        "INSERT INTO {diff} SELECT mv.ctid AS tid, newdata.*::{new} AS newdata \
         FROM {name} mv FULL JOIN {new} newdata ON ({} \
         AND newdata.* OPERATOR(pg_catalog.*=) mv.*) \
         WHERE newdata.* IS NULL OR mv.* IS NULL ORDER BY tid",
        conditions.join(" AND ")
    );
    run(s, &text, 0)?;
    run(s, &format!("ANALYZE {diff}"), 0)?;

    // Who calls puts the count back, also when this fails.
    s.slot::<ViewMaintenance>().0 += 1;
    let gone = format!(
        "DELETE FROM {name} mv WHERE ctid OPERATOR(pg_catalog.=) ANY \
         (SELECT diff.tid FROM {diff} diff WHERE diff.tid IS NOT NULL AND diff.newdata IS NULL)"
    );
    run(s, &gone, 0)?;
    let added =
        format!("INSERT INTO {name} SELECT (diff.newdata).* FROM {diff} diff WHERE tid IS NULL");
    run(s, &added, 0)?;
    s.slot::<ViewMaintenance>().0 -= 1;
    run(s, &format!("DROP TABLE {diff}, {new}"), 0)?;
    Ok(())
}
