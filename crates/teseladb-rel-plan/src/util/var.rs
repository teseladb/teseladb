//! Translated from optimizer/util/var.c of the reference (see NOTICE): the columns an expression uses.

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{Bitmapset, Node, ParamKind, PlaceHolderVar, Query, VarReturningType};

use super::walk::{Walk, walk, walk_children, walk_query, walk_query_or_expr};

/// Puts the number of a relation in a set of them.
pub fn add_relid(set: &mut Bitmapset, varno: i32) -> SqlResult<()> {
    let varno = usize::try_from(varno)
        .map_err(|_| SqlError::internal("negative bitmapset member not allowed"))?;
    set.insert(varno);
    Ok(())
}

fn join(set: &mut Bitmapset, more: &Bitmapset) {
    if !more.is_empty() {
        *set = set.union(more);
    }
}

/// Where the placeholders of a query are worked out.
pub trait Placeholders {
    /// The relations a placeholder was made for and those where it is worked out, if it is known already.
    fn placed(&self, id: u32) -> Option<(&Bitmapset, &Bitmapset)>;
}

/// The relations an expression uses at its own level. Without `root` a placeholder gives those inside it.
pub fn pull_varnos(root: Option<&dyn Placeholders>, node: &Node) -> SqlResult<Bitmapset> {
    pull_varnos_of_level(root, node, 0)
}

/// The relations of an outer level that an expression uses.
pub fn pull_varnos_of_level(
    root: Option<&dyn Placeholders>,
    node: &Node,
    level: u32,
) -> SqlResult<Bitmapset> {
    let mut pull = PullVarnos { root, level, varnos: Bitmapset::new() };
    walk_query_or_expr(node, &mut pull, 0)?;
    Ok(pull.varnos)
}

struct PullVarnos<'a> {
    root: Option<&'a dyn Placeholders>,
    level: u32,
    varnos: Bitmapset,
}

impl PullVarnos<'_> {
    fn placeholder(&mut self, root: &dyn Placeholders, phv: &PlaceHolderVar) {
        let placed = if phv.phlevelsup == 0 { root.placed(phv.phid) } else { None };
        match placed {
            None => join(&mut self.varnos, &phv.phrels),
            Some((rels, eval_at)) if *rels == phv.phrels => join(&mut self.varnos, eval_at),
            // Its relations changed since it was placed: the same change is made to where it is worked out.
            Some((rels, eval_at)) => {
                let mut now = eval_at.difference(&rels.difference(&phv.phrels));
                if now != *eval_at {
                    join(&mut now, &phv.phrels.difference(rels));
                }
                join(&mut self.varnos, &now);
            }
        }
        join(&mut self.varnos, &phv.phnullingrels);
    }
}

impl Walk for PullVarnos<'_> {
    fn node(&mut self, node: &Node) -> SqlResult<bool> {
        match node {
            Node::Var(v) => {
                if v.varlevelsup == self.level {
                    add_relid(&mut self.varnos, v.varno)?;
                    join(&mut self.varnos, &v.varnullingrels);
                }
                Ok(false)
            }
            Node::CurrentOfExpr(e) => {
                if self.level == 0 {
                    self.varnos.insert(e.cvarno as usize);
                }
                Ok(false)
            }
            Node::PlaceHolderVar(phv) if phv.phlevelsup == self.level => match self.root {
                Some(root) => {
                    self.placeholder(root, phv);
                    Ok(false)
                }
                None => walk_children(node, self),
            },
            node => walk_children(node, self),
        }
    }

    fn query(&mut self, query: &Query) -> SqlResult<bool> {
        self.level += 1;
        let found = walk_query(query, self, 0);
        self.level -= 1;
        found
    }
}

