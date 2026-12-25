//! Translated from the search of the uses of a row type of commands/tablecmds.c of the reference (see NOTICE): what keeps
//! rows of a table, or is made with its type, cannot be left behind when the table changes.

use teseladb_rel_catalog::dependency::{references_of, rows_on};
use teseladb_rel_catalog::describe::description;
use teseladb_rel_catalog::forms::*;
use teseladb_rel_catalog::lock;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::object::address::lock_object;
use teseladb_rel_core::ids::pg_class::{self, *};
use teseladb_rel_core::ids::{pg_index, pg_partitioned_table};
use teseladb_rel_core::{CacheId, HashSet, Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::expr_type;
use teseladb_rel_nodes::{DropBehavior, Node, RTEKind, RangeTblEntry};

use crate::rows::{cached, constraint, forms, stored, type_row};
use crate::table::has_storage;

/// The tables made with the type of a composite type, which change with it only if the user says so.
pub(crate) fn typed_tables(
    s: &mut Session,
    relation: &Relation,
    behavior: DropBehavior,
) -> SqlResult<Vec<Oid>> {
    let row_type = relation.row.oid(pg_class::RELTYPE)?;
    let found = forms::<PgClass>(s, &[(pg_class::RELOFTYPE, row_type.into())])?;
    if !found.is_empty() && behavior == DropBehavior::DropRestrict {
        let text = format!(
            "cannot alter type \"{}\" because it is the type of a typed table",
            relation.name
        );
        return Err(SqlError::new(states::DEPENDENT_OBJECTS_STILL_EXIST, text)
            .hint("Use ALTER ... CASCADE to alter the typed tables too."));
    }
    Ok(found.into_iter().map(|c| c.oid).collect())
}

/// What changes, for the errors.
#[derive(Clone, Copy)]
pub(crate) enum Origin<'a> {
    /// A relation, whose rows would.
    Relation(&'a Relation),
    /// A type that is not of a relation, by its name.
    Type(&'a str),
}

/// That something cannot change because something uses its rows.
fn refuse(of: Origin<'_>, what: &str) -> SqlError {
    let (kind, name, uses) = match of {
        Origin::Type(name) => ("type", name, "it"),
        Origin::Relation(of) => match of.kind {
            RELKIND_COMPOSITE_TYPE => ("type", &*of.name, "it"),
            RELKIND_FOREIGN_TABLE => ("foreign table", &*of.name, "its row type"),
            _ => ("table", &*of.name, "its row type"),
        },
    };
    SqlError::unsupported(format!("cannot alter {kind} \"{name}\" because {what} uses {uses}"))
}

fn refuse_object(s: &mut Session, of: Origin<'_>, object: ObjectAddress) -> SqlError {
    match description(s, object, false) {
        Ok(what) => refuse(of, &what.unwrap_or_default()),
        Err(error) => error,
    }
}

/// Whether an expression needs a type. `relation` is the one its variables are of.
fn needs(s: &mut Session, text: &str, relation: Oid, type_oid: Oid) -> SqlResult<bool> {
    let expr = stored(text)?;
    let entry = RangeTblEntry {
        rtekind: RTEKind::RteRelation,
        relid: relation,
        relkind: RELKIND_RELATION,
        ..RangeTblEntry::default()
    };
    let tables: &[Node] = if relation.is_valid() { &[entry.into()] } else { &[] };
    let wanted = ObjectAddress::new(PgType::CATALOG, type_oid);
    Ok(references_of(s, &expr, tables)?.contains(&wanted))
}

struct Search<'a> {
    origin: Origin<'a>,
    seen: HashSet<Oid>,
}

impl Search<'_> {
    fn go(&mut self, s: &mut Session, type_oid: Oid) -> SqlResult<()> {
        s.check_stack()?;
        if !type_oid.is_valid() || !self.seen.insert(type_oid) {
            return Ok(());
        }
        // What is being made with the type in another transaction is seen once that one ends.
        let of = ObjectAddress::new(PgType::CATALOG, type_oid);
        lock_object(s, of, lock::ACCESS_EXCLUSIVE)?;
        for row in rows_on(s, of)? {
            let object =
                ObjectAddress { catalog: row.classid, object: row.objid, sub: row.objsubid };
            self.check(s, object, type_oid)?;
        }
        Ok(())
    }

    fn check(&mut self, s: &mut Session, object: ObjectAddress, type_oid: Oid) -> SqlResult<()> {
        let oid = object.object;
        let refused = match object.catalog {
            PgOperator::CATALOG | PgCast::CATALOG => false,
            PgProc::CATALOG => {
                // Nobody gives it another default meanwhile.
                lock_object(s, object, lock::ACCESS_SHARE)?;
                let what = format!("function {oid}");
                let form: PgProc = cached(s, CacheId::Procoid, &[oid.into()], &what)?;
                let mut found = false;
                for text in [form.proargdefaults, form.prosqlbody].into_iter().flatten() {
                    found |= needs(s, &text, Oid::INVALID, type_oid)?;
                }
                found
            }
            PgConstraint::CATALOG => {
                let form = constraint(s, oid)?;
                match form.conbin {
                    Some(text) if form.contypid == type_oid => {
                        lock_object(s, object, lock::ACCESS_SHARE)?;
                        needs(s, &text, Oid::INVALID, type_oid)?
                    }
                    _ => form.contypid != type_oid,
                }
            }
            PgType::CATALOG => {
                self.go(s, oid)?;
                match type_row(s, oid)?.typdefaultbin {
                    Some(text) => needs(s, &text, Oid::INVALID, type_oid)?,
                    None => false,
                }
            }
            PgClass::CATALOG => self.check_relation(s, object, type_oid)?,
            _ => true,
        };
        if refused { Err(refuse_object(s, self.origin, object)) } else { Ok(()) }
    }

    fn check_relation(
        &mut self,
        s: &mut Session,
        object: ObjectAddress,
        type_oid: Oid,
    ) -> SqlResult<bool> {
        lock_object(s, object, lock::ACCESS_SHARE)?;
        let relation = s.relation(object.object)?;
        let columns = &relation.desc.attributes;
        let own = relation.row.oid(pg_class::RELTYPE)?;
        let column = match usize::try_from(object.sub) {
            Ok(number) if (1..=columns.len()).contains(&number) => Some(&columns[number - 1]),
            _ => columns.iter().find(|c| c.type_oid == type_oid && !c.dropped),
        };
        if let Some(column) = column {
            let kind = relation.kind;
            if has_storage(kind)
                || matches!(
                    kind,
                    RELKIND_PARTITIONED_TABLE | RELKIND_PARTITIONED_INDEX | RELKIND_FOREIGN_TABLE
                )
            {
                let what = format!("column \"{}.{}\"", relation.name, column.name);
                return Err(refuse(self.origin, &what));
            }
            if own.is_valid() && own != type_oid {
                self.go(s, own)?;
            }
        }
        if object.sub != 0 {
            return Ok(false);
        }
        if relation.kind == RELKIND_PARTITIONED_TABLE {
            let filter = [(pg_partitioned_table::PARTRELID, relation.oid.into())];
            for key in forms::<PgPartitionedTable>(s, &filter)? {
                let Some(text) = key.partexprs else { continue };
                if needs(s, &text, relation.oid, type_oid)? {
                    return Ok(true);
                }
            }
        }
        if let Some(index) = &relation.index {
            let form = PgIndex::of(&index.row)?;
            for text in [form.indexprs, form.indpred].into_iter().flatten() {
                if needs(s, &text, relation.table, type_oid)? {
                    return Ok(true);
                }
            }
        }
        Ok(own != type_oid && relation.row.oid(pg_class::RELOFTYPE)? != type_oid)
    }

    /// The expressions whose result is of one of the types that were found. Nothing notes the type of a result.
    fn check_results(&self, s: &mut Session) -> SqlResult<()> {
        let mut kept: Vec<(ObjectAddress, String)> = Vec::new();
        for form in forms::<PgPartitionedTable>(s, &[])? {
            let object = ObjectAddress::new(PgClass::CATALOG, form.partrelid);
            kept.extend(form.partexprs.map(|text| (object, text)));
        }
        for row in s.catalog().scan(s, pg_index::INDEX_RELATION_ID, &[])? {
            let form = PgIndex::of(&row)?;
            let object = ObjectAddress::new(PgClass::CATALOG, form.indexrelid);
            kept.extend(form.indexprs.map(|text| (object, text)));
        }
        for form in forms::<PgStatisticExt>(s, &[])? {
            let object = ObjectAddress::new(PgStatisticExt::CATALOG, form.oid);
            kept.extend(form.stxexprs.map(|text| (object, text)));
        }
        for (object, text) in kept {
            let Node::List(list) = stored(&text)? else { continue };
            for expr in list {
                let of = expr_type(s, &expr)?;
                if self.seen.contains(&of) {
                    return Err(refuse_object(s, self.origin, object));
                }
            }
        }
        Ok(())
    }
}

/// Fails if something keeps values of a composite type, or of one that has it inside: `find_composite_type_dependencies`.
pub(crate) fn check_uses(s: &mut Session, type_oid: Oid, origin: Origin<'_>) -> SqlResult<()> {
    let mut search = Search { origin, seen: HashSet::default() };
    search.go(s, type_oid)?;
    search.check_results(s)
}
