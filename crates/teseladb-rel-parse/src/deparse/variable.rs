//! Translated from get_variable and resolve_special_varno of utils/adt/ruleutils.c of the reference (see NOTICE): the
//! columns.

use std::rc::Rc;

use teseladb_rel_core::quote::quote_identifier;
use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{
    INDEX_VAR, INNER_VAR, Node, OUTER_VAR, RTEKind, RangeTblEntry, Var, VarReturningType,
};

use super::plan::column;
use super::space::Space;
use super::writer::{Writer, internal, part};
use crate::analyze::relation::attribute_name;

/// What to write when the node a column stands for is found.
pub(super) type Found<'a, 'q, 's> =
    &'a mut dyn FnMut(&mut Writer<'q, 's>, &'q Node) -> SqlResult<()>;

/// The table and the column of a variable: as they were written, when it is not of a plan.
pub(super) fn written_place(var: &Var, space: &Space<'_>) -> (i32, i16) {
    match i32::try_from(var.varnosyn) {
        Ok(table) if table > 0 && space.place.is_none() => (table, var.varattnosyn),
        _ => (var.varno, var.varattno),
    }
}

pub(super) fn name_of_entry(entry: &RangeTblEntry) -> &str {
    entry.eref.as_ref().and_then(|e| e.aliasname.as_deref()).unwrap_or_default()
}

/// The parent of a table that is shown in its place, and the column of it.
fn parent_of(space: &Space<'_>, mut table: i32, mut number: i16) -> SqlResult<Option<(i32, i16)>> {
    let info = |table: i32| {
        let place = usize::try_from(table).ok()?;
        space.append_rels.get(place).copied().flatten()
    };
    let mut found = false;
    let mut next = info(table);
    while let Some(child) = next {
        let parent = i32::try_from(child.parent_relid).unwrap_or(0);
        if space.entry(parent)?.rtekind != RTEKind::RteRelation {
            break;
        }
        found = false;
        if number > 0 {
            if i32::from(number) > child.num_child_cols {
                break;
            }
            number = child.parent_colnos.get(number as usize - 1).copied().unwrap_or(0);
            if number == 0 {
                break;
            }
        }
        table = parent;
        found = true;
        next = info(table);
    }
    Ok(found.then_some((table, number)))
}

impl<'q, 's> Writer<'q, 's> {
    /// The query of a variable, which is `up` queries out of the one it says.
    pub fn space_of(&self, var: &Var, up: u32) -> SqlResult<(usize, Rc<Space<'q>>)> {
        let level = (var.varlevelsup + up) as usize;
        match self.space(level) {
            Some(space) => Ok((level, space.clone())),
            None => internal(format!("bogus varlevelsup: {} offset {up}", var.varlevelsup)),
        }
    }

    /// `get_variable`: a column, and its name when it has one. Alone in a list, a whole row says its type.
    pub fn variable(&mut self, v: &'q Var, up: u32, alone: bool) -> SqlResult<Option<Rc<str>>> {
        let (level, space) = self.space_of(v, up)?;
        let (mut table, mut number) = written_place(v, &space);
        if table < 1 || table as usize > space.rtable.len() {
            self.resolve_var(v, &mut |w, node| w.special(node))?;
            return Ok(None);
        }
        if !self.at.append_parents.is_empty()
            && !space.append_rels.is_empty()
            && let Some((parent, column)) = parent_of(&space, table, number)?
            && self.at.append_parents.contains(parent as usize)
        {
            (table, number) = (parent, column);
        }
        let entry = space.entry(table)?;
        let table_name: Option<Rc<str>> = match v.varreturningtype {
            VarReturningType::VarReturningOld => space.old_alias.map(Rc::from),
            VarReturningType::VarReturningNew => space.new_alias.map(Rc::from),
            VarReturningType::VarReturningDefault => space.name(table),
        };
        let known = entry.eref.as_ref().map_or(0, |e| e.colnames.len());
        let has_plan = matches!(entry.rtekind, RTEKind::RteSubquery | RTEKind::RteCte);
        let inner = space.place.as_ref().filter(|place| place.inner.is_some());
        if let Some(place) = inner.filter(|_| has_plan && number > 0 && number as usize > known) {
            // A column that the planner added to a subquery has no name there: what it is of.
            let Some(target) = column(place.inner_list, number) else {
                let of = name_of_entry(entry);
                return internal(format!("invalid attnum {number} for relation \"{of}\""));
            };
            let node = part(&target.expr)?;
            let child = space.at_child(place.inner)?;
            self.with_space(level, child, |w| w.special(node))?;
            return Ok(None);
        }
        if entry.rtekind == RTEKind::RteJoin && entry.alias.is_none() {
            if entry.joinaliasvars.is_empty() {
                return internal("cannot decompile join alias var in plan tree");
            }
            if number > 0 {
                // A join without a name: the column is of the table it comes from.
                if let Some(Node::Var(real)) = entry.joinaliasvars.get(number as usize - 1) {
                    return self.variable(real, v.varlevelsup + up, alone);
                }
            }
        }
        let name: Option<Rc<str>> = match number {
            0 => None,
            1.. => match space.columns(table)?.names.get(number as usize - 1) {
                Some(name) => Some(name.clone().unwrap_or_else(|| "?dropped?column?".into())),
                None => {
                    let of = name_of_entry(entry);
                    return internal(format!("invalid attnum {number} for relation \"{of}\""));
                }
            },
            _ => Some(attribute_name(self.s, entry, number)?.into()),
        };
        let mut prefix = self.at.prefix
            || name.is_none()
            || v.varreturningtype != VarReturningType::VarReturningDefault;
        if self.at.in_order_by && !self.at.in_group_by && !prefix {
            prefix = self.clashes(v, name.as_deref().unwrap_or_default());
        }
        if let Some(table_name) = table_name.filter(|_| prefix) {
            let quoted = quote_identifier(self.s, &table_name);
            self.put(&quoted);
            self.put(".");
        }
        match &name {
            Some(name) => {
                let quoted = quote_identifier(self.s, name);
                self.put(&quoted);
            }
            None => {
                self.put("*");
                if alone {
                    self.type_label(v.vartype, v.vartypmod)?;
                }
            }
        }
        Ok(name)
    }

