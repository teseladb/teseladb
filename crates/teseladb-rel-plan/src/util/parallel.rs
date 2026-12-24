//! Translated from `max_parallel_hazard` and `is_parallel_safe` of optimizer/util/clauses.c of the reference (see NOTICE):
//! what has to run in the session and not in its workers.

use teseladb_rel_core::ids::pg_proc::{
    PROPARALLEL_RESTRICTED, PROPARALLEL_SAFE, PROPARALLEL_UNSAFE,
};
use teseladb_rel_core::{Session, SqlError, SqlResult};
use teseladb_rel_nodes::{Node, ParamKind, Query};

use super::catalog;
use super::clauses::check_functions;
use super::walk::{Walk, walk, walk_children, walk_list, walk_query};

/// The worst `proparallel` of what a query uses.
pub fn max_parallel_hazard(s: &mut Session, query: &Query) -> SqlResult<u8> {
    let mut hazard =
        Hazard { s, worst: PROPARALLEL_SAFE, stop_at: PROPARALLEL_UNSAFE, params: Vec::new() };
    hazard.query(query)?;
    Ok(hazard.worst)
}

/// Whether an expression can run in a worker. `params` are those of execution that a worker is given.
pub fn is_parallel_safe(s: &mut Session, node: &Node, params: Vec<i32>) -> SqlResult<bool> {
    let mut hazard = Hazard { s, worst: PROPARALLEL_SAFE, stop_at: PROPARALLEL_RESTRICTED, params };
    Ok(!walk(node, &mut hazard)?)
}

struct Hazard<'a> {
    s: &'a mut Session,
    worst: u8,
    stop_at: u8,
    params: Vec<i32>,
}

/// Notes a mark; returns whether there is no need to go on.
fn note(worst: &mut u8, stop_at: u8, mark: u8) -> SqlResult<bool> {
    match mark {
        PROPARALLEL_SAFE => Ok(false),
        PROPARALLEL_RESTRICTED => {
            *worst = mark;
            Ok(stop_at == mark)
        }
        PROPARALLEL_UNSAFE => {
            *worst = mark;
            Ok(true)
        }
        other => Err(SqlError::internal(format!(
            "unrecognized proparallel value \"{}\"",
            char::from(other)
        ))),
    }
}

impl Hazard<'_> {
    fn restricted(&mut self) -> SqlResult<bool> {
        note(&mut self.worst, self.stop_at, PROPARALLEL_RESTRICTED)
    }
}

impl Walk for Hazard<'_> {
    fn node(&mut self, node: &Node) -> SqlResult<bool> {
        let (worst, stop_at) = (&mut self.worst, self.stop_at);
        let ask = &mut |s: &mut Session, f| {
            let mark = catalog::func_parallel(s, f)?;
            note(worst, stop_at, mark)
        };
        if check_functions(self.s, node, ask)? {
            return Ok(true);
        }
        let stop = match node {
            Node::CoerceToDomain(_) | Node::WindowFunc(_) | Node::SubLink(_) => {
                self.restricted()?
            }
            Node::NextValueExpr(_) => note(&mut self.worst, self.stop_at, PROPARALLEL_UNSAFE)?,
            Node::SubPlan(plan) => {
                if !plan.parallel_safe && self.restricted()? {
                    return Ok(true);
                }
                let outer = self.params.len();
                self.params.extend(plan.param_ids.iter().filter_map(|id| match id {
                    Node::IntItem(id) => Some(*id),
                    _ => None,
                }));
                let found = walk_list(&plan.testexpr, self);
                self.params.truncate(outer);
                return Ok(found? || walk_list(&plan.args, self)?);
            }
            Node::Param(p) => {
                let given = match p.paramkind {
                    ParamKind::ParamExtern => true,
                    ParamKind::ParamExec => self.params.contains(&p.paramid),
                    _ => false,
                };
                return Ok(!given && self.restricted()?);
            }
            _ => false,
        };
        Ok(stop || walk_children(node, self)?)
    }

    fn query(&mut self, query: &Query) -> SqlResult<bool> {
        if !query.row_marks.is_empty() {
            self.worst = PROPARALLEL_UNSAFE;
            return Ok(true);
        }
        walk_query(query, self, 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::make::and_clause;
    use teseladb_rel_core::{Oid, functions};
    use teseladb_rel_nodes::{FuncExpr, Param, RowMarkClause, SubPlan};
    use teseladb_rel_testkit::Kit;

    fn call(funcid: Oid) -> Node {
        FuncExpr { funcid, ..FuncExpr::default() }.into()
    }

    #[test]
    fn a_query_is_as_bad_as_its_worst_function() {
        let s = &mut Kit::new(&[]).session;
        let mut worst = |functions: &[Oid]| {
            let target_list = functions.iter().map(|f| call(*f)).collect();
            max_parallel_hazard(s, &Query { target_list, ..Query::default() }).unwrap()
        };
        assert_eq!(worst(&[functions::F_INT4LT]), PROPARALLEL_SAFE);
        assert_eq!(worst(&[functions::F_RANDOM_, functions::F_INT4LT]), PROPARALLEL_RESTRICTED);
        assert_eq!(worst(&[functions::F_RANDOM_, functions::F_NEXTVAL]), PROPARALLEL_UNSAFE);
        let locks = Query { row_marks: vec![RowMarkClause::default().into()], ..Query::default() };
        assert_eq!(max_parallel_hazard(s, &locks), Ok(PROPARALLEL_UNSAFE));
    }

    #[test]
    fn a_parameter_is_safe_when_the_worker_has_it() {
        let s = &mut Kit::new(&[]).session;
        let param =
            Node::from(Param { paramkind: ParamKind::ParamExec, paramid: 3, ..Param::default() });
        assert_eq!(is_parallel_safe(s, &param, vec![]), Ok(false));
        assert_eq!(is_parallel_safe(s, &param, vec![3]), Ok(true));
        // The columns of a subplan are parameters of its own test only.
        let plan = |testexpr, args| SubPlan {
            testexpr,
            args,
            param_ids: vec![Node::IntItem(3)],
            parallel_safe: true,
            ..SubPlan::default()
        };
        let own = plan(Some(param.clone()), vec![]);
        assert_eq!(is_parallel_safe(s, &own.into(), vec![]), Ok(true));
        let given = plan(None, vec![param]);
        assert_eq!(is_parallel_safe(s, &and_clause(vec![given.into()]), vec![]), Ok(false));
    }
}
