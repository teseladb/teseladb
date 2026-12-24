//! Translated from the names of the columns of utils/adt/ruleutils.c of the reference (see NOTICE): a name for each column
//! of each table of a query that says which one it is, also when a table has changed since the query was written.

use std::rc::Rc;

use teseladb_rel_core::{HashSet, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{JoinExpr, Node, Query, RTEKind, RangeTblEntry, VarReturningType};

use super::space::{Name, entry_of, numbered, place_of};
use super::writer::internal;
use crate::analyze::relation::{ACCESS_SHARE, Expansion, entry_columns};
use crate::rewrite::open;

/// From how many columns the names that are taken are kept apart.
const MANY_COLUMNS: usize = 32;

/// `deparse_columns`: the names of the columns of a table.
#[derive(Clone, Debug, Default)]
pub(super) struct Columns {
    /// By their number in the query; those that are dropped have none.
    pub names: Vec<Name>,
    /// Those there are now, in their order, and whether each is new since the query was written.
    pub new_names: Vec<Name>,
    is_new: Vec<bool>,
    /// Whether they are written after the name of the table.
    pub print_aliases: bool,
    /// The names of the `USING` around, which no other column can have.
    parent_using: Vec<Rc<str>>,
    /// In a join, its two sides and the column of each one a column comes from.
    left: i32,
    right: i32,
    left_columns: Vec<i32>,
    right_columns: Vec<i32>,
    /// The names of its `USING`.
    pub using: Vec<Rc<str>>,
    /// The names that are taken, when there are many.
    taken: Option<HashSet<Rc<str>>>,
}

impl Columns {
    fn grow(&mut self, count: usize) {
        if count > self.names.len() {
            self.names.resize(count, None);
        }
    }

    /// Puts a name to a column, numbered from one, if it is one of the table.
    fn set(&mut self, column: i32, name: &Rc<str>) {
        let Some(place) = place_of(column) else { return };
        self.grow(place + 1);
        self.names[place] = Some(name.clone());
    }

    fn keep_taken(&mut self) {
        if self.names.len() < MANY_COLUMNS {
            return;
        }
        let own = self.names.iter().chain(&self.new_names).flatten();
        self.taken = Some(own.chain(&self.parent_using).cloned().collect());
    }

    fn take(&mut self, name: &Rc<str>) {
        if let Some(taken) = &mut self.taken {
            taken.insert(name.clone());
        }
    }

    fn has(&self, name: &str) -> bool {
        match &self.taken {
            Some(taken) => taken.contains(name),
            None => {
                let own = self.names.iter().chain(&self.new_names).flatten();
                own.chain(&self.parent_using).any(|n| **n == *name)
            }
        }
    }
}

struct Namer<'a> {
    rtable: &'a [Node],
    columns: Vec<Columns>,
    /// Whether the names of the `USING` have to be different in the whole query, and those there are.
    unique_using: bool,
    using: Vec<Rc<str>>,
}

/// The names of the columns of the tables of a query.
pub(super) fn columns_of_query(s: &mut Session, query: &Query) -> SqlResult<Vec<Columns>> {
    let mut namer = Namer {
        rtable: &query.rtable,
        columns: vec![Columns::default(); query.rtable.len()],
        unique_using: false,
        using: Vec::new(),
    };
    if let Some(from) = &query.jointree {
        for node in &from.fromlist {
            namer.unique_using = namer.unique_using || namer.has_dangerous_using(node)?;
        }
        for node in &from.fromlist {
            namer.name_using(node, &[])?;
        }
    }
    for rti in 1..=query.rtable.len() as i32 {
        let entry = entry_of(namer.rtable, rti)?;
        if entry.rtekind == RTEKind::RteJoin {
            namer.name_join(rti, entry)?;
        } else {
            namer.name_table(s, rti, entry)?;
        }
    }
    Ok(namer.columns)
}

/// `set_simple_column_names`: those of tables without a query around.
pub(super) fn simple_columns(s: &mut Session, rtable: &[Node]) -> SqlResult<Vec<Columns>> {
    let columns = vec![Columns::default(); rtable.len()];
    let mut namer = Namer { rtable, columns, unique_using: false, using: Vec::new() };
    for rti in 1..=rtable.len() as i32 {
        let entry = entry_of(rtable, rti)?;
        if entry.rtekind != RTEKind::RteJoin {
            namer.name_table(s, rti, entry)?;
        }
    }
    Ok(namer.columns)
}

