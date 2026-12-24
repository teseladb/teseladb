//! The rows of functions, in `FROM` and in a target list. Translated from executor/nodeFunctionscan.c and
//! executor/nodeProjectSet.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type::{INT8OID, RECORDOID};
use teseladb_rel_core::record::bless;
use teseladb_rel_core::result_type::ResultClass;
use teseladb_rel_core::services::Direction;
use teseladb_rel_core::{Attribute, Oid, Row, Session, SqlError, SqlResult, TupleDesc};
use teseladb_rel_nodes::instrument::Detail;
use teseladb_rel_nodes::{Bitmapset, FunctionScan, Node, ProjectSet, RangeTblFunction};

use super::scan::{Rows, ScanNode};
use super::{ExecNode, PlanNode, build};
use crate::expr::{Context, Env, Program};
use crate::rows::RowStore;
use crate::rows::step;
use crate::sets::{Gave, SetCall, TableCall, result_of};
use crate::state::{EState, Slot};
use crate::typing::{describe, need, target};

/// The columns some lists of names, types, modifiers and collations describe.
pub(super) fn described(
    names: &[Node],
    types: &[Node],
    modifiers: &[Node],
    collations: &[Node],
) -> TupleDesc {
    let oid = |list: &[Node], i: usize| match list.get(i) {
        Some(Node::OidItem(oid)) => *oid,
        _ => Oid::INVALID,
    };
    let modifier = |i: usize| match modifiers.get(i) {
        Some(Node::IntItem(modifier)) => *modifier,
        _ => -1,
    };
    let column = |(i, name): (usize, &Node)| {
        let name = name.as_string().unwrap_or("");
        Attribute::new(name, oid(types, i), modifier(i), oid(collations, i))
    };
    TupleDesc::new(names.iter().enumerate().map(column).collect())
}

struct Function {
    call: TableCall,
    desc: Rc<TupleDesc>,
    /// How many of its columns are of the table.
    columns: usize,
    params: Bitmapset,
    rows: Option<RowStore>,
}

impl Function {
    fn new(s: &mut Session, es: &Rc<EState>, n: &RangeTblFunction) -> SqlResult<Function> {
        let node = need(n.funcexpr.as_ref())?;
        let call = TableCall::new(s, &Env::new(es), node)?;
        let desc = if n.funccolnames.is_empty() {
            let result = result_of(s, node)?;
            match (result.class, result.desc) {
                (ResultClass::Composite | ResultClass::CompositeDomain, Some(desc)) => desc,
                (ResultClass::Scalar, _) => {
                    let collation = describe(s, node)?.collation;
                    let column = Attribute::new("", result.oid, -1, collation);
                    Rc::new(TupleDesc::new(vec![column]))
                }
                _ => {
                    return Err(SqlError::internal("function in FROM has unsupported return type"));
                }
            }
        } else {
            let desc = described(
                &n.funccolnames,
                &n.funccoltypes,
                &n.funccoltypmods,
                &n.funccolcollations,
            );
            bless(s, &desc)
        };
        let (columns, params) = (n.funccolcount as usize, n.funcparams.clone());
        Ok(Function { call, desc, columns, params, rows: None })
    }

    fn rows(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<&mut RowStore> {
        let rows = match self.rows.take() {
            Some(rows) => rows,
            None => self.call.rows(s, &Context::new(es), &self.desc)?,
        };
        Ok(self.rows.insert(rows))
    }
}

struct Functions {
    functions: Vec<Function>,
    ordinality: bool,
    /// Whether the rows of the only function are those of the table.
    simple: bool,
    at: usize,
}

impl Rows for Functions {
    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        let mut most = 0;
        for function in &mut self.functions {
            most = most.max(function.rows(s, es)?.len());
        }
        let Some(at) = step(&mut self.at, most, direction) else { return Ok(None) };
        if self.simple {
            return self.functions[0].rows(s, es)?.get(s, at);
        }
        let mut row = Vec::new();
        for function in &mut self.functions {
            let (from, columns) = (row.len(), function.columns);
            if let Some(slot) = function.rows(s, es)?.get(s, at)? {
                row.extend(slot.row.0.iter().take(columns).cloned());
            }
            // The functions with fewer rows give nulls from then on.
            row.resize(from + columns, None);
        }
        if self.ordinality {
            row.push(Some((at as i64 + 1).into()));
        }
        Ok(Some(Slot::new(Row(row))))
    }

