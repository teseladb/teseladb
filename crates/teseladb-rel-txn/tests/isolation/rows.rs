//! A small executor for statements over one table: it reads by the primary key or the whole table, and does with the rows
//! that others change what the executor of the reference does.

use teseladb_rel_core::functions::*;
use teseladb_rel_core::ids::pg_type::{INT4OID, INT8OID, TEXTOID};
use teseladb_rel_core::services::{
    Direction, Isolation, RowLock, ScanKey, ScanSpec, StoredRow, WaitPolicy, WriteOutcome,
};
use teseladb_rel_core::{Datum, Oid, Row, SqlError, SqlResult, states};
use teseladb_rel_nodes::*;
use teseladb_rel_testkit::isolation::Answer;

use super::talk::{LOCKS_ROWS, READS, Talker, WRITES, name_of, unsupported};

/// A table.
#[derive(Clone, Debug, Default)]
pub struct Table {
    pub name: String,
    pub oid: Oid,
    pub columns: Vec<(String, Oid)>,
    pub key: Vec<String>,
    /// The columns that refer to the key of another table.
    pub refers: Vec<(usize, String)>,
    /// The column that is numbered.
    pub serial: Option<usize>,
}

impl Table {
    pub fn column(&self, name: &str) -> SqlResult<usize> {
        let absent = || {
            let message = format!("column \"{name}\" does not exist");
            SqlError::new(states::UNDEFINED_COLUMN, message)
        };
        self.columns.iter().position(|(c, _)| c == name).ok_or_else(absent)
    }
}

/// What a `CREATE TABLE` makes.
pub fn table_of(c: &CreateStmt) -> SqlResult<Table> {
    let name = c.relation.as_ref().and_then(|r| r.relname.clone()).unwrap_or_default();
    let mut table = Table { name, ..Table::default() };
    let mut keys = Vec::new();
    for element in &c.table_elts {
        match element {
            Node::ColumnDef(d) => {
                let kind = d.type_name.as_ref().and_then(|t| t.names.last()).map_or("", name_of);
                if kind == "serial" {
                    table.serial = Some(table.columns.len());
                }
                let kind = match kind {
                    "int4" | "serial" => INT4OID,
                    "int8" | "numeric" => INT8OID,
                    _ => TEXTOID,
                };
                let name = d.colname.clone().unwrap_or_default();
                for constraint in &d.constraints {
                    let Node::Constraint(c) = constraint else { return Err(unsupported(element)) };
                    match c.contype {
                        ConstrType::ConstrPrimary => keys.push(name.clone()),
                        ConstrType::ConstrForeign => {
                            let other = c.pktable.as_ref().and_then(|r| r.relname.clone());
                            table.refers.push((table.columns.len(), other.unwrap_or_default()));
                        }
                        _ => {}
                    }
                }
                table.columns.push((name, kind));
            }
            Node::Constraint(c) if c.contype == ConstrType::ConstrPrimary => {
                keys.extend(c.keys.iter().map(|k| name_of(k).to_owned()));
            }
            _ => return Err(unsupported(element)),
        }
    }
    table.key = keys;
    Ok(table)
}

/// A value of an expression.
#[derive(Clone, Debug, Default, PartialEq, PartialOrd)]
pub enum Value {
    #[default]
    Null,
    Int(i64),
    Text(String),
    Bool(bool),
}

impl Value {
    pub fn text(&self) -> Option<String> {
        Some(match self {
            Value::Null => return None,
            Value::Int(n) => n.to_string(),
            Value::Text(t) => t.clone(),
            Value::Bool(b) => if *b { "t" } else { "f" }.to_owned(),
        })
    }

    fn int(&self) -> SqlResult<i64> {
        match self {
            Value::Int(n) => Ok(*n),
            Value::Text(t) => t.parse().map_err(|_| unsupported(self)),
            _ => Err(unsupported(self)),
        }
    }

    fn datum(&self, kind: Oid) -> SqlResult<Option<Datum>> {
        Ok(match self {
            Value::Null => None,
            _ if kind == INT4OID => {
                Some(Datum::Int4(i32::try_from(self.int()?).map_err(|_| unsupported(self))?))
            }
            _ if kind == INT8OID => Some(Datum::Int8(self.int()?)),
            value => value.text().map(Datum::text),
        })
    }

