//! Translated from `preprocess_function_rtes` of optimizer/prep/prepjointree.c and `inline_function_in_from` of
//! optimizer/util/clauses.c of the reference (see NOTICE): the functions of the `FROM`.

use teseladb_rel_catalog::acl::{self, AclResult};
use teseladb_rel_core::ids::{CacheId, pg_language, pg_proc, pg_type};
use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::hooks::SqlTable;
use teseladb_rel_nodes::{ACL_EXECUTE, FuncExpr, Node, ParamKind, Query, RTEKind, RangeTblEntry};

use crate::info::{Planner, RootId};
use crate::util::catalog;
use crate::util::clauses::{contain_subplans, contain_volatile_functions};
use crate::util::const_fold::eval_const_expressions;
use crate::util::manip::increment_levels;
use crate::util::walk::{Mutate, mutate_children, mutate_query};

/// `preprocess_function_rtes`: the functions of the `FROM` are worked out if they can be, and the query of one written in SQL
/// takes its place.
pub fn preprocess_functions(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    let params = p.st.glob.bound_params.clone();
    for i in 1..=p.st[root].parse.rtable.len() as i32 {
        let rte = p.st[root].rte_mut(i)?;
        if rte.rtekind != RTEKind::RteFunction {
            continue;
        }
        let mut functions = std::mem::take(&mut rte.functions);
        for node in &mut functions {
            let old = std::mem::take(node);
            *node = eval_const_expressions(p.s, Some(&mut p.st.view(root)), params.as_ref(), old)?;
        }
        let rte = p.st[root].rte_mut(i)?;
        rte.functions = functions;
        let rte = rte.clone();
        if let Some(query) = inline_in_from(p, &rte)? {
            let rte = p.st[root].rte_mut(i)?;
            rte.rtekind = RTEKind::RteSubquery;
            rte.subquery = Some(Box::new(query));
            rte.security_barrier = false;
            rte.funcordinality = false;
        }
    }
    Ok(())
}

/// `inline_function_in_from`: the query of the only function of an entry, when it gives the same in the place of the call.
fn inline_in_from(p: &mut Planner<'_>, rte: &RangeTblEntry) -> SqlResult<Option<Query>> {
    let [Node::RangeTblFunction(function)] = &rte.functions[..] else { return Ok(None) };
    let Some(Node::FuncExpr(call)) = &function.funcexpr else { return Ok(None) };
    if rte.funcordinality || !can_inline(p, call)? {
        return Ok(None);
    }
    let Some(read) = p.s.slot::<SqlTable>().0 else { return Ok(None) };
    let row = catalog::function_row(p.s, call.funcid)?;
    let name = row.str(pg_proc::PRONAME)?;
    let within = |error: SqlError| error.within(format!("SQL function \"{name}\" during inlining"));
    let Some(mut query) = read(p.s, function).map_err(within)? else { return Ok(None) };
    mutate_query(&mut query, &mut PutArgs { args: &call.args, level: 1 }, 0).map_err(within)?;
    let glob = &mut p.st.glob;
    glob.record_plan_dependency(CacheId::Procoid as i32, call.funcid);
    glob.depends_on_role |= query.has_row_security;
    Ok(Some(query))
}

/// Whether the call lets its query take its place, whatever the query is.
fn can_inline(p: &mut Planner<'_>, call: &FuncExpr) -> SqlResult<bool> {
    if !call.funcretset {
        return Ok(false);
    }
    // The query could work out an argument more than once.
    for arg in &call.args {
        if contain_volatile_functions(p.s, arg)? || contain_subplans(arg)? {
            return Ok(false);
        }
    }
    let (user, functions) = (p.s.user, pg_proc::PROCEDURE_RELATION_ID);
    if acl::object_check(p.s, functions, call.funcid, user, ACL_EXECUTE)? != AclResult::Ok {
        return Ok(false);
    }
    // One that changes while it runs has its own snapshot, and one of `void` would show what it does not give.
    let row = catalog::function_row(p.s, call.funcid)?;
    Ok(row.oid(pg_proc::PROLANG)? == pg_language::SQLLANGUAGE_ID
        && row.char(pg_proc::PROKIND)? == pg_proc::PROKIND_FUNCTION
        && row.get(pg_proc::PROCONFIG).is_none()
        && !row.bool(pg_proc::PROISSTRICT)?
        && row.char(pg_proc::PROVOLATILE)? != pg_proc::PROVOLATILE_VOLATILE
        && row.oid(pg_proc::PRORETTYPE)? != pg_type::VOIDOID
        && !row.bool(pg_proc::PROSECDEF)?
        && row.bool(pg_proc::PRORETSET)?
        && row.need(pg_proc::PRONARGS)?.as_i16()? as usize == call.args.len())
}

/// `substitute_actual_parameters_in_from`: the arguments, `level` queries further in.
struct PutArgs<'a> {
    args: &'a [Node],
    level: i32,
}

impl Mutate for PutArgs<'_> {
    fn node(&mut self, node: &mut Node) -> SqlResult<()> {
        let Node::Param(param) = &*node else { return mutate_children(node, self) };
        if param.paramkind != ParamKind::ParamExtern {
            return Ok(());
        }
        let place = usize::try_from(param.paramid).ok().and_then(|n| n.checked_sub(1));
        let Some(arg) = place.and_then(|n| self.args.get(n)) else {
            return Err(SqlError::internal(format!("invalid paramid: {}", param.paramid)));
        };
        let mut arg = arg.clone();
        increment_levels(&mut arg, self.level, 0)?;
        *node = arg;
        Ok(())
    }

    fn query(&mut self, query: &mut Query) -> SqlResult<()> {
        self.level += 1;
        let result = mutate_query(query, self, 0);
        self.level -= 1;
        result
    }
}
