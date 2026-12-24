//! Translated from the parts of optimizer/util/clauses.c of the reference (see NOTICE) that tell what cannot be null.

use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_nodes::{
    Bitmapset, BoolExprType, BoolTestType, Node, NullTestType, SubLinkType, Var, VarReturningType,
};

use super::catalog;
use super::clauses::is_strict_saop;
use super::var::FIRST_LOW_INVALID_ATTRIBUTE;

/// Columns by relation: at the number of each one, its columns less the number of the first system column.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Columns(Vec<Bitmapset>);

impl Columns {
    /// Adds a column.
    pub fn insert(&mut self, varno: i32, attno: i16) {
        let place = usize::try_from(i32::from(attno) - FIRST_LOW_INVALID_ATTRIBUTE);
        if let (Ok(varno), Ok(place)) = (usize::try_from(varno), place) {
            if self.0.len() <= varno {
                self.0.resize_with(varno + 1, Bitmapset::new);
            }
            self.0[varno].insert(place);
        }
    }

    /// Whether a column is in them.
    pub fn contains(&self, varno: i32, attno: i16) -> bool {
        let place = usize::try_from(i32::from(attno) - FIRST_LOW_INVALID_ATTRIBUTE);
        match (usize::try_from(varno), place) {
            (Ok(varno), Ok(place)) => self.0.get(varno).is_some_and(|set| set.contains(place)),
            _ => false,
        }
    }

    /// Adds the columns of another.
    pub fn add(&mut self, other: &Columns) {
        self.join(other.clone());
    }

    /// Whether there is none.
    pub fn is_empty(&self) -> bool {
        self.is_none()
    }

    /// The columns of a relation.
    pub fn of(&self, varno: usize) -> Vec<i32> {
        let places = self.0.get(varno).into_iter().flat_map(Bitmapset::iter);
        places.map(|place| place as i32 + FIRST_LOW_INVALID_ATTRIBUTE).collect()
    }

    /// Whether a relation has some of its columns in both.
    pub fn overlap(&self, other: &Columns) -> Bitmapset {
        let mut varnos = Bitmapset::new();
        for (varno, (ours, theirs)) in self.0.iter().zip(&other.0).enumerate() {
            if ours.overlaps(theirs) {
                varnos.insert(varno);
            }
        }
        varnos
    }
}

/// What `find_nonnullable` gathers.
trait Found: Default {
    fn is_none(&self) -> bool;
    fn join(&mut self, other: Self);
    fn meet(&mut self, other: Self);
    fn var(&mut self, var: &Var);
    /// The relations of a placeholder that uses only one.
    fn placeholder(&mut self, _rels: &Bitmapset) {}
    /// Whether a cast by text that gives a value was given a value.
    const CAST_KEEPS_LEVEL: bool;
}

impl Found for Bitmapset {
    const CAST_KEEPS_LEVEL: bool = true;

    fn is_none(&self) -> bool {
        self.is_empty()
    }

    fn join(&mut self, other: Self) {
        *self = self.union(&other);
    }

    fn meet(&mut self, other: Self) {
        *self = self.intersect(&other);
    }

    fn var(&mut self, var: &Var) {
        if let Ok(varno) = usize::try_from(var.varno) {
            self.insert(varno);
        }
    }

    fn placeholder(&mut self, rels: &Bitmapset) {
        *self = self.union(rels);
    }
}

impl Found for Columns {
    const CAST_KEEPS_LEVEL: bool = false;

    fn is_none(&self) -> bool {
        self.0.iter().all(Bitmapset::is_empty)
    }

    fn join(&mut self, other: Self) {
        if self.0.len() < other.0.len() {
            self.0.resize_with(other.0.len(), Bitmapset::new);
        }
        for (ours, theirs) in self.0.iter_mut().zip(&other.0) {
            *ours = ours.union(theirs);
        }
    }

    fn meet(&mut self, other: Self) {
        self.0.truncate(other.0.len());
        for (ours, theirs) in self.0.iter_mut().zip(&other.0) {
            *ours = ours.intersect(theirs);
        }
    }

    fn var(&mut self, var: &Var) {
        self.insert(var.varno, var.varattno);
    }
}

/// The relations whose columns cannot all be null in a row for which the clauses are true.
pub fn find_nonnullable_rels(s: &mut Session, clauses: &[Node]) -> SqlResult<Bitmapset> {
    all(s, clauses, true)
}

/// The columns that cannot be null in a row for which the clauses are true.
pub fn find_nonnullable_vars(s: &mut Session, clauses: &[Node]) -> SqlResult<Columns> {
    all(s, clauses, true)
}

fn all<F: Found>(s: &mut Session, nodes: &[Node], top: bool) -> SqlResult<F> {
    let mut found = F::default();
    for node in nodes {
        found.join(find(s, node, top)?);
    }
    Ok(found)
}

fn of<F: Found>(s: &mut Session, arg: &Option<Node>, top: bool) -> SqlResult<F> {
    match arg {
        Some(arg) => find(s, arg, top),
        None => Ok(F::default()),
    }
}

