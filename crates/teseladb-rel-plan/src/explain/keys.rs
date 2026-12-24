//! The keys of the sorts, the groups and the windows. Translated from commands/explain.c of the reference (see NOTICE).

use teseladb_rel_catalog::lsyscache::{
    get_collation_name, get_equality_op_for_ordering_op, get_opname, get_typcollation,
};
use teseladb_rel_core::quote::quote_identifier;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::explain::PlanPlace;
use teseladb_rel_nodes::typing::expr_type;
use teseladb_rel_nodes::{
    Agg, AggStrategy, FRAMEOPTION_NONDEFAULT, Group, MergeAppend, Node, Sort, WindowAgg,
};

use super::node::{Spot, Writer, plan_of};
use crate::util::typcache::type_ops;

/// How a node sorts by some columns of its list.
#[derive(Clone, Copy)]
struct Order<'a> {
    columns: &'a [i16],
    operators: &'a [Oid],
    collations: &'a [Oid],
    nulls_first: &'a [bool],
}

impl<'a> Order<'a> {
    fn of(sort: &'a Sort) -> Order<'a> {
        Order {
            columns: &sort.sort_col_idx,
            operators: &sort.sort_operators,
            collations: &sort.collations,
            nulls_first: &sort.nulls_first,
        }
    }
}

/// The expression of a column of the list of a node, by its number.
fn column<'a>(spot: Spot<'a>, number: i16) -> SqlResult<&'a Node> {
    let entry = spot.plan.targetlist.iter().find_map(|e| match e {
        Node::TargetEntry(e) if e.resno == number => e.expr.as_ref(),
        _ => None,
    });
    entry.ok_or_else(|| SqlError::internal(format!("no tlist entry for key {number}")))
}

/// What the order of a key has that is not what its type gives: `show_sortorder_options`.
fn order_options(
    s: &mut Session,
    expr: &Node,
    operator: Oid,
    collation: Oid,
    nulls_first: bool,
) -> SqlResult<String> {
    let of = expr_type(s, expr)?;
    let mut text = String::new();
    if collation.is_valid() && collation != get_typcollation(s, of)? {
        let name = get_collation_name(s, collation)?.ok_or_else(|| {
            SqlError::internal(format!("cache lookup failed for collation {}", collation.0))
        })?;
        text += &format!(" COLLATE {}", quote_identifier(s, &name));
    }
    let ops = type_ops(s, of)?;
    let mut reverse = false;
    if operator == ops.gt {
        text += " DESC";
        reverse = true;
    } else if operator != ops.lt {
        let name = get_opname(s, operator)?.ok_or_else(|| {
            SqlError::internal(format!("cache lookup failed for operator {}", operator.0))
        })?;
        text += &format!(" USING {name}");
        reverse = get_equality_op_for_ordering_op(s, operator)?.1;
    }
    match (nulls_first, reverse) {
        (true, false) => text += " NULLS FIRST",
        (false, true) => text += " NULLS LAST",
        _ => {}
    }
    Ok(text)
}