    fn rescan(&mut self, _: &mut Session, _: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        self.at = 0;
        for function in self.functions.iter_mut().filter(|f| f.params.overlaps(changed)) {
            function.rows = None;
        }
        Ok(())
    }
}

pub(super) fn functions(
    s: &mut Session,
    es: &Rc<EState>,
    n: &FunctionScan,
) -> SqlResult<Box<dyn ExecNode>> {
    let mut functions = Vec::with_capacity(n.functions.len());
    for function in &n.functions {
        let Node::RangeTblFunction(function) = function else {
            return Err(SqlError::internal("a function in FROM does not say its columns"));
        };
        functions.push(Function::new(s, es, function)?);
    }
    let simple = functions.len() == 1 && !n.funcordinality;
    let desc = if simple {
        // The type of the function can have changed since the plan was made.
        let desc = (*functions[0].desc).clone();
        Rc::new(TupleDesc { type_oid: RECORDOID, type_mod: -1, ..desc })
    } else {
        let columns = functions.iter().flat_map(|f| f.desc.attributes.iter().take(f.columns));
        let mut columns: Vec<_> = columns.cloned().collect();
        if n.funcordinality {
            columns.push(Attribute::new("", INT8OID, -1, Oid::INVALID));
        }
        Rc::new(TupleDesc::new(columns))
    };
    let rows = Functions { functions, ordinality: n.funcordinality, simple, at: 0 };
    Ok(Box::new(ScanNode::new(s, es, &n.scan, desc, rows)?))
}

enum Element {
    Set(Box<SetCall>),
    Value(Program),
}

/// A target list with functions that return rows: a row for each one they give.
pub(super) struct ProjectSetNode {
    child: PlanNode,
    elements: Vec<(Element, Gave)>,
    /// The row of the child, while some function has more to give for it.
    row: Option<Slot>,
}

impl ProjectSetNode {
    pub fn new(s: &mut Session, es: &Rc<EState>, n: &ProjectSet) -> SqlResult<ProjectSetNode> {
        let child = build(s, es, need(n.plan.lefttree.as_ref())?)?;
        let env = Env::joined(es, child.desc.clone(), None);
        let mut elements = Vec::with_capacity(n.plan.targetlist.len());
        for entry in &n.plan.targetlist {
            let node = need(target(entry)?.expr.as_ref())?;
            let element = match SetCall::new(s, &env, node)? {
                Some(call) => Element::Set(Box::new(call)),
                None => Element::Value(Program::new(s, &env, node)?),
            };
            elements.push((element, Gave::Nothing));
        }
        Ok(ProjectSetNode { child, elements, row: None })
    }

    fn project(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        input: Slot,
        again: bool,
    ) -> SqlResult<Option<Slot>> {
        let cx = Context::new(es).joined(Some(&input), None);
        let mut row = Vec::with_capacity(self.elements.len());
        let (mut some, mut more) = (false, false);
        for (element, gave) in &mut self.elements {
            // One that ended gives nulls while the others go on.
            if again && *gave == Gave::Nothing {
                row.push(None);
                continue;
            }
            let value = match element {
                Element::Set(call) => {
                    let (value, now) = call.next(s, &cx)?;
                    *gave = now;
                    some |= now != Gave::Nothing;
                    more |= now == Gave::More;
                    value
                }
                Element::Value(program) => {
                    *gave = Gave::Value;
                    program.eval(s, &cx)?
                }
            };
            row.push(value);
        }
        self.row = more.then_some(input);
        Ok(some.then(|| Slot::new(Row(row))))
    }
}

impl ExecNode for ProjectSetNode {
    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        s.check()?;
        if let Some(input) = self.row.take()
            && let Some(row) = self.project(s, es, input, true)?
        {
            return Ok(Some(row));
        }
        while let Some(input) = self.child.next(s, es, direction)? {
            s.check()?;
            if let Some(row) = self.project(s, es, input, false)? {
                return Ok(Some(row));
            }
        }
        Ok(None)
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        self.row = None;
        for (element, _) in &mut self.elements {
            if let Element::Set(call) = element {
                call.reset();
            }
        }
        self.child.rescan(s, es, changed)
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        see(&self.child, Detail::None);
    }
}
