//! The statements of the shell that change rows and the queries of the foreign keys: what the executor (035) does for them,
//! with the queue of the triggers of the foreign keys.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_rel_catalog::forms::*;
use teseladb_rel_core::catalog_data::functions as f;
use teseladb_rel_core::relation::Relation;
use teseladb_rel_core::security::SecurityContext;
use teseladb_rel_core::services::{
    CheckRun, RowId, SpiResult, StoredRow, WaitPolicy, WriteOutcome,
};
use teseladb_rel_core::trigger::{
    KeyChanges, KeySide, Trigger, TriggerData, TriggerOp, TriggerPlaces, TriggerWhen,
};
use teseladb_rel_core::{
    Attribute, CacheId, Datum, FnCall, FnState, HashMap, Oid, Row, Session, SqlError, SqlResult,
    TupleDesc,
};
use teseladb_rel_nodes::partition::partition_desc;
use teseladb_rel_nodes::pipeline::ParamTypes;
use teseladb_rel_nodes::*;
use teseladb_rel_parse::analyze::coerce::{Coercion, coerce_to_boolean, coerce_to_target_type};
use teseladb_rel_parse::analyze::collate::assign_expr_collations;
use teseladb_rel_parse::analyze::state::ParseState;
use teseladb_rel_plan::util::walk::{Mutate, mutate, mutate_children};

use super::views::stored;
use super::{resolve, sql};
use crate::tables::open;

/// A trigger that waits for the end of the statement.
struct Waiting {
    trigger: Rc<Trigger>,
    table: Rc<Relation>,
    op: TriggerOp,
    old: Option<Row>,
    new: Option<Row>,
    place: RowId,
}

/// What the statements keep, in a slot of the session.
#[derive(Default)]
pub struct Kept {
    queue: VecDeque<Waiting>,
    /// The rows the transaction has written.
    written: Vec<(Oid, RowId)>,
    /// The values of `DEFAULT`, as they were written.
    pub defaults: HashMap<(Oid, i16), Node>,
    /// The queries of the foreign keys: the user, what it could not do and how they ran.
    pub ran: Vec<(Oid, SecurityContext, CheckRun)>,
    /// The answers of the next queries, for those the double does not run.
    pub answers: VecDeque<SpiResult>,
}

/// A statement with its parameters.
pub struct Given<'a> {
    pub text: &'a str,
    pub types: &'a [Oid],
    pub args: &'a [Option<Datum>],
}

/// A row with the columns of the table it was asked for.
struct Found {
    table: Rc<Relation>,
    at: StoredRow,
    row: Row,
}

type Known = Vec<(Rc<Relation>, Option<String>)>;

/// A row of a table with the columns of another one, by their names.
fn as_row_of(row: &Row, from: &Relation, to: &Relation) -> Row {
    let place = |name: &str| from.desc.attributes.iter().position(|a| *a.name == *name);
    let value = |a: &Attribute| place(&a.name).and_then(|at| row.0[at].clone());
    Row(to.desc.attributes.iter().map(value).collect())
}

/// The rows of a table or of its partitions.
pub fn all(s: &mut Session, table: &Rc<Relation>) -> SqlResult<Vec<Row>> {
    Ok(read(s, table)?.into_iter().map(|f| f.row).collect())
}

fn read(s: &mut Session, table: &Rc<Relation>) -> SqlResult<Vec<Found>> {
    if table.kind != teseladb_rel_core::ids::pg_class::RELKIND_PARTITIONED_TABLE {
        let rows = stored(s, table)?.into_iter();
        return Ok(rows
            .map(|at| Found { table: table.clone(), row: at.row.clone(), at })
            .collect());
    }
    let mut all = Vec::new();
    for partition in partition_desc(s, table.oid, true)?.oids.clone() {
        let partition = s.relation(partition)?;
        for found in read(s, &partition)? {
            all.push(Found { row: as_row_of(&found.row, &partition, table), ..found });
        }
    }
    Ok(all)
}

/// Puts the values of the parameters, and the columns of the second table after those of the first.
struct Bind<'a> {
    args: &'a [Option<Datum>],
    first: usize,
}