/// Adds the columns of a relation that an expression uses, each at its number less that of the first system column.
pub fn pull_varattnos(node: &Node, varno: i32, attnos: &mut Bitmapset) -> SqlResult<()> {
    struct Pull<'a>(i32, &'a mut Bitmapset);
    impl Walk for Pull<'_> {
        fn node(&mut self, node: &Node) -> SqlResult<bool> {
            let Node::Var(v) = node else { return walk_children(node, self) };
            if v.varno == self.0 && v.varlevelsup == 0 {
                let attno = i32::from(v.varattno) - FIRST_LOW_INVALID_ATTRIBUTE;
                add_relid(self.1, attno)?;
            }
            Ok(false)
        }
    }
    walk(node, &mut Pull(varno, attnos)).map(drop)
}

/// The number before that of the first system column.
pub const FIRST_LOW_INVALID_ATTRIBUTE: i32 = -7;

/// The columns and the placeholders of a level, in the order they are found.
pub fn pull_vars_of_level(node: &Node, level: u32) -> SqlResult<Vec<Node>> {
    struct Pull(u32, Vec<Node>);
    impl Walk for Pull {
        fn node(&mut self, node: &Node) -> SqlResult<bool> {
            let level = match node {
                Node::Var(v) => v.varlevelsup,
                Node::PlaceHolderVar(phv) => phv.phlevelsup,
                node => return walk_children(node, self),
            };
            if level == self.0 {
                self.1.push(node.clone());
            }
            Ok(false)
        }

        fn query(&mut self, query: &Query) -> SqlResult<bool> {
            self.0 += 1;
            let found = walk_query(query, self, 0);
            self.0 -= 1;
            found
        }
    }
    let mut pull = Pull(level, Vec::new());
    walk_query_or_expr(node, &mut pull, 0)?;
    Ok(pull.1)
}

/// Whether an expression uses a column of its own level.
pub fn contain_var_clause(node: &Node) -> SqlResult<bool> {
    struct Contain;
    impl Walk for Contain {
        fn node(&mut self, node: &Node) -> SqlResult<bool> {
            match node {
                Node::Var(v) => Ok(v.varlevelsup == 0),
                Node::CurrentOfExpr(_) => Ok(true),
                Node::PlaceHolderVar(phv) if phv.phlevelsup == 0 => Ok(true),
                node => walk_children(node, self),
            }
        }
    }
    walk(node, &mut Contain)
}

/// Whether an expression uses a column of a level.
pub fn contain_vars_of_level(node: &Node, level: u32) -> SqlResult<bool> {
    struct Contain(u32);
    impl Walk for Contain {
        fn node(&mut self, node: &Node) -> SqlResult<bool> {
            match node {
                Node::Var(v) => Ok(v.varlevelsup == self.0),
                Node::CurrentOfExpr(_) => Ok(self.0 == 0),
                Node::PlaceHolderVar(phv) if phv.phlevelsup == self.0 => Ok(true),
                node => walk_children(node, self),
            }
        }

        fn query(&mut self, query: &Query) -> SqlResult<bool> {
            self.0 += 1;
            let found = walk_query(query, self, 0);
            self.0 -= 1;
            found
        }
    }
    walk_query_or_expr(node, &mut Contain(level), 0)
}

/// Whether an expression asks for the old row or for the new one.
pub fn contain_vars_returning_old_or_new(node: &Node) -> SqlResult<bool> {
    struct Contain;
    impl Walk for Contain {
        fn node(&mut self, node: &Node) -> SqlResult<bool> {
            match node {
                Node::Var(v) => Ok(v.varlevelsup == 0
                    && v.varreturningtype != VarReturningType::VarReturningDefault),
                Node::ReturningExpr(e) => Ok(e.retlevelsup == 0),
                node => walk_children(node, self),
            }
        }
    }
    walk(node, &mut Contain)
}

/// Whether an expression uses a column, or something that stands for one.
pub fn contain_var_or_representative(node: &Node) -> SqlResult<bool> {
    struct Contain;
    impl Walk for Contain {
        fn node(&mut self, node: &Node) -> SqlResult<bool> {
            match node {
                Node::Var(v) => Ok(v.varlevelsup == 0),
                Node::CurrentOfExpr(_) | Node::CaseTestExpr(_) => Ok(true),
                Node::PlaceHolderVar(phv) if phv.phlevelsup == 0 => Ok(true),
                Node::Param(p) => Ok(p.paramkind != ParamKind::ParamExtern),
                node => walk_children(node, self),
            }
        }
    }
    walk(node, &mut Contain)
}

