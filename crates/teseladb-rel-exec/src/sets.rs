//! Functions that return rows. Translated from executor/execSRF.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::ids::{pg_cast, pg_type};
use teseladb_rel_core::record::{Record, bless, deform, form, row_type};
use teseladb_rel_core::result_type::{CallTypes, ResultClass, ResultType, result_type, type_class};
use teseladb_rel_core::{
    Attribute, CacheId, Datum, Oid, Row, Session, SqlError, SqlResult, TupleDesc, states,
};
use teseladb_rel_nodes::Node;

use crate::expr::{Context, Env, Program, Projection};
use crate::lookup::{Site, check_execute};
use crate::rows::RowStore;
use crate::state::Slot;
use crate::typing::{describe, expr_type, type_name};

/// The columns an expression gives when it is read as a table.
pub(crate) fn result_of(s: &mut Session, node: &Node) -> SqlResult<ResultType> {
    let composite = |desc: Rc<TupleDesc>| ResultType {
        class: ResultClass::Composite,
        oid: desc.type_oid,
        desc: Some(desc),
    };
    match node {
        Node::FuncExpr(n) => {
            let args = types_of(s, &n.args)?;
            let call =
                CallTypes { args: &args, result: n.funcresulttype, collation: n.inputcollid };
            result_type(s, n.funcid, Some(call), None)
        }
        Node::OpExpr(n) => {
            let args = types_of(s, &n.args)?;
            let call = CallTypes { args: &args, result: n.opresulttype, collation: n.inputcollid };
            result_type(s, n.opfuncid, Some(call), None)
        }
        Node::RowExpr(n) if n.row_typeid == pg_type::RECORDOID => {
            let mut attributes = Vec::with_capacity(n.args.len());
            for (arg, name) in n.args.iter().zip(&n.colnames) {
                let t = describe(s, arg)?;
                let name = name.as_string().unwrap_or("");
                attributes.push(Attribute::new(name, t.oid, t.modifier, t.collation));
            }
            Ok(composite(bless(s, &TupleDesc::new(attributes))))
        }
        Node::Const(n) if n.consttype == pg_type::RECORDOID && n.constvalue.is_some() => {
            let (_, oid, modifier) = match &n.constvalue {
                Some(value) => Record::header(value)?,
                None => (0, pg_type::RECORDOID, -1),
            };
            if oid == pg_type::RECORDOID && modifier < 0 {
                return Ok(ResultType { class: ResultClass::Record, oid, desc: None });
            }
            Ok(composite(row_type(s, oid, modifier)?))
        }
        node => {
            let oid = expr_type(s, node)?;
            let (class, base) = type_class(s, oid)?;
            let desc = match class {
                ResultClass::Composite | ResultClass::CompositeDomain => {
                    Some(row_type(s, base, -1)?)
                }
                _ => None,
            };
            Ok(ResultType { class, oid, desc })
        }
    }
}

fn types_of(s: &mut Session, args: &[Node]) -> SqlResult<Vec<Oid>> {
    args.iter().map(|a| expr_type(s, a)).collect()
}

/// Whether a value of a type is one of another without a change (`IsBinaryCoercible`).
pub(crate) fn is_binary_coercible(s: &mut Session, from: Oid, to: Oid) -> SqlResult<bool> {
    use pg_type as t;
    if from == to || matches!(to, t::ANYOID | t::ANYELEMENTOID | t::ANYCOMPATIBLEOID) {
        return Ok(true);
    }
    let mut from = from;
    let mut info = s.type_info(from)?;
    while info.kind == t::TYPTYPE_DOMAIN {
        from = info.base;
        info = s.type_info(from)?;
    }
    if from == to {
        return Ok(true);
    }
    let is_array = info.element.is_valid() && info.layout.length == -1 && !info.array.is_valid();
    let general = match to {
        t::ANYARRAYOID | t::ANYCOMPATIBLEARRAYOID => is_array,
        t::ANYNONARRAYOID | t::ANYCOMPATIBLENONARRAYOID => !is_array,
        t::ANYENUMOID => info.kind == t::TYPTYPE_ENUM,
        t::ANYRANGEOID | t::ANYCOMPATIBLERANGEOID => info.kind == t::TYPTYPE_RANGE,
        t::ANYMULTIRANGEOID | t::ANYCOMPATIBLEMULTIRANGEOID => info.kind == t::TYPTYPE_MULTIRANGE,
        t::RECORDOID => info.kind == t::TYPTYPE_COMPOSITE,
        t::RECORDARRAYOID => is_array && s.type_info(info.element)?.kind == t::TYPTYPE_COMPOSITE,
        _ => false,
    };
    if general {
        return Ok(true);
    }
    let Some(cast) = s.lookup(CacheId::Castsourcetarget, &[from.into(), to.into()])? else {
        return Ok(false);
    };
    Ok(cast.char(pg_cast::CASTMETHOD)? == b'b' && cast.char(pg_cast::CASTCONTEXT)? == b'i')
}

