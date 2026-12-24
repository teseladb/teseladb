//! `ALTER TABLE … ADD FOREIGN KEY` for the shell, with what the definition of tables (031) does with the partitions.

use std::rc::Rc;

use teseladb_rel_catalog::forms::*;
use teseladb_rel_catalog::lsyscache::{
    get_opclass_family, get_opclass_input_type, get_opfamily_member, get_opname,
};
use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{pg_class, pg_type};
use teseladb_rel_core::relation::{ElementLayout, Relation};
use teseladb_rel_core::trigger::{KeySide, TriggerOp};
use teseladb_rel_core::{CacheId, Oid, PgFn, Session, SqlResult};
use teseladb_rel_nodes::partition::{partition_desc, partition_qual};
use teseladb_rel_nodes::*;

use super::objects;
use super::rows::{fire, foreign_keys, key_of, trigger_of};
use super::views::stored;
use crate::cast::text_of;
use crate::foreign_key::initial_check;
use crate::tables::open;

fn number(table: &Relation, name: &str) -> i16 {
    let at = table.desc.attributes.iter().position(|a| *a.name == *name);
    at.expect("a column") as i16 + 1
}

/// The columns of a table that have the names of some of another one.
fn same_columns(from: &Relation, columns: &[i16], to: &Relation) -> Vec<i16> {
    columns.iter().map(|c| number(to, &from.desc.attribute(*c).expect("a column").name)).collect()
}

/// The unique index over some columns of a table, in any order.
fn index_over(s: &mut Session, table: &Relation, columns: &[i16]) -> SqlResult<Rc<Relation>> {
    for index in &table.indexes {
        let index = s.relation(*index)?;
        let of = index.index.as_ref().expect("an index");
        if of.unique
            && of.columns.len() == columns.len()
            && columns.iter().all(|c| of.columns.contains(c))
        {
            return Ok(index.clone());
        }
    }
    panic!("no index over {columns:?}")
}

/// Writes a foreign key and its copies for the partitions of both tables.
fn write(
    s: &mut Session,
    given: &PgConstraint,
    fk: &Rc<Relation>,
    pk: &Rc<Relation>,
) -> SqlResult<Oid> {
    let taken = foreign_keys(s)?;
    let is_taken =
        |name: &str| taken.iter().any(|k| k.conrelid == given.conrelid && k.conname == name);
    let mut row = given.clone();
    if is_taken(&row.conname) {
        let free = (1..).map(|n| format!("{}_{n}", given.conname)).find(|name| !is_taken(name));
        row.conname = free.expect("a name");
    }
    let oid = objects::constraint(s, fk.oid, row)?;
    let (own, other) = (given.conkey.as_deref(), given.confkey.as_deref());
    let (own, other) = (own.expect("the columns"), other.expect("the columns"));
    if pk.kind == pg_class::RELKIND_PARTITIONED_TABLE {
        for partition in partition_desc(s, pk.oid, true)?.oids.clone() {
            let partition = s.relation(partition)?;
            let columns = same_columns(pk, other, &partition);
            let index = index_over(s, &partition, &columns)?.oid;
            let copy = PgConstraint {
                confrelid: partition.oid,
                confkey: Some(columns),
                conindid: index,
                conparentid: oid,
                ..given.clone()
            };
            write(s, &copy, fk, &partition)?;
        }
    }
    let is_first = given.conparentid.0 == 0 || key_of(s, given.conparentid)?.conrelid != fk.oid;
    if fk.kind == pg_class::RELKIND_PARTITIONED_TABLE && is_first {
        for partition in partition_desc(s, fk.oid, true)?.oids.clone() {
            let partition = s.relation(partition)?;
            let copy = PgConstraint {
                conrelid: partition.oid,
                conkey: Some(same_columns(fk, own, &partition)),
                conparentid: oid,
                ..given.clone()
            };
            write_referencing(s, &copy, &partition)?;
        }
    }
    Ok(oid)
}

fn write_referencing(s: &mut Session, given: &PgConstraint, fk: &Rc<Relation>) -> SqlResult<()> {
    let oid = objects::constraint(s, fk.oid, given.clone())?;
    assert_ne!(fk.kind, pg_class::RELKIND_PARTITIONED_TABLE);
    assert!(oid.is_valid());
    Ok(())
}

