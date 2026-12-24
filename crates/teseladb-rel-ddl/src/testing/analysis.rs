//! What the analysis does not give yet (028), for the tests: an `ALTER TABLE` made of the pieces of a `CREATE TABLE` with the
//! columns the table has.

use teseladb_rel_catalog::dependency::identity_sequence;
use teseladb_rel_catalog::lsyscache::{get_namespace_name, get_rel_name};
use teseladb_rel_core::ids::pg_class::{RELKIND_PARTITIONED_TABLE, RELPERSISTENCE_PERMANENT};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::definitions::{AlterTableParts, DefinitionExpr, Definitions, ExprScope};
use teseladb_rel_nodes::{
    AlterSeqStmt, AlterTableCmd, AlterTableStmt, AlterTableType, ColumnDef, ConstrType, Constraint,
    CreateStmt, DefElem, IndexStmt, Node, RangeVar, TypeName,
};

/// Puts it in the session.
pub(super) fn install(s: &mut Session) {
    s.slot::<Definitions>().alter_table = alter_table;
}

fn step(subtype: AlterTableType, def: Node) -> Node {
    AlterTableCmd { subtype, def: Some(def), ..AlterTableCmd::default() }.into()
}

fn type_name(type_oid: Oid, typemod: i32) -> Option<Box<TypeName>> {
    Some(Box::new(TypeName { type_oid, typemod, location: -1, ..TypeName::default() }))
}

/// What the elements would be in a table with the columns of this one, which are left out of what is given.
fn elements(
    s: &mut Session,
    table: Oid,
    added: Vec<Node>,
    text: &str,
    out: &mut AlterTableParts,
) -> SqlResult<Vec<ColumnDef>> {
    let of = s.relation(table)?;
    let mut table_elts = Vec::new();
    let new: Vec<_> = added.iter().filter_map(column_name).collect();
    for column in of.desc.attributes.iter().filter(|a| !a.dropped) {
        if !new.contains(&&*column.name) {
            let own = ColumnDef {
                colname: Some(column.name.to_string()),
                type_name: type_name(column.type_oid, column.type_mod),
                coll_oid: column.collation,
                location: -1,
                ..ColumnDef::default()
            };
            table_elts.push(own.into());
        }
    }
    let had = table_elts.len();
    table_elts.extend(added);
    let relation = RangeVar {
        schemaname: get_namespace_name(s, of.namespace)?,
        relname: Some(of.name.to_string()),
        relpersistence: RELPERSISTENCE_PERMANENT,
        location: -1,
        ..RangeVar::default()
    };
    let stmt =
        CreateStmt { relation: Some(Box::new(relation)), table_elts, ..CreateStmt::default() };
    let analyse = s.slot::<Definitions>().create_table;
    let mut columns = Vec::new();
    let mut made = false;
    for node in analyse(s, &stmt, text)? {
        match node {
            Node::CreateStmt(stmt) => {
                made = true;
                for node in stmt.table_elts.into_iter().skip(had) {
                    let Node::ColumnDef(column) = node else { unreachable!() };
                    columns.push(*column);
                }
                for rule in stmt.constraints.into_iter().chain(stmt.nnconstraints) {
                    let Node::Constraint(mut rule) = rule else { unreachable!() };
                    let name = rule.keys.first().and_then(Node::as_string).unwrap_or_default();
                    let has = of.desc.attributes.iter().any(|a| *a.name == *name && a.not_null);
                    if rule.contype == ConstrType::ConstrNotnull && has && rule.conname.is_none() {
                        continue;
                    }
                    rule.skip_validation = false;
                    out.stmt.cmds.push(step(AlterTableType::AtAddConstraint, (*rule).into()));
                }
            }
            Node::IndexStmt(stmt) => {
                let analyse = s.slot::<Definitions>().index;
                let stmt = analyse(s, table, &stmt, text)?;
                out.stmt.cmds.push(step(AlterTableType::AtAddIndex, stmt.into()));
            }
            Node::AlterTableStmt(stmt) => out.stmt.cmds.extend(stmt.cmds),
            other if made => out.after.push(other),
            other => out.before.push(other),
        }
    }
    Ok(columns)
}

fn column_name(node: &Node) -> Option<&str> {
    match node {
        Node::ColumnDef(column) => column.colname.as_deref(),
        _ => None,
    }
}

/// `UNIQUE USING INDEX` and `PRIMARY KEY USING INDEX`.
fn using_index(s: &mut Session, table: Oid, rule: &Constraint) -> SqlResult<Node> {
    let name = rule.indexname.as_deref().unwrap();
    let mut index_oid = Oid::INVALID;
    for index in &s.relation(table)?.indexes {
        if get_rel_name(s, *index)?.as_deref() == Some(name) {
            index_oid = *index;
        }
    }
    let stmt = IndexStmt {
        idxname: Some(rule.conname.clone().unwrap_or_else(|| name.to_owned())),
        index_oid,
        unique: true,
        primary: rule.contype == ConstrType::ConstrPrimary,
        isconstraint: true,
        deferrable: rule.deferrable,
        initdeferred: rule.initdeferred,
        transformed: true,
        ..IndexStmt::default()
    };
    Ok(step(AlterTableType::AtAddIndexConstraint, stmt.into()))
}

