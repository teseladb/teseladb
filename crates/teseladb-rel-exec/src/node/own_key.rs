//! The row that a scan of a whole table looks for, when its condition says the primary key.
//!
//! The planner scans a table of a few rows from end to end even when the condition is on its key: for the reference it is one
//! page. Here each row costs its own search among its versions, and the ones that other transactions are writing would be read
//! too, so the store is asked for the row alone. The plan stays as it was, and the condition is still looked at.

use std::rc::Rc;

use teseladb_rel_catalog::lsyscache::{get_commutator, get_func_leakproof, get_opcode};
use teseladb_rel_core::services::ScanKey;
use teseladb_rel_core::{Oid, Relation, Session, SqlResult};
use teseladb_rel_nodes::{Node, OpExpr, ParamKind, Scan, Var};

use crate::expr::{Context, Env, Program};
use crate::lookup::{EQUAL, equal_in};
use crate::state::EState;

/// The index of the primary key and what each of its columns has to be equal to.
pub(super) struct OwnKey {
    pub index: Oid,
    pub keys: Vec<ScanKey>,
}

/// An equality of a column to a value: the column, the operator with the column on its left, and the value.
struct Equality<'a> {
    column: i16,
    operator: Oid,
    collation: Oid,
    value: &'a Node,
}

fn without_label(node: &Node) -> &Node {
    match node {
        Node::RelabelType(label) => label.arg.as_ref().map_or(node, without_label),
        node => node,
    }
}

/// Whether it is the same for every row, and known before the first one.
fn is_value(node: &Node) -> bool {
    match without_label(node) {
        Node::Const(_) => true,
        Node::Param(param) => param.paramkind == ParamKind::ParamExtern,
        _ => false,
    }
}

fn column_of(node: &Node, table: u32) -> Option<&Var> {
    match without_label(node) {
        Node::Var(var) if var.varno == table as i32 && var.varlevelsup == 0 => Some(var),
        _ => None,
    }
}

/// The equality of a column that a condition may be: whether its operator is one of the index is not known yet.
fn equality<'a>(s: &mut Session, table: u32, n: &'a OpExpr) -> SqlResult<Option<Equality<'a>>> {
    let [left, right] = &n.args[..] else { return Ok(None) };
    let of = |var: &Var, operator, value| {
        Some(Equality { column: var.varattno, operator, collation: n.inputcollid, value })
    };
    Ok(match (column_of(left, table), column_of(right, table)) {
        (Some(var), None) if is_value(right) => of(var, n.opno, right),
        (None, Some(var)) if is_value(left) => of(var, get_commutator(s, n.opno)?, left),
        _ => None,
    })
}

/// Whether nobody can tell that a condition was not looked at for some rows: it cannot fail nor say anything.
fn is_quiet(s: &mut Session, node: &Node) -> SqlResult<bool> {
    let mut all =
        |nodes: &[Node]| nodes.iter().try_fold(true, |quiet, node| Ok(quiet && is_quiet(s, node)?));
    match node {
        Node::Var(_) | Node::Const(_) => Ok(true),
        Node::Param(param) => Ok(param.paramkind == ParamKind::ParamExtern),
        Node::RelabelType(label) => all(label.arg.as_slice()),
        Node::NullTest(test) => all(test.arg.as_slice()),
        Node::BooleanTest(test) => all(test.arg.as_slice()),
        Node::BoolExpr(n) => all(&n.args),
        Node::OpExpr(n) => Ok(all(&n.args)? && get_func_leakproof(s, n.opfuncid)?),
        _ => Ok(false),
    }
}

/// The equalities of the columns of the primary key, in its order. `None` when one is missing, or when some rows would not
/// reach a condition that comes before and could be told.
fn equalities<'a>(
    s: &mut Session,
    rel: &Relation,
    scan: &'a Scan,
) -> SqlResult<Option<Vec<Equality<'a>>>> {
    let mut found: Vec<Option<Equality<'a>>> = rel.primary_key.iter().map(|_| None).collect();
    for qual in &scan.plan.qual {
        if let Node::OpExpr(n) = qual
            && let Some(equality) = equality(s, scan.scanrelid, n)?
            && let Some(at) = rel.primary_key.iter().position(|c| *c == equality.column)
            && found[at].is_none()
        {
            found[at] = Some(equality);
            if found.iter().all(Option::is_some) {
                return Ok(found.into_iter().collect());
            }
        }
        if !is_quiet(s, qual)? {
            return Ok(None);
        }
    }
    Ok(None)
}

/// The key the condition of a scan says. `None` when it does not say one, or the rows are not in its order.
pub(super) fn own_key(
    s: &mut Session,
    es: &Rc<EState>,
    rel: &Relation,
    scan: &Scan,
) -> SqlResult<Option<OwnKey>> {
    // Whoever measures the scan is told how many rows did not meet the condition, so all of them are looked at.
    if rel.primary_key.is_empty() || es.measure.on || scan.plan.parallel_aware {
        return Ok(None);
    }
    let Some(equalities) = equalities(s, rel, scan)? else { return Ok(None) };
    for oid in &rel.indexes {
        let index = s.relation(*oid)?;
        let Some(info) = index.index.as_ref().filter(|i| i.primary) else { continue };
        if !s.store().index_serves(s, &index)? {
            return Ok(None);
        }
        let mut keys = Vec::with_capacity(equalities.len());
        for (at, equality) in equalities.iter().enumerate() {
            let (class, collation) = (info.classes.get(at), info.collations.get(at));
            let (Some(class), Some(collation)) = (class, collation) else { return Ok(None) };
            let orders_so = !collation.is_valid() || *collation == equality.collation;
            let subtype = equal_in(s, equality.operator, *class)?.filter(|_| orders_so);
            let Some(subtype) = subtype else { return Ok(None) };
            let mut value = Program::new(s, &Env::new(es), equality.value)?;
            keys.push(ScanKey {
                column: at as i16 + 1,
                strategy: EQUAL as u16,
                subtype,
                collation: equality.collation,
                function: get_opcode(s, equality.operator)?,
                argument: value.eval(s, &Context::new(es))?,
                any_of: false,
            });
        }
        return Ok(Some(OwnKey { index: *oid, keys }));
    }
    Ok(None)
}
