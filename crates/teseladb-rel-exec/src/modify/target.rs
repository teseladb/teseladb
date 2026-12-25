//! A table a statement writes to: its expressions, compiled the first time they are needed. Translated from
//! `ExecInitGenerated` and `ExecCheckPlanOutput` of executor/nodeModifyTable.c, `CheckValidResultRel` and
//! `ExecUpdateLockMode` of executor/execMain.c, and rewrite/rewriteHandler.c of the reference (see NOTICE).

use std::ops::ControlFlow;
use std::rc::Rc;

use teseladb_rel_core::ids::{pg_attrdef, pg_class, pg_index, pg_type};
use teseladb_rel_core::relation::IndexInfo;
use teseladb_rel_core::services::RowLock;
use teseladb_rel_core::table_use::ViewMaintenance;
use teseladb_rel_core::trigger::{TriggerOp, TriggerWhen};
use teseladb_rel_core::{Attribute, Relation, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::partition::{AttributeMap, map_by_name_if_needed};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{
    Bitmapset, CmdType, CoercionForm, CollateExpr, Const, Flow, Node, RowExpr, Var, Visit, Visitor,
    VisitorMut, WithCheckOption, from_text,
};

use super::conflict::Conflict;
use super::describe::FIRST_COLUMN;
use super::foreign::{self, Foreign};
use super::merge::Merge;
use super::replica::check_command_identity;
use crate::expr::{Context, Env, Program, Projection};
use crate::state::{EState, SlotData};
use crate::trigger::{Firing, Renumber};
use crate::typing::{describe, target, type_name};

/// `attgenerated` of a column kept with the row.
const STORED: u8 = b's';
/// `attgenerated` of a column worked out when it is read.
pub(crate) const VIRTUAL: u8 = b'v';

/// The columns an `UPDATE` changes, with their place in the row that has their values.
pub(super) struct Assignments(Vec<(usize, usize)>);

/// A table a statement writes to.
pub(super) struct Target {
    pub rel: Rc<Relation>,
    /// Its number in the statement.
    pub rti: u32,
    /// The columns the statement gives a value to.
    pub given: Bitmapset,
    pub updated: Bitmapset,
    /// Those that change in an update for its triggers, once they are needed.
    pub changed: Option<Rc<Bitmapset>>,
    /// Its triggers, if it has any.
    pub firing: Option<Firing>,
    /// The expressions of its stored generated columns for a new row, and for an update those that read a column it changes.
    generated: [Option<Vec<(usize, Program)>>; 2],
    /// Its `CHECK` constraints.
    pub checks: Option<Vec<(String, Program)>>,
    /// The generated columns that are not kept and take no null.
    pub virtual_not_null: Option<Vec<(usize, Program)>>,
    /// The indexes of its keys `WITHOUT OVERLAPS`, once they are needed.
    pub without_overlaps: Option<Vec<Rc<Relation>>>,
    /// Whether a `CHECK` constraint can see which rows are written.
    pub checks_see: bool,
    /// Whether its new rows can be written some at a time, once it is asked.
    pub together: Option<bool>,
    /// What the rows of a partition meet.
    pub partition: Option<Vec<Program>>,
    pub options: Vec<(WithCheckOption, Option<Program>)>,
    pub returning: Option<Projection>,
    /// Whether `RETURNING` or a check reads where the row is or who wrote it.
    pub reads_system: bool,
    pub assignments: Option<Assignments>,
    /// What to do with a row whose key is there already.
    pub conflict: Option<Conflict>,
    /// What a `MERGE` does with its rows.
    pub merge: Merge,
    /// What a table of another place has besides.
    pub foreign: Option<Foreign>,
    /// The table the statement names, when this is a part of it.
    pub root: Option<Above>,
}

/// The table above a partition, or above one that inherits from it.
pub(super) struct Above {
    pub rel: Rc<Relation>,
    given: Bitmapset,
    /// How the columns of its rows are found in those of the table under it, and the other way round, when they are not in
    /// the same places.
    from_root: Option<AttributeMap>,
    to_root: Option<AttributeMap>,
}

/// A row with its columns in other places (`execute_attr_map_slot`).
pub(super) fn mapped(map: Option<&AttributeMap>, row: Row) -> Row {
    match map {
        Some(map) => Row(map.iter().map(|from| row.get(*from).cloned()).collect()),
        None => row,
    }
}

/// The members of a set of columns with the places they have in another table (`execute_attr_map_cols`).
fn mapped_columns(map: Option<&AttributeMap>, columns: &Bitmapset) -> Bitmapset {
    let Some(map) = map else { return columns.clone() };
    let system = columns.iter().filter(|c| *c <= FIRST_COLUMN as usize);
    let member = |attnum: i32| (attnum + FIRST_COLUMN) as usize;
    let others = map.iter().enumerate().filter(|(_, from)| **from != 0);
    let others = others.filter(|(_, from)| columns.contains(member(i32::from(**from))));
    system.chain(others.map(|(to, _)| member(to as i32 + 1))).collect()
}

fn mismatch(detail: String) -> SqlError {
    let message = "table row type and query-specified row type do not match";
    SqlError::new(states::DATATYPE_MISMATCH, message).detail(detail)
}

/// Checks the value a statement gives to a column.
fn check_column(s: &mut Session, rel: &Relation, at: usize, value: &Node) -> SqlResult<()> {
    let column = &rel.desc.attributes[at];
    let is_null = matches!(value, Node::Const(c) if c.constvalue.is_none());
    let what = match (column.dropped, column.generated) {
        (true, _) => Some("dropped"),
        (false, 0) => None,
        (false, _) => Some("generated"),
    };
    let place = at + 1;
    if let Some(what) = what {
        if is_null {
            return Ok(());
        }
        return Err(mismatch(format!(
            "Query provides a value for a {what} column at ordinal position {place}."
        )));
    }
    let given = crate::typing::expr_type(s, value)?;
    if given == column.type_oid {
        return Ok(());
    }
    let (wanted, given) = (type_name(s, column.type_oid), type_name(s, given));
    Err(mismatch(format!(
        "Table has type {wanted} at ordinal position {place}, but query expects {given}."
    )))
}

/// Checks that the columns of a plan are those of the table (`ExecCheckPlanOutput`). Gives how many they are; what follows
/// is for the executor alone.
pub(super) fn check_output(s: &mut Session, rel: &Relation, list: &[Node]) -> SqlResult<usize> {
    let mut count = 0;
    for entry in list {
        let entry = target(entry)?;
        if entry.resjunk {
            continue;
        }
        if count >= rel.desc.len() {
            return Err(mismatch("Query has too many columns.".to_owned()));
        }
        check_column(s, rel, count, crate::typing::need(entry.expr.as_ref())?)?;
        count += 1;
    }
    if count != rel.desc.len() {
        return Err(mismatch("Query has too few columns.".to_owned()));
    }
    Ok(count)
}

impl Assignments {
    /// `columns` are the numbers of the columns that change, in the order of `list` (`ExecBuildUpdateProjection`).
    pub fn new(
        s: &mut Session,
        rel: &Relation,
        list: &[Node],
        columns: &[Node],
    ) -> SqlResult<Assignments> {
        let mut columns = crate::state::numbers_of(columns)?.into_iter();
        let mut all = Vec::new();
        for (from, entry) in list.iter().enumerate() {
            let entry = target(entry)?;
            if entry.resjunk {
                continue;
            }
            let number = columns.next().ok_or_else(|| {
                SqlError::internal("targetColnos does not match subplan target list")
            })?;
            let to = usize::try_from(number - 1)
                .ok()
                .filter(|to| *to < rel.desc.len())
                .ok_or_else(|| mismatch("Query has too many columns.".to_owned()))?;
            if rel.desc.attributes[to].dropped {
                return Err(mismatch(format!(
                    "Query provides a value for a dropped column at ordinal position {number}."
                )));
            }
            check_column(s, rel, to, crate::typing::need(entry.expr.as_ref())?)?;
            all.push((to, from));
        }
        if columns.next().is_some() {
            return Err(SqlError::internal("targetColnos does not match subplan target list"));
        }
        Ok(Assignments(all))
    }

    /// The row an update leaves.
    pub fn row(&self, rel: &Relation, old: &Row, values: &Row) -> Row {
        let mut row = old.clone();
        for (value, column) in row.0.iter_mut().zip(&rel.desc.attributes) {
            if column.dropped {
                *value = None;
            }
        }
        for (to, from) in &self.0 {
            row.0[*to] = values.0[*from].clone();
        }
        row
    }
}

impl Target {
    pub fn new(s: &mut Session, es: &EState, rti: u32) -> SqlResult<Target> {
        let rel = es.relation(s, rti)?;
        let columns =
            es.permissions(rti)?.map(|p| (p.inserted_cols.clone(), p.updated_cols.clone()));
        let (inserted, updated) = columns.unwrap_or_default();
        Ok(Target::over(rel, rti, inserted.union(&updated), updated))
    }

    /// One of the tables of a statement that names the table above it. `rti` is 0 when it has no number of its own.
    pub fn child(s: &mut Session, rel: Rc<Relation>, rti: u32, root: &Target) -> SqlResult<Target> {
        let missing_ok = !rel.row.bool(pg_class::RELISPARTITION)?;
        let from_root = map_by_name_if_needed(s, &root.rel.desc, &rel.desc, missing_ok)?;
        let to_root = map_by_name_if_needed(s, &rel.desc, &root.rel.desc, false)?;
        let given = mapped_columns(from_root.as_ref(), &root.given);
        let updated = mapped_columns(from_root.as_ref(), &root.updated);
        let above = Above { rel: root.rel.clone(), given: root.given.clone(), from_root, to_root };
        Ok(Target { root: Some(above), ..Target::over(rel, rti, given, updated) })
    }

    pub fn over(rel: Rc<Relation>, rti: u32, given: Bitmapset, updated: Bitmapset) -> Target {
        Target {
            rel,
            rti,
            given,
            updated,
            changed: None,
            firing: None,
            generated: [None, None],
            checks: None,
            virtual_not_null: None,
            without_overlaps: None,
            checks_see: false,
            together: None,
            partition: None,
            options: Vec::new(),
            returning: None,
            reads_system: false,
            assignments: None,
            conflict: None,
            merge: Merge::default(),
            foreign: None,
            root: None,
        }
    }

    pub fn is_view(&self) -> bool {
        self.rel.kind == pg_class::RELKIND_VIEW
    }

    /// A row of the table the statement names as one of this one.
    pub fn row_from_root(&self, row: Row) -> Row {
        mapped(self.root.as_ref().and_then(|r| r.from_root.as_ref()), row)
    }

    /// Whether its columns are not in the places of those of the table the statement names.
    pub fn is_mapped(&self) -> bool {
        self.root.as_ref().is_some_and(|r| r.from_root.is_some())
    }

    /// A row of this table as one of the table the statement names.
    pub fn row_to_root(&self, row: Row) -> Row {
        mapped(self.root.as_ref().and_then(|r| r.to_root.as_ref()), row)
    }

    /// The table an error describes a row of, and the columns the user gave.
    pub fn described(&self) -> (&Rc<Relation>, &Bitmapset) {
        self.root.as_ref().map_or((&self.rel, &self.given), |r| (&r.rel, &r.given))
    }

    /// Sets the checks of its views and of its policies.
    pub fn check_options(
        &mut self,
        s: &mut Session,
        env: &Env<'_>,
        list: &[Node],
    ) -> SqlResult<()> {
        for option in list {
            let Node::WithCheckOption(option) = option else {
                return Err(SqlError::internal("a check of a view is of another kind"));
            };
            let qual = match &option.qual {
                Some(Node::List(list)) => Program::qual(s, env, list)?,
                qual => Program::option(s, env, qual.as_ref())?,
            };
            self.reads_system |= qual.is_some() && reads_system(&option.qual);
            self.options.push(((**option).clone(), qual));
        }
        Ok(())
    }

    /// Sets what `RETURNING` gives.
    pub fn returns(&mut self, s: &mut Session, env: &Env<'_>, list: &[Node]) -> SqlResult<()> {
        self.returning = Some(Projection::new(s, env, list)?);
        self.reads_system |= list.iter().any(reads_system);
        Ok(())
    }

    /// Works out the generated columns that are kept (`ExecComputeStoredGenerated`).
    pub fn generate(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        updates: bool,
        row: &mut SlotData,
    ) -> SqlResult<()> {
        if !self.rel.desc.attributes.iter().any(|a| a.generated == STORED) {
            return Ok(());
        }
        if self.generated[usize::from(updates)].is_none() {
            let programs = self.generated_programs(s, es, updates)?;
            self.generated[usize::from(updates)] = Some(programs);
        }
        let programs = self.generated[usize::from(updates)].iter_mut().flatten();
        let mut values = Vec::new();
        for (at, program) in programs {
            values.push((*at, program.eval(s, &Context::new(es).scan(row))?));
        }
        for (at, value) in values {
            row.row.0[at] = value;
        }
        Ok(())
    }

    fn generated_programs(
        &self,
        s: &mut Session,
        es: &Rc<EState>,
        updates: bool,
    ) -> SqlResult<Vec<(usize, Program)>> {
        let mut programs = Vec::new();
        // A trigger can change any column.
        let all = !updates || self.fires(TriggerWhen::Before, TriggerOp::Update);
        let env = self.env(es);
        for (at, column) in self.rel.desc.attributes.iter().enumerate() {
            if column.generated != STORED {
                continue;
            }
            let node = generation(s, &self.rel, at)?;
            if all || columns_of(&node).overlaps(&self.updated) {
                programs.push((at, Program::prepared(s, &env, node)?));
            }
        }
        Ok(programs)
    }

    /// What an expression over a row of the table reads.
    pub fn env<'a>(&self, es: &'a Rc<EState>) -> Env<'a> {
        Env { scan: Some(self.rel.desc.clone()), ..Env::new(es) }
    }

    /// The strength of the lock an update needs: other rows can point to its key.
    pub fn update_lock(&self, s: &mut Session) -> SqlResult<RowLock> {
        for index in &self.rel.indexes {
            let index = s.relation(*index)?;
            let Some(info) = index.index.as_ref().filter(|i| i.unique) else { continue };
            // Only the indexes a foreign key can point to.
            if info.row.get(pg_index::INDPRED).is_some()
                || !info.row.bool(pg_index::INDIMMEDIATE)?
                || info.columns[..info.key_columns].contains(&0)
            {
                continue;
            }
            let changes = |c: &i16| self.updated.contains((i32::from(*c) + FIRST_COLUMN) as usize);
            if info.columns[..info.key_columns].iter().any(changes) {
                return Ok(RowLock::Update);
            }
        }
        Ok(RowLock::NoKeyUpdate)
    }
}