fn names_of(list: &[Node]) -> impl Iterator<Item = Rc<str>> + '_ {
    list.iter().map(|n| n.as_string().unwrap_or_default().into())
}

/// The name an entry gives to a column, counted from zero.
fn alias_of(entry: &RangeTblEntry, place: usize) -> Name {
    entry.alias.as_ref()?.colnames.get(place)?.as_string().map(Rc::from)
}

fn number(node: &Node) -> SqlResult<i32> {
    match node {
        Node::IntItem(n) => Ok(*n),
        other => internal(format!("unrecognized node type: {}", other.tag())),
    }
}

fn side(node: &Option<Node>) -> SqlResult<(i32, &Node)> {
    match node {
        Some(node @ Node::RangeTblRef(r)) => Ok((r.rtindex, node)),
        Some(node @ Node::JoinExpr(j)) => Ok((j.rtindex, node)),
        Some(other) => internal(format!("unrecognized node type in jointree: {}", other.tag())),
        None => internal("a join lacks a side"),
    }
}

impl Namer<'_> {
    fn of(&mut self, rti: i32) -> SqlResult<&mut Columns> {
        let columns = place_of(rti).and_then(|n| self.columns.get_mut(n));
        columns.ok_or_else(|| SqlError::internal(format!("invalid range table reference {rti}")))
    }

    /// `has_dangerous_join_using`: whether a join without a name has a column that is an expression over its two sides.
    fn has_dangerous_using(&self, node: &Node) -> SqlResult<bool> {
        let join = match node {
            Node::RangeTblRef(_) => return Ok(false),
            Node::FromExpr(from) => {
                for node in &from.fromlist {
                    if self.has_dangerous_using(node)? {
                        return Ok(true);
                    }
                }
                return Ok(false);
            }
            Node::JoinExpr(join) => join,
            other => return internal(format!("unrecognized node type: {}", other.tag())),
        };
        if join.alias.is_none() && !join.using_clause.is_empty() {
            let entry = entry_of(self.rtable, join.rtindex)?;
            let merged = usize::try_from(entry.joinmergedcols).unwrap_or(0);
            if entry.joinaliasvars.iter().take(merged).any(|v| !matches!(v, Node::Var(_))) {
                return Ok(true);
            }
        }
        let (_, left) = side(&join.larg)?;
        let (_, right) = side(&join.rarg)?;
        Ok(self.has_dangerous_using(left)? || self.has_dangerous_using(right)?)
    }

    /// `set_using_names`: the names of the columns of each `USING`, which its two sides have to have.
    fn name_using(&mut self, node: &Node, around: &[Rc<str>]) -> SqlResult<()> {
        let join = match node {
            Node::RangeTblRef(_) => return Ok(()),
            Node::FromExpr(from) => {
                for node in &from.fromlist {
                    self.name_using(node, around)?;
                }
                return Ok(());
            }
            Node::JoinExpr(join) => join,
            other => return internal(format!("unrecognized node type: {}", other.tag())),
        };
        let entry = entry_of(self.rtable, join.rtindex)?;
        let mut own = std::mem::take(self.of(join.rtindex)?);
        identify(join, entry, &mut own)?;
        if entry.alias.is_none() {
            // A join without a name has the names of its two sides.
            for (place, name) in own.names.iter().enumerate() {
                if let Some(name) = name {
                    self.push_down(&own, place, name)?;
                }
            }
        }
        let mut around = around.to_vec();
        own.grow(join.using_clause.len());
        for (place, written) in names_of(&join.using_clause).enumerate() {
            let name = match &own.names[place] {
                Some(name) => name.clone(),
                None => {
                    let asked = alias_of(entry, place).unwrap_or(written);
                    let name = self.unique(&asked, &own);
                    if self.unique_using {
                        self.using.push(name.clone());
                    }
                    own.names[place] = Some(name.clone());
                    name
                }
            };
            own.using.push(name.clone());
            around.push(name.clone());
            self.push_down(&own, place, &name)?;
        }
        let (left, right) = (own.left, own.right);
        *self.of(join.rtindex)? = own;
        self.of(left)?.parent_using.clone_from(&around);
        self.of(right)?.parent_using.clone_from(&around);
        self.name_using(side(&join.larg)?.1, &around)?;
        self.name_using(side(&join.rarg)?.1, &around)
    }

    /// Gives the name of a column of a join to those it comes from.
    fn push_down(&mut self, join: &Columns, place: usize, name: &Rc<str>) -> SqlResult<()> {
        let from = |list: &[i32]| list.get(place).copied().unwrap_or(0);
        self.of(join.left)?.set(from(&join.left_columns), name);
        self.of(join.right)?.set(from(&join.right_columns), name);
        Ok(())
    }

    /// `make_colname_unique`.
    fn unique(&self, name: &Rc<str>, columns: &Columns) -> Rc<str> {
        let taken = |name: &str| columns.has(name) || self.using.iter().any(|n| **n == *name);
        if !taken(name) {
            return name.clone();
        }
        let mut count = 1;
        loop {
            let other = numbered(name, count);
            if !taken(&other) {
                return other.into();
            }
            count += 1;
        }
    }

    /// `set_relation_column_names`: the names of what is not a join.
    fn name_table(&mut self, s: &mut Session, rti: i32, entry: &RangeTblEntry) -> SqlResult<()> {
        let real = real_names(s, entry)?;
        let mut own = std::mem::take(self.of(rti)?);
        own.grow(real.len());
        own.keep_taken();
        let old = entry.eref.as_ref().map_or(0, |e| e.colnames.len());
        let mut changed = false;
        let (mut new_names, mut is_new) = (Vec::new(), Vec::new());
        for (place, real) in real.iter().enumerate() {
            // Those that are dropped have no name.
            let Some(real) = real else { continue };
            let name = match &own.names[place] {
                Some(name) => name.clone(),
                None => {
                    let asked = alias_of(entry, place).unwrap_or_else(|| real.clone());
                    let name = self.unique(&asked, &own);
                    own.names[place] = Some(name.clone());
                    own.take(&name);
                    name
                }
            };
            changed |= name != *real;
            new_names.push(Some(name));
            is_new.push(place >= old);
        }
        own.taken = None;
        own.new_names = new_names;
        own.is_new = is_new;
        own.print_aliases = match entry.rtekind {
            RTEKind::RteRelation => changed,
            RTEKind::RteFunction => true,
            RTEKind::RteTablefunc => false,
            _ => entry.alias.as_ref().is_some_and(|a| !a.colnames.is_empty()) || changed,
        };
        *self.of(rti)? = own;
        Ok(())
    }

    /// `set_join_column_names`. The two sides, which go before in the list, have their names already.
    fn name_join(&mut self, rti: i32, entry: &RangeTblEntry) -> SqlResult<()> {
        let mut own = std::mem::take(self.of(rti)?);
        let left = std::mem::take(self.of(own.left)?);
        let right = std::mem::take(self.of(own.right)?);
        let old = entry.eref.as_ref().map_or(0, |e| e.colnames.len());
        own.grow(old);
        own.keep_taken();
        let mut changed = false;
        for place in own.using.len()..old {
            let from = |list: &[i32], of: &Columns| {
                let place = list.get(place).copied().and_then(place_of)?;
                Some(of.names.get(place).cloned().flatten())
            };
            let real = from(&own.left_columns, &left)
                .or_else(|| from(&own.right_columns, &right))
                .unwrap_or_else(|| {
                    let names = entry.eref.as_ref().map_or(&[][..], |e| &e.colnames);
                    names.get(place).and_then(|n| n.as_string().map(Rc::from))
                });
            let Some(real) = real else {
                own.names[place] = None;
                continue;
            };
            if entry.alias.is_none() {
                own.names[place] = Some(real.clone());
                own.take(&real);
                continue;
            }
            let name = match &own.names[place] {
                Some(name) => name.clone(),
                None => {
                    let asked = alias_of(entry, place).unwrap_or_else(|| real.clone());
                    let name = self.unique(&asked, &own);
                    own.names[place] = Some(name.clone());
                    own.take(&name);
                    name
                }
            };
            changed |= name != real;
        }
        // First the columns that come from both sides.
        let mut next = 0;
        while next < old && own.left_columns[next] != 0 && own.right_columns[next] != 0 {
            own.new_names.push(own.names[next].clone());
            own.is_new.push(false);
            next += 1;
        }
        let merged = next;
        let named = entry.alias.is_some();
        let of_left = own.left_columns[..merged].to_vec();
        let of_right = own.right_columns[..merged].to_vec();
        self.name_side(&mut own, &left, (&of_left, named), (&mut next, &mut changed));
        self.name_side(&mut own, &right, (&of_right, named), (&mut next, &mut changed));
        own.taken = None;
        own.print_aliases = named && changed;
        let (l, r) = (own.left, own.right);
        *self.of(l)? = left;
        *self.of(r)? = right;
        *self.of(rti)? = own;
        Ok(())
    }

    /// The columns a side of a join has now, but those that are already there because they come from both.
    fn name_side(
        &self,
        own: &mut Columns,
        side: &Columns,
        (merged, named): (&[i32], bool),
        (next, changed): (&mut usize, &mut bool),
    ) {
        let mut column = 0;
        for (child, is_new) in side.new_names.iter().zip(&side.is_new) {
            if *is_new {
                let Some(child) = child else { continue };
                let name = if named { self.unique(child, own) } else { child.clone() };
                *changed |= name != *child;
                own.take(&name);
                own.new_names.push(Some(name));
            } else {
                while side.names.get(column).is_some_and(Option::is_none) {
                    column += 1;
                }
                column += 1;
                if merged.iter().any(|n| place_of(*n) == Some(column - 1)) {
                    continue;
                }
                while own.names.get(*next).is_some_and(Option::is_none) {
                    *next += 1;
                }
                let name = own.names.get(*next).cloned().flatten();
                own.new_names.push(name);
                *next += 1;
            }
            own.is_new.push(*is_new);
        }
    }
}