    fn of(datum: Option<&Datum>) -> SqlResult<Value> {
        Ok(match datum {
            None => Value::Null,
            Some(Datum::Int4(n)) => Value::Int((*n).into()),
            Some(Datum::Int8(n)) => Value::Int(*n),
            Some(Datum::Bool(b)) => Value::Bool(*b),
            Some(d) => Value::Text(d.as_str()?.to_owned()),
        })
    }
}

/// The row an expression reads.
pub type Bound<'a> = Option<(&'a Table, &'a Row)>;

/// The functions with one argument of eight bytes, or none.
const FUNCTIONS: [(&str, Oid); 9] = [
    ("pg_advisory_lock", F_PG_ADVISORY_LOCK_INT8),
    ("pg_advisory_lock_shared", F_PG_ADVISORY_LOCK_SHARED_INT8),
    ("pg_advisory_unlock", F_PG_ADVISORY_UNLOCK_INT8),
    ("pg_advisory_unlock_shared", F_PG_ADVISORY_UNLOCK_SHARED_INT8),
    ("pg_advisory_unlock_all", F_PG_ADVISORY_UNLOCK_ALL),
    ("pg_advisory_xact_lock", F_PG_ADVISORY_XACT_LOCK_INT8),
    ("pg_advisory_xact_lock_shared", F_PG_ADVISORY_XACT_LOCK_SHARED_INT8),
    ("pg_try_advisory_lock", F_PG_TRY_ADVISORY_LOCK_INT8),
    ("pg_try_advisory_xact_lock", F_PG_TRY_ADVISORY_XACT_LOCK_INT8),
];

fn is_aggregate(node: &Node) -> bool {
    match node {
        Node::FuncCall(f) => {
            matches!(f.funcname.last().map(name_of), Some("sum" | "count" | "max"))
        }
        Node::CoalesceExpr(c) => c.args.iter().any(is_aggregate),
        Node::A_Expr(e) => e.lexpr.iter().chain(&e.rexpr).any(is_aggregate),
        _ => false,
    }
}

fn constant(value: &Value) -> Node {
    let val = match value {
        Value::Int(n) => Node::Float(n.to_string()),
        value => Node::String(value.text().unwrap_or_default()),
    };
    Node::A_Const(Box::new(A_Const { val, isnull: *value == Value::Null, location: 0 }))
}

fn named(target: &ResTarget) -> String {
    let own = match &target.val {
        Some(Node::ColumnRef(c)) => c.fields.last().map(name_of),
        Some(Node::FuncCall(f)) => f.funcname.last().map(name_of),
        Some(Node::CoalesceExpr(_)) => Some("coalesce"),
        _ => None,
    };
    target.name.clone().unwrap_or_else(|| own.unwrap_or("?column?").to_owned())
}