/// The columns of the table an expression reads, counted from the lowest system column.
pub(super) fn columns_of(node: &Node) -> Bitmapset {
    struct Columns(Bitmapset);
    impl Visitor for Columns {
        fn node(&mut self, node: &Node) -> Flow {
            match node {
                Node::Var(var) => {
                    self.0.insert((i32::from(var.varattno) + FIRST_COLUMN) as usize);
                    ControlFlow::Continue(())
                }
                node => node.visit_children(self),
            }
        }
    }
    let mut columns = Columns(Bitmapset::default());
    let _ = columns.node(node);
    columns.0
}

/// Whether some expressions read a system column that is only known once the row is written.
fn reads_system(nodes: &impl Visit) -> bool {
    struct Search;
    impl Visitor for Search {
        fn node(&mut self, node: &Node) -> Flow {
            const TABLE_OID: i16 = -6;
            match node {
                Node::Var(var) if var.varattno < 0 && var.varattno != TABLE_OID => {
                    ControlFlow::Break(())
                }
                node => node.visit_children(self),
            }
        }
    }
    nodes.visit(&mut Search).is_break()
}

/// The expression of a generated column (`build_generation_expression`).
pub(super) fn generation(s: &mut Session, rel: &Relation, at: usize) -> SqlResult<Node> {
    let number = at as i16 + 1;
    let filter = [(pg_attrdef::ADRELID, rel.oid.into()), (pg_attrdef::ADNUM, number.into())];
    let rows = s.catalog().known(s, pg_attrdef::ATTR_DEFAULT_RELATION_ID, &filter)?;
    let text = rows.first().and_then(|row| row.get(pg_attrdef::ADBIN)).ok_or_else(|| {
        SqlError::internal(format!(
            "no generation expression found for column number {number} of table \"{}\"",
            rel.name
        ))
    })?;
    let node = tree(text.as_str()?)?;
    let wanted = rel.desc.attributes[at].collation;
    if wanted.is_valid() && describe(s, &node)?.collation != wanted {
        let collated = CollateExpr { arg: Some(node), coll_oid: wanted, location: -1 };
        return Ok(Node::CollateExpr(Box::new(collated)));
    }
    Ok(node)
}

