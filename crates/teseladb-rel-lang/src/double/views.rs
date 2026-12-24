//! The queries over one table for the shell, which the relations made from a query are filled with, and what the definition
//! of tables (031) and the statements of a function (035) do for them.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use teseladb_rel_catalog::dependency::{Deletion, drop_objects};
use teseladb_rel_catalog::forms::*;
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lsyscache::get_rel_name;
use teseladb_rel_core::ids::{pg_class, pg_type};
use teseladb_rel_core::relation::Relation;
use teseladb_rel_core::security::SecurityContext;
use teseladb_rel_core::services::{
    CheckRun, Direction, ScanSpec, Spi, SpiPlan, SpiResult, StoredRow, WaitPolicy,
};
use teseladb_rel_core::table_use::ViewMaintenance;
use teseladb_rel_core::{
    Attribute, CacheId, Datum, FnCall, Oid, PgFn, Row, Session, SqlError, SqlResult, TupleDesc,
    record,
};
use teseladb_rel_nodes::hooks::{Languages, Settings, StatementContext};
use teseladb_rel_nodes::pipeline::{Dest, Execution, Params, Pipeline};
use teseladb_rel_nodes::*;
use teseladb_rel_parse::analyze::coerce::{Coercion, coerce_to_boolean, coerce_to_target_type};
use teseladb_rel_parse::analyze::collate::assign_expr_collations;
use teseladb_rel_parse::analyze::state::ParseState;

use super::objects::{self, Column};
use super::rows::{self, Given};
use super::spi::done;
use super::{resolve, sql};
use crate::event_trigger;
use crate::links::Links;
use crate::tables::{address, open};

/// Every row of a table with its place.
pub fn stored(s: &mut Session, table: &Rc<Relation>) -> SqlResult<Vec<StoredRow>> {
    let mut scan = s.store().scan(s, table, ScanSpec::default())?;
    let mut found = Vec::new();
    while let Some(row) = scan.next(s, Direction::Forward)? {
        found.push(row);
    }
    Ok(found)
}

fn target(name: Option<String>, at: usize, expr: Node) -> Node {
    let (resno, expr) = (at as i16 + 1, Some(expr));
    TargetEntry { expr, resno, resname: name, ..TargetEntry::default() }.into()
}

/// The query of a `SELECT` of expressions, over one table or none.
fn query(s: &mut Session, n: &SelectStmt, text: &str) -> SqlResult<Query> {
    let mut p = ParseState { text: Some(text), ..ParseState::default() };
    let mut known = Vec::new();
    for from in &n.from_clause {
        let Node::RangeVar(from) = from else { panic!("{from:?}") };
        known.push((open(s, from, 1)?, None));
    }
    let mut targets = Vec::new();
    for one in &n.target_list {
        let Node::ResTarget(one) = one else { panic!("{one:?}") };
        let raw = one.val.as_ref().expect("an expression");
        let mut name = one.name.clone();
        if let Node::ColumnRef(c) = raw {
            if let [Node::A_Star(_)] = &c.fields[..] {
                for a in &known[0].0.desc.attributes {
                    let fields = vec![Node::string(&*a.name)];
                    let of = ColumnRef { fields, ..(**c).clone() }.into();
                    let of = resolve::expression(s, &mut p, &of, &known)?;
                    targets.push(target(Some(a.name.to_string()), targets.len(), of));
                }
                continue;
            }
            name = name.or(c.fields.last().and_then(Node::as_string).map(str::to_owned));
        }
        let name = name.unwrap_or_else(|| "?column?".to_owned());
        let mut expr = resolve::expression(s, &mut p, raw, &known)?;
        if typing::describe(s, &expr)?.oid == pg_type::UNKNOWNOID {
            let how = Coercion::unwritten(CoercionContext::CoercionImplicit, -1);
            let of = (pg_type::UNKNOWNOID, pg_type::TEXTOID);
            expr = coerce_to_target_type(s, &mut p, expr, of.0, of.1, how)?.expect("a text");
        }
        assign_expr_collations(s, &p, &mut expr)?;
        targets.push(target(Some(name), targets.len(), expr));
    }
    let quals = match &n.where_clause {
        Some(raw) => {
            let expr = resolve::expression(s, &mut p, raw, &known)?;
            Some(coerce_to_boolean(s, &mut p, expr, "WHERE")?)
        }
        None => None,
    };
    let entry = |(table, _): &(Rc<Relation>, _)| {
        let (relid, relkind) = (table.oid, table.kind);
        RangeTblEntry { relid, relkind, ..RangeTblEntry::default() }.into()
    };
    Ok(Query {
        command_type: CmdType::CmdSelect,
        can_set_tag: true,
        target_list: targets,
        rtable: known.iter().map(entry).collect(),
        jointree: Some(Box::new(FromExpr { fromlist: Vec::new(), quals })),
        ..Query::default()
    })
}

