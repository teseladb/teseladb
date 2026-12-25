//! Translated from src/pl/plpgsql/src/pl_exec.c of the reference (see NOTICE): the variables.

use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{pg_namespace, pg_type};
use teseladb_rel_core::record::Record as Composite;
use teseladb_rel_core::sites::{self, RowSite, Site};
use teseladb_rel_core::trigger::{TriggerData, TriggerOp, TriggerWhen};
use teseladb_rel_core::{
    CacheId, Datum, Oid, Row, Session, Severity, SqlError, SqlResult, TupleDesc, record, states,
};

use super::Exec;
use crate::cast::{self, Val};
use crate::context;
use crate::plpgsql::ast::{Checks, Promise, Record, Scalar, Slot, VarType};
use crate::plpgsql::compile;
use crate::plpgsql::expr::hooks::SlotType;
use crate::rows::compatible;
use crate::types;

/// How the row of a record came to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Made {
    /// From a query, or without a type of its own.
    Whole,
    /// From a value of its type with so many columns, at a version of their layout.
    Value(usize, u64),
    /// Value by value.
    Fields,
}

/// The row of a record variable.
#[derive(Clone, Debug)]
pub(super) struct Rec {
    /// Its columns, which the session knows by their number.
    pub desc: Rc<TupleDesc>,
    /// Its values; `None` when it has a type and no row yet.
    pub row: Option<Row>,
    /// Where the row is, for its columns of the system.
    pub site: RowSite,
    /// Whether it is the new row of a trigger, whose place can be found later.
    pub is_new: bool,
    /// How the row came.
    pub made: Made,
}

impl Rec {
    /// A record that is not the new row of a trigger.
    pub fn new(desc: Rc<TupleDesc>, row: Option<Row>, site: RowSite) -> Rec {
        Rec { desc, row, site, is_new: false, made: Made::Whole }
    }

    /// The layout its row was made with, if the row says so.
    pub fn layout(&self) -> Option<Layout> {
        let type_oid = self.desc.type_oid;
        let (columns, version) = match self.made {
            _ if !type_oid.is_valid() || type_oid == pg_type::RECORDOID => return None,
            Made::Whole => return None,
            Made::Value(columns, version) => (columns, version),
            Made::Fields => (self.desc.len(), self.desc.version(self.desc.len())),
        };
        Some(Layout { type_oid, columns, version })
    }
}

/// What a row was made with: its type, how many columns and at which version.
#[derive(Clone, Copy, Debug)]
pub(super) struct Layout {
    pub type_oid: Oid,
    pub columns: usize,
    pub version: u64,
}

/// The value of a variable.
#[derive(Debug)]
pub(super) enum Value {
    /// Of one with a single value, and where it will come from if it is of a trigger and nobody has read it.
    Scalar(Option<Datum>, Option<Promise>),
    /// Of one with rows; `None` before the first one.
    Record(Option<Rec>),
    /// Of what is made of other variables.
    Nothing,
}

impl Value {
    /// The value before the function starts.
    pub fn initial(slot: &Slot) -> Value {
        match slot {
            Slot::Scalar(v) => Value::Scalar(None, v.promise),
            Slot::Record(_) => Value::Record(None),
            _ => Value::Nothing,
        }
    }
}

fn no_field(record: &str, name: &str) -> SqlError {
    let message = format!("record \"{record}\" has no field \"{name}\"");
    SqlError::new(states::UNDEFINED_COLUMN, message)
}

fn null_in(name: &str) -> SqlError {
    let message = format!("null value cannot be assigned to variable \"{name}\" declared NOT NULL");
    SqlError::new(states::NULL_VALUE_NOT_ALLOWED, message)
}

fn other_columns() -> SqlError {
    let message = "assigned value is incompatible with the variable's type";
    let detail = "A variable can retain the type definition established when it was first used.";
    SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message).detail(detail)
}

fn is_domain(record: &Record) -> bool {
    record.var_type.as_ref().is_some_and(|t| t.kind == pg_type::TYPTYPE_DOMAIN)
}