impl Mutate for Bind<'_> {
    fn node(&mut self, node: &mut Node) -> SqlResult<()> {
        match node {
            Node::Param(p) => {
                let constvalue = self.args[p.paramid as usize - 1].clone();
                *node = Const { consttype: p.paramtype, constvalue, ..Const::default() }.into();
            }
            Node::Var(v) if v.varno == 2 => v.varattno += self.first as i16,
            _ => mutate_children(node, self)?,
        }
        Ok(())
    }
}

/// An expression over some tables, of a type if one is asked for.
fn expression(
    s: &mut Session,
    raw: &Node,
    known: &Known,
    given: &Given<'_>,
    to: Option<(Oid, i32)>,
) -> SqlResult<Node> {
    let mut params = ParamTypes { types: given.types.to_vec(), fixed: true };
    let mut p =
        ParseState { text: Some(given.text), params: Some(&mut params), ..ParseState::default() };
    let mut expr = resolve::expression(s, &mut p, raw, known)?;
    if let Some((to, typmod)) = to {
        let from = typing::describe(s, &expr)?.oid;
        let how = Coercion::unwritten(CoercionContext::CoercionAssignment, typmod);
        expr = coerce_to_target_type(s, &mut p, expr, from, to, how)?.expect("a conversion");
    }
    assign_expr_collations(s, &p, &mut expr)?;
    let first = known.first().map_or(0, |k| k.0.desc.len());
    mutate(&mut expr, &mut Bind { args: given.args, first })?;
    Ok(expr)
}

fn condition(
    s: &mut Session,
    raw: Option<&Node>,
    known: &Known,
    given: &Given<'_>,
) -> SqlResult<Option<Node>> {
    let Some(raw) = raw else { return Ok(None) };
    let expr = expression(s, raw, known, given, None)?;
    coerce_to_boolean(s, &mut ParseState::default(), expr, "WHERE").map(Some)
}

fn holds(s: &mut Session, condition: Option<&Node>, row: &Row) -> SqlResult<bool> {
    let Some(condition) = condition else { return Ok(true) };
    Ok(sql::evaluate(s, condition, row)? == Some(Datum::Bool(true)))
}

/// Runs an `INSERT`, an `UPDATE` or a `DELETE` over one table. Gives how many rows it changed.
pub fn change(s: &mut Session, command: &Node, given: &Given<'_>) -> SqlResult<SpiResult> {
    let (tag, processed) = match command {
        Node::InsertStmt(n) => ("INSERT", insert(s, n, given)?),
        Node::UpdateStmt(n) => ("UPDATE", update(s, n, given)?),
        Node::DeleteStmt(n) => ("DELETE", delete(s, n, given)?),
        other => panic!("{other:?}"),
    };
    Ok(super::spi::done(tag, processed))
}

/// Runs a statement of the shell, with its triggers at its end.
pub fn statement(s: &mut Session, command: &Node, text: &str) -> SqlResult<()> {
    let kept = s.slot::<Kept>();
    kept.queue.clear();
    kept.written.clear();
    kept.ran.clear();
    change(s, command, &Given { text, types: &[], args: &[] })?;
    finish(s)
}

fn insert(s: &mut Session, n: &InsertStmt, given: &Given<'_>) -> SqlResult<u64> {
    let table = open(s, n.relation.as_ref().expect("a table"), 3)?;
    let Some(Node::SelectStmt(select)) = &n.select_stmt else { panic!("the values") };
    for values in &select.values_lists {
        let Node::List(values) = values else { panic!("{values:?}") };
        let mut row = vec![None; table.desc.len()];
        for ((value, column), slot) in values.iter().zip(&table.desc.attributes).zip(&mut row) {
            let to = Some((column.type_oid, column.type_mod));
            let value = expression(s, value, &Vec::new(), given, to)?;
            *slot = sql::evaluate(s, &value, &Row(Vec::new()))?;
        }
        let row = Row(row);
        let WriteOutcome::Done(place) = s.store().insert(s, &table, &row, None)? else {
            panic!("the row is twice")
        };
        s.slot::<Kept>().written.push((table.oid, place.clone()));
        queue(s, &table, TriggerOp::Insert, None, Some(&row), place)?;
    }
    Ok(select.values_lists.len() as u64)
}

