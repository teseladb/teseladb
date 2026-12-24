//! Translated from parser/parse_cte.c of the reference (see NOTICE): the order of the queries of a `WITH RECURSIVE` and the
//! form the recursive ones have to have.

use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    Bitmapset, CommonTableExpr, Flow, JoinType, Node, RangeVar, SelectStmt, SetOperation, Visit,
    Visitor, expr_location, list_location,
};

use super::raw::{self, Raw};
use crate::analyze::state::ParseState;

/// Runs a visitor over a tree and gives its error.
fn run<V: Visitor>(
    v: &mut V,
    visit: impl FnOnce(&mut V) -> Flow,
    error: impl FnOnce(&mut V) -> Option<SqlError>,
) -> SqlResult<()> {
    let _ = visit(v);
    error(v).map_or(Ok(()), Err)
}

/// Finds which queries of a `WITH` one of them uses.
struct Uses<'a> {
    s: &'a Session,
    names: &'a [String],
    inner: Vec<Vec<String>>,
    found: Bitmapset,
    error: Option<SqlError>,
}

impl Visitor for Uses<'_> {
    fn node(&mut self, node: &Node) -> Flow {
        if let Err(error) = self.s.check_stack() {
            self.error = Some(error);
            return Flow::Break(());
        }
        raw::node(self, node)
    }
}

impl Raw for Uses<'_> {
    fn inner(&mut self) -> &mut Vec<Vec<String>> {
        &mut self.inner
    }

    fn table(&mut self, var: &RangeVar) -> Flow {
        let name = var.relname.as_deref().unwrap_or_default();
        if var.schemaname.is_none()
            && !raw::is_inner(self, name)
            && let Some(place) = self.names.iter().position(|known| known == name)
        {
            self.found.insert(place);
        }
        Flow::Continue(())
    }
}

/// Puts the queries of a `WITH RECURSIVE` in an order in which each one uses only those before it and itself, and says
/// which ones use themselves.
pub(super) fn order(
    s: &Session,
    p: &ParseState<'_>,
    ctes: Vec<CommonTableExpr>,
) -> SqlResult<Vec<CommonTableExpr>> {
    let names: Vec<String> = ctes.iter().map(|c| c.ctename.clone().unwrap_or_default()).collect();
    let mut items = Vec::with_capacity(ctes.len());
    for (n, mut cte) in ctes.into_iter().enumerate() {
        let found = Bitmapset::new();
        let mut uses = Uses { s, names: &names, inner: Vec::new(), found, error: None };
        run(&mut uses, |v| cte.ctequery.visit(v), |v| v.error.take())?;
        let mut needs = uses.found;
        cte.cterecursive = needs.remove(n);
        items.push((n, needs, cte));
    }
    for i in 0..items.len() {
        let next = (i..items.len()).find(|j| items[*j].1.is_empty());
        let Some(next) = next else {
            let message = "mutual recursion between WITH items is not implemented";
            return Err(p.error(states::FEATURE_NOT_SUPPORTED, message, items[i].2.location));
        };
        items.swap(i, next);
        let done = items[i].0;
        for item in &mut items[i + 1..] {
            item.1.remove(done);
        }
    }
    Ok(items.into_iter().map(|(_, _, cte)| cte).collect())
}

/// Where a recursive query cannot use itself.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Allowed,
    NonRecursiveTerm,
    SubLink,
    OuterJoin,
    Intersect,
    Except,
}

impl Place {
    fn text(self) -> &'static str {
        match self {
            Place::Allowed => "",
            Place::NonRecursiveTerm => "its non-recursive term",
            Place::SubLink => "a subquery",
            Place::OuterJoin => "an outer join",
            Place::Intersect => "INTERSECT",
            Place::Except => "EXCEPT",
        }
    }
}

/// Looks at where a recursive query uses itself.
struct Form<'a, 'p> {
    s: &'a Session,
    p: &'a ParseState<'p>,
    name: &'a str,
    inner: Vec<Vec<String>>,
    uses: usize,
    place: Place,
    error: Option<SqlError>,
}

impl Form<'_, '_> {
    fn fail(&mut self, error: SqlError) -> Flow {
        self.error = Some(error);
        Flow::Break(())
    }

    /// Goes through something as if it was in a place.
    fn within(&mut self, place: Place, visit: impl FnOnce(&mut Self) -> Flow) -> Flow {
        let before = std::mem::replace(&mut self.place, place);
        visit(self)?;
        self.place = before;
        Flow::Continue(())
    }
}