fn place(desc: &TupleDesc, name: &str) -> Option<usize> {
    desc.attributes.iter().position(|a| !a.dropped && &*a.name == name)
}

impl Exec {
    /// Gives a variable a value of its own type.
    pub(super) fn set(&mut self, slot: usize, value: Option<Datum>) {
        self.values[slot] = Value::Scalar(value, None);
    }

    pub(super) fn set_found(&mut self, found: bool) {
        self.set(self.function.found, Some(found.into()));
    }

    pub(super) fn scalar_type(&self, slot: usize, scalar: &Scalar) -> Rc<VarType> {
        self.case_types.get(&slot).unwrap_or(&scalar.var_type).clone()
    }

    /// The columns of a record that may have no row yet.
    fn columns(&self, s: &mut Session, slot: usize, record: &Record) -> SqlResult<Rc<TupleDesc>> {
        if let Value::Record(Some(rec)) = &self.values[slot] {
            return Ok(rec.desc.clone());
        }
        let Some(now) = record.rows_now(s)? else {
            let message = format!("record \"{}\" is not assigned yet", record.name);
            let detail = "The tuple structure of a not-yet-assigned record is indeterminate.";
            let code = states::OBJECT_NOT_IN_PREREQUISITE_STATE;
            return Err(SqlError::new(code, message).detail(detail));
        };
        Ok(now.desc)
    }

    /// The columns of a variable with rows.
    pub(super) fn columns_of(&self, s: &mut Session, slot: usize) -> SqlResult<Rc<TupleDesc>> {
        match &self.function.clone().slots[slot] {
            Slot::Record(record) => self.columns(s, slot, record),
            _ => Err(SqlError::internal("a variable without rows has no columns")),
        }
    }

    /// The record of a field, its columns and the place of the field; `None` for a column of the system.
    fn field(
        &self,
        s: &mut Session,
        slot: usize,
        name: &str,
    ) -> SqlResult<(Rc<TupleDesc>, Option<usize>)> {
        let function = self.function.clone();
        let Slot::Record(record) = &function.slots[slot] else {
            return Err(SqlError::internal("a field is not of a record"));
        };
        let desc = self.columns(s, slot, record)?;
        match place(&desc, name) {
            Some(place) => Ok((desc, Some(place))),
            None if sites::system_type(name).is_some() => Ok((desc, None)),
            None => Err(no_field(&record.name, name)),
        }
    }

    /// The type of a variable, its modifier and its collation.
    pub(super) fn slot_type(&self, s: &mut Session, slot: usize) -> SlotType {
        let function = self.function.clone();
        match &function.slots[slot] {
            Slot::Scalar(v) => {
                let t = self.scalar_type(slot, v);
                Ok((t.oid, t.type_mod, t.collation))
            }
            Slot::Record(r) => {
                let oid = match &self.values[slot] {
                    Value::Record(Some(rec)) if r.type_oid() == pg_type::RECORDOID => {
                        rec.desc.type_oid
                    }
                    _ => r.type_oid(),
                };
                Ok((oid, -1, Oid::INVALID))
            }
            Slot::Field(f) => {
                let (desc, place) = self.field(s, f.record, &f.name)?;
                let Some(place) = place else {
                    let of_system = sites::system_type(&f.name).unwrap_or_default();
                    return Ok((of_system, -1, Oid::INVALID));
                };
                let column = &desc.attributes[place];
                Ok((column.type_oid, column.type_mod, column.collation))
            }
            Slot::Several(_) => Err(SqlError::internal("a list of variables has no type")),
        }
    }

    /// The types of every variable, for a query that is prepared.
    pub(super) fn slot_types(&self, s: &mut Session) -> Vec<SlotType> {
        (0..self.values.len()).map(|slot| self.slot_type(s, slot)).collect()
    }

