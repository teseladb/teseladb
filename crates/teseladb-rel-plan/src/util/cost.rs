//! Translated from `cost_qual_eval` of optimizer/path/costsize.c, `add_function_cost` of optimizer/util/plancat.c and
//! `estimate_array_length` of utils/adt/selfuncs.c of the reference (see NOTICE): what it costs to work out an expression.

use std::ops::AddAssign;

use teseladb_rel_core::ids::pg_proc;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::Node;

use super::catalog;
use super::clauses::array_len;
use super::expr::expr_type;
use super::helper::{self, Answer, Helper, Request};
use super::walk::{Walk, walk, walk_children};

/// How many elements an array has when nothing is known of it.
const DEFAULT_ARRAY_LENGTH: f64 = 10.0;

/// What an expression costs.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct QualCost {
    /// Once.
    pub startup: f64,
    /// For each row.
    pub per_tuple: f64,
}

impl AddAssign for QualCost {
    fn add_assign(&mut self, other: QualCost) {
        self.startup += other.startup;
        self.per_tuple += other.per_tuple;
    }
}

/// `cpu_operator_cost`.
pub fn cpu_operator_cost(s: &Session) -> f64 {
    s.guc.real("cpu_operator_cost", 0.0025)
}

/// Who knows how long the arrays in the columns are.
pub trait ArrayLengths {
    /// The mean length of the arrays an expression gives, if there are statistics of it.
    fn array_length(&mut self, s: &mut Session, node: &Node) -> SqlResult<Option<f64>>;
}

/// What some expressions cost.
pub fn cost_qual_eval<'a>(
    s: &mut Session,
    root: Option<&mut dyn ArrayLengths>,
    nodes: impl IntoIterator<Item = &'a Node>,
) -> SqlResult<QualCost> {
    let mut cost = Cost { s, root, total: QualCost::default() };
    for node in nodes {
        walk(node, &mut cost)?;
    }
    Ok(cost.total)
}

/// How many elements the array of an expression has.
pub fn estimate_array_length(
    s: &mut Session,
    root: Option<&mut dyn ArrayLengths>,
    node: &Node,
) -> SqlResult<f64> {
    let node = strip_array_coercion(node);
    match (node, root) {
        (Node::Const(c), _) => match &c.constvalue {
            Some(array) => Ok(array_len(array.as_bytes()?) as f64),
            None => Ok(0.0),
        },
        (Node::ArrayExpr(e), _) if !e.multidims => Ok(e.elements.len() as f64),
        (Node::Var(v), _) if v.varno == 0 => Ok(DEFAULT_ARRAY_LENGTH),
        (node, Some(root)) => {
            let known = root.array_length(s, node)?.filter(|n| *n > 0.0);
            Ok(known.unwrap_or(DEFAULT_ARRAY_LENGTH))
        }
        _ => Ok(DEFAULT_ARRAY_LENGTH),
    }
}

/// The array under the casts that change none of its elements.
pub fn strip_array_coercion(mut node: &Node) -> &Node {
    loop {
        node = match node {
            // A cast of each element that only changes its type is a RelabelType over the element.
            Node::ArrayCoerceExpr(e) => match (&e.elemexpr, &e.arg) {
                (Some(Node::RelabelType(relabel)), Some(arg))
                    if matches!(relabel.arg, Some(Node::CaseTestExpr(_))) =>
                {
                    arg
                }
                _ => return node,
            },
            Node::RelabelType(e) => match &e.arg {
                Some(arg) => arg,
                None => return node,
            },
            node => return node,
        }
    }
}

/// `add_function_cost`: what a call to a function costs. `node` is the expression that calls it, if there is one.
pub fn function_cost(s: &mut Session, function: Oid, node: Option<&Node>) -> SqlResult<QualCost> {
    let row = catalog::function_row(s, function)?;
    // No helper of the catalogs knows what its function costs.
    if let Some(Helper::Called(helper)) = Helper::of_row(s, &row)? {
        let request = Request::Cost { function, node: node.cloned() };
        if let Some(Answer::Cost(cost)) = helper::ask(s, None, helper, request)? {
            return Ok(cost);
        }
    }
    let per_tuple = f64::from(row.need(pg_proc::PROCOST)?.as_f32()?) * cpu_operator_cost(s);
    Ok(QualCost { startup: 0.0, per_tuple })
}

struct Cost<'a, 'r> {
    s: &'a mut Session,
    root: Option<&'r mut dyn ArrayLengths>,
    total: QualCost,
}

impl Cost<'_, '_> {
    fn function(&mut self, function: Oid, node: Option<&Node>) -> SqlResult<QualCost> {
        function_cost(self.s, function, node)
    }

    fn operator(&mut self, op: Oid, mut function: Oid, node: Option<&Node>) -> SqlResult<QualCost> {
        catalog::set_opfuncid(self.s, op, &mut function)?;
        self.function(function, node)
    }

    fn length(&mut self, array: Option<&Node>) -> SqlResult<f64> {
        let root = self.root.as_mut().map(|root| &mut **root as &mut dyn ArrayLengths);
        estimate_array_length(self.s, root, array.unwrap_or(&Node::Null))
    }

    fn any_of_array(&mut self, e: &teseladb_rel_nodes::ScalarArrayOpExpr) -> SqlResult<()> {
        let length = self.length(e.args.get(1))?;
        let compare = self.operator(e.opno, e.opfuncid, None)?;
        self.total.startup += compare.startup;
        if e.hashfuncid.is_valid() {
            // The array goes to a table once, and each row looks in it.
            let hash = self.function(e.hashfuncid, None)?;
            self.total.startup += hash.startup + length * hash.per_tuple;
            self.total.per_tuple += hash.per_tuple + compare.per_tuple;
        } else {
            // On average the element is found half way.
            self.total.per_tuple += compare.per_tuple * length * 0.5;
        }
        Ok(())
    }
}