/// `CREATE TABLE AS` and `SELECT INTO` as the analysis leaves them.
pub fn analyzed(s: &mut Session, command: &Node, text: &str) -> SqlResult<Option<Node>> {
    let mut made = match command {
        Node::CreateTableAsStmt(n) => (**n).clone(),
        Node::SelectStmt(n) if n.into_clause.is_some() => {
            let select = SelectStmt { into_clause: None, ..(**n).clone() };
            CreateTableAsStmt {
                query: Some(select.into()),
                into: n.into_clause.clone(),
                objtype: ObjectType::ObjectTable,
                is_select_into: true,
                ..CreateTableAsStmt::default()
            }
        }
        _ => return Ok(None),
    };
    let query = match made.query.take() {
        Some(Node::SelectStmt(n)) => query(s, &n, text)?,
        Some(execute) => Query {
            command_type: CmdType::CmdUtility,
            utility_stmt: Some(execute),
            ..Query::default()
        },
        None => panic!("no query"),
    };
    if made.objtype == ObjectType::ObjectMatview {
        made.into.as_mut().expect("a name").view_query = Some(Box::new(query.clone()));
    }
    made.query = Some(query.into());
    Ok(Some(made.into()))
}

/// `Pipeline::plan`
fn plan(_: &mut Session, query: Query, _: i32, _: Option<Params>) -> SqlResult<PlannedStmt> {
    let quals = query.jointree.and_then(|j| j.quals);
    let plan = Plan { targetlist: query.target_list, ..Plan::default() };
    let plan = ResultPlan { plan, resconstantqual: quals, ..ResultPlan::default() };
    Ok(PlannedStmt {
        command_type: query.command_type,
        plan_tree: Some(plan.into()),
        rtable: query.rtable,
        ..PlannedStmt::default()
    })
}

/// Who ran the queries: the user, what it could not do and the path.
#[derive(Default)]
pub struct Ran(pub Vec<(Oid, SecurityContext, Option<String>)>);

struct Running {
    desc: Rc<TupleDesc>,
    plan: Rc<PlannedStmt>,
}

impl Execution for Running {
    fn desc(&self) -> Rc<TupleDesc> {
        self.desc.clone()
    }

    fn run(&mut self, s: &mut Session, _: bool, _: u64, dest: &mut dyn Dest) -> SqlResult<u64> {
        let how =
            (s.user, *s.slot::<SecurityContext>(), s.guc.get("search_path").map(str::to_owned));
        s.slot::<Ran>().0.push(how);
        let Some(Node::ResultPlan(plan)) = &self.plan.plan_tree else { panic!("another plan") };
        dest.start(s, &self.desc)?;
        let rows = match self.plan.rtable.first() {
            Some(Node::RangeTblEntry(from)) => {
                let table = s.relation(from.relid)?;
                stored(s, &table)?.into_iter().map(|r| r.row).collect()
            }
            _ => vec![Row(Vec::new())],
        };
        let mut given = 0;
        for row in rows {
            if let Some(condition) = &plan.resconstantqual
                && !matches!(sql::evaluate(s, condition, &row)?, Some(Datum::Bool(true)))
            {
                continue;
            }
            let mut values = Vec::new();
            for target in &plan.plan.targetlist {
                let Node::TargetEntry(target) = target else { panic!("{target:?}") };
                let expr = target.expr.as_ref().expect("an expression");
                values.push(sql::evaluate(s, expr, &row)?);
            }
            dest.row(s, &Row(values))?;
            given += 1;
        }
        Ok(given)
    }