/// What `pull_var_clause` does with a kind of node.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pull {
    /// It is an error to find one.
    #[default]
    Refuse,
    /// It goes in the list.
    Include,
    /// The columns inside it go in the list.
    Recurse,
}

/// What `pull_var_clause` does with what holds columns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PullFlags {
    /// Aggregates and `GROUPING`.
    pub aggregates: Pull,
    /// Window functions.
    pub windows: Pull,
    /// Placeholders.
    pub placeholders: Pull,
}

/// The columns of an expression in the order they are found, with repetitions.
pub fn pull_var_clause(node: &Node, flags: PullFlags) -> SqlResult<Vec<Node>> {
    let mut pull = PullVarClause { flags, vars: Vec::new() };
    walk(node, &mut pull)?;
    Ok(pull.vars)
}

/// The columns of some expressions.
pub fn pull_var_clauses<'a>(
    nodes: impl IntoIterator<Item = &'a Node>,
    flags: PullFlags,
) -> SqlResult<Vec<Node>> {
    let mut pull = PullVarClause { flags, vars: Vec::new() };
    super::walk::walk_list(nodes, &mut pull)?;
    Ok(pull.vars)
}

struct PullVarClause {
    flags: PullFlags,
    vars: Vec<Node>,
}

impl Walk for PullVarClause {
    fn node(&mut self, node: &Node) -> SqlResult<bool> {
        let (name, level, pull) = match node {
            Node::Var(v) => ("Var", v.varlevelsup, Pull::Include),
            Node::Aggref(a) => ("Aggref", a.agglevelsup, self.flags.aggregates),
            Node::GroupingFunc(g) => ("GROUPING", g.agglevelsup, self.flags.aggregates),
            Node::WindowFunc(_) => ("WindowFunc", 0, self.flags.windows),
            Node::PlaceHolderVar(p) => ("PlaceHolderVar", p.phlevelsup, self.flags.placeholders),
            node => return walk_children(node, self),
        };
        if level != 0 {
            return Err(SqlError::internal(format!("Upper-level {name} found where not expected")));
        }
        match pull {
            Pull::Refuse => Err(SqlError::internal(format!("{name} found where not expected"))),
            Pull::Include => {
                self.vars.push(node.clone());
                Ok(false)
            }
            Pull::Recurse => walk_children(node, self),
        }
    }
}