    /// Whether a column of the result that is something else has this name: in an `ORDER BY` it would be taken for it.
    fn clashes(&self, var: &Var, name: &str) -> bool {
        let shown = self.at.targets.iter().filter_map(|node| match node {
            Node::TargetEntry(entry) if !entry.resjunk => Some(entry),
            _ => None,
        });
        shown.enumerate().any(|(place, entry)| {
            let named = self.at.result.as_ref().and_then(|desc| desc.attributes.get(place));
            let own = named.map(|a| &*a.name).or(entry.resname.as_deref());
            own == Some(name) && !matches!(&entry.expr, Some(Node::Var(v)) if **v == *var)
        })
    }

    /// `get_special_variable`: what a column stands for, between parentheses when it is not another column.
    fn special(&mut self, node: &'q Node) -> SqlResult<()> {
        let bare = matches!(node, Node::Var(_));
        if !bare {
            self.put("(");
        }
        self.expr(node, true)?;
        if !bare {
            self.put(")");
        }
        Ok(())
    }

    /// `resolve_special_varno`: goes down the plans to what a column stands for, and writes it there.
    pub fn resolve(&mut self, node: &'q Node, found: Found<'_, 'q, 's>) -> SqlResult<()> {
        self.s.check_stack()?;
        match node {
            Node::Var(var) if var.varno < 1 => self.resolve_var(var, found),
            node => found(self, node),
        }
    }

    /// The same from a column that is of one of the lists of a plan.
    fn resolve_var(&mut self, var: &'q Var, found: Found<'_, 'q, 's>) -> SqlResult<()> {
        let level = var.varlevelsup as usize;
        let space = match self.space(level) {
            Some(space) => space.clone(),
            None => return internal(format!("bogus varlevelsup: {level} offset 0")),
        };
        let of = |list: &'q [Node], which: &str| {
            let target = column(list, var.varattno).ok_or_else(|| {
                let message = format!("bogus varattno for {which} var: {}", var.varattno);
                SqlError::internal(message)
            })?;
            part(&target.expr)
        };
        if let Some(place) = &space.place {
            if var.varno == OUTER_VAR && !place.outer_list.is_empty() {
                let node = of(place.outer_list, "OUTER_VAR")?;
                let parents = match place.plan {
                    Node::Append(append) => Some(&append.apprelids),
                    Node::MergeAppend(append) => Some(&append.apprelids),
                    _ => None,
                };
                let all = match parents {
                    Some(more) => self.at.append_parents.union(more),
                    None => self.at.append_parents.clone(),
                };
                let before = std::mem::replace(&mut self.at.append_parents, all);
                let child = space.at_child(place.outer)?;
                let done = self.with_space(level, child, |w| w.resolve(node, found));
                self.at.append_parents = before;
                return done;
            }
            if var.varno == INNER_VAR && !place.inner_list.is_empty() {
                let node = of(place.inner_list, "INNER_VAR")?;
                let child = space.at_child(place.inner)?;
                return self.with_space(level, child, |w| w.resolve(node, found));
            }
            if var.varno == INDEX_VAR && !place.index_list.is_empty() {
                let node = of(place.index_list, "INDEX_VAR")?;
                return self.resolve(node, found);
            }
        }
        internal(format!("bogus varno: {}", var.varno))
    }
}