/// `identify_join_columns`: where the columns of a join come from.
fn identify(join: &JoinExpr, entry: &RangeTblEntry, own: &mut Columns) -> SqlResult<()> {
    own.left = side(&join.larg)?.0;
    own.right = side(&join.rarg)?.0;
    let merged = usize::try_from(entry.joinmergedcols).unwrap_or(0);
    let left = entry.joinleftcols.iter().map(number).collect::<SqlResult<Vec<_>>>()?;
    let right = entry.joinrightcols.iter().map(number).collect::<SqlResult<Vec<_>>>()?;
    let count = entry.joinaliasvars.len();
    if merged > left.len() || merged > right.len() || left.len() + right.len() - merged != count {
        return internal("the columns of a join are not those of its two sides");
    }
    own.right_columns = right[..merged].to_vec();
    own.right_columns.resize(left.len(), 0);
    own.right_columns.extend(&right[merged..]);
    own.left_columns = left;
    own.left_columns.resize(count, 0);
    Ok(())
}

/// The names a table has now, with none for the columns that are dropped.
fn real_names(s: &mut Session, entry: &RangeTblEntry) -> SqlResult<Vec<Name>> {
    if entry.rtekind == RTEKind::RteRelation {
        let table = open(s, entry.relid, ACCESS_SHARE)?;
        let name = |a: &teseladb_rel_core::Attribute| (!a.dropped).then(|| Rc::from(&*a.name));
        return Ok(table.desc.attributes.iter().map(name).collect());
    }
    let names: Vec<Rc<str>> =
        if entry.rtekind == RTEKind::RteFunction && !entry.functions.is_empty() {
            // The type of what a function gives can have changed.
            let how = Expansion {
                rtindex: 1,
                up: 0,
                returning: VarReturningType::VarReturningDefault,
                location: -1,
                dropped: true,
            };
            entry_columns(s, entry, how)?.into_iter().map(|(name, _)| name.into()).collect()
        } else {
            entry.eref.iter().flat_map(|e| names_of(&e.colnames)).collect()
        };
    // An empty name is that of a dropped column.
    Ok(names.into_iter().map(|name| (!name.is_empty()).then_some(name)).collect())
}