    fn finish(&mut self, _: &mut Session) -> SqlResult<()> {
        Ok(())
    }
}

/// `Pipeline::execute`
fn execute(s: &mut Session, plan: Rc<PlannedStmt>, _: Params) -> SqlResult<Box<dyn Execution>> {
    let targets = plan.plan_tree.as_ref().and_then(Node::plan).expect("a plan").targetlist.iter();
    let mut columns = Vec::new();
    for target in targets {
        let Node::TargetEntry(target) = target else { panic!("{target:?}") };
        let of = typing::describe(s, target.expr.as_ref().expect("an expression"))?;
        let name = target.resname.as_deref().expect("a name");
        columns.push(Attribute::new(name, of.oid, of.modifier, of.collation));
    }
    Ok(Box::new(Running { desc: Rc::new(TupleDesc::new(columns)), plan }))
}

fn mark(s: &mut Session, table: Oid, column: i16, value: bool) -> SqlResult<()> {
    let row = s.need(CacheId::Reloid, &[table.into()])?.with(column, Some(value.into()));
    s.catalog().update(s, PgClass::CATALOG, row)?;
    increment(s)
}

/// `Links::define_relation`
fn define_relation(s: &mut Session, n: &CreateStmt, kind: u8) -> SqlResult<Oid> {
    let mut columns = Vec::new();
    for column in &n.table_elts {
        let Node::ColumnDef(column) = column else { panic!("{column:?}") };
        let of = column.type_name.as_ref().expect("a type");
        columns.push(Column {
            name: column.colname.clone().expect("a name"),
            of: of.type_oid,
            typmod: of.typemod,
            collation: column.coll_oid,
            local: column.is_local,
            ..Column::default()
        });
    }
    let name = n.relation.as_ref().and_then(|r| r.relname.as_deref()).expect("a name");
    let table = objects::relation(s, name, kind, &columns)?;
    if kind == pg_class::RELKIND_MATVIEW {
        mark(s, table, pg_class::RELISPOPULATED, false)?;
    }
    Ok(table)
}

/// `Links::store_view_query`
fn store_view_query(s: &mut Session, view: Oid, query: &Query) -> SqlResult<()> {
    let oid = s.catalog().new_oid(s, PgRewrite::CATALOG)?;
    let row = PgRewrite {
        oid,
        rulename: "_RETURN".to_owned(),
        ev_class: view,
        ev_type: b'1',
        ev_enabled: b'O',
        is_instead: true,
        ev_qual: "<>".to_owned(),
        ev_action: to_text(&Node::List(vec![query.clone().into()])),
    };
    s.catalog().insert(s, PgRewrite::CATALOG, row.row())?;
    mark(s, view, pg_class::RELHASRULES, true)
}

/// `Links::new_heap`
fn new_heap(s: &mut Session, like: Oid, _: u8) -> SqlResult<Oid> {
    let columns: Vec<Column> = s
        .relation(like)?
        .desc
        .attributes
        .iter()
        .map(|a| Column {
            name: a.name.to_string(),
            of: a.type_oid,
            typmod: a.type_mod,
            collation: a.collation,
            local: true,
            ..Column::default()
        })
        .collect();
    let name = format!("pg_temp_{like}");
    let kind = pg_class::RELKIND_RELATION;
    let user = s.user;
    // As in the reference, it is of the owner of the other, who is the one that runs this.
    let table = objects::relation(s, &name, kind, &columns)?;
    assert_eq!(s.user, user);
    Ok(table)
}

