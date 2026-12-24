//! Translated from the part of `transformIndexConstraint` of parser/parse_utilcmd.c of the reference (see NOTICE) about `USING
//! INDEX`: a constraint over an index there is already.

use teseladb_rel_catalog::bootstrap::SYSTEM_COLUMNS;
use teseladb_rel_catalog::dependency::index_constraint;
use teseladb_rel_catalog::forms::{Form, PgIndex};
use teseladb_rel_catalog::lsyscache::{get_attoptions, get_relname_relid};
use teseladb_rel_catalog::relcache::{index_expressions, index_predicate};
use teseladb_rel_catalog::typcache::default_opclass;
use teseladb_rel_core::ids::pg_am::BTREE_AM_OID;
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult, SqlState, states};
use teseladb_rel_nodes::{ConstrType, Constraint, Node};

use super::not_null;
use super::table::Table;

const CANNOT: &str = "Cannot create a primary key or unique constraint using such an index.";

/// The name, the type and the collation of a column of a table by its number.
fn column(table: &Relation, number: i16) -> Option<(String, Oid, Oid)> {
    if let Some(system) = SYSTEM_COLUMNS.iter().find(|c| c.2 == number) {
        return Some((system.0.to_owned(), system.1, Oid::INVALID));
    }
    let place = usize::try_from(number).ok()?.checked_sub(1)?;
    let found = table.desc.attributes.get(place)?;
    Some((found.name.to_string(), found.type_oid, found.collation))
}

impl Table<'_> {
    /// Checks that an index can be that of a constraint, puts its columns in the constraint and gives its identifier.
    pub fn use_index(
        &mut self,
        s: &mut Session,
        constraint: &mut Constraint,
        name: &str,
    ) -> SqlResult<Oid> {
        let at = constraint.location;
        let fail = |code: SqlState, message: String| Err(self.p.error(code, message, at));
        let wrong = |message: String| {
            Err(self.p.error(states::WRONG_OBJECT_TYPE, message, at).detail(CANNOT))
        };
        let Some(table) = &self.existing else {
            let message = "cannot use an existing index in CREATE TABLE";
            return fail(states::FEATURE_NOT_SUPPORTED, message.to_owned());
        };
        let oid = get_relname_relid(s, name, table.namespace)?;
        if !oid.is_valid() {
            return fail(states::UNDEFINED_OBJECT, format!("index \"{name}\" does not exist"));
        }
        let relation = s.relation(oid)?;
        let Some(index) = &relation.index else {
            let message = format!("\"{name}\" is not an index");
            return Err(SqlError::new(states::WRONG_OBJECT_TYPE, message));
        };
        let form = PgIndex::of(&index.row)?;
        let unready = states::OBJECT_NOT_IN_PREREQUISITE_STATE;
        if index_constraint(s, oid)?.is_valid() {
            let message = format!("index \"{name}\" is already associated with a constraint");
            return fail(unready, message);
        }
        if form.indrelid != table.oid {
            let message = format!("index \"{name}\" does not belong to table \"{}\"", table.name);
            return fail(unready, message);
        }
        if !form.indisvalid {
            return fail(unready, format!("index \"{name}\" is not valid"));
        }
        if !form.indisunique {
            return wrong(format!("\"{name}\" is not a unique index"));
        }
        if !index_expressions(index)?.is_empty() {
            return wrong(format!("index \"{name}\" contains expressions"));
        }
        if !index_predicate(index)?.is_empty() {
            return wrong(format!("\"{name}\" is a partial index"));
        }
        if !form.indimmediate && !constraint.deferrable {
            let message = format!("\"{name}\" is a deferrable index");
            return Err(self
                .p
                .error(states::WRONG_OBJECT_TYPE, message, at)
                .detail("Cannot create a non-deferrable constraint using a deferrable index."));
        }
        if index.method != BTREE_AM_OID {
            return fail(states::WRONG_OBJECT_TYPE, format!("index \"{name}\" is not a btree"));
        }
        for (i, number) in index.columns.iter().enumerate() {
            let Some((column, of_type, collation)) = column(table, *number) else {
                let message = format!("invalid column {number} of index \"{name}\"");
                return Err(SqlError::internal(message));
            };
            if i >= index.key_columns {
                constraint.including.push(Node::string(column));
                continue;
            }
            let place = i as i16 + 1;
            let is_plain = index.classes[i] == default_opclass(s, of_type, index.method)?
                && index.collations[i] == collation
                && index.options[i] == 0
                && get_attoptions(s, oid, place)?.is_none();
            if !is_plain {
                return wrong(format!(
                    "index \"{name}\" column number {place} does not have default sorting behavior"
                ));
            }
            if constraint.contype == ConstrType::ConstrPrimary {
                self.not_nulls.push(not_null(&column));
            }
            constraint.keys.push(Node::string(column));
        }
        Ok(oid)
    }
}