fn update(s: &mut Session, n: &UpdateStmt, given: &Given<'_>) -> SqlResult<u64> {
    let table = open(s, n.relation.as_ref().expect("a table"), 3)?;
    let known = vec![(table.clone(), None)];
    let mut set = Vec::new();
    for target in &n.target_list {
        let Node::ResTarget(target) = target else { panic!("{target:?}") };
        let name = target.name.as_deref().expect("a column");
        let at = table.desc.attributes.iter().position(|a| *a.name == *name).expect("a column");
        let mut raw = target.val.clone().expect("a value");
        if let Node::SetToDefault(_) = raw {
            let null = A_Const { isnull: true, ..A_Const::default() };
            let default = s.slot::<Kept>().defaults.get(&(table.oid, at as i16 + 1)).cloned();
            raw = default.unwrap_or(null.into());
        }
        let column = &table.desc.attributes[at];
        let to = Some((column.type_oid, column.type_mod));
        set.push((at, expression(s, &raw, &known, given, to)?));
    }
    let wanted = condition(s, n.where_clause.as_ref(), &known, given)?;
    let mut count = 0;
    for found in read(s, &table)? {
        if !holds(s, wanted.as_ref(), &found.row)? {
            continue;
        }
        let mut new = found.row.clone();
        for (at, value) in &set {
            new.0[*at] = sql::evaluate(s, value, &found.row)?;
        }
        let (own, old) = (found.table, found.at.row);
        let new = as_row_of(&new, &table, &own);
        let place = found.at.id;
        let done = s.store().update(s, &own, &place, &new, WaitPolicy::Block)?;
        assert!(matches!(done, WriteOutcome::Done(_)), "{done:?}");
        queue(s, &own, TriggerOp::Update, Some(&old), Some(&new), place.clone())?;
        s.slot::<Kept>().written.push((own.oid, place));
        count += 1;
    }
    Ok(count)
}

fn delete(s: &mut Session, n: &DeleteStmt, given: &Given<'_>) -> SqlResult<u64> {
    let table = open(s, n.relation.as_ref().expect("a table"), 3)?;
    let known = vec![(table.clone(), None)];
    let wanted = condition(s, n.where_clause.as_ref(), &known, given)?;
    let mut count = 0;
    for found in read(s, &table)? {
        if holds(s, wanted.as_ref(), &found.row)? {
            s.store().delete(s, &found.table, &found.at.id, WaitPolicy::Block)?;
            let old = Some(&found.at.row);
            queue(s, &found.table, TriggerOp::Delete, old, None, found.at.id.clone())?;
            count += 1;
        }
    }
    Ok(count)
}

/// Every foreign key, the oldest first.
pub fn foreign_keys(s: &mut Session) -> SqlResult<Vec<PgConstraint>> {
    let rows = s.catalog().scan(s, PgConstraint::CATALOG, &[])?;
    let all = rows.iter().map(|r| PgConstraint::of(r)).collect::<SqlResult<Vec<_>>>()?;
    let mut keys: Vec<PgConstraint> = all.into_iter().filter(|c| c.contype == FOREIGN).collect();
    keys.sort_by_key(|c| c.oid);
    Ok(keys)
}

const FOREIGN: u8 = teseladb_rel_core::ids::pg_constraint::CONSTRAINT_FOREIGN;