impl Talker {
    pub fn value(&mut self, node: &Node, row: Bound<'_>) -> SqlResult<Value> {
        Ok(match node {
            Node::A_Const(c) if c.isnull => Value::Null,
            Node::A_Const(c) => match &c.val {
                Node::Integer(n) => Value::Int((*n).into()),
                Node::Float(n) => {
                    let whole = n.trim_end_matches('0').trim_end_matches('.');
                    Value::Int(whole.parse().map_err(|_| unsupported(node))?)
                }
                Node::Boolean(b) => Value::Bool(*b),
                Node::String(t) => Value::Text(t.clone()),
                _ => return Err(unsupported(node)),
            },
            Node::TypeCast(c) => self.value(c.arg.as_ref().expect("a value"), row)?,
            Node::ColumnRef(c) => {
                let (table, row) = row.ok_or_else(|| unsupported(node))?;
                let at = table.column(c.fields.last().map_or("", name_of))?;
                Value::of(row.0[at].as_ref())?
            }
            Node::NullTest(t) => {
                let value = self.value(t.arg.as_ref().expect("a value"), row)?;
                Value::Bool((value == Value::Null) == (t.nulltesttype == NullTestType::IsNull))
            }
            Node::BoolExpr(b) => {
                let stop = match b.boolop {
                    BoolExprType::AndExpr => Value::Bool(false),
                    BoolExprType::OrExpr => Value::Bool(true),
                    BoolExprType::NotExpr => {
                        let value = self.value(&b.args[0], row)?;
                        return Ok(Value::Bool(value == Value::Bool(false)));
                    }
                };
                for arg in &b.args {
                    if self.value(arg, row)? == stop {
                        return Ok(stop);
                    }
                }
                Value::Bool(stop == Value::Bool(false))
            }
            Node::SubLink(l) => {
                let Some(select) = &l.subselect else { return Err(unsupported(node)) };
                let Answer::Rows(_, rows) = self.rows(select)? else {
                    return Err(unsupported(node));
                };
                match rows.first().and_then(|r| r[0].clone()) {
                    None => Value::Null,
                    Some(text) => text.parse().map_or(Value::Text(text), Value::Int),
                }
            }
            Node::FuncCall(f) => {
                let name = f.funcname.last().map_or("", name_of);
                let args = f.args.iter().map(|a| self.value(a, row));
                let args = args.collect::<SqlResult<Vec<_>>>()?;
                match name {
                    "lower" => Value::Text(args[0].text().unwrap_or_default().to_ascii_lowercase()),
                    "current_setting" => {
                        let name = args[0].text().unwrap_or_default();
                        let value = self.kit.session.guc.get(&name).unwrap_or("read committed");
                        Value::Text(value.to_owned())
                    }
                    _ => {
                        let known = FUNCTIONS.iter().find(|(n, _)| *n == name);
                        let (_, function) = known.ok_or_else(|| unsupported(node))?;
                        let args = args.iter().map(|a| a.datum(INT8OID));
                        let args = args.collect::<SqlResult<Vec<_>>>()?;
                        match self.s().call(*function, Oid::INVALID, &args)? {
                            Some(value @ Datum::Bool(_)) => Value::of(Some(&value))?,
                            // `void` is written as nothing.
                            _ => Value::Text(String::new()),
                        }
                    }
                }
            }
            Node::A_Expr(e) => return self.operator(e, row),
            Node::CoalesceExpr(c) => {
                for arg in &c.args {
                    let value = self.value(arg, row)?;
                    if value != Value::Null {
                        return Ok(value);
                    }
                }
                Value::Null
            }
            _ => return Err(unsupported(node)),
        })
    }

    /// A value for a column, the next number of the table for `DEFAULT`.
    fn value_or_next(&mut self, table: &Table, node: &Node, row: Bound<'_>) -> SqlResult<Value> {
        match (node, table.serial) {
            (Node::SetToDefault(_), Some(_)) => Ok(Value::Int(self.next_number(&table.name))),
            _ => self.value(node, row),
        }
    }

    fn operator(&mut self, e: &A_Expr, row: Bound<'_>) -> SqlResult<Value> {
        let left = self.value(e.lexpr.as_ref().expect("a left side"), row)?;
        let right = e.rexpr.as_ref().expect("a right side");
        if e.kind == A_Expr_Kind::AexprIn {
            let Node::List(list) = right else { return Err(unsupported(e)) };
            let found = list.iter().map(|n| Ok(self.value(n, row)? == left));
            return Ok(Value::Bool(found.collect::<SqlResult<Vec<_>>>()?.contains(&true)));
        }
        let right = self.value(right, row)?;
        if left == Value::Null || right == Value::Null {
            return Ok(Value::Null);
        }
        Ok(match e.name.last().map_or("", name_of) {
            "=" => Value::Bool(left == right),
            "<>" => Value::Bool(left != right),
            "<" => Value::Bool(left < right),
            ">" => Value::Bool(left > right),
            "<=" => Value::Bool(left <= right),
            ">=" => Value::Bool(left >= right),
            "+" => Value::Int(left.int()? + right.int()?),
            "-" => Value::Int(left.int()? - right.int()?),
            "%" => Value::Int(left.int()? % right.int()?),
            "||" => {
                Value::Text(left.text().unwrap_or_default() + &right.text().unwrap_or_default())
            }
            _ => return Err(unsupported(e)),
        })
    }

    fn holds(&mut self, condition: Option<&Node>, table: &Table, row: &Row) -> SqlResult<bool> {
        match condition {
            None => Ok(true),
            Some(c) => Ok(self.value(c, Some((table, row)))? == Value::Bool(true)),
        }
    }