impl Visitor for Form<'_, '_> {
    fn node(&mut self, node: &Node) -> Flow {
        if let Err(error) = self.s.check_stack() {
            return self.fail(error);
        }
        match node {
            Node::JoinExpr(join) => {
                let outer = match self.place {
                    Place::Allowed => Place::OuterJoin,
                    place => place,
                };
                let (left, right) = match join.jointype {
                    JoinType::JoinInner => (self.place, self.place),
                    JoinType::JoinLeft => (self.place, outer),
                    JoinType::JoinRight => (outer, self.place),
                    _ => (outer, outer),
                };
                self.within(left, |v| join.larg.visit(v))?;
                self.within(right, |v| join.rarg.visit(v))?;
                join.quals.visit(self)
            }
            Node::SubLink(link) => {
                self.within(Place::SubLink, |v| link.subselect.visit(v))?;
                link.testexpr.visit(self)
            }
            node => raw::node(self, node),
        }
    }
}

impl Raw for Form<'_, '_> {
    fn inner(&mut self) -> &mut Vec<Vec<String>> {
        &mut self.inner
    }

    fn table(&mut self, var: &RangeVar) -> Flow {
        let name = var.relname.as_deref().unwrap_or_default();
        if var.schemaname.is_some() || name != self.name || raw::is_inner(self, name) {
            return Flow::Continue(());
        }
        let place = if self.place == Place::Allowed {
            self.uses += 1;
            if self.uses == 1 {
                return Flow::Continue(());
            }
            "appear more than once".to_owned()
        } else {
            format!("appear within {}", self.place.text())
        };
        let message = format!("recursive reference to query \"{name}\" must not {place}");
        let error = self.p.error(states::INVALID_RECURSION, message, var.location);
        self.fail(error)
    }

    fn select_body(&mut self, stmt: &SelectStmt) -> Flow {
        let all = |place| if stmt.all { place } else { Place::Allowed };
        let (left, right) = match (self.place, stmt.op) {
            (Place::Allowed, SetOperation::SetopIntersect) => {
                (all(Place::Intersect), all(Place::Intersect))
            }
            (Place::Allowed, SetOperation::SetopExcept) => (all(Place::Except), Place::Except),
            _ => return raw::select_parts(self, stmt),
        };
        for (place, side) in [(left, &stmt.larg), (right, &stmt.rarg)] {
            if let Some(side) = side {
                self.within(place, |v| raw::select(v, side))?;
            }
        }
        stmt.sort_clause.visit(self)?;
        stmt.limit_offset.visit(self)?;
        stmt.limit_count.visit(self)?;
        stmt.locking_clause.visit(self)
    }
}

/// Fails for a recursive query that is not `… UNION …` with itself once in the second part.
pub(super) fn check_form(s: &Session, p: &ParseState<'_>, cte: &CommonTableExpr) -> SqlResult<()> {
    if !cte.cterecursive {
        return Ok(());
    }
    let name = cte.ctename.as_deref().unwrap_or_default();
    let wrong = |message: String| Err(p.error(states::INVALID_RECURSION, message, cte.location));
    let Some(Node::SelectStmt(stmt)) = &cte.ctequery else {
        return wrong(format!(
            "recursive query \"{name}\" must not contain data-modifying statements"
        ));
    };
    if stmt.op != SetOperation::SetopUnion {
        return wrong(format!(
            "recursive query \"{name}\" does not have the form non-recursive-term UNION [ALL] recursive-term"
        ));
    }
    let look = |place: Place, visit: &dyn Fn(&mut Form<'_, '_>) -> Flow| -> SqlResult<usize> {
        let mut form = Form { s, p, name, inner: Vec::new(), uses: 0, place, error: None };
        run(&mut form, visit, |v| v.error.take())?;
        Ok(form.uses)
    };
    if let Some(with) = &stmt.with_clause {
        look(Place::SubLink, &|v| {
            raw::queries(with).try_for_each(|inner| inner.ctequery.visit(v))
        })?;
    }
    let refused = [
        ("ORDER BY", !stmt.sort_clause.is_empty(), list_location(&stmt.sort_clause)),
        ("OFFSET", stmt.limit_offset.is_some(), located(&stmt.limit_offset)),
        ("LIMIT", stmt.limit_count.is_some(), located(&stmt.limit_count)),
        ("FOR UPDATE/SHARE", !stmt.locking_clause.is_empty(), list_location(&stmt.locking_clause)),
    ];
    if let Some((what, _, location)) = refused.into_iter().find(|(_, given, _)| *given) {
        let message = format!("{what} in a recursive query is not implemented");
        return Err(p.error(states::FEATURE_NOT_SUPPORTED, message, location));
    }
    let side = |side: &Option<Box<SelectStmt>>, place| {
        look(place, &|v| side.iter().try_for_each(|side| raw::select(v, side)))
    };
    side(&stmt.larg, Place::NonRecursiveTerm)?;
    if side(&stmt.rarg, Place::Allowed)? != 1 {
        return Err(SqlError::internal("missing recursive reference"));
    }
    Ok(())
}

fn located(node: &Option<Node>) -> i32 {
    node.as_ref().map_or(-1, expr_location)
}
