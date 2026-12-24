//! The statements that change the tables of the other server.

use teseladb_rel_core::{Relation, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{Bitmapset, CmdType, DropBehavior, Node};
use teseladb_rel_plan::info::target::entry;
use teseladb_rel_plan::info::{Planner, RelId, RootId};
use teseladb_rel_plan::util::var::pull_varattnos;

use super::expr::Deparser;
use super::select::Statement;
use super::table::{List, column, column_place, relation_name, target_list};

/// The columns that have to come back after a row was changed: all of them when a trigger is waiting for the row, and those
/// that the checks and `RETURNING` use, because the other server can have changed them.
pub fn returned(
    varno: i32,
    has_after_trigger: bool,
    checks: &[Node],
    returning: &[Node],
) -> SqlResult<Bitmapset> {
    let mut used = Bitmapset::new();
    if has_after_trigger {
        used.insert(column_place(0));
    }
    for node in checks.iter().chain(returning) {
        pull_varattnos(node, varno, &mut used)?;
    }
    Ok(used)
}

/// A statement that changes the rows of a table one by one.
pub struct Change<'a> {
    /// The number of the table in the query.
    pub varno: i32,
    /// The table.
    pub table: &'a Relation,
    /// The columns that are written.
    pub columns: &'a [i32],
    /// The columns that come back.
    pub returned: &'a Bitmapset,
}

/// The text of a change of a row.
#[derive(Clone, Debug, Default)]
pub struct RowChange {
    /// The statement.
    pub sql: String,
    /// The numbers of the columns that come back.
    pub retrieved: Vec<i32>,
    /// Where the values of an `INSERT` end.
    pub values_end: usize,
}

fn number(column: i32) -> SqlResult<i16> {
    i16::try_from(column).map_err(|_| SqlError::internal("a column out of range"))
}

/// The parameters of a row: a column that is worked out there has none.
fn values(table: &Relation, columns: &[i32], first: usize) -> SqlResult<String> {
    let mut next = first;
    let mut texts = Vec::with_capacity(columns.len());
    for column in columns {
        let attribute = table.desc.attribute(number(*column)?);
        if attribute.is_some_and(|a| a.generated != 0) {
            texts.push("DEFAULT".to_owned());
            continue;
        }
        texts.push(format!("${next}"));
        next += 1;
    }
    Ok(texts.join(", "))
}

impl Change<'_> {
    fn end(&self, s: &mut Session, mut sql: String, values_end: usize) -> SqlResult<RowChange> {
        let retrieved =
            target_list(s, &mut sql, self.varno, self.table, self.returned, List::Returning)?;
        Ok(RowChange { sql, retrieved, values_end })
    }

    fn column(&self, s: &mut Session, sql: &mut String, of: i32) -> SqlResult<()> {
        column(s, sql, (self.varno, number(of)?), self.table.oid, false)
    }

    /// `deparseInsertSql`.
    pub fn insert(&self, s: &mut Session, does_nothing: bool) -> SqlResult<RowChange> {
        let mut sql = format!("INSERT INTO {}", relation_name(s, self.table)?);
        if self.columns.is_empty() {
            sql.push_str(" DEFAULT VALUES");
        } else {
            for (i, of) in self.columns.iter().enumerate() {
                sql.push_str(if i > 0 { ", " } else { "(" });
                self.column(s, &mut sql, *of)?;
            }
            sql.push_str(&format!(") VALUES ({})", values(self.table, self.columns, 1)?));
        }
        let values_end = sql.len();
        if does_nothing {
            sql.push_str(" ON CONFLICT DO NOTHING");
        }
        self.end(s, sql, values_end)
    }

    /// `deparseUpdateSql`. The first parameter is the row.
    pub fn update(&self, s: &mut Session) -> SqlResult<RowChange> {
        let mut sql = format!("UPDATE {} SET ", relation_name(s, self.table)?);
        let mut next = 2;
        for (i, of) in self.columns.iter().enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            self.column(s, &mut sql, *of)?;
            let attribute = self.table.desc.attribute(number(*of)?);
            if attribute.is_some_and(|a| a.generated != 0) {
                sql.push_str(" = DEFAULT");
            } else {
                sql.push_str(&format!(" = ${next}"));
                next += 1;
            }
        }
        sql.push_str(" WHERE ctid = $1");
        self.end(s, sql, 0)
    }

    /// `deparseDeleteSql`.
    pub fn delete(&self, s: &mut Session) -> SqlResult<RowChange> {
        let sql = format!("DELETE FROM {} WHERE ctid = $1", relation_name(s, self.table)?);
        self.end(s, sql, 0)
    }
}