/// Puts the expressions of the columns of the table `varno` that are not kept in their place
/// (`expand_generated_columns_in_expr`).
pub(crate) fn expand(
    s: &mut Session,
    rel: &Relation,
    node: &mut Node,
    varno: i32,
) -> SqlResult<()> {
    struct Expand<'a> {
        columns: &'a [Attribute],
        expressions: Vec<Option<Node>>,
        varno: i32,
    }
    impl Expand<'_> {
        /// The fields of a reference to the whole row; a column that was dropped has a null.
        fn fields(&self, row: &Var) -> Vec<Node> {
            let field = |(at, column): (usize, &Attribute)| match &self.expressions[at] {
                _ if column.dropped => Const {
                    consttype: pg_type::INT4OID,
                    consttypmod: -1,
                    location: -1,
                    ..Const::default()
                }
                .into(),
                Some(expression) => expression.clone(),
                None => Node::from(Var {
                    varattno: at as i16 + 1,
                    vartype: column.type_oid,
                    vartypmod: column.type_mod,
                    varcollid: column.collation,
                    varnosyn: row.varno as u32,
                    varattnosyn: at as i16 + 1,
                    ..row.clone()
                }),
            };
            self.columns.iter().enumerate().map(field).collect()
        }
    }
    impl VisitorMut for Expand<'_> {
        fn node(&mut self, node: &mut Node) -> Flow {
            let var = match node {
                Node::Var(var) if var.varno == self.varno => var,
                Node::Var(_) => return ControlFlow::Continue(()),
                node => return node.visit_children_mut(self),
            };
            if var.varattno == 0 {
                let row = RowExpr {
                    args: self.fields(var),
                    row_typeid: var.vartype,
                    row_format: CoercionForm::CoerceImplicitCast,
                    location: var.location,
                    ..RowExpr::default()
                };
                *node = row.into();
                return ControlFlow::Continue(());
            }
            let place = usize::try_from(i32::from(var.varattno) - 1).ok();
            if let Some(Some(expression)) = place.and_then(|at| self.expressions.get(at)) {
                *node = expression.clone();
            }
            ControlFlow::Continue(())
        }
    }
    let columns = &rel.desc.attributes;
    if !columns.iter().any(|a| a.generated == VIRTUAL) {
        return Ok(());
    }
    let mut expressions = Vec::with_capacity(columns.len());
    for (at, column) in columns.iter().enumerate() {
        let expression = (column.generated == VIRTUAL).then(|| generation(s, rel, at));
        let mut expression = expression.transpose()?;
        if let Some(node) = &mut expression {
            let _ = Renumber(1, varno).node(node);
        }
        expressions.push(expression);
    }
    let _ = node.visit_mut(&mut Expand { columns, expressions, varno });
    Ok(())
}

