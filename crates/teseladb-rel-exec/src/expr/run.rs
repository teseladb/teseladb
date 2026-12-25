//! The steps, one after another.

use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::bytes::ByteReader;
use teseladb_rel_core::commands::Commands;
use teseladb_rel_core::ids::{pg_authid, pg_database, pg_type as t};
use teseladb_rel_core::record::{Record, deform};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::services::RowId;
use teseladb_rel_core::subscript::{self, SubscriptCall};
use teseladb_rel_core::{
    CacheId, Datum, FnCall, FnState, Oid, Session, SqlError, SqlResult, functions, states,
};
use teseladb_rel_nodes::{CmdType, CompareType, Node, SQLValueFunctionOp};

use super::compile::first_columns;
use super::subscript::Bounds;
use super::{Action, ArrayCache, Context, Machine, Program, Reg, Step, Subscript, domain, row};
use crate::lookup::call_unlisted;
use crate::state::{EState, Slot, SlotData, System};
use crate::typing::{target, type_name};

const TRUE: Option<Datum> = Some(Datum::Bool(true));
const FALSE: Option<Datum> = Some(Datum::Bool(false));

/// The columns every row of a table has.
pub(super) const CTID: i16 = -1;
const XMIN: i16 = -2;
const CMIN: i16 = -3;
const XMAX: i16 = -4;
const CMAX: i16 = -5;
const TABLE_OID: i16 = -6;

fn boolean(value: bool) -> Option<Datum> {
    Some(Datum::Bool(value))
}

/// A place in a table as a value: the two halves of the block, the upper one first, and the item.
pub(crate) fn tid(ctid: (u32, u16)) -> Datum {
    let halves = [(ctid.0 >> 16) as u16, ctid.0 as u16, ctid.1];
    Datum::from(halves.iter().flat_map(|h| h.to_le_bytes()).collect::<Vec<u8>>())
}

/// The bytes of a `ctid`.
const TID_BYTES: usize = 6;

/// The `ctid` of a row followed by its place for the store.
pub(super) fn place(slot: &SlotData) -> SqlResult<Datum> {
    let system = slot.system.as_ref().ok_or_else(no_system)?;
    let mut bytes = tid(system.ctid).as_bytes()?.to_vec();
    bytes.extend_from_slice(&system.id.0);
    Ok(bytes.into())
}

/// The place [`place`] put after a `ctid`.
pub(crate) fn row_id(value: &Datum) -> SqlResult<RowId> {
    match value.as_bytes()?.get(TID_BYTES..) {
        Some(id) if !id.is_empty() => Ok(RowId(Rc::from(id))),
        _ => Err(SqlError::internal("a ctid does not say where its row is")),
    }
}

/// The block and the item a `ctid` says.
pub(crate) fn place_of_tid(value: &Datum) -> SqlResult<(u32, u16)> {
    let mut r = ByteReader::new(value.as_bytes()?);
    let mut half = || r.array::<2>().map(u16::from_le_bytes);
    let (high, low, item) = (half()?, half()?, half()?);
    Ok((u32::from(high) << 16 | u32::from(low), item))
}

/// A `ctid` as any other expression sees it.
pub(crate) fn plain_tid(value: Datum) -> Datum {
    match value {
        Datum::Bytes(b) if b.len() > TID_BYTES => Datum::Bytes(Rc::from(&b[..TID_BYTES])),
        other => other,
    }
}

/// The columns of a target list, without those of the executor, that can hold a `ctid` with the place of its row.
pub(crate) fn tids_of(es: &EState, list: &[Node]) -> SqlResult<Vec<usize>> {
    let mut tids = Vec::new();
    if es.marks_rows() {
        for (at, entry) in list.iter().enumerate() {
            let entry = target(entry)?;
            if !entry.resjunk && matches!(&entry.expr, Some(Node::Var(v)) if v.vartype == t::TIDOID)
            {
                tids.push(at);
            }
        }
    }
    Ok(tids)
}

/// A row without what those columns carry.
pub(crate) fn without_places(slot: Slot, tids: &[usize]) -> Slot {
    if tids.is_empty() {
        return slot;
    }
    let mut data = (*slot).clone();
    for at in tids {
        data.row.0[*at] = data.row.0[*at].take().map(plain_tid);
    }
    data.into()
}

fn no_system() -> SqlError {
    SqlError::unsupported("cannot retrieve a system column in this context")
}