/// Adds a foreign key to a table and looks for the keys of its rows.
pub fn add(s: &mut Session, fk: &Rc<Relation>, c: &Constraint) -> SqlResult<()> {
    let pk = open(s, c.pktable.as_ref().expect("a table"), 6)?;
    let names = |list: &[Node]| -> Vec<String> {
        list.iter().filter_map(Node::as_string).map(str::to_owned).collect()
    };
    let places = |table: &Relation, list: &[Node]| -> Vec<i16> {
        names(list).iter().map(|n| number(table, n)).collect()
    };
    let conkey = places(fk, &c.fk_attrs);
    let confkey =
        if c.pk_attrs.is_empty() { pk.primary_key.clone() } else { places(&pk, &c.pk_attrs) };
    let index = index_over(s, &pk, &confkey)?;
    let of = index.index.clone().expect("an index");
    let mut operators = [Vec::new(), Vec::new(), Vec::new()];
    for (own, other) in conkey.iter().zip(&confkey) {
        let place = of.columns.iter().position(|c| c == other).expect("a column");
        let family = get_opclass_family(s, of.classes[place])?;
        let taken = get_opclass_input_type(s, of.classes[place])?;
        let given = fk.desc.attribute(*own).expect("a column").type_oid;
        let pp = get_opfamily_member(s, family, taken, taken, 3)?;
        let pf = get_opfamily_member(s, family, taken, given, 3)?;
        let ff = get_opfamily_member(s, family, given, given, 3)?;
        // One of a type that is converted to the other.
        let both = pf.is_valid() && ff.is_valid();
        operators[0].push(if both { pf } else { pp });
        operators[1].push(pp);
        operators[2].push(if both { ff } else { pp });
    }
    let [pf, pp, ff] = operators;
    let name = format!("{}_{}_fkey", fk.name, names(&c.fk_attrs).join("_"));
    let set = places(fk, &c.fk_del_set_cols);
    let given = PgConstraint {
        conname: c.conname.clone().unwrap_or(name),
        contype: teseladb_rel_core::ids::pg_constraint::CONSTRAINT_FOREIGN,
        conrelid: fk.oid,
        confrelid: pk.oid,
        conindid: index.oid,
        confupdtype: c.fk_upd_action,
        confdeltype: c.fk_del_action,
        confmatchtype: c.fk_matchtype,
        conislocal: true,
        conkey: Some(conkey),
        confkey: Some(confkey),
        conpfeqop: Some(pf),
        conppeqop: Some(pp),
        conffeqop: Some(ff),
        confdelsetcols: (!set.is_empty()).then_some(set),
        ..PgConstraint::default()
    };
    let oid = write(s, &given, fk, &pk)?;
    if c.skip_validation {
        return Ok(());
    }
    let keys = foreign_keys(s)?;
    for key in keys.iter().filter(|k| k.oid == oid || k.conparentid == oid) {
        let table = s.relation(key.conrelid)?;
        if key.confrelid == pk.oid && table.kind == pg_class::RELKIND_RELATION {
            validate(s, key, &table, &pk)?;
        }
    }
    Ok(())
}

/// `validateForeignKeyConstraint`
fn validate(
    s: &mut Session,
    key: &PgConstraint,
    fk: &Rc<Relation>,
    pk: &Rc<Relation>,
) -> SqlResult<()> {
    let trigger = Rc::new(trigger_of(key, KeySide::Referencing, TriggerOp::Insert));
    if initial_check(s, &trigger, fk, pk)? {
        return Ok(());
    }
    for found in stored(s, fk)? {
        fire(s, &trigger, fk, TriggerOp::Insert, (Some(found.row), None), found.id)?;
    }
    Ok(())
}

/// `Links::partition_text`, as the reference writes it for the bounds of a range.
pub fn partition_text(s: &mut Session, table: Oid, alias: &str) -> SqlResult<String> {
    let quals = partition_qual(s, table)?;
    if quals.is_empty() {
        return Ok(String::new());
    }
    let of = s.relation(table)?;
    let parts = quals.iter().map(|q| written(s, q, &of, alias)).collect::<SqlResult<Vec<_>>>()?;
    Ok(format!("({})", parts.join(" AND ")))
}

fn written(s: &mut Session, node: &Node, table: &Relation, alias: &str) -> SqlResult<String> {
    Ok(match node {
        Node::Var(v) => {
            format!("{alias}.{}", table.desc.attribute(v.varattno).expect("a column").name)
        }
        Node::Const(c) => text_of(s, c.constvalue.as_ref().expect("a value"), c.consttype)?,
        Node::NullTest(t) => {
            let arg = written(s, t.arg.as_ref().expect("a column"), table, alias)?;
            format!("({arg} IS NOT NULL)")
        }
        Node::OpExpr(e) => {
            let left = written(s, &e.args[0], table, alias)?;
            let right = written(s, &e.args[1], table, alias)?;
            format!("({left} {} {right})", get_opname(s, e.opno)?.unwrap_or_default())
        }
        other => to_text(other),
    })
}

/// `REVOKE ALL ON … FROM` its owner: nobody can do anything with the table.
pub fn revoke(s: &mut Session, n: &GrantStmt) -> SqlResult<()> {
    for object in &n.objects {
        let Node::RangeVar(var) = object else { panic!("{object:?}") };
        let table = open(s, var, 1)?;
        let row = s.need(CacheId::Reloid, &[table.oid.into()])?;
        let layout = ElementLayout::builtin(pg_type::ACLITEMOID).expect("a layout");
        let nobody = Array::vector(pg_type::ACLITEMOID, Vec::new()).to_datum(layout)?;
        s.catalog().update(s, PgClass::CATALOG, row.with(pg_class::RELACL, Some(nobody)))?;
        teseladb_rel_catalog::increment(s)?;
    }
    Ok(())
}

/// The strategy of `<@` in an index of ranges, which is all that is asked here.
pub const FUNCTIONS: [(&str, PgFn); 1] = [("gist_translate_cmptype_common", |_, call| {
    assert_eq!(call.arg_i32(0)?, CompareType::CompareContainedBy as i32);
    Ok(Some(8i16.into()))
})];