    /// The value of a variable.
    pub(super) fn read(&mut self, s: &mut Session, slot: usize) -> SqlResult<Val> {
        let function = self.function.clone();
        match &function.slots[slot] {
            Slot::Scalar(v) => {
                if let Value::Scalar(_, Some(promise)) = self.values[slot] {
                    let value = self.fulfill(s, promise)?;
                    self.set(slot, value);
                }
                let Value::Scalar(value, _) = &self.values[slot] else {
                    return Err(SqlError::internal("a variable has a value of another kind"));
                };
                let t = self.scalar_type(slot, v);
                Ok(Val { value: value.clone(), type_oid: t.oid, type_mod: t.type_mod })
            }
            Slot::Record(r) => {
                let Value::Record(Some(rec)) = &self.values[slot] else {
                    return Ok(Val::new(None, r.type_oid()));
                };
                let rec = rec.clone();
                let value = rec.row.map(|row| record::form(s, &rec.desc, row)).transpose()?;
                Ok(if r.type_oid() == pg_type::RECORDOID {
                    Val { value, type_oid: rec.desc.type_oid, type_mod: rec.desc.type_mod }
                } else {
                    Val::new(value, r.type_oid())
                })
            }
            Slot::Several(row) => {
                let desc = row.desc.as_ref();
                let desc = desc.ok_or_else(|| SqlError::internal("row variable has no tupdesc"))?;
                let desc = record::bless(s, desc);
                let row = self.row_of(s, &row.vars, &desc)?;
                let row = row
                    .ok_or_else(|| SqlError::internal("row not compatible with its own tupdesc"))?;
                let value = Some(record::form(s, &desc, row)?);
                Ok(Val { value, type_oid: desc.type_oid, type_mod: desc.type_mod })
            }
            Slot::Field(f) => {
                let (type_oid, type_mod, _) = self.slot_type(s, slot)?;
                let (_, place) = self.field(s, f.record, &f.name)?;
                if place.is_none() {
                    self.find_new_row(s, f.record)?;
                }
                let value = match (&self.values[f.record], place) {
                    (Value::Record(Some(Rec { row: Some(row), .. })), Some(place)) => {
                        row.0.get(place).cloned().flatten()
                    }
                    (Value::Record(Some(Rec { row: Some(_), site, .. })), None) => {
                        site.value(&f.name).ok_or_else(|| {
                            let message = "cannot retrieve a system column in this context";
                            SqlError::unsupported(message)
                        })?
                    }
                    _ => None,
                };
                Ok(Val { value, type_oid, type_mod })
            }
        }
    }

    /// Several variables as a row, or `None` if their types are not those of its columns.
    pub(super) fn row_of(
        &mut self,
        s: &mut Session,
        vars: &[usize],
        desc: &TupleDesc,
    ) -> SqlResult<Option<Row>> {
        if desc.len() != vars.len() {
            return Ok(None);
        }
        let mut values = Vec::with_capacity(vars.len());
        for (var, column) in vars.iter().zip(&desc.attributes) {
            if column.dropped {
                values.push(None);
                continue;
            }
            let val = self.read(s, *var)?;
            if val.type_oid != column.type_oid {
                return Ok(None);
            }
            values.push(val.value);
        }
        Ok(Some(Row(values)))
    }

    /// Gives a variable a value of any type.
    pub(super) fn assign(&mut self, s: &mut Session, slot: usize, val: Val) -> SqlResult<()> {
        let function = self.function.clone();
        match &function.slots[slot] {
            Slot::Scalar(v) => {
                let t = self.scalar_type(slot, v);
                let value = cast::cast(s, val, t.oid, t.type_mod)?;
                if value.is_none() && v.not_null {
                    return Err(null_in(&v.name));
                }
                self.set(slot, value);
                Ok(())
            }
            Slot::Several(_) | Slot::Record(_) => {
                let Some(value) = &val.value else {
                    return match &function.slots[slot] {
                        Slot::Record(r) if r.not_null => Err(null_in(&r.name)),
                        _ => self.move_row(s, slot, None, None, RowSite::Loose),
                    };
                };
                if !types::is_row_type(s, val.type_oid)? {
                    let is_record = matches!(&function.slots[slot], Slot::Record(_));
                    let what = if is_record { "record" } else { "row" };
                    let message = format!("cannot assign non-composite value to a {what} variable");
                    return Err(SqlError::new(states::DATATYPE_MISMATCH, message));
                }
                self.move_value(s, slot, value)
            }
            Slot::Field(f) => {
                let (desc, place) = self.field(s, f.record, &f.name)?;
                let Some(place) = place else {
                    let message = format!("cannot assign to system column \"{}\"", f.name);
                    return Err(SqlError::unsupported(message));
                };
                let column = &desc.attributes[place];
                let value = cast::cast(s, val, column.type_oid, column.type_mod)?;
                let (row, site, is_new) = match &self.values[f.record] {
                    Value::Record(Some(Rec { row: Some(row), site, is_new, .. })) => {
                        (row.clone(), *site, *is_new)
                    }
                    _ => (Row(vec![None; desc.len()]), RowSite::Loose, false),
                };
                let row = row.with(place as i16 + 1, value);
                self.set_record(
                    s,
                    f.record,
                    Rec { desc, row: Some(row), site, is_new, made: Made::Fields },
                )
            }
        }
    }

