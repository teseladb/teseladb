//! Translated from `make_new_heap`, `swap_relation_files` and `finish_heap_swap` of commands/repack.c of the reference (see
//! NOTICE): the rows of a relation are made in another, which gives it its storage.

use teseladb_rel_catalog::dependency::{Deletion, change_reference, drop_objects};
use teseladb_rel_catalog::forms::{Form, PgAm, PgAttribute, PgClass};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lsyscache::get_namespace_name;
use teseladb_rel_catalog::namespace::lookup_creation_namespace;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_attribute;
use teseladb_rel_core::ids::pg_class::{RELKIND_RELATION, RELPERSISTENCE_TEMP};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};

use crate::index::build;
use crate::rows::{class, forms, save};
use crate::table::{NewRelation, create_relation};
use crate::tablespace;

/// Makes an empty table with the columns of a relation, which its rows go to while they are written again.
pub(crate) fn new_heap(s: &mut Session, like: Oid, persistence: u8) -> SqlResult<Oid> {
    let of = class(s, like)?;
    let (schema, space) = if persistence == RELPERSISTENCE_TEMP {
        let space = tablespace::default_tablespace(s, persistence, false)?;
        (lookup_creation_namespace(s, "pg_temp")?, space)
    } else {
        (of.relnamespace, of.reltablespace)
    };
    let mut columns = forms::<PgAttribute>(s, &[(pg_attribute::ATTRELID, like.into())])?;
    columns.retain(|c| c.attnum > 0);
    columns.sort_by_key(|c| c.attnum);
    for column in &mut columns {
        column.atthasdef = false;
        column.atthasmissing = false;
        column.attmissingval = None;
    }
    let name = format!("pg_temp_{like}");
    let new = NewRelation {
        tablespace: space,
        method: of.relam,
        columns,
        persistence,
        options: of.reloptions,
        default_privileges: false,
        allow_system: true,
        rewrite: like,
        ..NewRelation::new(&name, schema, of.relowner, RELKIND_RELATION)
    };
    create_relation(s, new)
}

/// Gives to each of two relations the storage of the other.
fn swap(s: &mut Session, one: Oid, other: Oid) -> SqlResult<()> {
    let (mut a, mut b) = (class(s, one)?, class(s, other)?);
    if !a.relfilenode.is_valid() || !b.relfilenode.is_valid() {
        let text =
            format!("cannot swap mapped relation \"{}\" with non-mapped relation", a.relname);
        return Err(SqlError::internal(text));
    }
    std::mem::swap(&mut a.relfilenode, &mut b.relfilenode);
    std::mem::swap(&mut a.reltablespace, &mut b.reltablespace);
    std::mem::swap(&mut a.relam, &mut b.relam);
    std::mem::swap(&mut a.relpersistence, &mut b.relpersistence);
    std::mem::swap(&mut a.reltoastrelid, &mut b.reltoastrelid);
    std::mem::swap(&mut a.relpages, &mut b.relpages);
    std::mem::swap(&mut a.reltuples, &mut b.reltuples);
    std::mem::swap(&mut a.relallvisible, &mut b.relallvisible);
    std::mem::swap(&mut a.relallfrozen, &mut b.relallfrozen);
    save(s, &a)?;
    save(s, &b)?;
    if a.relam != b.relam {
        for (form, old, new) in [(&a, b.relam, a.relam), (&b, a.relam, b.relam)] {
            let object = ObjectAddress::new(PgClass::CATALOG, form.oid);
            if change_reference(s, object, PgAm::CATALOG, old, new)? != 1 {
                let schema = get_namespace_name(s, form.relnamespace)?.unwrap_or_default();
                let text = format!(
                    "could not change access method dependency for relation \"{schema}.{}\"",
                    form.relname
                );
                return Err(SqlError::internal(text));
            }
        }
    }
    increment(s)
}

/// Gives a relation the rows of the table made for it, which goes, and fills its indexes with them.
pub(crate) fn swap_heap(s: &mut Session, old: Oid, new: Oid, persistence: u8) -> SqlResult<()> {
    swap(s, old, new)?;
    let of = class(s, old)?;
    for index in s.relation(old)?.indexes.clone() {
        let form = class(s, index)?;
        if form.relpersistence != persistence {
            save(s, &PgClass { relpersistence: persistence, ..form })?;
            increment(s)?;
        }
        build(s, &of, index)?;
    }
    let how = Deletion { internal: true, ..Deletion::default() };
    drop_objects(s, &[ObjectAddress::new(PgClass::CATALOG, new)], how)?;
    increment(s)?;
    crate::alter_table::clear_missing(s, old)
}

#[cfg(test)]
mod tests {
    use teseladb_rel_catalog::describe::regtypes::table_oid;
    use teseladb_rel_core::ids::pg_class::RELPERSISTENCE_PERMANENT;

    use super::*;
    use crate::testing::{kit, rows, run};

    #[test]
    fn a_relation_takes_the_rows_of_the_table_made_for_it() {
        let mut kit = kit();
        let s = &mut kit.session;
        run(s, "create table t (a int unique, b text)").unwrap();
        run(s, "insert into t (a, b) values (1, 'old')").unwrap();
        let table = table_oid(s, "t").unwrap();
        let before = class(s, table).unwrap();
        let new = new_heap(s, table, RELPERSISTENCE_PERMANENT).unwrap();
        let made = class(s, new).unwrap();
        assert_eq!(made.relname, format!("pg_temp_{table}"));
        assert_eq!((made.relrewrite, made.relam), (table, before.relam));
        run(s, &format!("insert into \"pg_temp_{table}\" (a, b) values (2, 'new'), (3, null)"))
            .unwrap();
        swap_heap(s, table, new, RELPERSISTENCE_PERMANENT).unwrap();
        assert_eq!(rows(s, "select a, b from t").unwrap(), "2|new\n3|\n");
        let after = class(s, table).unwrap();
        assert_eq!((after.oid, &*after.relname), (table, "t"));
        assert_eq!(after.relfilenode, made.relfilenode);
        assert!(s.lookup(teseladb_rel_core::CacheId::Reloid, &[new.into()]).unwrap().is_none());
    }

    #[test]
    fn the_rows_are_against_a_unique_index_when_it_is_filled() {
        let mut kit = kit();
        let s = &mut kit.session;
        run(s, "create table t (a int unique)").unwrap();
        let table = table_oid(s, "t").unwrap();
        let new = new_heap(s, table, RELPERSISTENCE_PERMANENT).unwrap();
        run(s, &format!("insert into \"pg_temp_{table}\" (a) values (2), (2)")).unwrap();
        let error = swap_heap(s, table, new, RELPERSISTENCE_PERMANENT).unwrap_err();
        assert_eq!(error.message, "could not create unique index \"t_a_key\"");
    }
}