/// `rebuildInsertSql`: an `INSERT` of a row made into one of `more` rows more, each of `params` parameters.
pub fn rebuild_insert(
    table: &Relation,
    of: &RowChange,
    columns: &[i32],
    params: usize,
    more: usize,
) -> SqlResult<String> {
    let (start, end) = of
        .sql
        .split_at_checked(of.values_end)
        .ok_or_else(|| SqlError::internal("an INSERT without the end of its values"))?;
    let mut sql = start.to_owned();
    for i in 1..=more {
        sql.push_str(&format!(", ({})", values(table, columns, params * i + 1)?));
    }
    sql.push_str(end);
    Ok(sql)
}

/// An `UPDATE` or a `DELETE` that is done there whole.
pub struct Direct<'a> {
    /// Which one.
    pub operation: CmdType,
    /// The number of the table in the query.
    pub varno: i32,
    /// The table.
    pub table: &'a Relation,
    /// The table or the join that has it.
    pub rel: RelId,
    /// The new values, and the columns they are of.
    pub values: Vec<(Node, i32)>,
    /// The conditions.
    pub conditions: Vec<Node>,
    /// What comes back.
    pub returning: Vec<Node>,
}

/// `deparseDirectUpdateSql` and `deparseDirectDeleteSql`.
pub fn direct(p: &mut Planner<'_>, root: RootId, what: Direct<'_>) -> SqlResult<Statement> {
    let is_join = p.st[what.rel].is_join();
    let is_update = what.operation == CmdType::CmdUpdate;
    let name = relation_name(p.s, what.table)?;
    let mut d = Deparser::new(p, root, what.rel, Some(Vec::new()));
    d.put(if is_update { "UPDATE " } else { "DELETE FROM " });
    d.put(&name);
    if is_join {
        d.put(&format!(" r{}", what.varno));
    }
    if is_update {
        d.put(" SET ");
        d.portably(|d| {
            d.list(&what.values, |d, (value, of)| {
                d.column(what.varno, number(*of)?, what.table.oid, false)?;
                d.put(" = ");
                d.expr(value)
            })
        })?;
    }
    let (mut conditions, mut more) = (what.conditions, Vec::new());
    if is_join {
        d.put(if is_update { " FROM " } else { " USING " });
        let (from, of_semijoins) = d.from(what.rel, true, Some(what.varno), &mut conditions)?;
        d.put(&from);
        more = of_semijoins;
    }
    d.filter(&conditions, &more)?;
    let retrieved = if is_join {
        d.explicit_target_list(&what.returning, true)?
    } else {
        let exprs: Vec<Node> = what
            .returning
            .iter()
            .filter_map(|n| entry(n).map_or(Some(n), |e| e.expr.as_ref()).cloned())
            .collect();
        let used = returned(what.varno, false, &[], &exprs)?;
        target_list(d.p.s, &mut d.sql, what.varno, what.table, &used, List::Returning)?
    };
    Ok(Statement { sql: d.sql, retrieved, params: d.params.unwrap_or_default() })
}

/// `deparseTruncateSql`.
pub fn truncate(
    s: &mut Session,
    tables: &[&Relation],
    behavior: DropBehavior,
    restarts: bool,
) -> SqlResult<String> {
    let mut names = Vec::with_capacity(tables.len());
    for table in tables {
        names.push(relation_name(s, table)?);
    }
    let sequences = if restarts { "RESTART" } else { "CONTINUE" };
    let behavior = match behavior {
        DropBehavior::DropRestrict => "RESTRICT",
        DropBehavior::DropCascade => "CASCADE",
    };
    Ok(format!("TRUNCATE {} {sequences} IDENTITY {behavior}", names.join(", ")))
}