    /// Reads by the primary key when the condition gives it, and the whole table when not.
    fn path(&mut self, table: &Table, condition: Option<&Node>) -> SqlResult<ScanSpec> {
        let parts = match condition {
            None => return Ok(ScanSpec::default()),
            Some(Node::BoolExpr(b)) if b.boolop == BoolExprType::AndExpr => &b.args[..],
            Some(one) => std::slice::from_ref(one),
        };
        for part in parts {
            let Node::A_Expr(e) = part else { continue };
            let (Some(Node::ColumnRef(c)), Some(value @ Node::A_Const(_))) = (&e.lexpr, &e.rexpr)
            else {
                continue;
            };
            let name = c.fields.last().map_or("", name_of);
            if e.kind != A_Expr_Kind::AexprOp
                || e.name.last().map(name_of) != Some("=")
                || table.key != [name]
            {
                continue;
            }
            let kind = table.columns[table.column(name)?].1;
            let key = ScanKey {
                column: 1,
                strategy: 3,
                subtype: kind,
                collation: Oid::INVALID,
                function: Oid::INVALID,
                argument: self.value(value, None)?.datum(kind)?,
                any_of: false,
            };
            let index = self.rel(table.oid)?.indexes.first().copied();
            return Ok(ScanSpec { index, keys: vec![key], ..ScanSpec::default() });
        }
        Ok(ScanSpec::default())
    }

    /// Runs something with each row that holds a condition, until it says that it is enough.
    fn each(
        &mut self,
        table: &Table,
        condition: Option<&Node>,
        mut then: impl FnMut(&mut Talker, StoredRow) -> SqlResult<bool>,
    ) -> SqlResult<()> {
        let spec = self.path(table, condition)?;
        let rel = self.rel(table.oid)?;
        let store = self.s().store();
        let mut scan = store.scan(self.s(), &rel, spec)?;
        while let Some(row) = scan.next(self.s(), Direction::Forward)? {
            if self.holds(condition, table, &row.row)? && !then(self, row)? {
                break;
            }
        }
        Ok(())
    }

    /// The row as another transaction left it, if it still holds the condition. With a snapshot of the whole transaction it
    /// is an error.
    fn again(
        &mut self,
        table: &Table,
        condition: Option<&Node>,
        outcome: WriteOutcome,
        deleted: &str,
    ) -> SqlResult<Option<StoredRow>> {
        let (moved, how) = match outcome {
            WriteOutcome::Updated(id) => (Some(id), "update"),
            WriteOutcome::Deleted => (None, deleted),
            WriteOutcome::SelfModified => return Ok(None),
            other => return Err(unsupported(&other)),
        };
        let txn = self.txn();
        if txn.isolation(self.s()) >= Isolation::RepeatableRead {
            let message = format!("could not serialize access due to concurrent {how}");
            return Err(SqlError::new(states::T_R_SERIALIZATION_FAILURE, message));
        }
        let Some(id) = moved else { return Ok(None) };
        let rel = self.rel(table.oid)?;
        let store = self.s().store();
        let Some(row) = store.fetch_latest(self.s(), &rel, &id)? else { return Ok(None) };
        Ok(if self.holds(condition, table, &row.row)? { Some(row) } else { None })
    }

    fn grab(
        &mut self,
        table: &Table,
        condition: Option<&Node>,
        mut row: StoredRow,
        clauses: &[(RowLock, WaitPolicy)],
    ) -> SqlResult<Option<StoredRow>> {
        let rel = self.rel(table.oid)?;
        let store = self.s().store();
        for (lock, wait) in clauses {
            loop {
                match store.lock(self.s(), &rel, &row.id, *lock, *wait)? {
                    WriteOutcome::Done(_) => break,
                    WriteOutcome::WouldBlock if *wait == WaitPolicy::Skip => return Ok(None),
                    WriteOutcome::WouldBlock => {
                        let name = &table.name;
                        let message =
                            format!("could not obtain lock on row in relation \"{name}\"");
                        return Err(SqlError::new(states::LOCK_NOT_AVAILABLE, message));
                    }
                    outcome => match self.again(table, condition, outcome, "update")? {
                        Some(now) => row = now,
                        None => return Ok(None),
                    },
                }
            }
        }
        Ok(Some(row))
    }

    pub fn rows(&mut self, stmt: &Node) -> SqlResult<Answer> {
        match stmt {
            Node::SelectStmt(q) => self.select(q),
            Node::InsertStmt(i) => self.insert(i),
            Node::UpdateStmt(u) => {
                let name = u.relation.as_ref().and_then(|r| r.relname.clone()).unwrap_or_default();
                self.change(&name, u.where_clause.as_ref(), Some(&u.target_list))
            }
            Node::DeleteStmt(d) => {
                let name = d.relation.as_ref().and_then(|r| r.relname.clone()).unwrap_or_default();
                self.change(&name, d.where_clause.as_ref(), None)
            }
            _ => Err(unsupported(stmt)),
        }
    }