/// Fails when the rows a function gave do not have the columns the statement asked for.
fn check_columns(s: &mut Session, wanted: &TupleDesc, given: &TupleDesc) -> SqlResult<()> {
    let mismatch = |detail: String| {
        let text = "function return row and query-specified return row do not match";
        SqlError::new(states::DATATYPE_MISMATCH, text).detail(detail)
    };
    if wanted.len() != given.len() {
        let plural = if given.len() == 1 { "" } else { "s" };
        return Err(mismatch(format!(
            "Returned row contains {} attribute{plural}, but query expects {}.",
            given.len(),
            wanted.len()
        )));
    }
    for (i, (to, from)) in wanted.attributes.iter().zip(&given.attributes).enumerate() {
        if is_binary_coercible(s, from.type_oid, to.type_oid)? {
            continue;
        }
        if !to.dropped {
            let (from, to) = (type_name(s, from.type_oid), type_name(s, to.type_oid));
            return Err(mismatch(format!(
                "Returned type {from} at ordinal position {}, but query expects {to}.",
                i + 1
            )));
        }
    }
    Ok(())
}

fn protocol(mode: &str) -> SqlError {
    let text = format!("table-function protocol for {mode} mode was not followed");
    SqlError::new(states::E_R_I_E_SRF_PROTOCOL_VIOLATED, text)
}

/// A function and its arguments.
struct Call {
    site: Site,
    args: Projection,
}

impl Call {
    /// The function a node calls; `None` for another kind of expression.
    fn new(s: &mut Session, env: &Env<'_>, node: &Node) -> SqlResult<Option<Call>> {
        let (function, args, collation, result, variadic) = match node {
            Node::FuncExpr(n) => {
                (n.funcid, &n.args, n.inputcollid, n.funcresulttype, n.funcvariadic)
            }
            Node::OpExpr(n) => (n.opfuncid, &n.args, n.inputcollid, n.opresulttype, false),
            _ => return Ok(None),
        };
        check_execute(s, function)?;
        let types = types_of(s, args)?;
        let site = Site::new(s, function, collation)?.typed(types, result, variadic);
        env.es.calls(&site.info);
        let args = Projection::of(s, env, &args.iter().collect::<Vec<_>>())?;
        Ok(Some(Call { site, args }))
    }

    fn lacks(&self, args: &Row) -> bool {
        self.site.info.strict && args.0.iter().any(Option::is_none)
    }
}

/// An expression whose value is read as a table.
pub(crate) enum TableCall {
    Function(Box<TableFunction>),
    /// A function the planner put its body in place of.
    Value {
        program: Program,
        is_row: bool,
    },
}

pub(crate) struct TableFunction {
    call: Call,
    is_row: bool,
}

/// Rows of the type of the first one that is not null.
#[derive(Default)]
struct SameType {
    first: Option<(Oid, i32, Rc<TupleDesc>)>,
}

impl SameType {
    fn row(&mut self, s: &mut Session, value: Option<Datum>, wanted: &TupleDesc) -> SqlResult<Row> {
        let Some(value) = value else { return Ok(Row(vec![None; wanted.len()])) };
        let (_, oid, modifier) = Record::header(&value)?;
        if self.first.as_ref().is_some_and(|(o, m, _)| (*o, *m) != (oid, modifier)) {
            let text = "rows returned by function are not all of the same row type";
            return Err(SqlError::new(states::DATATYPE_MISMATCH, text));
        }
        let (desc, row) = deform(s, &value)?;
        self.first.get_or_insert((oid, modifier, desc));
        Ok(row)
    }
}

impl TableCall {
    pub fn new(s: &mut Session, env: &Env<'_>, node: &Node) -> SqlResult<TableCall> {
        let oid = expr_type(s, node)?;
        let is_row = matches!(
            type_class(s, oid)?.0,
            ResultClass::Composite | ResultClass::CompositeDomain | ResultClass::Record
        );
        let call = match node {
            Node::FuncExpr(_) => Call::new(s, env, node)?,
            _ => None,
        };
        Ok(match call {
            Some(call) => TableCall::Function(Box::new(TableFunction { call, is_row })),
            None => TableCall::Value { program: Program::new(s, env, node)?, is_row },
        })
    }

    /// All the rows. `wanted` are the columns the statement asked for.
    pub fn rows(
        &mut self,
        s: &mut Session,
        cx: &Context<'_>,
        wanted: &Rc<TupleDesc>,
    ) -> SqlResult<RowStore> {
        let mut store = RowStore::default();
        let mut same = SameType::default();
        match self {
            TableCall::Function(function) => {
                function.fill(s, cx, wanted, &mut store, &mut same)?;
            }
            TableCall::Value { program, is_row } => {
                let value = program.eval(s, cx)?;
                let row = if *is_row { same.row(s, value, wanted)? } else { Row(vec![value]) };
                store.push(s, Slot::new(row))?;
            }
        }
        if let Some((_, _, given)) = &same.first {
            check_columns(s, wanted, given)?;
        }
        Ok(store)
    }
}