    /// Gives a text to a variable of any type; without one, an empty text.
    pub(super) fn assign_text(
        &mut self,
        s: &mut Session,
        slot: usize,
        text: Option<&str>,
    ) -> SqlResult<()> {
        let value = Some(Datum::text(text.unwrap_or("")));
        self.assign(s, slot, Val::new(value, pg_type::TEXTOID))
    }

    /// Puts a row in a record, once it is one of its domain.
    fn set_record(&mut self, s: &mut Session, slot: usize, rec: Rec) -> SqlResult<()> {
        let function = self.function.clone();
        if let Slot::Record(record) = &function.slots[slot]
            && is_domain(record)
        {
            let row = rec.row.clone();
            let value = row.map(|row| record::form(s, &rec.desc, row)).transpose()?;
            cast::check_domain(s, value, record.type_oid())?;
        }
        self.values[slot] = Value::Record(Some(rec));
        Ok(())
    }

    /// Gives a variable a row of a query. Without columns, the variable has no row; without a row, all is null.
    pub(super) fn move_row(
        &mut self,
        s: &mut Session,
        slot: usize,
        row: Option<Row>,
        desc: Option<&Rc<TupleDesc>>,
        site: RowSite,
    ) -> SqlResult<()> {
        let function = self.function.clone();
        let vars = match &function.slots[slot] {
            Slot::Record(record) => {
                return self.move_to_record(s, slot, record, row.map(|r| (r, site)), desc);
            }
            Slot::Several(several) => &several.vars,
            _ => return Err(SqlError::internal("unsupported target type")),
        };
        // Without a row there is nothing whose columns could be too many or too few.
        let columns = match (&row, desc) {
            (Some(row), Some(desc)) => Some((row, &**desc)),
            _ => None,
        };
        let mut given = Given::new(columns);
        for var in vars {
            let val = given.next().map_or_else(|| self.missing(s, columns.is_some()), Ok)?;
            self.assign(s, *var, val)?;
        }
        self.no_more(s, given)
    }

    fn move_to_record(
        &mut self,
        s: &mut Session,
        slot: usize,
        record: &Record,
        row: Option<(Row, RowSite)>,
        desc: Option<&Rc<TupleDesc>>,
    ) -> SqlResult<()> {
        let Some(desc) = desc else {
            if is_domain(record) {
                let now = record.rows_now(s)?;
                let desc = now.map_or_else(Rc::default, |n| n.desc);
                return self.set_record(s, slot, Rec::new(desc, None, RowSite::Loose));
            }
            self.values[slot] = Value::Record(None);
            return Ok(());
        };
        let own = match record.rows_now(s)? {
            Some(now) => now.desc,
            None => record::bless(s, desc),
        };
        let Some((row, site)) = row else {
            let row = Some(Row(vec![None; own.len()]));
            let rec = Rec { made: Made::Fields, ..Rec::new(own, row, RowSite::Loose) };
            self.values[slot] = Value::Record(Some(rec));
            return Ok(());
        };
        if record.type_oid() == pg_type::RECORDOID
            || Rc::ptr_eq(desc, &own)
            || compatible(desc, &own)
        {
            return self.set_record(s, slot, Rec::new(own, Some(row), site));
        }
        self.take_fields(s, slot, own, &row, desc)
    }

