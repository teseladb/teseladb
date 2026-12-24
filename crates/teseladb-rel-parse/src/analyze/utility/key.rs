//! Translated from `transformIndexConstraints` and `transformIndexConstraint` of parser/parse_utilcmd.c of the reference (see
//! NOTICE): the indexes of the constraints that need one.

use std::rc::Rc;

use teseladb_rel_catalog::lsyscache::{get_base_type, type_is_multirange, type_is_range};
use teseladb_rel_core::ids::pg_class::{
    RELKIND_FOREIGN_TABLE, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION,
};
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{ConstrType, Constraint, IndexElem, IndexStmt, Node};

use super::column::name_of;
use super::not_null;
use super::table::Table;
use crate::analyze::relation::{ACCESS_SHARE, open_table, system_column};
use crate::analyze::state::ParseState;
use crate::analyze::type_name::typename_type;
use crate::grammar::prelude::DEFAULT_INDEX_TYPE;

/// Where the column of a key is.
enum Place {
    /// Among those of the command.
    Own(usize),
    /// Among those every table has.
    System,
    /// In a table it inherits from, or in the one there is already; with its type.
    Other(Oid),
}

fn key_name(key: &Node) -> SqlResult<&str> {
    key.as_string().ok_or_else(|| SqlError::internal("a column of a key has no name"))
}

fn column_of(relation: &Relation, name: &str) -> Option<Oid> {
    let found = relation.desc.attributes.iter().find(|a| !a.dropped && &*a.name == name);
    found.map(|a| a.type_oid)
}

/// Whether two indexes of constraints are the same, whatever their names and whether they are unique.
fn are_alike(one: &IndexStmt, other: &IndexStmt) -> bool {
    one.index_params == other.index_params
        && one.index_including_params == other.index_including_params
        && one.where_clause == other.where_clause
        && one.exclude_op_names == other.exclude_op_names
        && one.access_method == other.access_method
        && one.nulls_not_distinct == other.nulls_not_distinct
        && one.deferrable == other.deferrable
        && one.initdeferred == other.initdeferred
}

