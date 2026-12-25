//! Translated from src/pl/plpgsql/src/pl_exec.c of the reference (see NOTICE): the execution of a function.

mod block;
mod cursor;
mod raise;
mod result;
#[cfg(test)]
mod site_tests;
mod sql;
#[cfg(test)]
mod tests;
mod vars;

use std::rc::Rc;

use teseladb_rel_core::fmgr::FnCall;
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::services::RowId;
use teseladb_rel_core::sites::{RowSite, TriggerSites};
use teseladb_rel_core::trigger::{
    EventTriggerData, TransitionTable, TransitionTables, TriggerData, TriggerOp, TriggerPlaces,
    TriggerWhen,
};
use teseladb_rel_core::{
    Attribute, Datum, HashMap, Oid, Row, Session, SqlError, SqlResult, TupleDesc, record, states,
};

use self::vars::{Layout, Rec, Value};
use super::ast::{Checks, Function, Slot, VarType};
use crate::cast::{self, Val};
use crate::context::{self, Entry, Frame};
use crate::rows::ByPosition;
use crate::types;

/// How a list of statements ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Flow {
    /// At its end.
    Go,
    /// With `EXIT`.
    Exit,
    /// With `RETURN`.
    Return,
    /// With `CONTINUE`.
    Continue,
}

/// An error a handler caught.
struct Caught {
    /// It, with the line of this function.
    error: SqlError,
    /// Its whole context.
    context: String,
}

/// A function in execution.
pub(super) struct Exec {
    function: Rc<Function>,
    frame: Rc<Frame>,
    values: Vec<Value>,
    /// The types of the variables of `CASE`, which are those of the value compared.
    case_types: HashMap<usize, Rc<VarType>>,
    result: Val,
    /// The record a trigger returns.
    returned: Option<Rec>,
    /// The rows of the result of a set.
    rows: Vec<Row>,
    /// The columns the caller expects.
    expected: Option<Rc<TupleDesc>>,
    /// The rows of the last statement.
    processed: u64,
    /// Where its first row is.
    site: RowSite,
    exit_label: Option<String>,
    caught: Option<Rc<Caught>>,
    /// Whether the error on its way out has the line of this function already.
    rethrown: bool,
    atomic: bool,
    trigger: Option<Rc<TriggerData>>,
    /// Where the new row of a trigger is, when its place was not said: it is read if the function asks for it.
    new_place: Option<RowId>,
    event: Option<Rc<EventTriggerData>>,
    /// The checks the variables of the session ask for, as warnings and as errors, and the version they were read at.
    checks: Option<(u64, Checks, Checks)>,
}

impl Exec {
    fn new(function: Rc<Function>, atomic: bool) -> Exec {
        let frame = Frame { signature: function.signature.clone(), ..Frame::default() };
        let values = function.slots.iter().map(Value::initial).collect();
        Exec {
            function,
            frame: Rc::new(frame),
            values,
            case_types: HashMap::default(),
            result: Val::new(None, Oid::INVALID),
            returned: None,
            rows: Vec::new(),
            expected: None,
            processed: 0,
            site: RowSite::Unknown,
            exit_label: None,
            caught: None,
            rethrown: false,
            atomic,
            trigger: None,
            new_place: None,
            event: None,
            checks: None,
        }
    }

    /// Runs something as this function: its errors get its line.
    fn run<T>(
        mut self,
        s: &mut Session,
        body: impl FnOnce(&mut Exec, &mut Session) -> SqlResult<T>,
    ) -> SqlResult<T> {
        let entry = Entry::Frame(self.frame.clone());
        self.doing("during initialization of execution state");
        let result = context::within(s, entry, |s| body(&mut self, s));
        result.map_err(|e| self.with_line(e))
    }

    fn with_line(&mut self, error: SqlError) -> SqlError {
        if std::mem::take(&mut self.rethrown) { error } else { error.within(self.frame.context()) }
    }

    fn doing(&self, what: &'static str) {
        self.frame.doing.set(Some(what));
    }

    /// Runs the statements of the function.
    fn body(&mut self, s: &mut Session, what: &str) -> SqlResult<()> {
        self.doing("during function entry");
        self.set_found(false);
        self.frame.doing.set(None);
        let function = self.function.clone();
        self.frame.line.set(function.line);
        self.frame.statement.set(Some("statement block"));
        s.check()?;
        let flow = self.block(s, &function.action)?;
        self.frame.statement.set(None);
        self.frame.line.set(0);
        if flow != Flow::Return {
            let message = format!("control reached end of {what} without RETURN");
            return Err(SqlError::new(
                states::S_R_E_FUNCTION_EXECUTED_NO_RETURN_STATEMENT,
                message,
            ));
        }
        Ok(())
    }
}