/// `top` says that the clause has to be true; below, that it only cannot be null.
fn find<F: Found>(s: &mut Session, node: &Node, top: bool) -> SqlResult<F> {
    s.check_stack()?;
    match node {
        Node::Var(v) if v.varlevelsup == 0 => {
            let mut found = F::default();
            found.var(v);
            Ok(found)
        }
        Node::List(list) => all(s, list, top),
        Node::FuncExpr(e) if catalog::func_strict(s, e.funcid)? => all(s, &e.args, false),
        Node::OpExpr(e) => {
            let mut function = e.opfuncid;
            catalog::set_opfuncid(s, e.opno, &mut function)?;
            if catalog::func_strict(s, function)? {
                all(s, &e.args, false)
            } else {
                Ok(F::default())
            }
        }
        Node::ScalarArrayOpExpr(e) if is_strict_saop(s, e, top)? => all(s, &e.args, false),
        Node::BoolExpr(e) => match e.boolop {
            BoolExprType::AndExpr if top => all(s, &e.args, true),
            BoolExprType::NotExpr => all(s, &e.args, false),
            // Below the top an AND can be not null with one false clause, as an OR can be with one true.
            _ => {
                let mut found = F::default();
                for arg in &e.args {
                    let next = find(s, arg, top)?;
                    if found.is_none() {
                        found = next;
                    } else {
                        found.meet(next);
                    }
                    if found.is_none() {
                        break;
                    }
                }
                Ok(found)
            }
        },
        Node::RelabelType(e) => of(s, &e.arg, top),
        Node::CoerceViaIO(e) => of(s, &e.arg, top && F::CAST_KEEPS_LEVEL),
        Node::ArrayCoerceExpr(e) => of(s, &e.arg, top),
        Node::ConvertRowtypeExpr(e) => of(s, &e.arg, top),
        Node::CollateExpr(e) => of(s, &e.arg, top),
        Node::NullTest(e) if top && e.nulltesttype == NullTestType::IsNotNull && !e.argisrow => {
            of(s, &e.arg, false)
        }
        Node::BooleanTest(e)
            if top
                && matches!(
                    e.booltesttype,
                    BoolTestType::IsTrue | BoolTestType::IsFalse | BoolTestType::IsNotUnknown
                ) =>
        {
            of(s, &e.arg, false)
        }
        Node::SubPlan(e)
            if (top && e.sub_link_type == SubLinkType::AnySublink)
                || e.sub_link_type == SubLinkType::RowcompareSublink =>
        {
            of(s, &e.testexpr, top)
        }
        Node::PlaceHolderVar(p) => {
            let mut found: F = of(s, &p.phexpr, top)?;
            if p.phlevelsup == 0 && p.phrels.single().is_some() {
                found.placeholder(&p.phrels);
            }
            Ok(found)
        }
        _ => Ok(F::default()),
    }
}

/// The columns that are null in a row for which the clauses are true.
pub fn find_forced_null_vars(clauses: &[Node]) -> Columns {
    let mut found = Columns::default();
    for clause in clauses {
        match (find_forced_null_var(clause), clause) {
            (Some(var), _) => found.var(var),
            (None, Node::List(list)) => found.join(find_forced_null_vars(list)),
            (None, Node::BoolExpr(e)) if e.boolop == BoolExprType::AndExpr => {
                found.join(find_forced_null_vars(&e.args));
            }
            _ => {}
        }
    }
    found
}

/// The column of a clause that says that it is null and nothing else.
pub fn find_forced_null_var(node: &Node) -> Option<&Var> {
    let arg = match node {
        Node::NullTest(e) if e.nulltesttype == NullTestType::IsNull && !e.argisrow => &e.arg,
        Node::BooleanTest(e) if e.booltesttype == BoolTestType::IsUnknown => &e.arg,
        _ => return None,
    };
    match arg {
        Some(Node::Var(v)) if v.varlevelsup == 0 => Some(v),
        _ => None,
    }
}

/// Who knows the columns of the relations of a query that take no null.
pub trait NotNull {
    /// Whether a column of the tables of the query, by its number from 1, takes no null.
    fn not_null(&mut self, s: &mut Session, varno: i32, attno: i16) -> SqlResult<bool>;
}

/// Whether a column cannot be null.
pub fn var_is_nonnullable(s: &mut Session, root: &mut dyn NotNull, v: &Var) -> SqlResult<bool> {
    if v.varlevelsup != 0
        || !v.varnullingrels.is_empty()
        || v.varreturningtype != VarReturningType::VarReturningDefault
    {
        return Ok(false);
    }
    match v.varattno {
        ..0 => Ok(true),
        0 => Ok(false),
        attno => root.not_null(s, v.varno, attno),
    }
}

