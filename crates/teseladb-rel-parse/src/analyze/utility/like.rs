//! Translated from `transformTableLikeClause` and `expandTableLikeClause` of parser/parse_utilcmd.c, and from
//! `RelationGetNotNullConstraints` of catalog/pg_constraint.c, of the reference (see NOTICE): `LIKE` in `CREATE TABLE`.

use teseladb_rel_catalog::acl;
use teseladb_rel_catalog::dependency::{check_types_of_expression, identity_sequence};
use teseladb_rel_catalog::forms::{Form, PgAttrdef, PgAttribute, PgClass, PgConstraint};
use teseladb_rel_catalog::lsyscache::{get_attname, get_namespace_name};
use teseladb_rel_catalog::namespace::{Lookup, range_var_relid};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::object::address::{relation_constraint, relkind_not_supported};
use teseladb_rel_catalog::relcache::{constraints, statistics_objects};
use teseladb_rel_core::ids::pg_class::{
    RELATION_RELATION_ID, RELKIND_COMPOSITE_TYPE, RELKIND_FOREIGN_TABLE, RELKIND_MATVIEW,
    RELKIND_PARTITIONED_TABLE, RELKIND_RELATION, RELKIND_VIEW,
};
use teseladb_rel_core::ids::pg_constraint::{
    CONSTRAINT_CHECK, CONSTRAINT_NOTNULL, CONSTRAINT_RELATION_ID,
};
use teseladb_rel_core::ids::pg_statistic_ext::STATISTIC_EXT_RELATION_ID;
use teseladb_rel_core::ids::pg_type::TYPE_RELATION_ID;
use teseladb_rel_core::ids::{CacheId, pg_attrdef};
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::definitions::{CommandFacts, IndexClone};
use teseladb_rel_nodes::partition::{map_by_name, map_variables};
use teseladb_rel_nodes::{ACL_SELECT, ACL_USAGE};
use teseladb_rel_nodes::{
    AlterTableCmd, AlterTableStmt, AlterTableType, ConstrType, Constraint, Node, ObjectType,
    TableLikeClause, TableLikeOption, from_text, to_text,
};

use super::clone::{clone_index, clone_statistics};
use super::table::{Table, add_constraint_step};
use super::{column_def, comment, comment_of};
use crate::analyze::relation::ACCESS_SHARE;
use crate::grammar::build::range_var;

/// The methods that compress the values of a column, by their letter.
const COMPRESSIONS: [(u8, &str); 2] = [(b'p', "pglz"), (b'l', "lz4")];

fn has(like: &TableLikeClause, option: TableLikeOption) -> bool {
    like.options & option as u32 != 0
}

/// The row of a column in `pg_attribute`.
pub(super) fn attribute_row(s: &mut Session, table: Oid, number: i16) -> SqlResult<PgAttribute> {
    let row = s.lookup(CacheId::Attnum, &[table.into(), number.into()])?;
    let missing =
        || SqlError::internal(format!("cache lookup failed for attribute {number} of {table}"));
    PgAttribute::of(row.ok_or_else(missing)?.as_ref())
}

/// The number of the column at this place of the row, from 0.
pub(super) fn number_at(place: usize) -> SqlResult<i16> {
    i16::try_from(place + 1).map_err(|_| SqlError::internal("a table has too many columns"))
}

/// A constraint of a relation by its name, as an object.
fn constraint_address(s: &mut Session, table: Oid, name: &str) -> SqlResult<ObjectAddress> {
    Ok(ObjectAddress::new(CONSTRAINT_RELATION_ID, relation_constraint(s, table, name, false)?))
}

/// The constraints of a relation of one kind, by their names.
fn constraints_of(s: &mut Session, table: Oid, kind: u8) -> SqlResult<Vec<PgConstraint>> {
    let mut found = constraints(s, table)?;
    found.retain(|c| c.contype == kind);
    found.sort_by(|a, b| a.conname.cmp(&b.conname));
    Ok(found)
}

/// `RelationGetNotNullConstraints`: the `NOT NULL` of a relation, as a command writes them.
fn not_null_constraints(s: &mut Session, table: Oid) -> SqlResult<Vec<Constraint>> {
    let mut made = Vec::new();
    for form in constraints_of(s, table, CONSTRAINT_NOTNULL)? {
        let Some([column]) = form.conkey.as_deref() else {
            let message = format!("conkey is not a 1-D smallint array for constraint {}", form.oid);
            return Err(SqlError::internal(message));
        };
        let column = get_attname(s, table, *column, false)?.unwrap_or_default();
        made.push(Constraint {
            contype: ConstrType::ConstrNotnull,
            conname: Some(form.conname),
            location: -1,
            keys: vec![Node::string(column)],
            is_enforced: true,
            skip_validation: !form.convalidated,
            initially_valid: true,
            is_no_inherit: form.connoinherit,
            ..Constraint::default()
        });
    }
    Ok(made)
}