/// The columns of the rows a call gives, when they are known.
fn result_columns(
    s: &mut Session,
    function: &Function,
    call: &FnCall<'_>,
) -> SqlResult<Option<Rc<TupleDesc>>> {
    if let Some(Slot::Several(row)) = function.output.map(|o| &function.slots[o])
        && let Some(desc) = &row.desc
    {
        return Ok(Some(record::bless(s, desc)));
    }
    if function.result_type == pg_type::RECORDOID {
        let expected = call.state.set.desc.clone();
        return Ok(expected.map(|desc| record::bless(s, &desc)));
    }
    if function.returns_row {
        return record::row_type(s, function.result_type, -1).map(Some);
    }
    Ok(None)
}

/// Calls a function that is not of a trigger.
pub fn call_function(
    s: &mut Session,
    function: Rc<Function>,
    call: &mut FnCall<'_>,
    atomic: bool,
) -> SqlResult<Option<Datum>> {
    let columns = result_columns(s, &function, call)?;
    let mut exec = Exec::new(function.clone(), atomic);
    if function.returns_set {
        exec.expected = match (&call.state.set.desc, &columns) {
            (Some(desc), _) | (None, Some(desc)) => Some(desc.clone()),
            (None, None) if function.result_type != pg_type::RECORDOID => {
                let column = Attribute::new("", function.result_type, -1, Oid::INVALID);
                Some(Rc::new(TupleDesc::new(vec![column])))
            }
            _ => None,
        };
    }
    let args = call.args;
    let (value, set) = exec.run(s, |exec, s| {
        exec.doing("while storing call arguments into local variables");
        for (slot, value) in function.arguments.iter().zip(args) {
            exec.store_argument(s, *slot, value.clone())?;
        }
        exec.body(s, "function")?;
        exec.doing("while casting return value to function's return type");
        if function.returns_set {
            let rows = std::mem::take(&mut exec.rows);
            return Ok((None, Some((exec.expected.clone(), rows))));
        }
        let value = exec.returned(s, columns.as_deref())?;
        exec.doing("during function exit");
        Ok((value, None))
    })?;
    if let Some((desc, rows)) = set {
        call.state.set.desc = desc.or(call.state.set.desc.take());
        call.state.set.rows = Some(rows);
    }
    Ok(value)
}

/// Runs the text of a `DO`.
pub fn run_inline(s: &mut Session, function: Rc<Function>, atomic: bool) -> SqlResult<()> {
    Exec::new(function, atomic).run(s, |exec, s| exec.body(s, "function"))
}

/// Calls the function of a trigger. The row it gives is left in the data of the call.
pub fn call_trigger(
    s: &mut Session,
    function: Rc<Function>,
    data: Rc<TriggerData>,
) -> SqlResult<()> {
    let sites = std::mem::take(s.slot::<TriggerSites>());
    let mut exec = Exec::new(function.clone(), true);
    exec.trigger = Some(data.clone());
    let named =
        [(&data.trigger.new_table, &data.new_rows), (&data.trigger.old_table, &data.old_rows)];
    let tables = named.into_iter().filter_map(|(name, rows)| {
        let (name, rows) = (name.clone()?, rows.clone()?);
        Some(TransitionTable { name, relation: data.relation.oid, rows })
    });
    let tables = TransitionTables(tables.collect());
    let before = std::mem::replace(s.slot::<TransitionTables>(), tables);
    let result = exec.run(s, |exec, s| {
        exec.new_and_old(s, &data, sites)?;
        exec.body(s, "trigger procedure")?;
        exec.doing("during function exit");
        exec.trigger_row(s, &data)
    });
    *s.slot::<TransitionTables>() = before;
    let (row, layout) = result?;
    // It is whoever stores the row that finds that its type is not the one it was made with.
    let is_stored = data.when != TriggerWhen::After && data.op != TriggerOp::Delete;
    if let Some(layout) = layout.filter(|_| is_stored) {
        let columns = data.relation.desc.clone();
        let now = if layout.type_oid == columns.type_oid {
            columns
        } else {
            record::row_type(s, layout.type_oid, -1)?
        };
        record::check_version(s, &now, layout.columns, layout.version)?;
    }
    *data.result.borrow_mut() = row;
    Ok(())
}

/// Calls the function of an event trigger.
pub fn call_event_trigger(
    s: &mut Session,
    function: Rc<Function>,
    data: Rc<EventTriggerData>,
) -> SqlResult<()> {
    let mut exec = Exec::new(function, true);
    exec.event = Some(data);
    exec.run(s, |exec, s| exec.body(s, "trigger procedure"))
}

impl Exec {
    fn store_argument(
        &mut self,
        s: &mut Session,
        slot: usize,
        value: Option<Datum>,
    ) -> SqlResult<()> {
        let function = self.function.clone();
        match &function.slots[slot] {
            Slot::Record(_) => match value {
                Some(value) => self.move_value(s, slot, &value),
                None => self.move_row(s, slot, None, None, RowSite::Loose),
            },
            _ => {
                self.set(slot, value);
                Ok(())
            }
        }
    }

