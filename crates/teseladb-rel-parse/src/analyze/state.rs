//! Translated from parser/parse_node.c and parser/parse_node.h of the reference (see NOTICE). What the analysis of a
//! statement knows at each moment.

use std::rc::Rc;

use teseladb_rel_core::{Oid, Relation, SqlError, SqlResult, SqlState, states};
use teseladb_rel_nodes::hooks::NameHooks;
use teseladb_rel_nodes::pipeline::ParamTypes;
use teseladb_rel_nodes::{
    Alias, Bitmapset, CommonTableExpr, LockingClause, Node, RTEPermissionInfo, RangeTblEntry,
    TargetEntry, Var, VarReturningType, WindowDef,
};

use super::kind::ExprKind;
use super::place;

/// The most columns a table can have.
pub const MAX_COLUMNS: usize = 1600;
/// The most columns the row of a query can have, with those it only uses.
pub const MAX_TARGETS: usize = 1664;

/// A column of an entry of the namespace: the column it is and the one it was written as.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NsColumn {
    /// The entry of the range table; 0 for a dropped column.
    pub varno: i32,
    /// Its number.
    pub attno: i16,
    /// Its type.
    pub type_oid: Oid,
    /// The modifier of its type.
    pub typmod: i32,
    /// Its collation.
    pub collation: Oid,
    /// Whether it is of the old or of the new row.
    pub returning: VarReturningType,
    /// The entry it was written as.
    pub varno_syn: u32,
    /// Its number there.
    pub attno_syn: i16,
    /// Whether `*` leaves it out.
    pub dont_expand: bool,
}

impl NsColumn {
    /// The column as an expression of the query it is in.
    pub fn var(&self) -> Var {
        Var {
            varno: self.varno,
            varattno: self.attno,
            vartype: self.type_oid,
            vartypmod: self.typmod,
            varcollid: self.collation,
            varreturningtype: self.returning,
            varnosyn: self.varno_syn,
            varattnosyn: self.attno_syn,
            location: -1,
            ..Var::default()
        }
    }
}

/// An entry of the range table as the names see it.
#[derive(Clone, Debug, Default)]
pub struct NsItem {
    /// The name of the table and those of its columns.
    pub names: Rc<Alias>,
    /// Its place in the range table, from 1.
    pub rtindex: i32,
    /// Its columns, as many as the names.
    pub columns: Rc<[NsColumn]>,
    /// Whether the name of the table is visible.
    pub rel_visible: bool,
    /// Whether the columns are visible without the name of the table.
    pub cols_visible: bool,
    /// Whether it is visible only from a `LATERAL`.
    pub lateral_only: bool,
    /// If so, whether the type of the join allows it.
    pub lateral_ok: bool,
    /// Whether it is the old or the new row of `RETURNING`.
    pub returning: VarReturningType,
    /// Whether its names are only those `JOIN … USING … AS` gives, and not all of the entry.
    pub partial: bool,
}

/// A function or an operator that gives rows, told from the others of the query by its number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowSource {
    number: u32,
    /// Where it is.
    pub location: i32,
}