/// The command that wrote a row of the transaction in course; 0 for those of others.
fn command(s: &mut Session, system: &System) -> SqlResult<u32> {
    // One that writes may not have ended any command: the transaction got its number in this one.
    if s.slot::<Commands>().is_used() {
        let xid = s.txn().xid(s)?;
        s.slot::<Commands>().know(xid);
    }
    Ok(s.slot::<Commands>().command(system.xmin, &system.id))
}

fn system(s: &mut Session, slot: &SlotData, attnum: i16) -> SqlResult<Option<Datum>> {
    let system = slot.system.as_ref().ok_or_else(no_system)?;
    Ok(Some(match attnum {
        CTID => tid(system.ctid),
        TABLE_OID => system.table.into(),
        XMIN | CMIN | XMAX | CMAX if system.bare => return Err(no_system()),
        // The column holds the low half of the number of the transaction.
        XMIN => Oid(system.xmin as u32).into(),
        XMAX => Oid(system.xmax as u32).into(),
        // One field holds both.
        CMIN | CMAX => Oid(command(s, system)?).into(),
        _ => return Err(SqlError::internal(format!("invalid system column {attnum}"))),
    }))
}

impl Program {
    /// Runs the steps, which leave their values in the registers.
    pub(super) fn run(&mut self, s: &mut Session, cx: &Context<'_>) -> SqlResult<()> {
        let (steps, m) = (&self.steps, &mut self.machine);
        let mut at = 0;
        while let Some(step) = steps.get(at) {
            at += 1;
            match step {
                Step::Var { source, attnum, out } => {
                    m.regs[*out] = match cx.slot(*source) {
                        Some(slot) => slot.row.get(*attnum).cloned(),
                        None => missing_row(cx, *source)?,
                    };
                }
                Step::Mismatch(error) => return Err(error.clone()),
                Step::Const { value, out } => m.regs[*out].clone_from(value),
                Step::Copy { from, out } => m.regs[*out] = m.regs[*from].clone(),
                Step::Call { site, first, count, out } => {
                    m.regs[*out] = m.sites[*site].call(s, &m.regs[*first..first + count])?;
                }
                Step::Qual { out, to } => {
                    if m.regs[*out] != TRUE {
                        m.regs[*out] = FALSE;
                        at = *to;
                    }
                }
                Step::Bool { out, null, first, last, stop, to } => {
                    if *first {
                        m.regs[*null] = FALSE;
                    }
                    match &m.regs[*out] {
                        None => m.regs[*null] = TRUE,
                        Some(value) if value.as_bool()? == *stop => {
                            at = *to;
                            continue;
                        }
                        Some(_) => {}
                    }
                    if *last && m.regs[*null] == TRUE {
                        m.regs[*out] = None;
                    }
                }
                Step::Not { out } => {
                    if let Some(value) = &m.regs[*out] {
                        m.regs[*out] = boolean(!value.as_bool()?);
                    }
                }
                Step::Jump { to } => at = *to,
                Step::JumpIfNull { value, to } => {
                    if m.regs[*value].is_none() {
                        at = *to;
                    }
                }
                Step::JumpIfNotNull { value, to } => {
                    if m.regs[*value].is_some() {
                        at = *to;
                    }
                }
                Step::JumpIfNotTrue { value, to } => {
                    if m.regs[*value] != TRUE {
                        at = *to;
                    }
                }
                Step::JumpUnless { state, flow, to } => {
                    if !m.json_flow(*state, *flow) {
                        at = *to;
                    }
                }
                Step::Returning { old, out, to } => {
                    if (if *old { cx.old } else { cx.new }).is_none() {
                        m.regs[*out] = None;
                        at = *to;
                    }
                }
                Step::Subscripts { first, count, given, assign, out, to } => {
                    let null = (0..*count).any(|i| given[i] && m.regs[first + i].is_none());
                    if null && *assign {
                        return Err(SqlError::new(
                            states::NULL_VALUE_NOT_ALLOWED,
                            "array subscript in assignment must not be null",
                        ));
                    }
                    if null {
                        m.regs[*out] = None;
                        at = *to;
                    }
                }
                Step::RowCompare { site, first, out, null, done } => {
                    m.regs[*out] = m.sites[*site].call(s, &m.regs[*first..first + 2])?;
                    match &m.regs[*out] {
                        None => at = *null,
                        Some(order) if order.as_i32()? != 0 => at = *done,
                        Some(_) => {}
                    }
                }
                Step::JsonPath { state, out } => at = m.json_path(s, *state, *out)?,
                other => m.step(s, cx, other)?,
            }
        }
        Ok(())
    }
}

