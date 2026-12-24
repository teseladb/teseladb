//! The plans of `super::sql` and their execution.

use std::rc::Rc;

use teseladb_rel_core::{Attribute, Oid, Row, Session, SqlResult, TupleDesc};
use teseladb_rel_nodes::pipeline::{Dest, Execution, Params};
use teseladb_rel_nodes::*;

use super::evaluate::evaluate;
use super::sql::{constant, type_of};

/// Whether an expression has the same value for any row.
fn is_constant(node: &Node) -> bool {
    match node {
        Node::Const(_) => true,
        Node::OpExpr(e) => e.args.iter().all(is_constant),
        _ => false,
    }
}

/// `Pipeline::plan`. What is constant is evaluated here, as the real one does.
pub fn plan(
    s: &mut Session,
    mut query: Query,
    _: i32,
    _: Option<Params>,
) -> SqlResult<PlannedStmt> {
    for target in &mut query.target_list {
        if let Node::TargetEntry(t) = target
            && let Some(expr) = &mut t.expr
            && is_constant(expr)
        {
            let value = evaluate(s, expr, &Row(Vec::new()))?;
            *expr = constant(value, type_of(expr)).node;
        }
    }
    let resconstantqual = query.jointree.and_then(|j| j.quals);
    let plan = Plan { targetlist: query.target_list, ..Plan::default() };
    let plan = ResultPlan { plan, resconstantqual, ..ResultPlan::default() };
    Ok(PlannedStmt {
        command_type: query.command_type,
        can_set_tag: query.can_set_tag,
        plan_tree: Some(Node::ResultPlan(Box::new(plan))),
        rtable: query.rtable,
        ..PlannedStmt::default()
    })
}

/// A plan of `plan` that runs.
struct Running {
    desc: Rc<TupleDesc>,
    plan: Rc<PlannedStmt>,
    params: Row,
    next: usize,
}

impl Execution for Running {
    fn desc(&self) -> Rc<TupleDesc> {
        self.desc.clone()
    }

    fn run(&mut self, s: &mut Session, _: bool, count: u64, dest: &mut dyn Dest) -> SqlResult<u64> {
        if self.plan.command_type != CmdType::CmdSelect {
            return Ok(1);
        }
        let Some(Node::ResultPlan(plan)) = &self.plan.plan_tree else { panic!("another plan") };
        let values = match self.plan.rtable.first() {
            Some(Node::RangeTblEntry(table)) => &table.values_lists[..],
            _ => &[Node::Null],
        };
        let mut given = 0;
        while let Some(list) = values.get(self.next) {
            self.next += 1;
            let mut row = self.params.clone();
            if let Node::List(list) = list {
                let values = list.iter().map(|v| evaluate(s, v, &self.params));
                row = Row(values.collect::<SqlResult<_>>()?);
            }
            if let Some(condition) = &plan.resconstantqual
                && !evaluate(s, condition, &row)?.map_or(Ok(false), |v| v.as_bool())?
            {
                continue;
            }
            let mut values = Vec::new();
            for target in &plan.plan.targetlist {
                let Node::TargetEntry(target) = target else { panic!("{target:?}") };
                values.push(evaluate(s, target.expr.as_ref().expect("an expression"), &row)?);
            }
            dest.row(s, &Row(values))?;
            given += 1;
            if given == count {
                break;
            }
        }
        Ok(given)
    }

    fn finish(&mut self, _: &mut Session) -> SqlResult<()> {
        Ok(())
    }
}

/// `Pipeline::execute`
pub fn execute(
    _: &mut Session,
    plan: Rc<PlannedStmt>,
    params: Params,
) -> SqlResult<Box<dyn Execution>> {
    let targets = plan.plan_tree.as_ref().and_then(Node::plan).map(|p| &p.targetlist[..]);
    let column = |node: &Node| match node {
        Node::TargetEntry(t) => {
            let expr = t.expr.as_ref().expect("an expression");
            let type_mod = if let Node::Param(p) = expr { p.paramtypmod } else { -1 };
            let name = t.resname.as_deref().unwrap_or_default();
            Attribute::new(name, type_of(expr), type_mod, Oid::INVALID)
        }
        other => panic!("{other:?}"),
    };
    let columns = targets.unwrap_or_default().iter().map(column).collect();
    let desc = Rc::new(TupleDesc::new(columns));
    let params = Row(params.iter().map(|p| p.1.clone()).collect());
    Ok(Box::new(Running { desc, plan, params, next: 0 }))
}