impl Table<'_> {
    /// The columns of another relation. What needs those of this table to be there is left for `table_like`.
    pub fn add_like(&mut self, s: &mut Session, mut like: TableLikeClause) -> SqlResult<()> {
        use TableLikeOption::*;
        let source = self.like_source(s, &like)?;
        for (i, a) in source.desc.attributes.iter().enumerate().filter(|(_, a)| !a.dropped) {
            let number = number_at(i)?;
            let row = attribute_row(s, source.oid, number)?;
            let mut column = column_def(&a.name, a.type_oid, a.type_mod, a.collation);
            if a.has_default && a.generated != 0 && has(&like, CreateTableLikeGenerated) {
                column.generated = a.generated;
            }
            if a.identity != 0 && has(&like, CreateTableLikeIdentity) && !self.is_foreign {
                let sequence = identity_sequence(s, source.oid, number, false)?;
                let sequence_options = s.slot::<CommandFacts>().sequence_options;
                let options = sequence_options(s, sequence)?.into_iter().map(Node::from).collect();
                self.add_like_identity(s, &mut column, options)?;
                column.identity = a.identity;
            }
            if has(&like, CreateTableLikeStorage) && !self.is_foreign {
                column.storage = row.attstorage;
            }
            if has(&like, CreateTableLikeCompression) && !self.is_foreign {
                let method = COMPRESSIONS.iter().find(|m| m.0 == row.attcompression);
                column.compression = method.map(|m| m.1.to_owned());
            }
            if has(&like, CreateTableLikeComments) {
                let of = ObjectAddress {
                    catalog: RELATION_RELATION_ID,
                    object: source.oid,
                    sub: i32::from(number),
                };
                if let Some(text) = comment_of(s, of)? {
                    let made = comment(ObjectType::ObjectColumn, &self.name, &a.name, text);
                    self.after.push(made);
                }
            }
            self.columns.push(column);
        }
        for constraint in not_null_constraints(s, source.oid)? {
            if has(&like, CreateTableLikeComments) {
                let name = constraint.conname.as_deref().unwrap_or_default();
                let of = constraint_address(s, source.oid, name)?;
                if let Some(text) = comment_of(s, of)? {
                    self.after.push(comment(
                        ObjectType::ObjectTabconstraint,
                        &self.name,
                        name,
                        text,
                    ));
                }
            }
            self.not_nulls.push(constraint);
        }
        let later = [
            CreateTableLikeDefaults,
            CreateTableLikeGenerated,
            CreateTableLikeConstraints,
            CreateTableLikeIndexes,
            CreateTableLikeStatistics,
        ];
        if later.into_iter().any(|o| has(&like, o)) {
            like.relation_oid = source.oid;
            self.likes.push(like);
        }
        Ok(())
    }

    /// The relation of a `LIKE`, which the user can read.
    fn like_source(
        &self,
        s: &mut Session,
        like: &TableLikeClause,
    ) -> SqlResult<std::rc::Rc<Relation>> {
        let var = like.relation.as_deref();
        let var = var.ok_or_else(|| SqlError::internal("a LIKE has no relation"))?;
        let how = Lookup { lock: ACCESS_SHARE, ..Lookup::default() };
        let placed = |e| self.p.called_at(e, var.location);
        let oid = range_var_relid(s, var, how, None).map_err(placed)?;
        let source = s.relation(oid).map_err(placed)?;
        if !matches!(
            source.kind,
            RELKIND_RELATION
                | RELKIND_VIEW
                | RELKIND_MATVIEW
                | RELKIND_COMPOSITE_TYPE
                | RELKIND_FOREIGN_TABLE
                | RELKIND_PARTITIONED_TABLE
        ) {
            let message = format!("relation \"{}\" is invalid in LIKE clause", source.name);
            let error = SqlError::new(states::WRONG_OBJECT_TYPE, message);
            return Err(placed(error.detail(relkind_not_supported(source.kind))));
        }
        let user = s.user;
        if source.kind == RELKIND_COMPOSITE_TYPE {
            let of_type = PgClass::of(&source.row)?.reltype;
            let result = acl::object_check(s, TYPE_RELATION_ID, of_type, user, ACL_USAGE)?;
            acl::require(result, ObjectType::ObjectType, &source.name)?;
        } else {
            let result = acl::class_check(s, source.oid, user, ACL_SELECT)?;
            acl::require(result, acl::relation_kind(source.kind), &source.name)?;
        }
        Ok(source)
    }
}

fn whole_row(detail: String) -> SqlError {
    SqlError::unsupported("cannot convert whole-row table reference").detail(detail)
}