/// `Links::swap_heap`
fn swap_heap(s: &mut Session, old: Oid, new: Oid, _: u8) -> SqlResult<()> {
    let (old, new) = (s.relation(old)?, s.relation(new)?);
    let store = s.store();
    store.truncate(s, &old)?;
    // Its rows are in another place now.
    let old = s.relation(old.oid)?;
    for row in stored(s, &new)? {
        store.insert(s, &old, &row.row, None)?;
    }
    store.truncate(s, &new)?;
    drop_objects(s, &[address(new.oid)], Deletion::default())
}

/// The statements of a refresh that lets others read, which are always the same ones: it does what each of them does.
#[derive(Default)]
pub struct Merge {
    /// The texts it was given.
    pub texts: RefCell<Vec<String>>,
    changes: RefCell<Vec<Change>>,
    /// The first word of the statement that fails.
    pub fails: Cell<Option<&'static str>>,
}

enum Change {
    Gone(StoredRow),
    New(Row),
}

/// The relation a text names after a word, with the schema of the tables of the tests before it.
fn named(s: &mut Session, text: &str, before: &str) -> SqlResult<Rc<Relation>> {
    let rest = text.split_once(before).expect("a name").1;
    let name = rest.strip_prefix("public.").expect("a schema");
    let name = name.split([' ', ')']).next().expect("a name").trim_matches('"').to_owned();
    let var =
        RangeVar { schemaname: Some("public".into()), relname: Some(name), ..Default::default() };
    open(s, &var, 1)
}

fn is_whole(row: &Row) -> bool {
    row.0.iter().all(Option::is_some)
}

impl Merge {
    /// The queries it was given in the last command, with the names of its tables always the same.
    pub fn told(&self) -> Vec<String> {
        let texts = self.texts.borrow().clone();
        let seen = |text: &String| {
            ["SELECT", "INSERT", "UPDATE", "DELETE"].iter().any(|command| text.starts_with(command))
        };
        let plain = |text: String| {
            let mut parts = text.split("public.pg_temp_");
            let mut out = parts.next().unwrap_or_default().to_owned();
            for part in parts {
                out += "temp.new";
                out += part.trim_start_matches(|c: char| c.is_ascii_digit());
            }
            out
        };
        texts.into_iter().filter(seen).map(plain).collect()
    }

    fn run(&self, s: &mut Session, text: &str) -> SqlResult<SpiResult> {
        if self.fails.get().is_some_and(|first| text.starts_with(first)) {
            return Err(SqlError::internal("the store failed"));
        }
        let limits = *s.slot::<SecurityContext>();
        let open = s.slot::<ViewMaintenance>().is_open();
        if text.starts_with("CREATE TEMP TABLE ") {
            assert!(limits.local_user && !limits.restricted, "{limits:?}");
            return Ok(done("CREATE TABLE", 0));
        }
        assert!(limits.restricted && !limits.local_user, "{limits:?}");
        if text.starts_with("SELECT newdata") {
            return self.duplicated(s, text);
        }
        if text.contains(" FULL JOIN ") {
            return self.compare(s, text);
        }
        if text.starts_with("DELETE FROM ") {
            assert!(open);
            let view = named(s, text, "DELETE FROM ")?;
            for change in &*self.changes.borrow() {
                if let Change::Gone(row) = change {
                    s.store().delete(s, &view, &row.id, WaitPolicy::Block)?;
                }
            }
        } else if text.starts_with("INSERT INTO ") {
            assert!(open);
            let view = named(s, text, "INSERT INTO ")?;
            for change in &*self.changes.borrow() {
                if let Change::New(row) = change {
                    s.store().insert(s, &view, row, None)?;
                }
            }
        } else if text.starts_with("DROP TABLE ") {
            let table = named(s, text, "_2, ")?;
            s.store().truncate(s, &table)?;
            drop_objects(s, &[address(table.oid)], Deletion::default())?;
        }
        Ok(done("", 0))
    }