    fn select(&mut self, q: &SelectStmt) -> SqlResult<Answer> {
        let targets: Vec<&ResTarget> = q
            .target_list
            .iter()
            .filter_map(|t| if let Node::ResTarget(t) = t { Some(&**t) } else { None })
            .collect();
        let (names, rows) = match q.from_clause.first() {
            None => {
                let row =
                    targets.iter().map(|t| self.value(t.val.as_ref().expect("a value"), None));
                let row = row.collect::<SqlResult<Vec<_>>>()?;
                (targets.iter().map(|t| named(t)).collect(), vec![row])
            }
            Some(Node::RangeVar(from)) => {
                let mode = if q.locking_clause.is_empty() { READS } else { LOCKS_ROWS };
                let name = from.relname.as_deref().unwrap_or("");
                let table = self.lock_table(name, mode, WaitPolicy::Block)?;
                let found = self.found(q, &table)?;
                self.project(&table, &targets, &found)?
            }
            Some(other) => return Err(unsupported(other)),
        };
        let text = |row: &Vec<Value>| row.iter().map(Value::text).collect();
        Ok(Answer::Rows(names, rows.iter().map(text).collect()))
    }

    /// The rows of a query, locked if it asks for it.
    fn found(&mut self, q: &SelectStmt, table: &Table) -> SqlResult<Vec<StoredRow>> {
        let mut clauses = Vec::new();
        for clause in &q.locking_clause {
            let Node::LockingClause(c) = clause else { return Err(unsupported(clause)) };
            let lock = match c.strength {
                LockClauseStrength::LcsForkeyshare => RowLock::KeyShare,
                LockClauseStrength::LcsForshare => RowLock::Share,
                LockClauseStrength::LcsFornokeyupdate => RowLock::NoKeyUpdate,
                _ => RowLock::Update,
            };
            clauses.push((lock, self.wait_of(c)));
        }
        let limit = match &q.limit_count {
            Some(n) => usize::try_from(self.value(n, None)?.int()?).unwrap_or(0),
            None => usize::MAX,
        };
        let order = match q.sort_clause.first() {
            Some(Node::SortBy(by)) => match &by.node {
                Some(Node::ColumnRef(c)) => Some(c.fields.last().map_or("", name_of).to_owned()),
                other => return Err(unsupported(other)),
            },
            _ => None,
        };
        let condition = q.where_clause.as_ref();
        // The rows come in the order of the key.
        let sorted = order.filter(|by| table.key.first() != Some(by));
        let mut out = Vec::new();
        self.each(table, condition, |me, row| {
            let row = if sorted.is_some() {
                Some(row)
            } else {
                me.grab(table, condition, row, &clauses)?
            };
            out.extend(row);
            Ok(sorted.is_some() || out.len() < limit)
        })?;
        if let Some(by) = sorted {
            let at = table.column(&by)?;
            let value = |r: &StoredRow| Value::of(r.row.0[at].as_ref());
            let mut keyed = out.into_iter().map(|r| Ok((value(&r)?, r)));
            let mut keyed = keyed.by_ref().collect::<SqlResult<Vec<_>>>()?;
            keyed.sort_by(|a, b| a.0.partial_cmp(&b.0).expect("values of a type"));
            out = Vec::new();
            for (_, row) in keyed {
                out.extend(self.grab(table, condition, row, &clauses)?);
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    fn project(
        &mut self,
        table: &Table,
        targets: &[&ResTarget],
        found: &[StoredRow],
    ) -> SqlResult<(Vec<String>, Vec<Vec<Value>>)> {
        let value = |t: &&ResTarget| t.val.clone().expect("a value");
        if targets.iter().any(|t| is_aggregate(&value(t))) {
            let row = targets.iter().map(|t| self.aggregate(table, &value(t), found));
            let row = row.collect::<SqlResult<_>>()?;
            return Ok((targets.iter().map(|t| named(t)).collect(), vec![row]));
        }
        let mut names = Vec::new();
        let mut rows = vec![Vec::new(); found.len()];
        for target in targets {
            let node = value(target);
            if matches!(&node, Node::ColumnRef(c) if matches!(c.fields.last(), Some(Node::A_Star(_))))
            {
                names.extend(table.columns.iter().map(|(name, _)| name.clone()));
                for (row, found) in rows.iter_mut().zip(found) {
                    for d in &found.row.0 {
                        row.push(Value::of(d.as_ref())?);
                    }
                }
                continue;
            }
            names.push(named(target));
            for (row, found) in rows.iter_mut().zip(found) {
                row.push(self.value(&node, Some((table, &found.row)))?);
            }
        }
        Ok((names, rows))
    }

    fn aggregate(&mut self, table: &Table, node: &Node, rows: &[StoredRow]) -> SqlResult<Value> {
        let f = match node {
            Node::FuncCall(f) => f,
            Node::CoalesceExpr(_) | Node::A_Expr(_) => {
                let mut node = node.clone();
                let args: Vec<&mut Node> = match &mut node {
                    Node::CoalesceExpr(c) => c.args.iter_mut().collect(),
                    Node::A_Expr(e) => e.lexpr.iter_mut().chain(&mut e.rexpr).collect(),
                    _ => Vec::new(),
                };
                for arg in args {
                    if is_aggregate(arg) {
                        *arg = constant(&self.aggregate(table, arg, rows)?);
                    }
                }
                return self.value(&node, None);
            }
            _ => return Err(unsupported(node)),
        };
        if f.agg_star {
            return Ok(Value::Int(rows.len() as i64));
        }
        let mut values = Vec::new();
        for row in rows {
            values.push(self.value(&f.args[0], Some((table, &row.row)))?.int()?);
        }
        Ok(match f.funcname.last().map_or("", name_of) {
            _ if values.is_empty() => Value::Null,
            "sum" => Value::Int(values.iter().sum()),
            "max" => values.iter().max().map_or(Value::Null, |n| Value::Int(*n)),
            _ => return Err(unsupported(node)),
        })
    }

    fn insert(&mut self, i: &InsertStmt) -> SqlResult<Answer> {
        let name = i.relation.as_ref().and_then(|r| r.relname.clone()).unwrap_or_default();
        let table = self.lock_table(&name, WRITES, WaitPolicy::Block)?;
        let Some(Node::SelectStmt(source)) = &i.select_stmt else { return Err(unsupported(i)) };
        let mut rows = Vec::new();
        for list in &source.values_lists {
            let Node::List(list) = list else { return Err(unsupported(list)) };
            let value = |n| self.value_or_next(&table, n, None);
            rows.push(list.iter().map(value).collect::<SqlResult<Vec<_>>>()?);
        }
        if source.values_lists.is_empty() {
            let Answer::Rows(_, found) = self.select(source)? else { return Err(unsupported(i)) };
            let value = |v: Option<String>| v.map_or(Value::Null, Value::Text);
            rows.extend(found.into_iter().map(|r| r.into_iter().map(value).collect()));
        }
        let places = match &i.cols[..] {
            [] => (0..table.columns.len()).collect(),
            cols => cols
                .iter()
                .map(|c| match c {
                    Node::ResTarget(t) => table.column(t.name.as_deref().unwrap_or("")),
                    _ => Err(unsupported(c)),
                })
                .collect::<SqlResult<Vec<_>>>()?,
        };
        let rel = self.rel(table.oid)?;
        let store = self.s().store();
        for values in rows {
            let mut row = Row(vec![None; table.columns.len()]);
            for (place, value) in places.iter().zip(&values) {
                row.0[*place] = value.datum(table.columns[*place].1)?;
            }
            match store.insert(self.s(), &rel, &row, None)? {
                WriteOutcome::Done(_) => self.refers(&table, &row)?,
                other => return Err(self.duplicate(&table, &other)),
            }
        }
        Ok(Answer::Done)
    }

    fn duplicate(&self, table: &Table, outcome: &WriteOutcome) -> SqlError {
        match outcome {
            WriteOutcome::Duplicate { .. } => {
                let name = &table.name;
                let message =
                    format!("duplicate key value violates unique constraint \"{name}_pkey\"");
                SqlError::new(states::UNIQUE_VIOLATION, message)
            }
            other => unsupported(other),
        }
    }

    /// Locks the rows a row refers to, as the triggers of the foreign keys do.
    fn refers(&mut self, table: &Table, row: &Row) -> SqlResult<()> {
        for (at, name) in &table.refers {
            let Some(value) = &row.0[*at] else { continue };
            let other = self.lock_table(name, LOCKS_ROWS, WaitPolicy::Block)?;
            let mut there = false;
            let value = value.clone();
            self.each(&other, None, |me, row| {
                if row.row.0[0].as_ref() == Some(&value) {
                    let clauses = [(RowLock::KeyShare, WaitPolicy::Block)];
                    there |= me.grab(&other, None, row, &clauses)?.is_some();
                }
                Ok(true)
            })?;
            if !there {
                let name = &table.name;
                let message =
                    format!("insert or update on table \"{name}\" violates foreign key constraint");
                return Err(SqlError::new(states::FOREIGN_KEY_VIOLATION, message));
            }
        }
        Ok(())
    }

    /// Changes the rows that hold a condition, or deletes them without new values.
    fn change(
        &mut self,
        name: &str,
        condition: Option<&Node>,
        targets: Option<&Vec<Node>>,
    ) -> SqlResult<Answer> {
        let table = self.lock_table(name, WRITES, WaitPolicy::Block)?;
        let rel = self.rel(table.oid)?;
        let store = self.s().store();
        // The keys that are no longer there.
        let mut gone = Vec::new();
        self.each(&table, condition, |me, found| {
            let mut found = Some(found);
            while let Some(row) = found {
                let mut new = row.row.clone();
                for target in targets.into_iter().flatten() {
                    let Node::ResTarget(t) = target else { return Err(unsupported(target)) };
                    let at = table.column(t.name.as_deref().unwrap_or(""))?;
                    let value = t.val.as_ref().expect("a value");
                    let value = me.value_or_next(&table, value, Some((&table, &row.row)))?;
                    new.0[at] = value.datum(table.columns[at].1)?;
                }
                let block = WaitPolicy::Block;
                let outcome = match targets {
                    Some(_) => store.update(me.s(), &rel, &row.id, &new, block)?,
                    None => store.delete(me.s(), &rel, &row.id, block)?,
                };
                found = match outcome {
                    WriteOutcome::Done(_) => {
                        if table.refers.iter().any(|(at, _)| new.0[*at] != row.row.0[*at]) {
                            me.refers(&table, &new)?;
                        }
                        if targets.is_none() || new.0[0] != row.row.0[0] {
                            gone.extend(row.row.0[0].clone());
                        }
                        None
                    }
                    duplicate @ WriteOutcome::Duplicate { .. } => {
                        return Err(me.duplicate(&table, &duplicate));
                    }
                    outcome => me.again(&table, condition, outcome, "delete")?,
                };
            }
            Ok(true)
        })?;
        self.referred(&table, &gone)?;
        Ok(Answer::Done)
    }

    /// Looks for rows that refer to keys that are gone, as the triggers of the foreign keys do.
    fn referred(&mut self, table: &Table, gone: &[Datum]) -> SqlResult<()> {
        let refers = |t: &Table| t.refers.iter().any(|(_, name)| *name == table.name);
        let others: Vec<Table> = self.tables.values().filter(|t| refers(t)).cloned().collect();
        if gone.is_empty() || others.is_empty() {
            return Ok(());
        }
        let txn = self.txn();
        let snapshot = txn.statement_snapshot(self.s())?;
        txn.push_snapshot(self.s(), snapshot);
        let checked = others.iter().try_for_each(|other| self.has_none(table, gone, other));
        txn.pop_snapshot(self.s());
        checked
    }

    /// That no row of another table refers to keys that are gone.
    fn has_none(&mut self, table: &Table, gone: &[Datum], other: &Table) -> SqlResult<()> {
        self.lock_table(&other.name, LOCKS_ROWS, WaitPolicy::Block)?;
        for (at, _) in other.refers.iter().filter(|(_, name)| *name == table.name) {
            let mut found = false;
            self.each(other, None, |me, row| {
                if row.row.0[*at].as_ref().is_some_and(|d| gone.contains(d)) {
                    let clauses = [(RowLock::KeyShare, WaitPolicy::Block)];
                    found |= me.grab(other, None, row, &clauses)?.is_some();
                }
                Ok(!found)
            })?;
            if found {
                let (name, other, column) = (&table.name, &other.name, &other.columns[*at].0);
                let message = format!(
                    "update or delete on table \"{name}\" violates foreign key constraint \
                     \"{other}_{column}_fkey\" on table \"{other}\""
                );
                return Err(SqlError::new(states::FOREIGN_KEY_VIOLATION, message));
            }
        }
        Ok(())
    }
}
