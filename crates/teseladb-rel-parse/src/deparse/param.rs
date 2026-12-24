//! Translated from get_parameter and what it looks for in utils/adt/ruleutils.c of the reference (see NOTICE): the
//! parameters, which in a plan stand for a column of another plan or for what a subquery gives.

use teseladb_rel_core::quote::quote_identifier;
use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{Node, Param, ParamKind, SubLinkType, SubPlan, Var};

use super::writer::{Writer, internal};

/// What a parameter of a plan stands for.
#[derive(Clone, Copy)]
pub(super) enum Referent<'q> {
    /// An argument of a subquery.
    Node(&'q Node),
    /// A column of the outer side of a join.
    Var(&'q Var),
}

fn is_param(node: &Node, param: &Param) -> bool {
    matches!(node, Node::IntItem(n) if *n == param.paramid)
}

/// The place of a parameter among those a subquery gives.
fn among(list: &[Node], param: &Param) -> Option<usize> {
    list.iter().position(|node| is_param(node, param))
}

/// The subquery that runs before a plan and gives a parameter.
fn initial<'q>(plan: &'q Node, param: &Param) -> Option<(&'q SubPlan, usize)> {
    plan.plan()?.init_plan.iter().find_map(|node| match node {
        Node::SubPlan(sub) => Some((&**sub, among(&sub.set_param, param)?)),
        _ => None,
    })
}

/// How a subquery of a plan is called.
pub(super) fn title(sub: &SubPlan) -> String {
    let hashed = if sub.use_hash_table { "hashed " } else { "" };
    let kind = if sub.is_init_plan { "InitPlan" } else { "SubPlan" };
    format!("{hashed}{kind} {}", sub.plan_name.as_deref().unwrap_or_default())
}

impl<'q> Writer<'q, '_> {
    /// `find_param_referent`: the expression a parameter stands for, and the place, among the plans over this one, of the
    /// one where it is.
    pub fn referent(&self, param: &Param) -> SqlResult<Option<(Referent<'q>, usize)>> {
        if param.paramkind != ParamKind::ParamExec {
            return Ok(None);
        }
        let space = self.here()?;
        let Some(place) = &space.place else { return Ok(None) };
        let mut child = place.plan;
        for (number, ancestor) in place.ancestors.iter().enumerate().rev() {
            let ancestor: &'q Node = ancestor;
            let nest = match ancestor {
                Node::NestLoop(nest) => Some(&**nest),
                Node::LookupJoin(join) => Some(&join.nest),
                _ => None,
            };
            if let Some(nest) = nest {
                let inner = nest.join.plan.righttree.as_ref();
                if inner.is_some_and(|inner| std::ptr::eq(inner, child)) {
                    for own in &nest.nest_params {
                        let Node::NestLoopParam(own) = own else { continue };
                        if own.paramno == param.paramid {
                            let var = own.paramval.as_deref();
                            let var =
                                var.ok_or_else(|| SqlError::internal("a parameter is empty"))?;
                            return Ok(Some((Referent::Var(var), number)));
                        }
                    }
                }
            }
            if let Node::SubPlan(sub) = ancestor {
                let own = sub.par_param.iter().zip(&sub.args);
                if let Some((_, arg)) = own.into_iter().find(|(own, _)| is_param(own, param)) {
                    // The argument is of the plan that has the subquery.
                    let over = &place.ancestors[..number];
                    return match over.iter().rposition(|n| !matches!(n, Node::SubPlan(_))) {
                        Some(number) => Ok(Some((Referent::Node(arg), number))),
                        None => internal("SubPlan cannot be outermost ancestor"),
                    };
                }
                continue;
            }
            child = ancestor;
        }
        Ok(None)
    }

    /// `find_param_generator`: the subquery that gives a parameter and which of its columns it is.
    fn generator(&self, param: &Param) -> SqlResult<Option<(&'q SubPlan, usize)>> {
        if param.paramkind != ParamKind::ParamExec {
            return Ok(None);
        }
        let space = self.here()?;
        let Some(place) = &space.place else { return Ok(None) };
        if let Some(found) = initial(place.plan, param) {
            return Ok(Some(found));
        }
        for node in place.plan.plan().map_or(&[][..], |plan| &plan.targetlist) {
            let Node::TargetEntry(target) = node else { continue };
            let Some(Node::SubPlan(sub)) = &target.expr else { continue };
            if sub.sub_link_type == SubLinkType::MultiexprSublink
                && let Some(number) = among(&sub.set_param, param)
            {
                return Ok(Some((sub, number)));
            }
        }
        for ancestor in place.ancestors.iter().rev() {
            let ancestor: &'q Node = ancestor;
            let found = match ancestor {
                Node::SubPlan(sub) => among(&sub.param_ids, param).map(|n| (&**sub, n)),
                plan => initial(plan, param),
            };
            if found.is_some() {
                return Ok(found);
            }
        }
        Ok(None)
    }

    /// `get_parameter`.
    pub fn param(&mut self, param: &Param) -> SqlResult<()> {
        if !self.at.spaces.is_empty() {
            if let Some((node, number)) = self.referent(param)? {
                let space = self.here()?.at_ancestor(number)?;
                let before = std::mem::replace(&mut self.at.prefix, true);
                let bare = match node {
                    Referent::Var(_) => true,
                    Referent::Node(node) => matches!(
                        node,
                        Node::Var(_) | Node::Aggref(_) | Node::GroupingFunc(_) | Node::Param(_)
                    ),
                };
                if !bare {
                    self.put("(");
                }
                let done = self.with_space(0, space, |w| match node {
                    Referent::Node(node) => w.expr(node, false),
                    Referent::Var(var) => w.variable(var, 0, false).map(|_| ()),
                });
                if !bare {
                    self.put(")");
                }
                self.at.prefix = before;
                return done;
            }
            if let Some((sub, number)) = self.generator(param)? {
                let text = format!("({}).col{}", title(sub), number + 1);
                self.put(&text);
                return Ok(());
            }
        }
        if param.paramkind == ParamKind::ParamExtern
            && let Some(name) = self.argument(param)
        {
            self.put(&name);
            return Ok(());
        }
        self.put(&format!("${}", param.paramid));
        Ok(())
    }

    /// The name of an argument of the function whose body this is.
    fn argument(&self, param: &Param) -> Option<String> {
        let arguments = self.at.spaces.first()?.arguments.as_ref()?;
        let place = usize::try_from(param.paramid).ok()?.checked_sub(1)?;
        let name = quote_identifier(self.s, arguments.names.get(place)?.as_deref()?);
        // A column could have the same name.
        if self.at.spaces.iter().any(|space| !space.names.is_empty()) {
            return Some(format!("{}.{name}", quote_identifier(self.s, &arguments.function)));
        }
        Some(name)
    }
}