/// Whether the value of an expression cannot be null. Without `root` nothing is known of the columns.
pub fn expr_is_nonnullable(
    s: &mut Session,
    mut root: Option<&mut (dyn NotNull + '_)>,
    node: &Node,
) -> SqlResult<bool> {
    s.check_stack()?;
    match node {
        Node::Var(v) => match root {
            Some(root) => var_is_nonnullable(s, root, v),
            None => Ok(false),
        },
        Node::Const(c) => Ok(c.constvalue.is_some()),
        Node::CoalesceExpr(e) => any_nonnullable(s, root, &e.args),
        Node::MinMaxExpr(e) => any_nonnullable(s, root, &e.args),
        Node::CaseExpr(e) => {
            let whens = e.args.iter().map(|when| match when {
                Node::CaseWhen(when) => &when.result,
                _ => &None,
            });
            for result in std::iter::once(&e.defresult).chain(whens) {
                let Some(result) = result else { return Ok(false) };
                if !expr_is_nonnullable(s, reborrow(&mut root), result)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        Node::ArrayExpr(_) | Node::NullTest(_) | Node::BooleanTest(_) => Ok(true),
        Node::RelabelType(e) => match &e.arg {
            Some(arg) => expr_is_nonnullable(s, root, arg),
            None => Ok(false),
        },
        _ => Ok(false),
    }
}

fn reborrow<'a>(root: &'a mut Option<&mut (dyn NotNull + '_)>) -> Option<&'a mut dyn NotNull> {
    match root {
        Some(root) => Some(&mut **root),
        None => None,
    }
}

fn any_nonnullable(
    s: &mut Session,
    mut root: Option<&mut (dyn NotNull + '_)>,
    args: &[Node],
) -> SqlResult<bool> {
    for arg in args {
        if expr_is_nonnullable(s, reborrow(&mut root), arg)? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::make::{and_clause, bool_const, not_clause, or_clause};
    use teseladb_rel_core::Oid;
    use teseladb_rel_nodes::{BooleanTest, CoalesceExpr, NullTest, OpExpr};
    use teseladb_rel_testkit::Kit;

    fn var(varno: i32) -> Node {
        Var { varno, varattno: 1, ..Var::default() }.into()
    }

    fn less(a: i32, b: i32) -> Node {
        OpExpr { opno: Oid(97), args: vec![var(a), var(b)], ..OpExpr::default() }.into()
    }

    fn test(varno: i32, nulltesttype: NullTestType) -> Node {
        NullTest { arg: Some(var(varno)), nulltesttype, argisrow: false, location: -1 }.into()
    }

    fn rels(clause: Node) -> Vec<usize> {
        find_nonnullable_rels(&mut Kit::new(&[]).session, &[clause]).unwrap().iter().collect()
    }

    #[test]
    fn a_strict_operator_needs_all_its_columns() {
        assert_eq!(rels(less(1, 2)), [1, 2]);
        assert_eq!(rels(and_clause(vec![less(1, 2), less(3, 3)])), [1, 2, 3]);
        assert_eq!(rels(or_clause(vec![less(1, 2), less(2, 3)])), [2]);
        assert_eq!(rels(not_clause(less(1, 2))), [1, 2]);
        // NOT (a AND b) can be true with one of them null.
        assert_eq!(rels(not_clause(and_clause(vec![less(1, 1), less(2, 2)]))), [0usize; 0]);
    }

    #[test]
    fn a_test_of_null_says_something_only_at_the_top() {
        assert_eq!(rels(test(1, NullTestType::IsNotNull)), [1]);
        assert_eq!(rels(test(1, NullTestType::IsNull)), [0usize; 0]);
        assert_eq!(rels(not_clause(test(1, NullTestType::IsNotNull))), [0usize; 0]);
    }

    #[test]
    fn the_columns_that_have_to_be_null_are_known() {
        let s = &mut Kit::new(&[]).session;
        let unknown =
            BooleanTest { arg: Some(var(2)), booltesttype: BoolTestType::IsUnknown, location: -1 };
        let null = and_clause(vec![test(1, NullTestType::IsNull), unknown.into()]);
        let null = find_forced_null_vars(&[null]);
        assert!(null.contains(1, 1) && null.contains(2, 1) && !null.contains(1, 2));
        let not_null = find_nonnullable_vars(s, &[less(2, 3)]).unwrap();
        assert_eq!(not_null.overlap(&null).iter().collect::<Vec<_>>(), [2]);
    }

    #[test]
    fn one_argument_that_is_never_null_is_enough() {
        struct First;
        impl NotNull for First {
            fn not_null(&mut self, _: &mut Session, varno: i32, _: i16) -> SqlResult<bool> {
                Ok(varno == 1)
            }
        }
        let s = &mut Kit::new(&[]).session;
        let coalesce = |args| Node::from(CoalesceExpr { args, ..CoalesceExpr::default() });
        let both = coalesce(vec![var(2), var(1)]);
        assert_eq!(expr_is_nonnullable(s, Some(&mut First), &both), Ok(true));
        assert_eq!(expr_is_nonnullable(s, None, &both), Ok(false));
        let null = coalesce(vec![var(2), bool_const(None)]);
        assert_eq!(expr_is_nonnullable(s, Some(&mut First), &null), Ok(false));
    }
}