pub(crate) fn read_tree(text: &str) -> SqlResult<Node> {
    from_text(text).map_err(|e| SqlError::internal(e.to_string()))
}

/// What a `LIKE` leaves for when the table is made, for `Definitions::table_like`.
pub(super) fn table_like(
    s: &mut Session,
    table: Oid,
    like: &TableLikeClause,
) -> SqlResult<Vec<Node>> {
    use TableLikeOption::*;
    if !like.relation_oid.is_valid() {
        let message = "expandTableLikeClause called on untransformed LIKE clause";
        return Err(SqlError::internal(message));
    }
    let source = s.relation(like.relation_oid)?;
    let child = s.relation(table)?;
    let schema = get_namespace_name(s, child.namespace)?;
    let name = range_var(schema, Some(child.name.clone()), -1);
    let map = map_by_name(s, &child.desc, &source.desc, false)?;
    let mut steps = Vec::new();
    let mut after = Vec::new();
    for (i, a) in source.desc.attributes.iter().enumerate() {
        let wanted =
            if a.generated != 0 { CreateTableLikeGenerated } else { CreateTableLikeDefaults };
        if a.dropped || !a.has_default || !has(like, wanted) {
            continue;
        }
        let number = number_at(i)?;
        let filter = [(pg_attrdef::ADRELID, source.oid.into()), (pg_attrdef::ADNUM, number.into())];
        let rows = s.catalog().scan(s, pg_attrdef::ATTR_DEFAULT_RELATION_ID, &filter)?;
        let row = rows.first().ok_or_else(|| {
            SqlError::internal(format!(
                "default expression not found for attribute {number} of relation \"{}\"",
                source.name
            ))
        })?;
        let mut default = read_tree(&PgAttrdef::of(row)?.adbin)?;
        if map_variables(&mut default, 1, &map, Oid::INVALID)? {
            return Err(whole_row(format!(
                "Generation expression for column \"{}\" contains a whole-row reference to table \"{}\".",
                a.name, source.name
            )));
        }
        let step = AlterTableCmd {
            subtype: AlterTableType::AtCookedColumnDefault,
            num: map[i],
            def: Some(default),
            ..AlterTableCmd::default()
        };
        steps.push(step.into());
    }
    if has(like, CreateTableLikeConstraints) {
        for form in constraints_of(s, source.oid, CONSTRAINT_CHECK)? {
            let kept = read_tree(form.conbin.as_deref().unwrap_or_default())?;
            let mut check = kept.clone();
            if map_variables(&mut check, 1, &map, Oid::INVALID)? {
                return Err(whole_row(format!(
                    "Constraint \"{}\" contains a whole-row reference to table \"{}\".",
                    form.conname, source.name
                )));
            }
            let user = s.user;
            check_types_of_expression(s, &kept, source.oid, user)?;
            if has(like, CreateTableLikeComments) {
                let of = ObjectAddress::new(CONSTRAINT_RELATION_ID, form.oid);
                if let Some(text) = comment_of(s, of)? {
                    let kind = ObjectType::ObjectTabconstraint;
                    after.push(comment(kind, &name, &form.conname, text));
                }
            }
            steps.push(add_constraint_step(Constraint {
                contype: ConstrType::ConstrCheck,
                conname: Some(form.conname),
                location: -1,
                is_enforced: form.conenforced,
                initially_valid: form.conenforced,
                is_no_inherit: form.connoinherit,
                cooked_expr: Some(to_text(&check)),
                skip_validation: true,
                ..Constraint::default()
            }));
        }
    }
    let mut made = Vec::new();
    if !steps.is_empty() {
        let command = AlterTableStmt {
            relation: Some(Box::new(name.clone())),
            cmds: steps,
            objtype: ObjectType::ObjectTable,
            ..AlterTableStmt::default()
        };
        made.push(command.into());
    }
    made.append(&mut after);
    let comments = has(like, CreateTableLikeComments);
    if has(like, CreateTableLikeIndexes) && child.kind != RELKIND_FOREIGN_TABLE {
        for index in &source.indexes {
            let clone = IndexClone { table, source: *index, columns: &map };
            let (mut stmt, _) = clone_index(s, &clone)?;
            if comments {
                stmt.idxcomment = comment_of(s, ObjectAddress::new(RELATION_RELATION_ID, *index))?;
            }
            made.push(stmt.into());
        }
    }
    if has(like, CreateTableLikeStatistics) {
        for statistics in statistics_objects(s, source.oid)? {
            let mut stmt = clone_statistics(s, &name, table, statistics, &map)?;
            if comments {
                let of = ObjectAddress::new(STATISTIC_EXT_RELATION_ID, statistics);
                stmt.stxcomment = comment_of(s, of)?;
            }
            made.push(stmt.into());
        }
    }
    Ok(made)
}