/// The null of a row before or after a change that is not there.
#[cold]
pub(super) fn missing_row(cx: &Context<'_>, source: super::Source) -> SqlResult<Option<Datum>> {
    match source {
        super::Source::Old | super::Source::New => Ok(None),
        _ => cx.need(source).map(|_| None),
    }
}

impl Machine {
    /// A step that goes on to the next one.
    fn step(&mut self, s: &mut Session, cx: &Context<'_>, step: &Step) -> SqlResult<()> {
        match step {
            Step::SysVar { source, attnum, out } => {
                self.regs[*out] = match cx.slot(*source) {
                    Some(slot) => system(s, slot, *attnum)?,
                    None => missing_row(cx, *source)?,
                };
            }
            Step::PlainTid { out } => self.regs[*out] = self.regs[*out].take().map(plain_tid),
            Step::WholeRow { source, desc, layouts, out } => {
                self.regs[*out] = match cx.slot(*source) {
                    Some(slot) => {
                        let row = first_columns(&slot.row, desc.len());
                        Some(Record::new(desc, row).to_datum(layouts)?)
                    }
                    None => missing_row(cx, *source)?,
                };
            }
            Step::ParamExec { id, out } => self.regs[*out] = cx.es.param(s, *id)?,
            Step::ParamExtern { id, type_oid, out } => {
                self.regs[*out] = extern_param(s, cx, *id, *type_oid)?;
            }
            Step::ParamSet { id, from } => {
                let value = self.regs[*from].clone();
                cx.es.set_param(*id, crate::state::ParamExec::Value(value))?;
            }
            Step::CaseValue { out } => self.regs[*out] = cx.case_value.cloned(),
            Step::DomainValue { out } => self.regs[*out] = cx.domain_value.cloned(),
            Step::Result { at, out } => {
                self.regs[*out] = cx.results.get(*at).cloned().ok_or_else(|| {
                    SqlError::internal("an expression reads the result of an aggregate too soon")
                })?;
            }
            Step::Grouping { columns, out } => {
                let grouped = |c: &i32| {
                    cx.grouped.is_none_or(|g| usize::try_from(*c).is_ok_and(|c| g.contains(c)))
                };
                let bits = columns.iter().fold(0i32, |n, c| (n << 1) | i32::from(!grouped(c)));
                self.regs[*out] = Some(bits.into());
            }
            Step::MergeAction { out } => {
                let action = match cx.merge_action {
                    Some(CmdType::CmdInsert) => "INSERT",
                    Some(CmdType::CmdUpdate) => "UPDATE",
                    Some(CmdType::CmdDelete) => "DELETE",
                    _ => return Err(SqlError::internal("no merge action in progress")),
                };
                self.regs[*out] = Some(action.into());
            }
            Step::Distinct { site, first, out } => {
                let args = &self.regs[*first..first + 2];
                self.regs[*out] = match (&args[0], &args[1]) {
                    (None, None) => FALSE,
                    (Some(_), Some(_)) => {
                        let equal = self.sites[*site].call(s, args)?;
                        equal.map(|e| e.as_bool()).transpose()?.map(|e| Datum::Bool(!e))
                    }
                    _ => TRUE,
                };
            }
            Step::NullIf { site, first, out } => {
                let args = &self.regs[*first..first + 2];
                let equal = args.iter().all(Option::is_some) && self.sites[*site].test(s, args)?;
                self.regs[*out] = if equal { None } else { self.regs[*first].clone() };
            }
            Step::AnyArray { site, first, array, cache, any, out } => {
                self.regs[*out] = self.any_array(s, (*site, None), *first, *array, *cache, *any)?;
            }
            Step::HashedArray { site, hash, first, array, cache, any, out } => {
                self.regs[*out] =
                    self.any_array(s, (*site, Some(*hash)), *first, *array, *cache, *any)?;
            }
            Step::SubPlan { run, out } => self.regs[*out] = self.subplans[*run].run(s, cx)?,
            Step::FieldSelect { field, type_oid, out } => {
                if let Some(value) = self.regs[*out].take() {
                    self.regs[*out] = row::field(s, &value, *field, *type_oid)?;
                }
            }
            Step::FieldDeform { from, first, desc } => {
                let columns = first..&(first + desc.len());
                let values = match &self.regs[*from] {
                    Some(value) => deform(s, value)?.1.0,
                    None => vec![],
                };
                let mut values = values.into_iter();
                for reg in *columns.start..*columns.end {
                    self.regs[reg] = values.next().flatten();
                }
            }
            Step::RowForm { first, desc, layouts, out } => {
                let row = teseladb_rel_core::Row(self.regs[*first..first + desc.len()].to_vec());
                self.regs[*out] = Some(Record::new(desc, row).to_datum(layouts)?);
            }
            Step::IoCoerce { output, input, parameter, soft, out } => {
                self.io_coerce(s, (*output, *input), *parameter, *soft, *out)?;
            }
            Step::ArrayCoerce { from, to, element, map, out } => {
                if let Some(value) = self.regs[*out].take() {
                    let map = map.map(|i| &mut self.programs[i]);
                    self.regs[*out] =
                        Some(coerce_array(s, cx, &value, (*from, *to), *element, map)?);
                }
            }
            Step::Relabel { to, out } => {
                self.regs[*out] = self.regs[*out].take().map(|v| v.held_as(*to));
            }
            Step::ConvertRow { to, out } => {
                if let Some(value) = self.regs[*out].take() {
                    self.regs[*out] = Some(row::convert(s, &value, *to)?);
                }
            }
            Step::ArrayForm { first, count, element, layout, nested, out } => {
                let values = &self.regs[*first..first + count];
                self.regs[*out] = Some(if *nested {
                    {
                        let mismatch = "multidimensional arrays must have array expressions with matching dimensions";
                        row::array_of_arrays(s, values, (*element, *layout), mismatch)?
                    }
                } else {
                    Array::vector(*element, values.to_vec()).to_datum(*layout)?
                });
            }
            Step::RowCompareEnd { kind, out } => {
                let order = self.regs[*out].take().map_or(Ok(0), |v| v.as_i32())?;
                self.regs[*out] = boolean(match kind {
                    CompareType::CompareLt => order < 0,
                    CompareType::CompareLe => order <= 0,
                    CompareType::CompareGe => order >= 0,
                    CompareType::CompareGt => order > 0,
                    _ => return Err(SqlError::internal("a comparison of rows is not of order")),
                });
            }
            Step::MinMax { site, first, count, work, greatest, out } => {
                self.regs[*work] = None;
                for i in *first..first + count {
                    if self.regs[i].is_none() {
                        continue;
                    }
                    self.regs[work + 1] = self.regs[i].clone();
                    let better = if self.regs[*work].is_none() {
                        true
                    } else {
                        let order = self.sites[*site].call(s, &self.regs[*work..work + 2])?;
                        match order.map(|o| o.as_i32()).transpose()? {
                            Some(order) if *greatest => order < 0,
                            Some(order) => order > 0,
                            None => false,
                        }
                    };
                    if better {
                        self.regs[*work] = self.regs[work + 1].take();
                    }
                }
                self.regs[*out] = self.regs[*work].take();
            }
            Step::SqlValue { op, type_mod, out } => self.regs[*out] = sql_value(s, *op, *type_mod)?,
            Step::Unlisted { name, types, result, first, out } => {
                let args = &self.regs[*first..first + types.len()];
                self.regs[*out] = call_unlisted(s, name, types.clone(), *result, args, false)?.0;
            }
            Step::TypeSubscript { handler, request, first, out } => {
                let given = 1 + usize::from(request.assign);
                let count = given + request.types.len();
                let regs = &self.regs[*first..first + count];
                self.regs[*out] = subscripted(s, *handler, request, regs.split_at(given))?;
            }
            Step::JsonCoerce { state, exists, to_int, out } => {
                self.json_coerce(s, *state, *exists, *to_int, *out)?;
            }
            Step::JsonCheck { state, out } => self.json_check(*state, *out)?,
            Step::RowNull { is_null, out } => {
                let result = row::row_is_null(s, self.regs[*out].as_ref(), *is_null)?;
                self.regs[*out] = boolean(result);
            }
            Step::NullTest { is_null, out } => {
                self.regs[*out] = boolean(self.regs[*out].is_none() == *is_null);
            }
            Step::BoolTest { results, out } => {
                let at = match &self.regs[*out] {
                    Some(value) => usize::from(!value.as_bool()?),
                    None => 2,
                };
                self.regs[*out] = boolean(results[at]);
            }
            Step::DomainNotNull { domain, soft, value } => {
                if self.regs[*value].is_none() {
                    let error = domain::null_error(s, *domain);
                    self.fail(*soft, error)?;
                }
            }
            Step::DomainCheck { domain, constraint, soft, check } => {
                // A condition that is null is met.
                if self.regs[*check] == FALSE {
                    let error = domain::check_error(s, *domain, constraint);
                    self.fail(*soft, error)?;
                }
            }
            Step::CurrentOf => {
                return Err(SqlError::unsupported(
                    "WHERE CURRENT OF is not supported for this table type",
                ));
            }
            Step::NextValue { sequence, type_oid, out } => {
                let next = s.txn().sequence_next(s, *sequence)?;
                self.regs[*out] = Some(match *type_oid {
                    t::INT2OID => (next as i16).into(),
                    t::INT4OID => (next as i32).into(),
                    t::INT8OID => next.into(),
                    other => {
                        return Err(SqlError::internal(format!(
                            "unsupported sequence type {other}"
                        )));
                    }
                });
            }
            Step::Subscript(part) => self.subscript(part)?,
            _ => return Err(SqlError::internal("a step that jumps was not expected")),
        }
        Ok(())
    }