/// The change of the sequence of an identity.
fn change_sequence(s: &mut Session, sequence: Oid, options: Vec<Node>) -> SqlResult<Node> {
    let relation = RangeVar {
        schemaname: {
            let schema = s.relation(sequence)?.namespace;
            get_namespace_name(s, schema)?
        },
        relname: get_rel_name(s, sequence)?,
        relpersistence: RELPERSISTENCE_PERMANENT,
        location: -1,
        ..RangeVar::default()
    };
    let sequence = Some(Box::new(relation));
    Ok(AlterSeqStmt { sequence, options, for_identity: true, ..AlterSeqStmt::default() }.into())
}

fn alter_table(
    s: &mut Session,
    table: Oid,
    stmt: &AlterTableStmt,
    text: &str,
) -> SqlResult<AlterTableParts> {
    let mut out = AlterTableParts {
        before: Vec::new(),
        stmt: AlterTableStmt { cmds: Vec::new(), ..stmt.clone() },
        after: Vec::new(),
    };
    for node in &stmt.cmds {
        let Node::AlterTableCmd(step) = node else { unreachable!() };
        let mut step = (**step).clone();
        let of = s.relation(table)?;
        let name = step.name.clone().unwrap_or_default();
        let found = of.desc.attributes.iter().position(|a| *a.name == *name);
        let missing = || {
            let text = format!("column \"{name}\" of relation \"{}\" does not exist", of.name);
            SqlError::new(states::UNDEFINED_COLUMN, text)
        };
        match (step.subtype, step.def.take()) {
            (AlterTableType::AtAddColumn, Some(def)) => {
                let at = out.stmt.cmds.len();
                let mut columns = elements(s, table, vec![def], text, &mut out)?;
                step.def = columns.pop().map(Node::from);
                out.stmt.cmds.insert(at, step.into());
                continue;
            }
            (AlterTableType::AtAddConstraint, Some(Node::Constraint(rule))) => {
                if rule.indexname.is_some() {
                    let made = using_index(s, table, &rule)?;
                    out.stmt.cmds.push(made);
                    continue;
                }
                let skip = (rule.skip_validation, rule.initially_valid);
                elements(s, table, vec![(*rule).into()], text, &mut out)?;
                if let Some(Node::AlterTableCmd(last)) = out.stmt.cmds.last_mut()
                    && let Some(Node::Constraint(rule)) = &mut last.def
                {
                    (rule.skip_validation, rule.initially_valid) = skip;
                }
                continue;
            }
            (AlterTableType::AtAlterColumnType, Some(Node::ColumnDef(mut def))) => {
                if let Some(using) = &def.raw_default {
                    let kind = DefinitionExpr::AlterColTransform;
                    let scope = ExprScope { kind, relation: table, value: None, text };
                    let expression = s.slot::<Definitions>().expression;
                    def.cooked_default = Some(expression(s, using, &scope)?);
                }
                let number = found.ok_or_else(missing)? as i16 + 1;
                if of.desc.attributes[number as usize - 1].identity != 0 {
                    let sequence = identity_sequence(s, table, number, false)?;
                    let arg = def.type_name.clone().map(|t| Node::from(*t));
                    let defname = Some("as".to_owned());
                    let option = DefElem { defname, arg, location: -1, ..DefElem::default() };
                    let change = change_sequence(s, sequence, vec![option.into()])?;
                    out.before.push(change);
                }
                step.def = Some((*def).into());
            }
            (AlterTableType::AtAddIdentity, Some(Node::Constraint(rule))) => {
                let of = &of.desc.attributes[found.ok_or_else(missing)?];
                let identity = rule.generated_when;
                let column = ColumnDef {
                    colname: Some(name.clone()),
                    type_name: type_name(of.type_oid, of.type_mod),
                    constraints: vec![(*rule).into()],
                    location: -1,
                    ..ColumnDef::default()
                };
                let cmds = std::mem::take(&mut out.stmt.cmds);
                elements(s, table, vec![column.into()], text, &mut out)?;
                out.stmt.cmds = cmds;
                let colname = Some(name.clone());
                step.def = Some(ColumnDef { colname, identity, ..ColumnDef::default() }.into());
            }
            (AlterTableType::AtSetIdentity, Some(Node::List(options))) => {
                let is_kind = |o: &Node| matches!(o, Node::DefElem(o) if o.defname.as_deref() == Some("generated"));
                let (kind, others) = options.into_iter().partition::<Vec<_>, _>(is_kind);
                let number = found.ok_or_else(missing)? as i16 + 1;
                let sequence = identity_sequence(s, table, number, true)?;
                if sequence.is_valid() {
                    let change = change_sequence(s, sequence, others)?;
                    out.before.push(change);
                }
                step.def = Some(Node::List(kind));
            }
            (AlterTableType::AtAttachPartition, Some(Node::PartitionCmd(mut cmd))) => {
                if of.kind == RELKIND_PARTITIONED_TABLE
                    && let Some(bound) = &mut cmd.bound
                {
                    let transform = s.slot::<Definitions>().partition_bound;
                    **bound = transform(s, table, bound, text)?;
                }
                step.def = Some((*cmd).into());
            }
            (_, def) => step.def = def,
        }
        out.stmt.cmds.push(step.into());
    }
    Ok(out)
}