/// A tree kept in a catalog.
pub(crate) fn tree(text: &str) -> SqlResult<Node> {
    from_text(text).map_err(|e| SqlError::internal(e.to_string()))
}

/// The expressions of the columns of an index that are not of the table, ready to be worked out.
pub(super) fn index_expressions(s: &mut Session, info: &IndexInfo) -> SqlResult<Vec<Node>> {
    match info.row.get(pg_index::INDEXPRS).map(|t| tree(t.as_str()?)).transpose()? {
        None => Ok(Vec::new()),
        Some(Node::List(list)) => {
            let prepare = s.slot::<Pipeline>().prepare;
            list.into_iter().map(|node| prepare(s, node)).collect()
        }
        Some(_) => Err(SqlError::internal("the expressions of an index are not a list")),
    }
}

/// Fails for a relation that cannot be written to (`CheckValidResultRel`).
pub(super) fn check_relation(
    s: &mut Session,
    target: &mut Target,
    operation: CmdType,
    actions: &[Node],
) -> SqlResult<()> {
    let rel = target.rel.clone();
    let wrong = |what: &str| {
        let message = format!("cannot change {what} \"{}\"", rel.name);
        Err(SqlError::new(states::WRONG_OBJECT_TYPE, message))
    };
    match rel.kind {
        pg_class::RELKIND_RELATION | pg_class::RELKIND_PARTITIONED_TABLE => {
            if operation != CmdType::CmdMerge {
                return check_command_identity(s, &rel, operation);
            }
            for action in actions {
                if let Node::MergeAction(action) = action {
                    check_command_identity(s, &rel, action.command_type)?;
                }
            }
            Ok(())
        }
        pg_class::RELKIND_SEQUENCE => wrong("sequence"),
        pg_class::RELKIND_TOASTVALUE => wrong("TOAST relation"),
        pg_class::RELKIND_VIEW => check_view(target, operation, actions),
        // The refresh of the view puts its changes.
        pg_class::RELKIND_MATVIEW if s.slot::<ViewMaintenance>().is_open() => Ok(()),
        pg_class::RELKIND_MATVIEW => wrong("materialized view"),
        pg_class::RELKIND_FOREIGN_TABLE => {
            target.foreign = Some(foreign::check(s, &rel, operation)?);
            Ok(())
        }
        _ => wrong("relation"),
    }
}