impl Table<'_> {
    /// The indexes of the constraints: that of the primary key first, and only one of those that are alike.
    pub fn make_indexes(&mut self, s: &mut Session) -> SqlResult<Vec<IndexStmt>> {
        let mut has_primary = false;
        let mut made: Vec<IndexStmt> = Vec::with_capacity(self.keys.len());
        for constraint in std::mem::take(&mut self.keys) {
            if constraint.contype == ConstrType::ConstrPrimary
                && std::mem::replace(&mut has_primary, true)
            {
                let name = self.relname();
                let message = format!("multiple primary keys for table \"{name}\" are not allowed");
                let code = states::INVALID_TABLE_DEFINITION;
                return Err(self.p.error(code, message, constraint.location));
            }
            made.push(self.make_index(s, constraint)?);
        }
        let (mut kept, rest): (Vec<_>, Vec<_>) = made.into_iter().partition(|i| i.primary);
        for index in rest {
            match kept.iter_mut().find(|k| are_alike(&index, k)) {
                None => kept.push(index),
                Some(prior) => {
                    prior.unique |= index.unique;
                    if prior.idxname.is_none() {
                        prior.idxname = index.idxname;
                    }
                }
            }
        }
        Ok(kept)
    }

    fn make_index(&mut self, s: &mut Session, mut constraint: Constraint) -> SqlResult<IndexStmt> {
        let index_oid = match constraint.indexname.take() {
            Some(name) => self.use_index(s, &mut constraint, &name)?,
            None => Oid::INVALID,
        };
        let (mut params, mut operators) = (Vec::new(), Vec::new());
        let mut method = constraint.access_method.take();
        if constraint.contype == ConstrType::ConstrExclusion {
            for pair in std::mem::take(&mut constraint.exclusions) {
                let Node::List(pair) = pair else {
                    return Err(SqlError::internal("an exclusion is not a pair"));
                };
                let Ok([column, operator]) = <[Node; 2]>::try_from(pair) else {
                    return Err(SqlError::internal("an exclusion is not a pair"));
                };
                params.push(column);
                operators.push(operator);
            }
        } else {
            params = self.key_params(s, &constraint)?;
            if constraint.without_overlaps {
                if constraint.keys.len() < 2 {
                    let message = "constraint using WITHOUT OVERLAPS needs at least two columns";
                    return Err(SqlError::new(states::SYNTAX_ERROR, message));
                }
                method = Some("gist".to_owned());
            }
        }
        let mut including = Vec::with_capacity(constraint.including.len());
        for key in &constraint.including {
            let name = key_name(key)?;
            self.need_column(s, name, constraint.location)?;
            including.push(param(name));
        }
        Ok(IndexStmt {
            idxname: constraint.conname,
            relation: Some(Box::new(self.name.clone())),
            access_method: method.or_else(|| Some(DEFAULT_INDEX_TYPE.to_owned())),
            table_space: constraint.indexspace,
            index_params: params,
            index_including_params: including,
            options: constraint.options,
            where_clause: constraint.where_clause,
            exclude_op_names: operators,
            index_oid,
            unique: constraint.contype != ConstrType::ConstrExclusion,
            nulls_not_distinct: constraint.nulls_not_distinct,
            primary: constraint.contype == ConstrType::ConstrPrimary,
            isconstraint: true,
            iswithoutoverlaps: constraint.without_overlaps,
            deferrable: constraint.deferrable,
            initdeferred: constraint.initdeferred,
            reset_default_tblspc: constraint.reset_default_tblspc,
            ..IndexStmt::default()
        })
    }

    /// The columns of a primary key or of a unique constraint.
    fn key_params(&mut self, s: &mut Session, constraint: &Constraint) -> SqlResult<Vec<Node>> {
        let is_primary = constraint.contype == ConstrType::ConstrPrimary;
        let mut params = Vec::with_capacity(constraint.keys.len());
        for (i, key) in constraint.keys.iter().enumerate() {
            let name = key_name(key)?;
            let place = self.need_column(s, name, constraint.location)?;
            if is_primary {
                self.need_not_null(name, place.as_ref())?;
            }
            if constraint.keys[..i].contains(key) {
                let what = if is_primary { "primary key" } else { "unique" };
                let message = format!("column \"{name}\" appears twice in {what} constraint");
                return Err(self.p.error(states::DUPLICATE_COLUMN, message, constraint.location));
            }
            if constraint.without_overlaps && i + 1 == constraint.keys.len() {
                self.check_range(s, name, place, constraint.location)?;
            }
            params.push(param(name));
        }
        Ok(params)
    }

    /// Where a column of a key is. That of an `ALTER TABLE` can be in the table, which is looked at when the index is made.
    fn need_column(&self, s: &mut Session, name: &str, location: i32) -> SqlResult<Option<Place>> {
        if let Some(i) = self.columns.iter().position(|c| name_of(c) == name) {
            return Ok(Some(Place::Own(i)));
        }
        if system_column(name).is_some() {
            return Ok(Some(Place::System));
        }
        for parent in &self.parents {
            let Node::RangeVar(parent) = parent else {
                return Err(SqlError::internal("a parent of a table has no name"));
            };
            let relation: Rc<Relation> =
                open_table(s, &ParseState::default(), parent, ACCESS_SHARE)?;
            if !matches!(
                relation.kind,
                RELKIND_RELATION | RELKIND_FOREIGN_TABLE | RELKIND_PARTITIONED_TABLE
            ) {
                let relname = parent.relname.as_deref().unwrap_or_default();
                let message =
                    format!("inherited relation \"{relname}\" is not a table or foreign table");
                return Err(SqlError::new(states::WRONG_OBJECT_TYPE, message));
            }
            if let Some(of_type) = column_of(&relation, name) {
                return Ok(Some(Place::Other(of_type)));
            }
        }
        if self.existing.is_some() {
            return Ok(None);
        }
        let message = format!("column \"{name}\" named in key does not exist");
        Err(self.p.error(states::UNDEFINED_COLUMN, message, location))
    }

    /// Makes a column of the primary key `NOT NULL`.
    fn need_not_null(&mut self, name: &str, place: Option<&Place>) -> SqlResult<()> {
        match place {
            // In ALTER TABLE the column has it already, as it says it is of the key.
            Some(Place::Own(i)) if self.existing.is_none() => {
                let column = &mut self.columns[*i];
                if !column.is_not_null {
                    column.is_not_null = true;
                    self.not_nulls.push(not_null(name));
                    return Ok(());
                }
                let of_column =
                    |c: &&Constraint| c.keys.first().and_then(Node::as_string) == Some(name);
                if self.not_nulls.iter().find(of_column).is_some_and(|c| c.is_no_inherit) {
                    return Err(SqlError::new(
                        states::SYNTAX_ERROR,
                        format!(
                            "conflicting NO INHERIT declaration for not-null constraint on column \"{name}\""
                        ),
                    ));
                }
            }
            Some(Place::Other(_)) => self.not_nulls.push(not_null(name)),
            _ => {}
        }
        Ok(())
    }

    /// Fails if the column of `WITHOUT OVERLAPS` is not of ranges.
    fn check_range(
        &self,
        s: &mut Session,
        name: &str,
        place: Option<Place>,
        location: i32,
    ) -> SqlResult<()> {
        let of_type = match place {
            Some(Place::Own(i)) => match &self.columns[i].type_name {
                Some(name) => typename_type(s, name, self.p.text)?.0.oid,
                None => Oid::INVALID,
            },
            Some(Place::System) => Oid::INVALID,
            Some(Place::Other(of_type)) => of_type,
            // The error is that of the index if it is not in the table either.
            None => match self.existing.as_ref().and_then(|t| column_of(t, name)) {
                Some(of_type) => of_type,
                None => return Ok(()),
            },
        };
        if of_type.is_valid() {
            let base = get_base_type(s, of_type)?;
            if type_is_range(s, base)? || type_is_multirange(s, base)? {
                return Ok(());
            }
        }
        let message =
            format!("column \"{name}\" in WITHOUT OVERLAPS is not a range or multirange type");
        Err(self.p.error(states::DATATYPE_MISMATCH, message, location))
    }
}

/// A column of an index, as it is.
fn param(name: &str) -> Node {
    IndexElem { name: Some(name.to_owned()), location: -1, ..IndexElem::default() }.into()
}