impl TableFunction {
    fn fill(
        &mut self,
        s: &mut Session,
        cx: &Context<'_>,
        wanted: &Rc<TupleDesc>,
        store: &mut RowStore,
        same: &mut SameType,
    ) -> SqlResult<()> {
        let Call { site, args } = &mut self.call;
        let args = args.row(s, cx)?;
        let returns_set = site.info.returns_set;
        if self.call.lacks(&args) {
            if !returns_set {
                store.push(s, Slot::nulls(wanted.len()))?;
            }
            return Ok(());
        }
        let site = &mut self.call.site;
        let mut first = true;
        loop {
            s.check()?;
            site.state.set.done = false;
            site.state.set.desc = Some(wanted.clone());
            let value = site.call(s, &args.0)?;
            if let Some(rows) = site.state.set.rows.take() {
                if !first || !returns_set {
                    return Err(protocol("materialize"));
                }
                if let Some(given) = site.state.set.desc.take() {
                    check_columns(s, wanted, &given)?;
                }
                return rows.into_iter().try_for_each(|row| store.push(s, Slot::new(row)));
            }
            if returns_set && site.state.set.done {
                return Ok(());
            }
            let row = if self.is_row { same.row(s, value, wanted)? } else { Row(vec![value]) };
            store.push(s, Slot::new(row))?;
            if !returns_set {
                return Ok(());
            }
            first = false;
        }
    }
}

/// What a function in a target list gave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gave {
    Value,
    /// There may be more after this one.
    More,
    Nothing,
}

/// A function that returns rows in a target list, which gives one value each time.
pub(crate) struct SetCall {
    call: Call,
    is_row: bool,
    /// The columns of its rows, when they are known.
    desc: Option<Rc<TupleDesc>>,
    /// The arguments, while the function has more to give for them.
    kept: Option<Row>,
    /// The rows of a function that gave them all at once.
    rows: Option<(std::vec::IntoIter<Row>, Rc<TupleDesc>)>,
}

impl SetCall {
    /// The function a node calls when it returns rows; `None` for any other expression.
    pub fn new(s: &mut Session, env: &Env<'_>, node: &Node) -> SqlResult<Option<SetCall>> {
        let is_set = match node {
            Node::FuncExpr(n) => n.funcretset,
            Node::OpExpr(n) => n.opretset,
            _ => false,
        };
        if !is_set {
            return Ok(None);
        }
        let Some(call) = Call::new(s, env, node)? else { return Ok(None) };
        let result = result_of(s, node)?;
        let is_row = !matches!(result.class, ResultClass::Scalar | ResultClass::Other);
        let desc = match result.class {
            ResultClass::Scalar => Some(Rc::new(TupleDesc::new(vec![Attribute::new(
                "",
                result.oid,
                -1,
                Oid::INVALID,
            )]))),
            _ => result.desc,
        };
        Ok(Some(SetCall { call, is_row, desc, kept: None, rows: None }))
    }

    /// Forgets what is left of the last arguments.
    pub fn reset(&mut self) {
        (self.kept, self.rows) = (None, None);
        self.call.site.state = teseladb_rel_core::FnState::default();
    }

    pub fn next(&mut self, s: &mut Session, cx: &Context<'_>) -> SqlResult<(Option<Datum>, Gave)> {
        if self.rows.is_none() {
            let args = match self.kept.take() {
                Some(args) => args,
                None => self.call.args.row(s, cx)?,
            };
            if self.call.lacks(&args) {
                return Ok((None, Gave::Nothing));
            }
            let set = &mut self.call.site.state.set;
            (set.done, set.desc) = (false, self.desc.clone());
            let value = self.call.site.call(s, &args.0)?;
            let set = &mut self.call.site.state.set;
            let Some(rows) = set.rows.take() else {
                if set.done {
                    return Ok((None, Gave::Nothing));
                }
                self.kept = Some(args);
                return Ok((value, Gave::More));
            };
            let given = set.desc.take();
            let desc = match (&self.desc, given) {
                (Some(wanted), given) => {
                    if let Some(given) = given {
                        check_columns(s, wanted, &given)?;
                    }
                    wanted.clone()
                }
                (None, Some(given)) => bless(s, &given),
                (None, None) => {
                    return Err(SqlError::new(
                        states::FEATURE_NOT_SUPPORTED,
                        "function returning setof record called in context that cannot accept type \
                         record",
                    ));
                }
            };
            self.rows = Some((rows.into_iter(), desc));
        }
        let Some((rows, desc)) = &mut self.rows else { return Ok((None, Gave::Nothing)) };
        match rows.next() {
            Some(row) if self.is_row => Ok((Some(form(s, desc, row)?), Gave::More)),
            Some(row) => Ok((row.get(1).cloned(), Gave::More)),
            None => {
                self.rows = None;
                Ok((None, Gave::Nothing))
            }
        }
    }
}