/// Fails for a view without triggers in place of what the statement does (`view_has_instead_trigger`).
fn check_view(target: &Target, operation: CmdType, actions: &[Node]) -> SqlResult<()> {
    let has = |command: CmdType| {
        let op = match command {
            CmdType::CmdInsert => TriggerOp::Insert,
            CmdType::CmdDelete => TriggerOp::Delete,
            _ => TriggerOp::Update,
        };
        target.fires(TriggerWhen::InsteadOf, op)
    };
    if operation != CmdType::CmdMerge {
        return if has(operation) {
            Ok(())
        } else {
            Err(view_error(&target.rel, operation, false))
        };
    }
    for action in actions {
        if let Node::MergeAction(action) = action
            && action.command_type != CmdType::CmdNothing
            && !has(action.command_type)
        {
            return Err(view_error(&target.rel, action.command_type, true));
        }
    }
    Ok(())
}

/// The error of a view nothing says how to write to (`error_view_not_updatable`).
fn view_error(rel: &Relation, operation: CmdType, merges: bool) -> SqlError {
    let (what, doing, event) = match operation {
        CmdType::CmdInsert => ("insert into", "inserting into", "INSERT"),
        CmdType::CmdDelete => ("delete from", "deleting from", "DELETE"),
        _ => ("update", "updating", "UPDATE"),
    };
    let message = format!("cannot {what} view \"{}\"", rel.name);
    let hint = if merges {
        format!("To enable {doing} the view using MERGE, provide an INSTEAD OF {event} trigger.")
    } else {
        format!(
            "To enable {doing} the view, provide an INSTEAD OF {event} trigger or an unconditional ON {event} DO INSTEAD rule."
        )
    };
    SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message).hint(hint)
}