    /// Fails, or keeps the first error for the SQL/JSON expression that asked for it.
    fn fail(&mut self, soft: Option<usize>, error: SqlError) -> SqlResult<()> {
        match soft {
            Some(state) => {
                self.jsons[state].kept.get_or_insert(error);
                Ok(())
            }
            None => Err(error),
        }
    }

    fn io_coerce(
        &mut self,
        s: &mut Session,
        (output, input): (usize, usize),
        parameter: Oid,
        soft: Option<usize>,
        out: Reg,
    ) -> SqlResult<()> {
        let text = match self.regs[out].take() {
            Some(value) => {
                let text = self.sites[output].call(s, &[Some(value)])?;
                if text.is_none() {
                    let oid = self.sites[output].info.oid;
                    return Err(SqlError::internal(format!("function {oid} returned NULL")));
                }
                text
            }
            None => None,
        };
        let was_null = text.is_none();
        let site = &mut self.sites[input];
        site.state.soft_error = soft.map(|_| None);
        // An input function that takes nulls is called with one, as that of a domain has to be.
        let value = site.call(s, &[text, Some(parameter.into()), Some((-1).into())])?;
        if let Some(error) = site.state.soft_error.take().flatten() {
            return self.fail(soft, error);
        }
        if value.is_none() != was_null {
            let oid = site.info.oid;
            let what = if was_null { "non-NULL" } else { "NULL" };
            return Err(SqlError::internal(format!("input function {oid} returned {what}")));
        }
        self.regs[out] = value;
        Ok(())
    }