    /// The first row without nulls that is twice.
    fn duplicated(&self, s: &mut Session, text: &str) -> SqlResult<SpiResult> {
        let table = named(s, text, " FROM ")?;
        let rows = stored(s, &table)?;
        let twice = |(at, one): &(usize, &StoredRow)| {
            is_whole(&one.row) && rows.iter().enumerate().any(|(i, r)| i != *at && r.row == one.row)
        };
        let Some((_, found)) = rows.iter().enumerate().find(twice) else {
            return Ok(done("SELECT", 0));
        };
        let of = table.row.oid(pg_class::RELTYPE)?;
        let desc = record::row_type(s, of, -1)?;
        let value = record::form(s, &desc, found.row.clone())?;
        Ok(super::spi::rows(&[("newdata", of)], vec![vec![Some(value)]]))
    }

    /// The rows only one of the two has. The columns of the conditions are never equal when they are null.
    fn compare(&self, s: &mut Session, text: &str) -> SqlResult<SpiResult> {
        let (new, old) = (named(s, text, " FULL JOIN ")?, named(s, text, " FROM ")?);
        let named = |a: &Attribute| {
            [format!("newdata.{} ", a.name), format!("newdata.\"{}\" ", a.name)]
                .iter()
                .chain([&format!("newdata.{}::", a.name), &format!("newdata.\"{}\"::", a.name)])
                .any(|t| text.contains(&**t))
        };
        let keys: Vec<usize> = new
            .desc
            .attributes
            .iter()
            .enumerate()
            .filter(|(_, a)| named(a))
            .map(|(i, _)| i)
            .collect();
        assert!(!keys.is_empty());
        let same = |a: &Row, b: &Row| a == b && keys.iter().all(|k| a.0[*k].is_some());
        let (new, old) = (stored(s, &new)?, stored(s, &old)?);
        let gone = old.iter().filter(|o| !new.iter().any(|n| same(&n.row, &o.row)));
        let come = new.iter().filter(|n| !old.iter().any(|o| same(&n.row, &o.row)));
        let gone = gone.map(|r| Change::Gone(r.clone()));
        let come = come.map(|r| Change::New(r.row.clone()));
        *self.changes.borrow_mut() = gone.chain(come).collect();
        Ok(done("INSERT", 0))
    }
}

/// A text and the types of its parameters.
type Prepared = (String, Vec<Oid>);

fn unused<T>() -> SqlResult<T> {
    Err(SqlError::internal("a refresh has no cursors"))
}

impl Spi for Merge {
    fn prepare(&self, _: &mut Session, text: &str, types: &[Oid]) -> SqlResult<SpiPlan> {
        Ok(Rc::new((text.to_owned(), types.to_vec())))
    }

    fn execute_check(
        &self,
        s: &mut Session,
        plan: &SpiPlan,
        args: &[Option<Datum>],
        how: CheckRun,
    ) -> SqlResult<SpiResult> {
        let (text, types) = plan.downcast_ref::<Prepared>().expect("a plan");
        self.texts.borrow_mut().push(text.clone());
        rows::check(s, &Given { text, types, args }, how)
    }

    fn execute(
        &self,
        s: &mut Session,
        plan: &SpiPlan,
        _: &[Option<Datum>],
        read_only: bool,
        _: u64,
    ) -> SqlResult<SpiResult> {
        assert!(!read_only);
        // Otherwise a statement would not see what the one before did.
        assert!(!s.slot::<StatementContext>().nonatomic);
        let (text, _) = plan.downcast_ref::<Prepared>().expect("a plan");
        self.texts.borrow_mut().push(text.clone());
        let command = ["CREATE", "ALTER", "DROP"].iter().any(|c| text.starts_with(c));
        if !command {
            return self.run(s, text);
        }
        let parsed = teseladb_rel_parse::parse(s, text)?;
        let command = parsed[0].stmt.as_ref().expect("a command");
        let mut result = SpiResult::default();
        event_trigger::around(s, command, |s| {
            result = self.run(s, text)?;
            Ok(())
        })?;
        Ok(result)
    }

    fn open(
        &self,
        _: &mut Session,
        _: Option<&str>,
        _: &SpiPlan,
        _: &[Option<Datum>],
        _: bool,
    ) -> SqlResult<String> {
        unused()
    }