    /// Gives a record the values of a row of other columns, one by one (`exec_move_row_from_fields`).
    fn take_fields(
        &mut self,
        s: &mut Session,
        slot: usize,
        own: Rc<TupleDesc>,
        row: &Row,
        desc: &TupleDesc,
    ) -> SqlResult<()> {
        let mut given = Given::new(Some((row, desc)));
        let mut values = Vec::with_capacity(own.len());
        for column in &own.attributes {
            if column.dropped {
                values.push(None);
                continue;
            }
            let val = given.next().map_or_else(|| self.missing(s, true), Ok)?;
            values.push(cast::cast(s, val, column.type_oid, column.type_mod)?);
        }
        self.no_more(s, given)?;
        let rec = Rec::new(own, Some(Row(values)), RowSite::Loose);
        self.set_record(s, slot, Rec { made: Made::Fields, ..rec })
    }

    /// Gives a variable a row that is a value.
    pub(super) fn move_value(
        &mut self,
        s: &mut Session,
        slot: usize,
        value: &Datum,
    ) -> SqlResult<()> {
        let function = self.function.clone();
        if let Slot::Record(record) = &function.slots[slot] {
            record.rows_now(s)?;
        }
        let (columns, type_oid, type_mod) = Composite::header(value)?;
        let made = Made::Value(columns, Composite::version(value)?);
        // A variable goes on with the columns its type had when it got its first row.
        if let Value::Record(Some(rec)) = &self.values[slot]
            && rec.desc.type_oid == type_oid
            && (type_oid != pg_type::RECORDOID || rec.desc.type_mod == type_mod)
        {
            let kept = rec.desc.clone();
            let row = record::deform_as(s, value, &kept)?;
            let rec = Rec { made, ..Rec::new(kept, Some(row), RowSite::Formed) };
            return self.set_record(s, slot, rec);
        }
        let (desc, row) = record::deform(s, value)?;
        self.move_row(s, slot, Some(row), Some(&desc), RowSite::Formed)?;
        if let Value::Record(Some(rec)) = &mut self.values[slot]
            && rec.made == Made::Whole
            && rec.desc.type_oid == type_oid
        {
            rec.made = made;
        }
        Ok(())
    }

    /// Gives a record the row of another as it is, with the columns of the type when it was made
    /// (`exec_move_row_from_datum`). Says whether it could: a record without a row is a null.
    pub(super) fn copy_record(
        &mut self,
        s: &mut Session,
        from: usize,
        slot: usize,
    ) -> SqlResult<bool> {
        let function = self.function.clone();
        let (Slot::Record(record), Slot::Record(source), Value::Record(Some(given))) =
            (&function.slots[slot], &function.slots[from], &self.values[from])
        else {
            return Ok(false);
        };
        if from == slot {
            return Ok(true);
        }
        if given.row.is_none() {
            return Ok(false);
        }
        let given = given.clone();
        let now = record.rows_now(s)?.map(|now| now.desc);
        if given.made != Made::Fields
            && let Value::Record(Some(kept)) = &self.values[slot]
            && kept.desc.type_oid == given.desc.type_oid
            && (kept.desc.type_oid != pg_type::RECORDOID
                || kept.desc.type_mod == given.desc.type_mod)
        {
            let kept = kept.desc.clone();
            return self.copy_whole(s, slot, kept, given).map(|()| true);
        }
        // A new record takes the columns of the one it comes from when both are of one type, though the type has others
        // now. The type of a record is that of its row, and a domain is not its type.
        let declared = match source.type_oid() {
            pg_type::RECORDOID => given.desc.type_oid,
            named => named,
        };
        let own = match now {
            Some(now) if record.type_oid() != declared => now,
            None if is_domain(source) => record::row_type(s, given.desc.type_oid, -1)?,
            _ => given.desc.clone(),
        };
        let is_whole =
            record.type_oid() == pg_type::RECORDOID || record.type_oid() == given.desc.type_oid;
        if given.made != Made::Fields && is_whole {
            return self.copy_whole(s, slot, own, given).map(|()| true);
        }
        let Rec { desc, row: Some(row), .. } = given else { return Ok(false) };
        if Rc::ptr_eq(&own, &desc) {
            let rec = Rec { made: Made::Fields, ..Rec::new(own, Some(row), RowSite::Loose) };
            self.set_record(s, slot, rec)?;
        } else {
            self.take_fields(s, slot, own, &row, &desc)?;
        }
        Ok(true)
    }