    /// Whether a value compares with any element of an array, or with all. Without a hash of the value each one is tried.
    fn any_array(
        &mut self,
        s: &mut Session,
        (site, hash): (usize, Option<usize>),
        first: Reg,
        array: Reg,
        cache: usize,
        any: bool,
    ) -> SqlResult<Option<Datum>> {
        let Some(array) = &self.regs[array] else { return Ok(None) };
        let strict = self.sites[site].info.strict;
        let Datum::Bytes(bytes) = array else {
            return Err(SqlError::internal("an array is not made of bytes"));
        };
        let same = self.arrays[cache].of.as_ref().is_some_and(|of| std::rc::Rc::ptr_eq(of, bytes));
        if !same {
            let bytes = bytes.clone();
            let element = s.type_info(element_of(&bytes)?)?;
            let values = Array::from_datum(array, element.layout)?.values;
            let mut made = ArrayCache { of: Some(bytes), ..ArrayCache::default() };
            made.has_null = values.iter().any(Option::is_none);
            if let Some(hash) = hash {
                for value in values.into_iter().flatten() {
                    let key = self.sites[hash].call(s, &[Some(value.clone())])?;
                    let key = key.map_or(Ok(0), |k| k.as_i32())?;
                    made.table.entry(key).or_default().push(value);
                }
            } else {
                made.values = values;
            }
            self.arrays[cache] = made;
        }
        let cached = &self.arrays[cache];
        let is_empty = cached.values.is_empty() && cached.table.is_empty() && !cached.has_null;
        if is_empty {
            return Ok(boolean(!any));
        }
        if strict && self.regs[first].is_none() {
            return Ok(None);
        }
        if let Some(hash) = hash {
            return self.search(s, site, hash, first, cache, any);
        }
        let mut null = false;
        for value in &self.arrays[cache].values {
            self.regs[first + 1].clone_from(value);
            match self.sites[site].call(s, &self.regs[first..first + 2])? {
                None => null = true,
                Some(met) if met.as_bool()? == any => return Ok(boolean(any)),
                Some(_) => {}
            }
        }
        Ok(if null { None } else { boolean(!any) })
    }