/// Where the first column of a level is in the text, -1 if there is none.
pub fn locate_var_of_level(node: &Node, level: u32) -> SqlResult<i32> {
    struct Locate(u32, i32);
    impl Walk for Locate {
        fn node(&mut self, node: &Node) -> SqlResult<bool> {
            match node {
                Node::Var(v) if v.varlevelsup == self.0 && v.location >= 0 => {
                    self.1 = v.location;
                    Ok(true)
                }
                Node::Var(_) | Node::CurrentOfExpr(_) => Ok(false),
                node => walk_children(node, self),
            }
        }

        fn query(&mut self, query: &Query) -> SqlResult<bool> {
            self.0 += 1;
            let found = walk_query(query, self, 0);
            self.0 -= 1;
            found
        }
    }
    let mut locate = Locate(level, -1);
    walk_query_or_expr(node, &mut locate, 0)?;
    Ok(locate.1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::make::and_clause;
    use teseladb_rel_nodes::{Aggref, Param, SubLink, Var};

    fn var(varno: i32, level: u32) -> Node {
        Var { varno, varattno: 2, varlevelsup: level, location: varno * 10, ..Var::default() }
            .into()
    }

    fn set(members: &[usize]) -> Bitmapset {
        let mut set = Bitmapset::new();
        members.iter().for_each(|m| {
            set.insert(*m);
        });
        set
    }

    /// `v1 AND EXISTS (SELECT v2, outer v3, outer outer v4)`.
    fn tree() -> Node {
        let query =
            Query { target_list: vec![var(2, 0), var(3, 1), var(4, 2)], ..Query::default() };
        let link = SubLink { subselect: Some(query.into()), ..SubLink::default() };
        and_clause(vec![var(1, 0), link.into()])
    }

    #[test]
    fn the_relations_are_those_of_the_level() {
        assert_eq!(pull_varnos(None, &tree()), Ok(set(&[1, 3])));
        assert_eq!(pull_varnos_of_level(None, &tree(), 1), Ok(set(&[4])));
        assert_eq!(pull_vars_of_level(&tree(), 0), Ok(vec![var(1, 0), var(3, 1)]));
        assert_eq!(contain_vars_of_level(&tree(), 1), Ok(true));
        assert_eq!(contain_vars_of_level(&tree(), 2), Ok(false));
        assert_eq!(locate_var_of_level(&tree(), 1), Ok(40));
        assert_eq!(locate_var_of_level(&tree(), 2), Ok(-1));
    }

    #[test]
    fn a_column_made_null_by_a_join_uses_the_join() {
        let v = Var { varno: 1, varnullingrels: set(&[5]), ..Var::default() };
        assert_eq!(pull_varnos(None, &v.into()), Ok(set(&[1, 5])));
    }

    #[test]
    fn a_placeholder_uses_the_relations_where_it_is_worked_out() {
        struct Placed(Bitmapset, Bitmapset);
        impl Placeholders for Placed {
            fn placed(&self, id: u32) -> Option<(&Bitmapset, &Bitmapset)> {
                (id == 1).then_some((&self.0, &self.1))
            }
        }
        let placed = Placed(set(&[1, 2]), set(&[1, 2, 3]));
        let phv = |phid, phrels: &[usize]| {
            Node::from(PlaceHolderVar {
                phexpr: Some(var(9, 0)),
                phrels: set(phrels),
                phid,
                phnullingrels: set(&[7]),
                ..PlaceHolderVar::default()
            })
        };
        let relids = |node: &Node| pull_varnos(Some(&placed), node).unwrap();
        assert_eq!(relids(&phv(1, &[1, 2])), set(&[1, 2, 3, 7]));
        // Relation 2 became relation 6.
        assert_eq!(relids(&phv(1, &[1, 6])), set(&[1, 3, 6, 7]));
        assert_eq!(relids(&phv(2, &[4])), set(&[4, 7]));
        assert_eq!(pull_varnos(None, &phv(1, &[1, 2])), Ok(set(&[9])));
    }

    #[test]
    fn the_columns_of_a_relation_have_their_place_after_the_system_ones() {
        let mut attnos = Bitmapset::new();
        pull_varattnos(&and_clause(vec![var(1, 0), var(2, 0)]), 1, &mut attnos).unwrap();
        assert_eq!(attnos, set(&[(2 - FIRST_LOW_INVALID_ATTRIBUTE) as usize]));
    }

    #[test]
    fn an_aggregate_goes_in_whole_or_by_its_columns_or_is_refused() {
        let agg = Node::from(Aggref { args: vec![var(1, 0)], ..Aggref::default() });
        let with =
            |aggregates| pull_var_clause(&agg, PullFlags { aggregates, ..PullFlags::default() });
        assert_eq!(with(Pull::Include), Ok(vec![agg.clone()]));
        assert_eq!(with(Pull::Recurse), Ok(vec![var(1, 0)]));
        assert_eq!(with(Pull::Refuse).unwrap_err().message, "Aggref found where not expected");
        assert_eq!(
            pull_var_clause(&var(1, 1), PullFlags::default()).unwrap_err().message,
            "Upper-level Var found where not expected"
        );
    }

    #[test]
    fn a_parameter_of_execution_stands_for_a_column() {
        let param = |paramkind| Node::from(Param { paramkind, ..Param::default() });
        assert_eq!(contain_var_or_representative(&param(ParamKind::ParamExec)), Ok(true));
        assert_eq!(contain_var_or_representative(&param(ParamKind::ParamExtern)), Ok(false));
        assert_eq!(contain_var_clause(&param(ParamKind::ParamExec)), Ok(false));
    }
}