/// The trigger of a foreign key, as the definition of tables (031) makes it.
pub fn trigger_of(key: &PgConstraint, side: KeySide, op: TriggerOp) -> Trigger {
    let on_delete = op == TriggerOp::Delete;
    let function = match (side, if on_delete { key.confdeltype } else { key.confupdtype }) {
        (KeySide::Referencing, _) if op == TriggerOp::Insert => f::F_RI_FKEY_CHECK_INS,
        (KeySide::Referencing, _) => f::F_RI_FKEY_CHECK_UPD,
        (_, FKCONSTR_ACTION_CASCADE) if on_delete => f::F_RI_FKEY_CASCADE_DEL,
        (_, FKCONSTR_ACTION_CASCADE) => f::F_RI_FKEY_CASCADE_UPD,
        (_, FKCONSTR_ACTION_SETNULL) if on_delete => f::F_RI_FKEY_SETNULL_DEL,
        (_, FKCONSTR_ACTION_SETNULL) => f::F_RI_FKEY_SETNULL_UPD,
        (_, FKCONSTR_ACTION_SETDEFAULT) if on_delete => f::F_RI_FKEY_SETDEFAULT_DEL,
        (_, FKCONSTR_ACTION_SETDEFAULT) => f::F_RI_FKEY_SETDEFAULT_UPD,
        (_, FKCONSTR_ACTION_RESTRICT) if on_delete => f::F_RI_FKEY_RESTRICT_DEL,
        (_, FKCONSTR_ACTION_RESTRICT) => f::F_RI_FKEY_RESTRICT_UPD,
        _ if on_delete => f::F_RI_FKEY_NOACTION_DEL,
        _ => f::F_RI_FKEY_NOACTION_UPD,
    };
    assert_eq!(KeySide::of(function), Some(side));
    let other = if side == KeySide::Referenced { key.conrelid } else { key.confrelid };
    Trigger {
        oid: key.oid,
        name: "RI_ConstraintTrigger".to_owned(),
        function,
        enabled: b'O',
        internal: true,
        constraint_relation: other,
        constraint_index: key.conindid,
        constraint: key.oid,
        ..Trigger::default()
    }
}

/// Leaves for the end the triggers of a change that matters to a foreign key.
fn queue(
    s: &mut Session,
    table: &Rc<Relation>,
    op: TriggerOp,
    old: Option<&Row>,
    new: Option<&Row>,
    place: RowId,
) -> SqlResult<()> {
    let ask = *s.slot::<KeyChanges>();
    let ours = s.slot::<Kept>().written.contains(&(table.oid, place.clone()));
    let keys = foreign_keys(s)?;
    for key in &keys {
        // The copies of a foreign key for the partitions of one of the tables have the triggers of that table only.
        let parent = keys.iter().find(|k| k.oid == key.conparentid);
        let sides = [
            (KeySide::Referenced, key.confrelid, parent.map(|p| p.confrelid), TriggerOp::Insert),
            (KeySide::Referencing, key.conrelid, parent.map(|p| p.conrelid), TriggerOp::Delete),
        ];
        for (side, of, above, never) in sides {
            if of != table.oid || above == Some(of) || op == never {
                continue;
            }
            let trigger = Rc::new(trigger_of(key, side, op));
            let matters = match (side, old, new) {
                (KeySide::Referenced, Some(old), new) => {
                    (ask.referenced)(s, &trigger, table, old, new)?
                }
                (_, Some(old), Some(new)) => (ask.referencing)(s, &trigger, table, old, new, ours)?,
                _ => true,
            };
            if matters {
                s.slot::<Kept>().queue.push_back(Waiting {
                    trigger,
                    table: table.clone(),
                    op,
                    old: old.cloned(),
                    new: new.cloned(),
                    place: place.clone(),
                });
            }
        }
    }
    Ok(())
}

/// Runs the triggers that wait, with those that they leave.
pub fn finish(s: &mut Session) -> SqlResult<()> {
    while let Some(next) = s.slot::<Kept>().queue.pop_front() {
        let (row, new_row) = match next.op {
            TriggerOp::Insert => (next.new, None),
            _ => (next.old, next.new),
        };
        fire(s, &next.trigger, &next.table, next.op, (row, new_row), next.place)?;
    }
    Ok(())
}

/// Runs a trigger over a row.
pub fn fire(
    s: &mut Session,
    trigger: &Rc<Trigger>,
    table: &Rc<Relation>,
    op: TriggerOp,
    (row, new_row): (Option<Row>, Option<Row>),
    place: RowId,
) -> SqlResult<()> {
    *s.slot::<TriggerPlaces>() = TriggerPlaces { old: Some(place.clone()), new: Some(place) };
    let data = Rc::new(TriggerData {
        op,
        when: TriggerWhen::After,
        for_each_row: true,
        relation: table.clone(),
        row,
        new_row,
        trigger: trigger.clone(),
        old_rows: None,
        new_rows: None,
        result: RefCell::default(),
    });
    call(s, trigger.function, data)
}