/// What is known of one of the queries, one inside another.
#[derive(Clone, Debug)]
pub struct Level {
    /// The range table.
    pub rtable: Vec<RangeTblEntry>,
    /// The privileges its tables need.
    pub permissions: Vec<RTEPermissionInfo>,
    /// For each entry of the range table that is a join, the entries of its two sides.
    pub joins: Vec<Option<(i32, i32)>>,
    /// For each entry of the range table, the outer joins that can make it null.
    pub nulling_rels: Vec<Bitmapset>,
    /// The items of `FROM`.
    pub join_list: Vec<Node>,
    /// The entries whose names can be used.
    pub namespace: Vec<NsItem>,
    /// Whether a `LATERAL` is in analysis, so that the entries before it are visible.
    pub lateral_active: bool,
    /// The queries of `WITH` whose names can be used.
    pub ctes: Vec<CommonTableExpr>,
    /// The names of those that come later.
    pub future_ctes: Vec<String>,
    /// The query of `WITH` this one is, in the list of the query around it.
    pub parent_cte: Option<usize>,
    /// The table an `INSERT`, an `UPDATE`, a `DELETE` or a `MERGE` changes.
    pub target_relation: Option<Rc<Relation>>,
    /// Its entry.
    pub target_item: Option<NsItem>,
    /// The entry of the columns that are grouped by.
    pub grouping_item: Option<NsItem>,
    /// The windows, those of `WINDOW` and those written in a call.
    pub windows: Vec<WindowDef>,
    /// The place of the expression in analysis.
    pub expr_kind: ExprKind,
    /// The number of the next column of the row.
    pub next_resno: i32,
    /// The sources of the assignments to several columns at once.
    pub multiassign: Vec<TargetEntry>,
    /// `FOR UPDATE` and the like, from the statement.
    pub locking: Vec<LockingClause>,
    /// Whether the query around it locks its rows.
    pub locked_from_parent: bool,
    /// Whether the constants without a type in the row become texts.
    pub resolve_unknowns: bool,
    /// Whether it has aggregates.
    pub has_aggs: bool,
    /// Whether it has window functions.
    pub has_windows: bool,
    /// Whether one of the columns of the query gives rows.
    pub has_target_sets: bool,
    /// Whether it has queries inside its expressions.
    pub has_sub_links: bool,
    /// Whether its `WITH` changes data.
    pub has_modifying_cte: bool,
    /// The names of the columns of the queries used as a value, by where they were written.
    pub subquery_names: Vec<(i32, Option<String>)>,
    /// The last function found that gives rows.
    pub last_set: Option<RowSource>,
}

impl Default for Level {
    fn default() -> Level {
        Level {
            rtable: Vec::new(),
            permissions: Vec::new(),
            joins: Vec::new(),
            nulling_rels: Vec::new(),
            join_list: Vec::new(),
            namespace: Vec::new(),
            lateral_active: false,
            ctes: Vec::new(),
            future_ctes: Vec::new(),
            parent_cte: None,
            target_relation: None,
            target_item: None,
            grouping_item: None,
            windows: Vec::new(),
            expr_kind: ExprKind::None,
            next_resno: 1,
            multiassign: Vec::new(),
            locking: Vec::new(),
            locked_from_parent: false,
            resolve_unknowns: true,
            has_aggs: false,
            has_windows: false,
            has_target_sets: false,
            has_sub_links: false,
            has_modifying_cte: false,
            subquery_names: Vec::new(),
            last_set: None,
        }
    }
}

/// The state of the analysis of a statement.
#[derive(Default)]
pub struct ParseState<'a> {
    /// The statement, which gives the errors their position.
    pub text: Option<&'a str>,
    /// The types of its parameters; none when it cannot have any.
    pub params: Option<&'a mut ParamTypes>,
    /// Whose variables it can use.
    pub hooks: Option<Rc<dyn NameHooks>>,
    /// The query in analysis.
    pub top: Level,
    /// Those around it, the nearest last.
    pub outer: Vec<Level>,
}