    /// Gives a record with these columns the row of another of its type (`check_record_tupdescs_match`).
    fn copy_whole(
        &mut self,
        s: &mut Session,
        slot: usize,
        desc: Rc<TupleDesc>,
        given: Rec,
    ) -> SqlResult<()> {
        if !Rc::ptr_eq(&desc, &given.desc) {
            if !compatible(&given.desc, &desc) {
                return Err(other_columns());
            }
            if let Made::Value(columns, version) = given.made
                && desc.type_oid != pg_type::RECORDOID
            {
                record::check_version(s, &desc, columns, version)?;
            }
        }
        self.set_record(s, slot, Rec { desc, ..given })
    }

    /// Finds the place of a record that has the new row of a trigger, if nobody said it.
    fn find_new_row(&mut self, s: &mut Session, slot: usize) -> SqlResult<()> {
        let (Some(id), Some(data)) = (&self.new_place, &self.trigger) else { return Ok(()) };
        let table = &data.relation;
        if let Value::Record(Some(rec)) = &mut self.values[slot]
            && rec.is_new
            && rec.site == RowSite::Unknown
            && let Some(row) = s.store().fetch_latest(s, table, id)?
        {
            let site = Site { ctid: row.ctid, xmin: row.xmin, table: table.oid };
            rec.site = RowSite::Stored(site);
        }
        Ok(())
    }

    /// Gives a record that has just got the row of another the place of that row too.
    pub(super) fn copy_site(&mut self, from: Option<(Oid, RowSite, bool)>, slot: usize) {
        let function = self.function.clone();
        if let Some((type_oid, site, is_new)) = from
            && let Slot::Record(to) = &function.slots[slot]
            && let Value::Record(Some(rec)) = &mut self.values[slot]
        {
            let same = to.type_oid() == pg_type::RECORDOID || rec.desc.type_oid == type_oid;
            rec.site = if same { site } else { RowSite::Loose };
            rec.is_new = same && is_new;
        }
    }

    /// The type of the row of a record and its place.
    pub(super) fn site(&self, slot: usize) -> Option<(Oid, RowSite, bool)> {
        match &self.values[slot] {
            Value::Record(Some(Rec { desc, row: Some(_), made: Made::Fields, .. })) => {
                Some((desc.type_oid, RowSite::Loose, false))
            }
            Value::Record(Some(Rec { desc, row: Some(_), site, is_new, .. })) => {
                Some((desc.type_oid, *site, *is_new))
            }
            _ => None,
        }
    }

    /// The checks of the session: as warnings and as errors.
    pub(super) fn checks(&mut self, s: &Session) -> (Checks, Checks) {
        let version = s.guc.version();
        match self.checks {
            Some((at, warnings, errors)) if at == version => (warnings, errors),
            _ => {
                let warnings = compile::checks(s, "plpgsql.extra_warnings");
                let errors = compile::checks(s, "plpgsql.extra_errors");
                self.checks = Some((version, warnings, errors));
                (warnings, errors)
            }
        }
    }

    /// Fails with an error, or only warns of it.
    pub(super) fn complain(s: &mut Session, fails: bool, error: SqlError) -> SqlResult<()> {
        if fails {
            return Err(error);
        }
        context::notice(s, SqlError { severity: Severity::Warning, ..error });
        Ok(())
    }