/// Calls the function of a trigger.
pub fn call(s: &mut Session, function: Oid, data: Rc<TriggerData>) -> SqlResult<()> {
    let info = s.function(function)?;
    let state = &mut FnState { context: Some(data), ..FnState::default() };
    let given = s.invoke(&mut FnCall { args: &[], collation: Oid::INVALID, info: &info, state })?;
    assert_eq!(given, None);
    Ok(())
}

/// `Spi::execute_check`
pub fn check(s: &mut Session, given: &Given<'_>, how: CheckRun) -> SqlResult<SpiResult> {
    let ran = (s.user, *s.slot::<SecurityContext>(), how);
    s.slot::<Kept>().ran.push(ran);
    if let Some(answer) = s.slot::<Kept>().answers.pop_front() {
        return Ok(answer);
    }
    let parsed = teseladb_rel_parse::parse(s, given.text)?;
    match parsed[0].stmt.as_ref().expect("a statement") {
        Node::SelectStmt(n) => select(s, n, given, how.limit),
        command => change(s, command, given),
    }
}

/// The table of a `FROM`, with its alias.
fn source(s: &mut Session, node: Option<&Node>) -> SqlResult<(Rc<Relation>, Option<String>)> {
    let Some(Node::RangeVar(var)) = node else { panic!("{node:?}") };
    let alias = var.alias.as_ref().and_then(|a| a.aliasname.clone());
    Ok((open(s, var, 1)?, alias))
}

/// A query over a table, or over two joined by a condition.
fn select(s: &mut Session, n: &SelectStmt, given: &Given<'_>, limit: u64) -> SqlResult<SpiResult> {
    let mut known = Vec::new();
    let mut rows: Vec<Row>;
    if let [Node::JoinExpr(join)] = &n.from_clause[..] {
        known.push(source(s, join.larg.as_ref())?);
        known.push(source(s, join.rarg.as_ref())?);
        let on = condition(s, join.quals.as_ref(), &known, given)?;
        let (left, right) = (read(s, &known[0].0)?, read(s, &known[1].0)?);
        rows = Vec::new();
        for one in &left {
            let before = rows.len();
            for other in &right {
                let row = Row([&one.row.0[..], &other.row.0].concat());
                if holds(s, on.as_ref(), &row)? {
                    rows.push(row);
                }
            }
            if rows.len() == before && matches!(join.jointype, JoinType::JoinLeft) {
                rows.push(Row([&one.row.0[..], &vec![None; known[1].0.desc.len()]].concat()));
            }
        }
    } else {
        known.push(source(s, n.from_clause.first())?);
        rows = read(s, &known[0].0)?.into_iter().map(|f| f.row).collect();
    }
    let wanted = condition(s, n.where_clause.as_ref(), &known, given)?;
    let mut targets = Vec::new();
    let mut columns = Vec::new();
    for target in &n.target_list {
        let Node::ResTarget(target) = target else { panic!("{target:?}") };
        let raw = target.val.as_ref().expect("an expression");
        let name = match raw {
            Node::ColumnRef(c) => c.fields.last().and_then(Node::as_string).unwrap_or_default(),
            _ => "?column?",
        };
        let expr = expression(s, raw, &known, given, None)?;
        let of = typing::describe(s, &expr)?;
        columns.push(Attribute::new(name, of.oid, of.modifier, of.collation));
        targets.push(expr);
    }
    let mut found = Vec::new();
    for row in rows {
        if (limit == 0 || (found.len() as u64) < limit) && holds(s, wanted.as_ref(), &row)? {
            let values = targets.iter().map(|t| sql::evaluate(s, t, &row));
            found.push(Row(values.collect::<SqlResult<_>>()?));
        }
    }
    Ok(SpiResult {
        desc: Rc::new(TupleDesc::new(columns)),
        processed: found.len() as u64,
        rows: found,
        tag: "SELECT".to_owned(),
    })
}

/// The constraint with an identifier.
pub fn key_of(s: &mut Session, oid: Oid) -> SqlResult<PgConstraint> {
    let row = s.lookup(CacheId::Constroid, &[oid.into()])?;
    PgConstraint::of(&*row.ok_or_else(|| SqlError::internal("no foreign key"))?)
}