    /// The result as one of the type the function declares.
    fn returned(
        &mut self,
        s: &mut Session,
        columns: Option<&TupleDesc>,
    ) -> SqlResult<Option<Datum>> {
        let function = self.function.clone();
        let result = std::mem::replace(&mut self.result, Val::null());
        let wanted = function.result_type;
        let Some(value) = &result.value else {
            if function.returns_domain {
                let of =
                    if result.type_oid.is_valid() { result.type_oid } else { pg_type::UNKNOWNOID };
                return cast::cast(s, Val::new(None, of), wanted, -1);
            }
            return Ok(None);
        };
        if !function.returns_row {
            if wanted == pg_type::VOIDOID {
                return Ok(result.value);
            }
            return cast::cast(s, Val { type_mod: -1, ..result }, wanted, -1);
        }
        if wanted == result.type_oid && wanted != pg_type::RECORDOID {
            return Ok(result.value);
        }
        let Some(columns) = columns else { return Ok(result.value) };
        let (given, row) = record::deform(s, value)?;
        let message = "returned record type does not match expected record type";
        let row = ByPosition::new(s, &given, columns, message)?.convert(row);
        let value = record::form(s, columns, row)?;
        if function.returns_domain {
            cast::check_domain(s, Some(value.clone()), wanted)?;
        }
        Ok(Some(value))
    }

    /// Gives `new` and `old` their rows.
    fn new_and_old(
        &mut self,
        s: &mut Session,
        data: &TriggerData,
        sites: TriggerSites,
    ) -> SqlResult<()> {
        let Some((new, old)) = self.function.new_old else { return Ok(()) };
        let desc = record::bless(s, &data.relation.desc);
        let (mut new_row, old_row) = match data.op {
            _ if !data.for_each_row => (None, None),
            TriggerOp::Insert => (data.row.clone(), None),
            TriggerOp::Update => (data.new_row.clone(), data.row.clone()),
            TriggerOp::Delete => (None, data.row.clone()),
            TriggerOp::Truncate => {
                let message = "unrecognized trigger action: not INSERT, DELETE, or UPDATE";
                return Err(SqlError::internal(message));
            }
        };
        // The stored columns that are worked out have still the values of the row before.
        if data.op == TriggerOp::Update
            && data.when == TriggerWhen::Before
            && let Some(row) = &mut new_row
        {
            for (value, column) in row.0.iter_mut().zip(&desc.attributes) {
                if column.generated == b's' {
                    *value = None;
                }
            }
        }
        let (new_site, old_site) = match (data.op, data.when) {
            // Before it is written, the row has no place.
            (_, TriggerWhen::Before) => (RowSite::Formed, sites.row),
            (TriggerOp::Insert, _) => (sites.row, RowSite::Loose),
            _ => (sites.new_row, sites.row),
        };
        if new_site == RowSite::Unknown {
            self.new_place = s.slot::<TriggerPlaces>().new.clone();
        }
        let (new_rec, site) = (desc.clone(), new_site);
        self.values[new] =
            Value::Record(Some(Rec { is_new: true, ..Rec::new(new_rec, new_row, site) }));
        self.values[old] = Value::Record(Some(Rec::new(desc, old_row, old_site)));
        Ok(())
    }

    /// The row a trigger gives, and the layout it was made with if whoever stores it has to look at it.
    fn trigger_row(
        &mut self,
        s: &mut Session,
        data: &TriggerData,
    ) -> SqlResult<(Option<Row>, Option<Layout>)> {
        if self.function.returns_set {
            let message = "trigger procedure cannot return a set";
            return Err(SqlError::new(states::DATATYPE_MISMATCH, message));
        }
        if !data.for_each_row {
            return Ok((None, None));
        }
        let message = "returned row structure does not match the structure of the triggering table";
        let columns = data.relation.desc.clone();
        if let Some(rec) = self.returned.take() {
            let layout = rec.layout();
            let Rec { desc, row: Some(row), .. } = rec else { return Ok((None, None)) };
            if Rc::ptr_eq(&desc, &columns) {
                return Ok((Some(row), layout));
            }
            let map = ByPosition::new(s, &desc, &columns, message)?;
            let layout = layout.filter(|_| !map.changes(&desc, &columns));
            return Ok((Some(map.convert(row)), layout));
        }
        let Some(value) = self.result.value.take() else { return Ok((None, None)) };
        let (given, row) = record::deform(s, &value)?;
        let row = ByPosition::new(s, &given, &columns, message)?.convert(row);
        Ok((Some(row), None))
    }

    /// Fails if a type has no rows.
    fn need_row_type(&self, s: &mut Session, oid: Oid) -> SqlResult<()> {
        if oid.is_valid() && types::is_row_type(s, oid)? {
            return Ok(());
        }
        let message = "cannot return non-composite value from function returning composite type";
        Err(SqlError::new(states::DATATYPE_MISMATCH, message))
    }
}