impl Writer<'_> {
    /// Whether the columns of the nodes over the tables go with the name of theirs.
    pub(super) fn prefixes(&self) -> bool {
        self.many || self.o.verbose
    }

    /// The texts of some columns of the list of a node, with the conversions at their top.
    fn key_texts(&self, s: &mut Session, spot: Spot<'_>, keys: &[i16]) -> SqlResult<Vec<String>> {
        let text = |number: &i16| self.text(s, spot, column(spot, *number)?, self.prefixes(), true);
        keys.iter().map(text).collect()
    }

    /// The keys of a node, the first ones of which its rows were in order by: `show_sort_group_keys`.
    fn sort_keys(
        &mut self,
        s: &mut Session,
        spot: Spot<'_>,
        order: Order<'_>,
        presorted: usize,
    ) -> SqlResult<()> {
        if order.columns.is_empty() {
            return Ok(());
        }
        let mut texts = self.key_texts(s, spot, order.columns)?;
        let before = texts[..presorted].to_vec();
        for (i, text) in texts.iter_mut().enumerate() {
            let expr = column(spot, order.columns[i])?;
            let (operator, collation) = (order.operators[i], order.collations[i]);
            *text += &order_options(s, expr, operator, collation, order.nulls_first[i])?;
        }
        self.out.list("Sort Key", &texts);
        if presorted > 0 {
            self.out.list("Presorted Key", &before);
        }
        Ok(())
    }

    /// The keys of a sort, that may be partly done.
    pub(super) fn sort(
        &mut self,
        s: &mut Session,
        spot: Spot<'_>,
        sort: &Sort,
        presorted: i32,
    ) -> SqlResult<()> {
        self.sort_keys(s, spot, Order::of(sort), usize::try_from(presorted).unwrap_or_default())
    }

    /// The keys of an `Append` that keeps the order.
    pub(super) fn merge_keys(
        &mut self,
        s: &mut Session,
        spot: Spot<'_>,
        n: &MergeAppend,
    ) -> SqlResult<()> {
        let order = Order {
            columns: &n.sort_col_idx,
            operators: &n.sort_operators,
            collations: &n.collations,
            nulls_first: &n.nulls_first,
        };
        self.sort_keys(s, spot, order, 0)
    }

    /// Does something with the node below another one, whose list the keys of this one are of.
    fn with_child<T>(
        &mut self,
        spot: Spot<'_>,
        work: impl FnOnce(&mut Self, Spot<'_>) -> SqlResult<T>,
    ) -> SqlResult<T> {
        let child = spot.plan.lefttree.as_ref();
        let child = child.ok_or_else(|| SqlError::internal("a node with keys has no child"))?;
        let mut ancestors = spot.ancestors.to_vec();
        ancestors.push(spot.node);
        let plan = plan_of(child)?;
        work(self, Spot { node: child, plan, ancestors: &ancestors, did: spot.did })
    }

    fn group_keys(&mut self, s: &mut Session, spot: Spot<'_>, keys: &[i16]) -> SqlResult<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let texts = self.with_child(spot, |this, child| this.key_texts(s, child, keys))?;
        self.out.list("Group Key", &texts);
        Ok(())
    }

    /// `show_group_keys`.
    pub(super) fn group(&mut self, s: &mut Session, spot: Spot<'_>, n: &Group) -> SqlResult<()> {
        self.group_keys(s, spot, &n.grp_col_idx)
    }

    /// `show_agg_keys`.
    pub(super) fn aggregate(&mut self, s: &mut Session, spot: Spot<'_>, n: &Agg) -> SqlResult<()> {
        if n.grouping_sets.is_empty() {
            return self.group_keys(s, spot, &n.grp_col_idx);
        }
        self.with_child(spot, |this, child| {
            this.out.open("Grouping Sets", Some("Grouping Sets"), false);
            this.grouping_set(s, child, n, None)?;
            for step in &n.chain {
                let Node::Agg(step) = step else {
                    let message = format!("a step of the groups is a {}", step.tag());
                    return Err(SqlError::internal(message));
                };
                let sort = match &step.plan.lefttree {
                    Some(Node::Sort(sort)) => Some(&**sort),
                    _ => None,
                };
                this.grouping_set(s, child, step, sort)?;
            }
            this.out.close("Grouping Sets", false);
            Ok(())
        })
    }

    /// `show_grouping_set_keys`.
    fn grouping_set(
        &mut self,
        s: &mut Session,
        child: Spot<'_>,
        n: &Agg,
        sort: Option<&Sort>,
    ) -> SqlResult<()> {
        let (key, keys) = match n.aggstrategy {
            AggStrategy::AggHashed | AggStrategy::AggMixed => ("Hash Key", "Hash Keys"),
            _ => ("Group Key", "Group Keys"),
        };
        self.out.open("Grouping Set", None, true);
        let deeper = usize::from(sort.is_some() && self.out.is_text());
        if let Some(sort) = sort {
            self.sort(s, child, sort, 0)?;
            self.out.indent += deeper;
        }
        self.out.open(keys, Some(keys), false);
        for set in &n.grouping_sets {
            let set: &[Node] = match set {
                Node::List(set) => set,
                Node::Null => &[],
                other => {
                    let message = format!("a grouping set is a {}", other.tag());
                    return Err(SqlError::internal(message));
                }
            };
            let number = |i: &Node| match i {
                Node::IntItem(i) => usize::try_from(*i).ok().and_then(|i| n.grp_col_idx.get(i)),
                _ => None,
            };
            let numbers: Option<Vec<i16>> = set.iter().map(|i| number(i).copied()).collect();
            let numbers = numbers.ok_or_else(|| SqlError::internal("a grouping set has no key"))?;
            let texts = self.key_texts(s, child, &numbers)?;
            if texts.is_empty() && self.out.is_text() {
                self.out.string(key, "()");
            } else {
                self.out.nested_list(key, &texts);
            }
        }
        self.out.close(keys, false);
        self.out.indent -= deeper;
        self.out.close("Grouping Set", true);
        Ok(())
    }

    /// `show_window_def`.
    pub(super) fn window(
        &mut self,
        s: &mut Session,
        spot: Spot<'_>,
        n: &WindowAgg,
    ) -> SqlResult<()> {
        let mut parts = Vec::new();
        for (what, keys) in [("PARTITION BY", &n.part_col_idx), ("ORDER BY", &n.ord_col_idx)] {
            if !keys.is_empty() {
                let texts = self.with_child(spot, |this, child| this.key_texts(s, child, keys))?;
                parts.push(format!("{what} {}", texts.join(", ")));
            }
        }
        if n.frame_options & FRAMEOPTION_NONDEFAULT != 0 {
            let place = PlanPlace { plan: spot.node, ancestors: spot.ancestors };
            parts.push(self.texts.frame(s, place, n, self.prefixes())?);
        }
        let name = quote_identifier(s, n.winname.as_deref().unwrap_or_default());
        self.out.string("Window", &format!("{name} AS ({})", parts.join(" ")));
        Ok(())
    }
}