    fn fetch(&self, _: &mut Session, _: &str, _: i64) -> SqlResult<SpiResult> {
        unused()
    }

    fn close(&self, _: &mut Session, _: &str) -> SqlResult<()> {
        unused()
    }

    fn call(&self, s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
        (s.slot::<Languages>().0)(s, call)
    }
}

/// Gives a session the pieces above.
pub fn install(s: &mut Session) {
    let stages = s.slot::<Pipeline>();
    stages.rewrite = |_, query| Ok(vec![query]);
    stages.plan = plan;
    stages.execute = execute;
    *s.slot::<Settings>() = super::programs::settings();
    let links = s.slot::<Links>();
    links.define_relation = define_relation;
    links.store_view_query = store_view_query;
    links.new_heap = new_heap;
    links.swap_heap = swap_heap;
    links.prepared_select = |s, execute, params, text| {
        // Every statement was prepared as this one, unless its name says otherwise.
        assert_eq!(execute.name.as_deref(), Some("prepared"));
        let parsed = teseladb_rel_parse::parse(s, "select a, b from t")?;
        let Some(Node::SelectStmt(select)) = &parsed[0].stmt else { panic!("{text}") };
        let query = query(s, select, text)?;
        Ok((Rc::new(plan(s, query, 0, None)?), params.clone()))
    };
}

/// The rows of a relation as texts, in order.
pub fn rows_of(s: &mut Session, name: &str) -> SqlResult<Vec<Vec<String>>> {
    let name = name.trim_matches('"').to_owned();
    let var = RangeVar { relname: Some(name), ..RangeVar::default() };
    let table = open(s, &var, 1)?;
    let mut out = Vec::new();
    for row in rows::all(s, &table)? {
        let mut line = Vec::new();
        for (value, of) in row.0.iter().zip(&table.desc.attributes) {
            line.push(match value {
                Some(value) => crate::cast::text_of(s, value, of.type_oid)?,
                None => "<null>".to_owned(),
            });
        }
        out.push(line);
    }
    Ok(out)
}

/// The columns of the relations made from a query, and whether they are filled.
pub fn made(s: &mut Session) -> SqlResult<Vec<Vec<String>>> {
    let mut out = Vec::new();
    for class in s.catalog().scan(s, PgClass::CATALOG, &[])? {
        let class = PgClass::of(&class)?;
        let kinds = [pg_class::RELKIND_RELATION, pg_class::RELKIND_MATVIEW];
        if class.oid.0 < Oid::FIRST_NORMAL.0 || !kinds.contains(&class.relkind) {
            continue;
        }
        for a in &s.relation(class.oid)?.desc.attributes {
            let collation = s.lookup(CacheId::Colloid, &[a.collation.into()])?;
            let collation = collation.map(|r| PgCollation::of(&r)).transpose()?;
            out.push(vec![
                get_rel_name(s, class.oid)?.unwrap_or_default(),
                char::from(class.relkind).to_string(),
                if class.relispopulated { "t" } else { "f" }.to_owned(),
                a.name.to_string(),
                get_type_name(s, a.type_oid)?,
                a.type_mod.to_string(),
                collation.map(|c| c.collname).unwrap_or_default(),
            ]);
        }
    }
    Ok(out)
}

fn get_type_name(s: &mut Session, of: Oid) -> SqlResult<String> {
    Ok(PgType::of(&*s.need(CacheId::Typeoid, &[of.into()])?)?.typname)
}

/// `record_out`, for values that need no quotes.
fn record_out(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (desc, row) = record::deform(s, call.arg(0)?)?;
    let mut parts = Vec::new();
    for (value, of) in row.0.iter().zip(&desc.attributes) {
        parts.push(match value {
            Some(value) => crate::cast::text_of(s, value, of.type_oid)?,
            None => String::new(),
        });
    }
    Ok(Some(Datum::text(format!("({})", parts.join(",")))))
}

pub const FUNCTIONS: [(&str, PgFn); 1] = [("record_out", record_out)];