    /// The same with the hash of the value. The function is that of `=`, for `NOT IN` too.
    fn search(
        &mut self,
        s: &mut Session,
        site: usize,
        hash: usize,
        first: Reg,
        cache: usize,
        any: bool,
    ) -> SqlResult<Option<Datum>> {
        let cached = &self.arrays[cache];
        let (is_null, all);
        let candidates: &[Datum] = if self.regs[first].is_some() {
            let key = self.sites[hash].call(s, &self.regs[first..=first])?;
            is_null = false;
            cached.table.get(&key.map_or(Ok(0), |k| k.as_i32())?).map_or(&[], Vec::as_slice)
        } else {
            // A function that takes nulls says which elements a null is equal to.
            is_null = true;
            all = cached.table.values().flatten().cloned().collect::<Vec<_>>();
            &all
        };
        let mut null = false;
        for value in candidates {
            self.regs[first + 1] = Some(value.clone());
            match self.sites[site].call(s, &self.regs[first..first + 2])? {
                None => null = true,
                Some(equal) if equal.as_bool()? => return Ok(boolean(any)),
                Some(_) => {}
            }
        }
        if cached.has_null {
            self.regs[first + 1] = None;
            match self.sites[site].call(s, &self.regs[first..first + 2])? {
                None => null = true,
                Some(equal) if equal.as_bool()? => return Ok(boolean(any)),
                Some(_) => {}
            }
        }
        // Between values that are not null only a hash that differs was left out, which is not equal.
        Ok(if null && (is_null || cached.has_null) { None } else { boolean(!any) })
    }

    fn subscript(&mut self, part: &Subscript) -> SqlResult<()> {
        let index = |reg: Reg, given: bool| match &self.regs[reg] {
            Some(value) if given => value.as_i32().map(Some),
            _ => Ok(None),
        };
        let mut bounds = [(None, None); teseladb_rel_core::array::MAX_DIMENSIONS];
        let mut upper = [0; teseladb_rel_core::array::MAX_DIMENSIONS];
        for i in 0..part.upper {
            let to = index(part.first + i, part.given[i])?;
            upper[i] = to.unwrap_or_default();
            if part.slice {
                let at = part.upper + i;
                bounds[i] = (index(part.first + at, part.given[at])?, to);
            }
        }
        let (bounds, upper): (&Bounds, &[i32]) = (&bounds[..part.upper], &upper[..part.upper]);
        let c = &part.container;
        let array = self.regs[part.out].as_ref();
        let read = |array: Option<&Datum>| match array {
            None => Ok(None),
            Some(array) if part.slice => c.slice(array, bounds).map(Some),
            Some(array) => c.get(array, upper),
        };
        match part.action {
            Action::Fetch => self.regs[part.out] = read(array)?,
            Action::Old(to) => self.regs[to] = read(array)?,
            Action::Assign(from) => {
                self.regs[part.out] = if part.slice {
                    c.set_slice(array, bounds, self.regs[from].as_ref())?
                } else {
                    c.set(array, upper, self.regs[from].clone())?
                };
            }
        }
        Ok(())
    }
}

/// The type of the elements of an array.
fn element_of(array: &[u8]) -> SqlResult<Oid> {
    let mut r = ByteReader::new(array);
    r.take(8)?;
    r.u32().map(Oid)
}

fn extern_param(
    s: &mut Session,
    cx: &Context<'_>,
    id: i32,
    type_oid: Oid,
) -> SqlResult<Option<Datum>> {
    let place = usize::try_from(id).ok().and_then(|i| i.checked_sub(1));
    match place.and_then(|i| cx.es.params.get(i)) {
        Some((given, value)) if *given == type_oid => Ok(value.clone()),
        Some((given, _)) if given.is_valid() => {
            let (given, wanted) = (type_name(s, *given), type_name(s, type_oid));
            Err(SqlError::new(
                states::DATATYPE_MISMATCH,
                format!(
                    "type of parameter {id} ({given}) does not match that when preparing the plan ({wanted})"
                ),
            ))
        }
        _ => Err(SqlError::new(
            states::UNDEFINED_OBJECT,
            format!("no value found for parameter {id}"),
        )),
    }
}

