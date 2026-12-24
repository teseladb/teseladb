//! Translated from the commands of commands/sequence.c of the reference (see NOTICE). The numbers of a sequence are of the
//! transactions (033), under its `relfilenode`.

mod params;

use teseladb_rel_catalog::dependency::{
    DependencyType, check_membership, delete_records_of_class, record, sequence_owner,
};
use teseladb_rel_catalog::forms::{Form, PgAttribute, PgClass, PgSequence};
use teseladb_rel_catalog::lsyscache::{get_attnum, get_rel_name, get_type};
use teseladb_rel_catalog::namespace::{
    Lookup, check_creation_namespace, range_var, range_var_relid,
};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::object::address::relkind_not_supported;
use teseladb_rel_catalog::{increment, lock};
use teseladb_rel_core::ids::{pg_class, pg_sequence, pg_type};
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{AlterSeqStmt, CreateSeqStmt, DefElem, Node};

use crate::rows::{add, class, erase, forms, new_oid, save};
use crate::table::{NewRelation, create_relation, owns_relation, temp_is_allowed};
use params::{Start, params};

fn row(s: &mut Session, sequence: Oid) -> SqlResult<PgSequence> {
    let found = forms(s, &[(pg_sequence::SEQRELID, sequence.into())])?.into_iter().next();
    found.ok_or_else(|| SqlError::internal(format!("cache lookup failed for sequence {sequence}")))
}

fn columns(s: &mut Session) -> SqlResult<Vec<PgAttribute>> {
    let mut out = Vec::new();
    for (name, type_oid) in [
        ("last_value", pg_type::INT8OID),
        ("log_cnt", pg_type::INT8OID),
        ("is_called", pg_type::BOOLOID),
    ] {
        let of = get_type(s, type_oid)?;
        out.push(PgAttribute {
            attname: name.to_owned(),
            atttypid: type_oid,
            attlen: of.typlen,
            atttypmod: -1,
            attbyval: of.typbyval,
            attalign: of.typalign,
            attstorage: of.typstorage,
            attnotnull: true,
            attislocal: true,
            ..PgAttribute::default()
        });
    }
    Ok(out)
}

/// `CREATE SEQUENCE`. Gives 0 when there was a relation with its name.
pub fn create_sequence(s: &mut Session, stmt: &CreateSeqStmt, text: &str) -> SqlResult<Oid> {
    let missing = || SqlError::internal("a sequence has no name");
    let mut var = stmt.sequence.as_deref().ok_or_else(missing)?.clone();
    let name = var.relname.clone().unwrap_or_default();
    if stmt.if_not_exists {
        let (_, old) = check_creation_namespace(s, &mut var, 0)?;
        if old.is_valid() {
            check_membership(s, ObjectAddress::new(PgClass::CATALOG, old))?;
            let text = format!("relation \"{name}\" already exists, skipping");
            s.notice(SqlError { code: states::DUPLICATE_TABLE, ..SqlError::notice(text) });
            return Ok(Oid::INVALID);
        }
    }
    let new = params(s, &stmt.options, stmt.for_identity, None, text)?;
    let (schema, _) = check_creation_namespace(s, &mut var, 0)?;
    temp_is_allowed(s, var.relpersistence)?;
    let owner = if stmt.owner_id.is_valid() { stmt.owner_id } else { s.user };
    let relation = NewRelation {
        columns: columns(s)?,
        persistence: var.relpersistence,
        ..NewRelation::new(
            crate::names::clip(&name, crate::names::NAME_MAX),
            schema,
            owner,
            pg_class::RELKIND_SEQUENCE,
        )
    };
    let oid = create_relation(s, relation)?;
    add(s, &PgSequence { seqrelid: oid, ..new.form })?;
    increment(s)?;
    s.txn().sequence_set(s, oid, new.start.value, new.start.called)?;
    if let Some(owner) = &new.owner {
        own(s, oid, owner, stmt.for_identity)?;
    }
    Ok(oid)
}

/// `ALTER SEQUENCE`. Gives 0 when it is not there and may not be.
pub fn alter_sequence(s: &mut Session, stmt: &AlterSeqStmt, text: &str) -> SqlResult<Oid> {
    let missing = || SqlError::internal("a sequence has no name");
    let var = stmt.sequence.as_deref().ok_or_else(missing)?;
    let how = Lookup {
        lock: lock::SHARE_ROW_EXCLUSIVE,
        missing_ok: stmt.missing_ok,
        wait: WaitPolicy::Block,
    };
    let oid =
        range_var_relid(s, var, how, Some(&mut |s, var, found, _| owns_relation(s, var, found)))?;
    let name = var.relname.as_deref().unwrap_or_default();
    if !oid.is_valid() {
        s.notice(SqlError::notice(format!("relation \"{name}\" does not exist, skipping")));
        return Ok(oid);
    }
    let form = class(s, oid)?;
    if form.relkind != pg_class::RELKIND_SEQUENCE {
        let text = format!("\"{name}\" is not a sequence");
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text));
    }
    let old = row(s, oid)?;
    let (value, called) = s.txn().sequence_last(s, oid)?;
    let new =
        params(s, &stmt.options, stmt.for_identity, Some((old, Start { value, called })), text)?;
    save(s, &new.form)?;
    if new.rewrite {
        restart(s, form, new.start)?;
    }
    if let Some(owner) = &new.owner {
        own(s, oid, owner, stmt.for_identity)?;
    }
    Ok(oid)
}

