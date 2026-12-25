//! What a row has to meet to be written: columns that take no null, `CHECK`, the bounds of a partition, and the conditions
//! of views and policies. Translated from executor/execMain.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::ids::{pg_class, pg_constraint, pg_index};
use teseladb_rel_core::without_overlaps::{check_not_empty, is_without_overlaps};
use teseladb_rel_core::{Datum, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::partition::partition_qual;
use teseladb_rel_nodes::{NullTest, NullTestType, WCOKind};

use super::describe::{of_table, row_text};
use super::target::{Target, VIRTUAL, expand, generation, tree};
use super::together::sees_rows;
use crate::expr::{Context, Program, passes};
use crate::state::{EState, SlotData};

/// A constraint fails only when it is false: a null passes.
fn holds(program: &mut Program, s: &mut Session, cx: &Context<'_>) -> SqlResult<bool> {
    Ok(program.eval(s, cx)? != Some(Datum::Bool(false)))
}

impl Target {
    /// The error with the values of the row.
    fn failing(&self, s: &mut Session, row: &SlotData, error: SqlError) -> SqlResult<SqlError> {
        let (rel, given) = self.described();
        let text = row_text(s, rel, &self.row_to_root(row.row.clone()), given)?;
        Ok(match text {
            Some(text) => error.detail(format!("Failing row contains {text}.")),
            None => error,
        })
    }

    #[cold]
    fn null_error(&self, s: &mut Session, row: &SlotData, at: usize) -> SqlError {
        let column = &self.rel.desc.attributes[at].name;
        let message = format!(
            "null value in column \"{column}\" of relation \"{}\" violates not-null constraint",
            self.rel.name
        );
        match self.failing(s, row, SqlError::new(states::NOT_NULL_VIOLATION, message)) {
            Ok(error) | Err(error) => of_table(s, &self.rel, error).column(&**column),
        }
    }

    /// Fails for a row that a key `WITHOUT OVERLAPS` does not take, before it is written.
    pub fn check_overlaps(&mut self, s: &mut Session, row: &Row) -> SqlResult<()> {
        if self.without_overlaps.is_none() {
            let mut found = Vec::new();
            for oid in &self.rel.indexes {
                let index = s.relation(*oid)?;
                if let Some(info) = &index.index
                    && is_without_overlaps(info)?
                    && info.row.bool(pg_index::INDISREADY)?
                {
                    found.push(index);
                }
            }
            self.without_overlaps = Some(found);
        }
        for index in self.without_overlaps.iter().flatten() {
            let Some(info) = &index.index else { continue };
            let last = info.key_columns.checked_sub(1).and_then(|at| info.columns.get(at));
            check_not_empty(s, &self.rel, info, last.and_then(|column| row.get(*column)))?;
        }
        Ok(())
    }

    /// Checks the columns that take no null and the `CHECK` constraints (`ExecConstraints`).
    pub fn check_row(&mut self, s: &mut Session, es: &Rc<EState>, row: &SlotData) -> SqlResult<()> {
        let mut has_virtual = false;
        for (at, column) in self.rel.desc.attributes.iter().enumerate() {
            if !column.not_null {
                continue;
            }
            if column.generated == VIRTUAL {
                has_virtual = true;
            } else if row.row.0[at].is_none() {
                return Err(self.null_error(s, row, at));
            }
        }
        let cx = Context::new(es).scan(row);
        if has_virtual {
            if self.virtual_not_null.is_none() {
                self.virtual_not_null = Some(self.virtual_programs(s, es)?);
            }
            let mut failed = None;
            for (at, program) in self.virtual_not_null.iter_mut().flatten() {
                if !holds(program, s, &cx)? {
                    failed = Some(*at);
                    break;
                }
            }
            if let Some(at) = failed {
                return Err(self.null_error(s, row, at));
            }
        }
        if self.rel.row.need(pg_class::RELCHECKS)?.as_i16()? > 0 {
            self.check_constraints(s, es, row)?;
        }
        Ok(())
    }

    fn check_constraints(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        row: &SlotData,
    ) -> SqlResult<()> {
        if self.checks.is_none() {
            let (programs, see) = self.check_programs(s, es)?;
            (self.checks, self.checks_see) = (Some(programs), see);
        }
        let cx = Context::new(es).scan(row);
        let mut failed = None;
        for (name, program) in self.checks.iter_mut().flatten() {
            if !holds(program, s, &cx)? {
                failed = Some(name.clone());
                break;
            }
        }
        let Some(name) = failed else { return Ok(()) };
        let message = format!(
            "new row for relation \"{}\" violates check constraint \"{name}\"",
            self.rel.name
        );
        let error = self.failing(s, row, SqlError::new(states::CHECK_VIOLATION, message))?;
        Err(of_table(s, &self.rel, error).constraint(name))
    }

    /// Those of the generated columns that are not kept and take no null.
    fn virtual_programs(
        &self,
        s: &mut Session,
        es: &Rc<EState>,
    ) -> SqlResult<Vec<(usize, Program)>> {
        let mut programs = Vec::new();
        for (at, column) in self.rel.desc.attributes.iter().enumerate() {
            if !column.not_null || column.generated != VIRTUAL {
                continue;
            }
            let test = NullTest {
                arg: Some(generation(s, &self.rel, at)?),
                nulltesttype: NullTestType::IsNotNull,
                location: -1,
                ..NullTest::default()
            };
            programs.push((at, Program::prepared(s, &self.env(es), test.into())?));
        }
        Ok(programs)
    }

    /// Those of the `CHECK` constraints that are enforced, in the order of their names.
    /// Its `CHECK` constraints, and whether one of them can see which rows are written.
    fn check_programs(
        &self,
        s: &mut Session,
        es: &Rc<EState>,
    ) -> SqlResult<(Vec<(String, Program)>, bool)> {
        let filter = [(pg_constraint::CONRELID, self.rel.oid.into())];
        let (mut checks, mut see) = (Vec::new(), false);
        let mut found = 0;
        for row in s.catalog().known(s, pg_constraint::CONSTRAINT_RELATION_ID, &filter)?.iter() {
            if row.char(pg_constraint::CONTYPE)? != pg_constraint::CONSTRAINT_CHECK {
                continue;
            }
            found += 1;
            if !row.bool(pg_constraint::CONENFORCED)? {
                continue;
            }
            let mut node = tree(row.str(pg_constraint::CONBIN)?)?;
            expand(s, &self.rel, &mut node, 1)?;
            see = see || sees_rows(s, &node)?;
            let program = Program::prepared(s, &self.env(es), node)?;
            checks.push((row.str(pg_constraint::CONNAME)?.to_owned(), program));
        }
        let wanted = self.rel.row.need(pg_class::RELCHECKS)?.as_i16()?;
        if found != wanted {
            return Err(SqlError::internal(format!(
                "{} pg_constraint record(s) missing for relation \"{}\"",
                wanted - found,
                self.rel.name
            )));
        }
        checks.sort_by(|a, b| a.0.cmp(&b.0));
        Ok((checks, see))
    }

    /// Whether a row is one of the partition (`ExecPartitionCheck`); it is for a table that is not a partition.
    pub fn in_partition(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        row: &SlotData,
    ) -> SqlResult<bool> {
        if !self.rel.row.bool(pg_class::RELISPARTITION)? {
            return Ok(true);
        }
        if self.partition.is_none() {
            let env = self.env(es);
            let qual = partition_qual(s, self.rel.oid)?;
            let programs = qual.iter().map(|n| Program::prepared(s, &env, n.clone()));
            self.partition = Some(programs.collect::<SqlResult<_>>()?);
        }
        let cx = Context::new(es).scan(row);
        for program in self.partition.iter_mut().flatten() {
            if !holds(program, s, &cx)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The error of a row that is not of the partition.
    #[cold]
    pub fn partition_error(&self, s: &mut Session, row: &SlotData) -> SqlResult<SqlError> {
        let message =
            format!("new row for relation \"{}\" violates partition constraint", self.rel.name);
        let error = self.failing(s, row, SqlError::new(states::CHECK_VIOLATION, message))?;
        Ok(of_table(s, &self.rel, error))
    }

    /// Checks the conditions of a kind that views and policies set (`ExecWithCheckOptions`).
    pub fn check_views(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        kind: WCOKind,
        row: &SlotData,
    ) -> SqlResult<()> {
        let cx = Context::new(es).scan(row);
        let mut failed = None;
        for (option, qual) in self.options.iter_mut().filter(|(o, _)| o.kind == kind) {
            if !passes(qual, s, &cx)? {
                let table = option.relname.clone().unwrap_or_default();
                failed = Some((table, option.polname.clone()));
                break;
            }
        }
        let Some((table, policy)) = failed else { return Ok(()) };
        let (what, how) = match kind {
            WCOKind::WcoViewCheck => {
                let message = format!("new row violates check option for view \"{table}\"");
                let error = SqlError::new(states::WITH_CHECK_OPTION_VIOLATION, message);
                return Err(self.failing(s, row, error)?);
            }
            WCOKind::WcoViewConflictCheck => {
                let message = format!("conflicting row is not visible through view \"{table}\"");
                return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message));
            }
            WCOKind::WcoRlsInsertCheck | WCOKind::WcoRlsUpdateCheck => ("new", ""),
            WCOKind::WcoRlsMergeUpdateCheck | WCOKind::WcoRlsMergeDeleteCheck => {
                ("target", " (USING expression)")
            }
            WCOKind::WcoRlsConflictCheck => ("new", " (USING expression)"),
        };
        let policy = policy.map_or(String::new(), |p| format!(" \"{p}\""));
        let message = format!(
            "{what} row violates row-level security policy{policy}{how} for table \"{table}\""
        );
        Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message))
    }
}