fn coerce_array(
    s: &mut Session,
    cx: &Context<'_>,
    value: &Datum,
    (from, to): (ElementLayout, ElementLayout),
    element: Oid,
    map: Option<&mut Program>,
) -> SqlResult<Datum> {
    let mut array = Array::from_datum(value, from)?;
    array.element = element;
    if let Some(map) = map {
        for value in &mut array.values {
            let given = value.take();
            *value = map.eval(s, &Context { case_value: given.as_ref(), ..*cx })?;
        }
    }
    array.to_datum(to)
}

/// The value of `CURRENT_DATE`, `CURRENT_USER` and the others without parentheses.
fn sql_value(s: &mut Session, op: SQLValueFunctionOp, type_mod: i32) -> SqlResult<Option<Datum>> {
    use SQLValueFunctionOp as Op;
    let (from_timestamp, to_precision) = match op {
        Op::SvfopCurrentRole | Op::SvfopCurrentUser | Op::SvfopUser => return role(s, s.user),
        Op::SvfopSessionUser => return role(s, s.session_user),
        Op::SvfopCurrentCatalog => {
            let row = s.need(CacheId::Databaseoid, &[s.database.into()])?;
            return Ok(row.get(pg_database::DATNAME).cloned());
        }
        Op::SvfopCurrentSchema => return s.call(functions::F_CURRENT_SCHEMA, Oid::INVALID, &[]),
        Op::SvfopCurrentDate => (functions::F_DATE_TIMESTAMPTZ, None),
        Op::SvfopCurrentTime | Op::SvfopCurrentTimeN => {
            (functions::F_TIMETZ_TIMESTAMPTZ, Some(functions::F_TIMETZ_TIMETZ_INT4))
        }
        Op::SvfopCurrentTimestamp | Op::SvfopCurrentTimestampN => {
            (Oid::INVALID, Some(functions::F_TIMESTAMPTZ_TIMESTAMPTZ_INT4))
        }
        Op::SvfopLocaltime | Op::SvfopLocaltimeN => {
            (functions::F_TIME_TIMESTAMPTZ, Some(functions::F_TIME_TIME_INT4))
        }
        Op::SvfopLocaltimestamp | Op::SvfopLocaltimestampN => {
            (functions::F_TIMESTAMP_TIMESTAMPTZ, Some(functions::F_TIMESTAMP_TIMESTAMP_INT4))
        }
    };
    let mut value = Some(s.env().transaction_start().into());
    if from_timestamp.is_valid() {
        value = s.call(from_timestamp, Oid::INVALID, &[value])?;
    }
    match to_precision {
        Some(function) if type_mod >= 0 => {
            s.call(function, Oid::INVALID, &[value, Some(type_mod.into())])
        }
        _ => Ok(value),
    }
}

fn role(s: &mut Session, oid: Oid) -> SqlResult<Option<Datum>> {
    let row = s.need(CacheId::Authoid, &[oid.into()])?;
    Ok(row.get(pg_authid::ROLNAME).cloned())
}

/// Calls the function of a type for its subscripts with the container, the new value of an assignment and the subscripts.
fn subscripted(
    s: &mut Session,
    handler: Oid,
    request: &SubscriptCall,
    (args, subscripts): (&[Option<Datum>], &[Option<Datum>]),
) -> SqlResult<Option<Datum>> {
    if !request.assign && args[0].is_none() {
        return Ok(None);
    }
    let subscripts = subscripts
        .iter()
        .map(|v| subscript::Subscript { lower: None, upper: Some(v.clone()) })
        .collect();
    let context = Rc::new(SubscriptCall { subscripts, ..request.clone() });
    let mut state = FnState { context: Some(context), ..FnState::default() };
    let info = s.function(handler)?;
    let call = &mut FnCall { args, collation: Oid::INVALID, info: &info, state: &mut state };
    // The handler is strict about its own argument, not about the value that changes: a null one takes its first key.
    match info.function {
        Some(function) => function(s, call),
        None => s.invoke(call),
    }
}