/// Gives a sequence a new place for its numbers, so that undoing the command puts back the ones there were.
fn restart(s: &mut Session, form: PgClass, start: Start) -> SqlResult<()> {
    let oid = form.oid;
    let relfilenode = new_oid::<PgClass>(s)?;
    save(s, &PgClass { relfilenode, ..form })?;
    increment(s)?;
    s.txn().sequence_set(s, oid, start.value, start.called)
}

/// Puts a sequence back to its first value, for `TRUNCATE … RESTART IDENTITY`.
pub fn reset(s: &mut Session, sequence: Oid) -> SqlResult<()> {
    let value = row(s, sequence)?.seqstart;
    let form = class(s, sequence)?;
    restart(s, form, Start { value, called: false })
}

/// Takes the row of a sequence out of its catalog.
pub(crate) fn drop_row(s: &mut Session, sequence: Oid) -> SqlResult<()> {
    let filter = [(pg_sequence::SEQRELID, sequence.into())];
    if erase(s, PgSequence::CATALOG, &filter)? == 0 {
        return Err(SqlError::internal(format!("cache lookup failed for sequence {sequence}")));
    }
    Ok(())
}

/// The options that make a sequence like another.
pub fn sequence_options(s: &mut Session, sequence: Oid) -> SqlResult<Vec<DefElem>> {
    let form = row(s, sequence)?;
    let number = |value: i64| Node::Float(value.to_string());
    let option = |(name, value): (&str, Node)| DefElem {
        defname: Some(name.to_owned()),
        arg: Some(value),
        location: -1,
        ..DefElem::default()
    };
    Ok([
        ("cache", number(form.seqcache)),
        ("cycle", Node::Boolean(form.seqcycle)),
        ("increment", number(form.seqincrement)),
        ("maxvalue", number(form.seqmax)),
        ("minvalue", number(form.seqmin)),
        ("start", number(form.seqstart)),
    ]
    .map(option)
    .into())
}

/// `OWNED BY`: the sequence goes when its column does.
fn own(s: &mut Session, sequence: Oid, names: &[Node], identity: bool) -> SqlResult<()> {
    let how = if identity { DependencyType::Internal } else { DependencyType::Auto };
    let form = class(s, sequence)?;
    let owner = match names {
        [] => return Err(SqlError::internal("OWNED BY has no name")),
        [one] => {
            if one.as_string() != Some("none") {
                let error = SqlError::new(states::SYNTAX_ERROR, "invalid OWNED BY option");
                return Err(error.hint("Specify OWNED BY table.column or OWNED BY NONE."));
            }
            None
        }
        [table @ .., column] => Some(owner_column(s, &form, table, column)?),
    };
    if !identity && let Some((table, _)) = sequence_owner(s, sequence, DependencyType::Internal)? {
        let table = get_rel_name(s, table)?.unwrap_or_default();
        let error = SqlError::unsupported("cannot change ownership of identity sequence");
        let detail = format!("Sequence \"{}\" is linked to table \"{table}\".", form.relname);
        return Err(error.detail(detail));
    }
    let own = ObjectAddress::new(PgClass::CATALOG, sequence);
    delete_records_of_class(s, own.catalog, sequence, PgClass::CATALOG, how)?;
    match owner {
        Some(owner) => record(s, own, owner, how),
        None => Ok(()),
    }
}

fn owner_column(
    s: &mut Session,
    sequence: &PgClass,
    table: &[Node],
    column: &Node,
) -> SqlResult<ObjectAddress> {
    use pg_class::*;
    let how = Lookup { lock: lock::ACCESS_SHARE, missing_ok: false, wait: WaitPolicy::Block };
    let oid = range_var_relid(s, &range_var(table)?, how, None)?;
    let of = class(s, oid)?;
    let kinds = [RELKIND_RELATION, RELKIND_FOREIGN_TABLE, RELKIND_VIEW, RELKIND_PARTITIONED_TABLE];
    if !kinds.contains(&of.relkind) {
        let text = format!("sequence cannot be owned by relation \"{}\"", of.relname);
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text)
            .detail(relkind_not_supported(of.relkind)));
    }
    let not_ready = |text: &str| Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, text));
    if sequence.relowner != of.relowner {
        return not_ready("sequence must have same owner as table it is linked to");
    }
    if sequence.relnamespace != of.relnamespace {
        return not_ready("sequence must be in same schema as table it is linked to");
    }
    let name = column.as_string().unwrap_or_default();
    let number = get_attnum(s, oid, name)?;
    if number == 0 {
        let text = format!("column \"{name}\" of relation \"{}\" does not exist", of.relname);
        return Err(SqlError::new(states::UNDEFINED_COLUMN, text));
    }
    Ok(ObjectAddress::column(oid, number))
}

#[cfg(test)]
mod tests;