impl Walk for Cost<'_, '_> {
    fn node(&mut self, node: &Node) -> SqlResult<bool> {
        match node {
            Node::FuncExpr(e) => {
                let cost = self.function(e.funcid, Some(node))?;
                self.total += cost;
            }
            Node::OpExpr(e) => {
                let cost = self.operator(e.opno, e.opfuncid, Some(node))?;
                self.total += cost;
            }
            Node::DistinctExpr(e) => {
                let cost = self.operator(e.opno, e.opfuncid, Some(node))?;
                self.total += cost;
            }
            Node::NullIfExpr(e) => {
                let cost = self.operator(e.opno, e.opfuncid, Some(node))?;
                self.total += cost;
            }
            Node::ScalarArrayOpExpr(e) => self.any_of_array(e)?,
            // They are worked out by their own nodes of the plan, which count them.
            Node::Aggref(_) | Node::WindowFunc(_) | Node::PlaceHolderVar(_) => return Ok(false),
            Node::GroupingFunc(_) => {
                self.total.per_tuple += cpu_operator_cost(self.s);
                return Ok(false);
            }
            Node::CoerceViaIO(e) => {
                let (input, _) = catalog::type_input(self.s, e.resulttype)?;
                let from = expr_type(self.s, e.arg.as_ref().unwrap_or(&Node::Null))?;
                let output = catalog::type_output(self.s, from)?;
                for function in [input, output] {
                    let cost = self.function(function, None)?;
                    self.total += cost;
                }
            }
            Node::ArrayCoerceExpr(e) => {
                let outer = std::mem::take(&mut self.total);
                if let Some(element) = &e.elemexpr {
                    walk(element, self)?;
                }
                let element = std::mem::replace(&mut self.total, outer);
                self.total.startup += element.startup;
                if element.per_tuple > 0.0 {
                    self.total.per_tuple += element.per_tuple * self.length(e.arg.as_ref())?;
                }
            }
            Node::RowCompareExpr(e) => {
                for op in &e.opnos {
                    if let Node::OidItem(op) = op {
                        let cost = self.operator(*op, Oid::INVALID, None)?;
                        self.total += cost;
                    }
                }
            }
            Node::MinMaxExpr(_)
            | Node::SQLValueFunction(_)
            | Node::XmlExpr(_)
            | Node::CoerceToDomain(_)
            | Node::NextValueExpr(_)
            | Node::JsonExpr(_) => self.total.per_tuple += cpu_operator_cost(self.s),
            Node::SubLink(_) => {
                return Err(SqlError::internal("cannot handle unplanned sub-select"));
            }
            Node::SubPlan(plan) => {
                self.total.startup += plan.startup_cost;
                self.total.per_tuple += plan.per_call_cost;
                return Ok(false);
            }
            Node::AlternativeSubPlan(e) => {
                return walk(e.subplans.first().unwrap_or(&Node::Null), self);
            }
            _ => {}
        }
        walk_children(node, self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::make::constant;
    use teseladb_rel_core::ids::pg_type::INT4OID;
    use teseladb_rel_nodes::{ArrayExpr, OpExpr, ScalarArrayOpExpr, SubLink, SubPlan};
    use teseladb_rel_testkit::Kit;

    fn close(cost: QualCost, startup: f64, per_tuple: f64) {
        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
        assert!(near(cost.startup, startup) && near(cost.per_tuple, per_tuple), "{cost:?}");
    }

    #[test]
    fn each_operator_costs_what_its_function_does() {
        let s = &mut Kit::new(&[]).session;
        let less = |args| Node::from(OpExpr { opno: Oid(97), args, ..OpExpr::default() });
        let node = less(vec![less(vec![]), less(vec![])]);
        close(cost_qual_eval(s, None, [&node]).unwrap(), 0.0, 3.0 * 0.0025);
    }

    #[test]
    fn a_search_in_an_array_costs_half_of_its_elements() {
        let s = &mut Kit::new(&[]).session;
        let one = Node::from(constant(s, INT4OID, -1, Oid::INVALID, Some(1.into())).unwrap());
        let array = ArrayExpr { elements: vec![one.clone(); 12], ..ArrayExpr::default() };
        let mut any = ScalarArrayOpExpr {
            opno: Oid(96),
            use_or: true,
            args: vec![one, array.into()],
            ..ScalarArrayOpExpr::default()
        };
        close(cost_qual_eval(s, None, [&any.clone().into()]).unwrap(), 0.0, 6.0 * 0.0025);
        any.hashfuncid = teseladb_rel_core::functions::F_HASHINT4;
        close(cost_qual_eval(s, None, [&any.into()]).unwrap(), 12.0 * 0.0025, 2.0 * 0.0025);
    }

    #[test]
    fn a_subquery_costs_what_its_plan_says() {
        let s = &mut Kit::new(&[]).session;
        let plan = SubPlan { startup_cost: 3.0, per_call_cost: 2.0, ..SubPlan::default() };
        close(cost_qual_eval(s, None, [&plan.into()]).unwrap(), 3.0, 2.0);
        let error = cost_qual_eval(s, None, [&SubLink::default().into()]).unwrap_err();
        assert_eq!(error.message, "cannot handle unplanned sub-select");
    }
}