    /// Says that a row has another number of columns than the variables, if the session asks for it.
    fn wrong_number(&mut self, s: &mut Session) -> SqlResult<()> {
        let (warnings, errors) = self.checks(s);
        if !warnings.multi_assignment && !errors.multi_assignment {
            return Ok(());
        }
        let list = if errors.multi_assignment { "extra_errors" } else { "extra_warnings" };
        let message = "number of source and target fields in assignment does not match";
        let error = SqlError::new(states::DATATYPE_MISMATCH, message)
            .detail(format!("strict_multi_assignment check of {list} is active."))
            .hint("Make sure the query returns the exact list of columns.");
        Exec::complain(s, errors.multi_assignment, error)
    }

    fn missing(&mut self, s: &mut Session, has_columns: bool) -> SqlResult<Val> {
        if has_columns {
            self.wrong_number(s)?;
        }
        Ok(Val::null())
    }

    fn no_more(&mut self, s: &mut Session, mut given: Given<'_>) -> SqlResult<()> {
        if given.next().is_some() { self.wrong_number(s) } else { Ok(()) }
    }

    /// The value of a variable of a trigger.
    fn fulfill(&mut self, s: &mut Session, promise: Promise) -> SqlResult<Option<Datum>> {
        if let Promise::Event | Promise::Tag = promise {
            let event = self.event.as_ref().ok_or_else(|| {
                SqlError::internal("event trigger promise is not in an event trigger function")
            })?;
            let text = if promise == Promise::Event { &event.event } else { &event.tag };
            return Ok(Some(Datum::text(text)));
        }
        let data = self
            .trigger
            .clone()
            .ok_or_else(|| SqlError::internal("trigger promise is not in a trigger function"))?;
        of_trigger(s, &data, promise)
    }
}

fn of_trigger(s: &mut Session, data: &TriggerData, promise: Promise) -> SqlResult<Option<Datum>> {
    let text = match promise {
        Promise::Name => &data.trigger.name,
        Promise::When => match data.when {
            TriggerWhen::Before => "BEFORE",
            TriggerWhen::After => "AFTER",
            TriggerWhen::InsteadOf => "INSTEAD OF",
        },
        Promise::Level if data.for_each_row => "ROW",
        Promise::Level => "STATEMENT",
        Promise::Operation => match data.op {
            TriggerOp::Insert => "INSERT",
            TriggerOp::Update => "UPDATE",
            TriggerOp::Delete => "DELETE",
            TriggerOp::Truncate => "TRUNCATE",
        },
        Promise::TableName => &data.relation.name,
        Promise::TableSchema => {
            let row = s.need(CacheId::Namespaceoid, &[data.relation.namespace.into()])?;
            return Ok(row.get(pg_namespace::NSPNAME).cloned());
        }
        Promise::Relation => return Ok(Some(data.relation.oid.into())),
        Promise::ArgumentCount => {
            return Ok(Some((data.trigger.arguments.len() as i32).into()));
        }
        Promise::Arguments => {
            let given = &data.trigger.arguments;
            if given.is_empty() {
                return Ok(None);
            }
            let mut array = Array::vector(
                pg_type::TEXTOID,
                given.iter().map(|a| Some(Datum::text(a))).collect(),
            );
            array.lower = vec![0];
            let layout = s.type_info(pg_type::TEXTOID)?.layout;
            return array.to_datum(layout).map(Some);
        }
        Promise::Event | Promise::Tag => {
            return Err(SqlError::internal("a trigger of a table has no event"));
        }
    };
    Ok(Some(Datum::text(text)))
}

/// The values of a row one after another, with their types.
struct Given<'a>(Option<(&'a Row, &'a TupleDesc)>, usize);

impl<'a> Given<'a> {
    fn new(row: Option<(&'a Row, &'a TupleDesc)>) -> Given<'a> {
        Given(row, 0)
    }
}

impl Iterator for Given<'_> {
    type Item = Val;

    fn next(&mut self) -> Option<Val> {
        let (row, desc) = self.0?;
        while desc.attributes.get(self.1).is_some_and(|a| a.dropped) {
            self.1 += 1;
        }
        let column = desc.attributes.get(self.1)?;
        let value = row.0.get(self.1).cloned().flatten();
        self.1 += 1;
        Some(Val { value, type_oid: column.type_oid, type_mod: column.type_mod })
    }
}