impl ParseState<'_> {
    /// An error at a place of the statement.
    #[cold]
    pub fn error(&self, code: SqlState, message: impl Into<String>, location: i32) -> SqlError {
        self.at(SqlError::new(code, message), location)
    }

    /// Starts the analysis of a query inside the one in course.
    pub fn enter(&mut self) {
        self.outer.push(std::mem::take(&mut self.top));
    }

    /// Ends the analysis of a query inside another and gives what is known of it.
    pub fn leave(&mut self) -> SqlResult<Level> {
        let around = self.outer.pop();
        let around = around.ok_or_else(|| SqlError::internal("no query is around this one"))?;
        let level = std::mem::replace(&mut self.top, around);
        level.check_size()?;
        Ok(level)
    }

    /// The number for the next column of the row.
    pub fn take_resno(&mut self) -> i16 {
        let number = self.top.next_resno;
        self.top.next_resno += 1;
        // Too many are an error when the query ends.
        i16::try_from(number).unwrap_or(i16::MAX)
    }

    /// The same as `level`, to change it.
    pub fn level_mut(&mut self, up: u32) -> SqlResult<&mut Level> {
        let level = match up {
            0 => Some(&mut self.top),
            _ => self.outer.iter_mut().rev().nth(up as usize - 1),
        };
        level.ok_or_else(|| SqlError::internal("a name is of a query that is not around this one"))
    }

    /// An entry of the range table of one of the queries.
    pub fn entry(&self, varno: i32, up: u32) -> SqlResult<&RangeTblEntry> {
        let found = usize::try_from(varno - 1).ok();
        let found = found.and_then(|n| self.level(up)?.rtable.get(n));
        found.ok_or_else(|| SqlError::internal("a column is of an entry that does not exist"))
    }

    /// Puts an error at a place of the statement, unless it has one already.
    pub fn at(&self, error: SqlError, location: i32) -> SqlError {
        match self.text {
            Some(text) => error.at(text, location),
            None => error,
        }
    }

    /// Puts the error of what was called for a place of the statement at that place.
    pub fn called_at(&self, error: SqlError, location: i32) -> SqlError {
        place(error, self.text, location)
    }

    /// One of the queries: 0 is the innermost, 1 the one around it.
    pub fn level(&self, up: u32) -> Option<&Level> {
        match up {
            0 => Some(&self.top),
            _ => self.outer.iter().rev().nth(up as usize - 1),
        }
    }

    /// Remembers a function that gives rows.
    pub fn found_set(&mut self, location: i32) {
        let number = self.top.last_set.map_or(0, |last| last.number) + 1;
        self.top.last_set = Some(RowSource { number, location });
    }

    /// The entry a column of a row is of.
    pub fn item_of(&self, var: &Var) -> Option<&NsItem> {
        self.level(var.varlevelsup)?
            .namespace
            .iter()
            .find(|i| i.rtindex == var.varno && i.returning == var.varreturningtype)
    }

    /// The columns of an entry, those `*` gives, with their names.
    pub fn columns_of(&self, item: &NsItem, up: u32, location: i32) -> Vec<(String, Var)> {
        let mut found = Vec::with_capacity(item.columns.len());
        for (name, column) in item.names.colnames.iter().zip(item.columns.iter()) {
            let name = name.as_string().unwrap_or_default();
            if column.dont_expand || name.is_empty() {
                continue;
            }
            let var = Var {
                varnullingrels: self.nulling_rels(column.varno, up),
                varlevelsup: up,
                location,
                ..column.var()
            };
            found.push((name.to_owned(), var));
        }
        found
    }

    /// The outer joins that can make an entry null, for its columns.
    pub fn nulling_rels(&self, varno: i32, up: u32) -> Bitmapset {
        let place = usize::try_from(varno - 1).ok();
        self.level(up).and_then(|level| level.nulling_rels.get(place?)).cloned().unwrap_or_default()
    }
}

impl Level {
    /// Fails for a row with too many columns.
    pub fn check_size(&self) -> SqlResult<()> {
        if self.next_resno > MAX_TARGETS as i32 + 1 {
            let message = format!("target lists can have at most {MAX_TARGETS} entries");
            return Err(SqlError::new(states::TOO_MANY_COLUMNS, message));
        }
        Ok(())
    }

    /// An entry of the range table, from 1.
    pub fn entry(&self, varno: i32) -> SqlResult<&RangeTblEntry> {
        let found = usize::try_from(varno - 1).ok().and_then(|n| self.rtable.get(n));
        found.ok_or_else(|| SqlError::internal("a column is of an entry that does not exist"))
    }

    /// The same, to change it.
    pub fn entry_mut(&mut self, varno: i32) -> SqlResult<&mut RangeTblEntry> {
        let found = usize::try_from(varno - 1).ok().and_then(|n| self.rtable.get_mut(n));
        found.ok_or_else(|| SqlError::internal("a column is of an entry that does not exist"))
    }

    /// The privileges an entry needs.
    pub fn permission(&mut self, varno: i32) -> SqlResult<&mut RTEPermissionInfo> {
        let (index, relid) = {
            let entry = self.entry(varno)?;
            (entry.perminfoindex, entry.relid)
        };
        let found = (index as usize).checked_sub(1).and_then(|n| self.permissions.get_mut(n));
        found.filter(|p| p.relid == relid).ok_or_else(|| {
            let message = format!("invalid perminfoindex {index} in RTE with relid {relid}");
            SqlError::internal(message)
        })
    }
}

/// The columns as expressions.
pub fn column_nodes(columns: Vec<(String, Var)>) -> Vec<Node> {
    columns.into_iter().map(|(_, var)| Node::from(var)).collect()
}
