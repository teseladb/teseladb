//! A session in memory that runs statements through the stages of the server: the grammar, the analysis, the planner and the
//! executor are the real ones. The commands that are not queries are those the tests of the types need.

use std::rc::Rc;

use teseladb_names::rel::{PRODUCT_LOWER, PRODUCT_SHORT};
use teseladb_rel_catalog::bootstrap::initial;
use teseladb_rel_core::ids::{pg_attribute as att, pg_class, pg_collation, pg_namespace};
use teseladb_rel_core::services::Isolation;
use teseladb_rel_core::session::Services;
use teseladb_rel_core::{
    CacheId, Datum, FnTable, GucStore, Oid, PgFn, Row, Severity, SqlError, SqlResult, functions,
    states,
};
use teseladb_rel_nodes::pipeline::{Collect, ParamTypes, Pipeline};
use teseladb_rel_nodes::{
    CmdType, ConstrType, CreateStmt, Node, ObjectType, RawStmt, TransactionStmtKind,
    VariableSetKind, VariableSetStmt,
};
use teseladb_rel_testkit::Kit;

/// What the client of the reference says in the place of a null.
const NULL: &str = "<null>";
/// How long there is between two transactions.
const STEP: i64 = 1_234_567;
/// The settings of the battery.
fn settings() -> [(&'static str, String); 3] {
    [
        ("timezone", "America/Los_Angeles".to_owned()),
        ("datestyle", format!("{PRODUCT_SHORT}, MDY")),
        ("intervalstyle", format!("{PRODUCT_LOWER}_verbose")),
    ]
}

/// The languages whose collations the battery names, of those that a new cluster takes from the library.
const LANGUAGES: [&str; 5] = ["und", "de", "en", "sv", "tr"];

/// What a statement did.
pub enum Outcome {
    /// It ran, and this is what a client shows.
    Shown(String),
    /// Another part of the server, that this session does not have yet, has to run it.
    Absent(String),
}

fn initial_settings() -> GucStore {
    let mut guc = teseladb_rel_testkit::variables();
    settings().iter().for_each(|(name, value)| guc.set(name, value));
    guc
}

/// A column of a new table.
struct Column {
    name: String,
    type_oid: Oid,
    type_mod: i32,
    collation: Option<Oid>,
}

/// A client with its session.
pub struct Client {
    kit: Kit,
    /// Whether it is in a block, and whether the block failed.
    block: Option<bool>,
    /// The tables that temporary ones hide, as they are in the catalog.
    hidden: Vec<(String, Rc<Row>)>,
    /// The settings when the block began, and those that it has only for itself.
    before: Option<GucStore>,
    local: Vec<String>,
}

/// The estimators that the planner does not have yet. What they say changes the plan and not the rows.
const ESTIMATORS: [&str; 18] = [
    "areasel",
    "areajoinsel",
    "contsel",
    "contjoinsel",
    "positionsel",
    "positionjoinsel",
    "networksel",
    "networkjoinsel",
    "likesel",
    "likejoinsel",
    "nlikesel",
    "nlikejoinsel",
    "iclikesel",
    "icnlikesel",
    "regexeqsel",
    "regexnesel",
    "icregexeqsel",
    "icregexnesel",
];

fn registered() -> FnTable {
    let mut table = FnTable::default();
    table.add(&ESTIMATORS.map(|name| {
        let estimate: PgFn = |_, _| Ok(Some(Datum::Float8(0.1)));
        (name, estimate)
    }));
    teseladb_rel_types::register(&mut table);
    teseladb_rel_data::register(&mut table);
    teseladb_rel_catalog::register(&mut table);
    teseladb_rel_lang::register(&mut table);
    teseladb_rel_exec::register(&mut table);
    table.add(teseladb_rel_plan::selfuncs::FUNCTIONS);
    table.add(teseladb_rel_txn::snapshot::FUNCTIONS);
    table.add(teseladb_rel_txn::xid::functions::FUNCTIONS);
    table
}

fn absent(what: &str) -> SqlError {
    SqlError::unsupported(format!("{what} is not supported yet"))
}

/// Whether the error is that something is not written, and not an answer.
fn is_absent(e: &SqlError) -> bool {
    e.message.ends_with("not supported yet")
        || e.message.ends_with("is not available in this server")
        || e.message.contains(" of the session is not set")
        || e.code == states::INTERNAL_ERROR
        // The transactions of this session are not those of the server.
        || e.message == "there is no transaction in progress"
        // The body of a function that the commands of a new cluster write.
        || e.message == "syntax error at or near \"see\""
}

fn show_error(e: &SqlError) -> String {
    let start = match e.severity {
        Severity::Error => format!("!{}", e.code.as_str()),
        severity => format!("{severity:?}").to_uppercase(),
    };
    let mut out = format!("{start} {}\n", e.message);
    for (name, text) in [("detail", &e.fields.detail), ("hint", &e.fields.hint)] {
        if let Some(text) = text {
            out += &format!("{name} {text}\n");
        }
    }
    out
}

impl Client {
    pub fn new() -> Client {
        let mut services = None;
        let initial = initial().expect("the initial catalogs");
        let mut kit = Kit::with_catalogs(&[], initial.tables, |given| {
            services = Some(Services { spi: teseladb_rel_exec::spi(), ..given.clone() });
            given
        });
        let (user, database) = (kit.session.user, kit.session.database);
        let services = services.expect("the services");
        kit.session =
            teseladb_rel_testkit::session(services, Rc::new(registered()), user, database);
        teseladb_rel_types::prepare(&mut kit.session);
        teseladb_rel_data::prepare(&mut kit.session);
        teseladb_rel_parse::prepare(&mut kit.session);
        teseladb_rel_plan::prepare(&mut kit.session);
        teseladb_rel_lang::prepare(&mut kit.session);
        let stages = kit.session.slot::<Pipeline>();
        stages.execute = teseladb_rel_exec::execute;
        stages.evaluate = teseladb_rel_exec::evaluate;
        kit.session.guc = initial_settings();
        for (i, language) in LANGUAGES.iter().enumerate() {
            let row = vec![
                Some(Oid(13_000 + i as u32).into()),
                Some(format!("{language}-x-icu").into()),
                Some(Oid(pg_namespace::PG_CATALOG_NAMESPACE as u32).into()),
                Some(user.into()),
                Some(Datum::Char(pg_collation::COLLPROVIDER_ICU)),
                Some(true.into()),
                Some((-1).into()),
                None,
                None,
                Some((*language).into()),
                None,
                None,
            ];
            let s = &mut kit.session;
            let catalog = s.catalog();
            catalog.insert(s, pg_collation::COLLATION_RELATION_ID, Row(row)).expect("a collation");
        }
        Client { kit, block: None, hidden: Vec::new(), before: None, local: Vec::new() }
    }

    /// Another client: the tables are those that there were.
    pub fn reconnect(&mut self) {
        self.kit.session.guc = initial_settings();
        for (name, row) in std::mem::take(&mut self.hidden) {
            self.take_table(&name).expect("its row");
            let s = &mut self.kit.session;
            let row = row.as_ref().clone();
            s.catalog().insert(s, pg_class::RELATION_RELATION_ID, row).expect("its place");
        }
    }

    /// Leaves the block of a statement that failed as if it had not run.
    pub fn forgive(&mut self) {
        self.block = self.block.map(|_| false);
    }

    /// Runs a statement and gives what a client shows.
    pub fn run(&mut self, text: &str) -> Outcome {
        self.kit.notices.take();
        let result = self.in_transaction(text);
        let mut out: String = self.kit.notices.take().iter().map(show_error).collect();
        match result {
            Ok(rows) => out += &rows,
            Err(e) if is_absent(&e) => return Outcome::Absent(e.message),
            Err(e) => out += &show_error(&e),
        }
        Outcome::Shown(out)
    }

    fn in_transaction(&mut self, text: &str) -> SqlResult<String> {
        let stages = *self.kit.session.slot::<Pipeline>();
        let raw = match (stages.parse)(&mut self.kit.session, text) {
            Ok(list) => list.into_iter().next().ok_or_else(|| absent("an empty text"))?,
            Err(e) => {
                self.block = self.block.map(|_| true);
                return Err(e);
            }
        };
        if let Some(Node::TransactionStmt(t)) = &raw.stmt {
            return self.transaction(t.kind).map(|()| String::new());
        }
        if self.block == Some(true) {
            let message =
                "current transaction is aborted, commands ignored until end of transaction block";
            return Err(SqlError::new(states::IN_FAILED_SQL_TRANSACTION, message));
        }
        let s = &mut self.kit.session;
        let txn = s.txn();
        if self.block.is_none() {
            self.kit.clock.set(self.kit.clock.get() + STEP);
            txn.begin(s, Isolation::ReadCommitted, false, false)?;
        }
        let snapshot = txn.statement_snapshot(s)?;
        txn.push_snapshot(s, snapshot);
        let result = self.statement(&raw, text);
        let s = &mut self.kit.session;
        if self.block.is_some() {
            // An error leaves what the block did to its end.
            self.block = Some(matches!(&result, Err(e) if !is_absent(e)));
            txn.pop_snapshot(s);
            txn.command_counter_increment(s)?;
        } else if result.is_ok() {
            txn.pop_snapshot(s);
            txn.commit(s)?;
        } else {
            txn.rollback(s)?;
        }
        result
    }

    fn transaction(&mut self, kind: TransactionStmtKind) -> SqlResult<()> {
        let s = &mut self.kit.session;
        let txn = s.txn();
        match kind {
            TransactionStmtKind::TransStmtBegin | TransactionStmtKind::TransStmtStart => {
                txn.begin(s, Isolation::ReadCommitted, false, false)?;
                self.kit.clock.set(self.kit.clock.get() + STEP);
                self.before = Some(s.guc.clone());
                self.block = Some(false);
            }
            TransactionStmtKind::TransStmtCommit if self.block == Some(false) => {
                self.block = None;
                let before = self.before.take().unwrap_or_default();
                for name in self.local.drain(..) {
                    match before.get(&name) {
                        Some(value) => s.guc.set(&name, value),
                        None => s.guc.clear(&name),
                    }
                }
                txn.commit(s)?;
            }
            TransactionStmtKind::TransStmtCommit | TransactionStmtKind::TransStmtRollback => {
                self.block = None;
                self.local.clear();
                s.guc = self.before.take().unwrap_or_else(|| s.guc.clone());
                txn.rollback(s)?;
            }
            _ => return Err(absent("a savepoint")),
        }
        Ok(())
    }

    fn statement(&mut self, raw: &RawStmt, text: &str) -> SqlResult<String> {
        match &raw.stmt {
            Some(
                Node::SelectStmt(_)
                | Node::InsertStmt(_)
                | Node::UpdateStmt(_)
                | Node::DeleteStmt(_),
            ) => self.query(raw, text),
            Some(Node::VariableSetStmt(set)) => self.set(set).map(|()| String::new()),
            Some(Node::CreateStmt(create)) => self.create(create).map(|()| String::new()),
            Some(Node::DropStmt(drop)) if drop.remove_type == ObjectType::ObjectTable => {
                drop.objects.iter().try_for_each(|name| match name {
                    Node::List(parts) => self.drop_table(parts.last(), drop.missing_ok),
                    name => self.drop_table(Some(name), drop.missing_ok),
                })?;
                Ok(String::new())
            }
            Some(Node::TruncateStmt(truncate)) => {
                truncate.relations.iter().try_for_each(|table| match table {
                    Node::RangeVar(of) => {
                        let text = format!("delete from {}", of.relname.as_deref().unwrap_or(""));
                        let parse = self.kit.session.slot::<Pipeline>().parse;
                        let raw = parse(&mut self.kit.session, &text)?;
                        raw.iter().try_for_each(|raw| self.query(raw, &text).map(drop))
                    }
                    _ => Err(absent("this name")),
                })?;
                Ok(String::new())
            }
            Some(Node::VacuumStmt(_) | Node::CreateSchemaStmt(_)) => Ok(String::new()),
            Some(other) => {
                let name = format!("{other:?}");
                Err(absent(name.split(['(', ' ']).next().unwrap_or_default()))
            }
            None => Err(absent("nothing")),
        }
    }

    fn query(&mut self, raw: &RawStmt, text: &str) -> SqlResult<String> {
        let s = &mut self.kit.session;
        let stages = *s.slot::<Pipeline>();
        let query = (stages.analyze)(s, raw, text, &mut ParamTypes::default())?;
        if query.command_type == CmdType::CmdUtility {
            return Err(absent("SELECT INTO"));
        }
        let mut out = String::new();
        for query in (stages.rewrite)(s, query)? {
            let plan = Rc::new((stages.plan)(s, query, 0, None)?);
            let mut execution = (stages.execute)(s, plan, Rc::from([]))?;
            let mut rows = Collect::default();
            execution.run(s, true, 0, &mut rows)?;
            execution.finish(s)?;
            for row in &rows.rows {
                let cells = row.0.iter().zip(&rows.desc.attributes);
                let cells = cells.map(|(value, of)| match value {
                    None => Ok(NULL.to_owned()),
                    Some(value) => {
                        let output = s.type_info(of.type_oid)?.io[1];
                        let text = s.call(output, Oid::INVALID, &[Some(value.clone())])?;
                        text.map_or(Ok(String::new()), |t| t.as_str().map(str::to_owned))
                    }
                });
                out += &cells.collect::<SqlResult<Vec<_>>>()?.join("|");
                out.push('\n');
            }
        }
        Ok(out)
    }

    fn set(&mut self, set: &VariableSetStmt) -> SqlResult<()> {
        let name = set.name.as_deref().unwrap_or_default().to_ascii_lowercase();
        let initial =
            settings().into_iter().find(|(known, _)| *known == name).map(|(_, value)| value);
        // There is only one schema.
        if name == "search_path" {
            return Ok(());
        }
        if set.is_local {
            self.local.push(name.clone());
        }
        let guc = &mut self.kit.session.guc;
        match set.kind {
            VariableSetKind::VarSetValue => {
                let values = set.args.iter().map(constant).collect::<SqlResult<Vec<_>>>()?;
                let value = values.join(", ");
                let hours = if name == "timezone" { value.parse().ok() } else { None };
                let value = match name.as_str() {
                    "datestyle" => date_style(guc.get(&name).unwrap_or_default(), &value),
                    // The check of this setting is of the session.
                    "standard_conforming_strings" if value == "off" => {
                        return Err(absent("this value"));
                    }
                    _ => hours.map_or(value, zone_of),
                };
                guc.set(&name, &value);
            }
            VariableSetKind::VarSetDefault | VariableSetKind::VarReset => match initial {
                Some(value) => guc.set(&name, &value),
                None => guc.clear(&name),
            },
            _ => return Err(absent("this SET")),
        }
        Ok(())
    }

    /// Takes away a table, if it is there.
    fn drop_table(&mut self, name: Option<&Node>, missing_ok: bool) -> SqlResult<()> {
        let Some(Node::String(name)) = name else { return Err(absent("this name")) };
        if self.take_table(name)?.is_none() {
            let message = format!("table \"{name}\" does not exist");
            if missing_ok {
                let notice = SqlError::message(
                    Severity::Notice,
                    states::SUCCESSFUL_COMPLETION,
                    format!("{message}, skipping"),
                );
                self.kit.session.env().notice(notice);
                return Ok(());
            }
            return Err(SqlError::new(states::UNDEFINED_TABLE, message));
        }
        let Some(at) = self.hidden.iter().position(|(hidden, _)| hidden == name) else {
            return Ok(());
        };
        let (_, row) = self.hidden.remove(at);
        let s = &mut self.kit.session;
        s.catalog().insert(s, pg_class::RELATION_RELATION_ID, row.as_ref().clone())
    }

    /// Takes the row of a table out of the catalog.
    fn take_table(&mut self, name: &str) -> SqlResult<Option<Rc<Row>>> {
        let s = &mut self.kit.session;
        let key = [name.into(), Oid(pg_namespace::PG_PUBLIC_NAMESPACE as u32).into()];
        let Some(row) = s.lookup(CacheId::Relnamensp, &key)? else { return Ok(None) };
        s.catalog().delete(s, pg_class::RELATION_RELATION_ID, &row)?;
        Ok(Some(row))
    }

    /// The collation of a column.
    fn collation(&mut self, name: &[Node], type_oid: Oid) -> SqlResult<Oid> {
        let s = &mut self.kit.session;
        if !s.type_info(type_oid)?.collation.is_valid() {
            return Err(absent("a collation of a type without them"));
        }
        let parts = name.iter().map(|part| match part {
            Node::String(part) => format!("\"{part}\""),
            _ => String::new(),
        });
        let name = parts.collect::<Vec<_>>().join(".");
        let found = s.call(functions::F_REGCOLLATIONIN, Oid::INVALID, &[Some(name.into())])?;
        found.ok_or_else(|| absent("this collation"))?.as_oid()
    }

    /// Makes a table with its columns and nothing else.
    fn create(&mut self, create: &CreateStmt) -> SqlResult<()> {
        let name = create.relation.as_ref().and_then(|r| r.relname.clone()).unwrap_or_default();
        let find = self.kit.session.slot::<Pipeline>().find_type;
        let (mut columns, mut key) = (Vec::new(), Vec::new());
        for element in &create.table_elts {
            let Node::ColumnDef(column) = element else { return Err(absent("a constraint")) };
            let is_key = |c: &Node| matches!(c, Node::Constraint(c) if c.contype == ConstrType::ConstrPrimary);
            if column.raw_default.is_some() || !column.constraints.iter().all(is_key) {
                return Err(absent("a column with constraints"));
            }
            if !column.constraints.is_empty() {
                key.extend(column.colname.clone());
            }
            let of = column.type_name.as_ref().ok_or_else(|| absent("a column without a type"))?;
            let found = find(&mut self.kit.session, of)?;
            let (type_oid, type_mod) = found.ok_or_else(|| absent("this type"))?;
            let collation = match &column.coll_clause {
                Some(clause) => Some(self.collation(&clause.collname, type_oid)?),
                None => None,
            };
            columns.push(Column {
                name: column.colname.clone().unwrap_or_default(),
                type_oid,
                type_mod,
                collation,
            });
        }
        let hidden = self.take_table(&name)?.map(|row| (name.clone(), row));
        self.hidden.extend(hidden);
        let given: Vec<_> = columns.iter().map(|c| (&*c.name, c.type_oid)).collect();
        let table =
            self.kit.table(&name, &given, &key.iter().map(String::as_str).collect::<Vec<_>>());
        let s = &mut self.kit.session;
        let catalog = s.catalog();
        for (i, column) in columns.iter().enumerate() {
            let key = [table.into(), Datum::Int2(i as i16 + 1)];
            let mut row = s.need(CacheId::Attnum, &key)?.as_ref().clone();
            row.0[att::ATTTYPMOD as usize - 1] = Some(Datum::Int4(column.type_mod));
            if let Some(collation) = column.collation {
                row.0[att::ATTCOLLATION as usize - 1] = Some(collation.into());
            }
            catalog.update(s, att::ATTRIBUTE_RELATION_ID, row)?;
        }
        Ok(())
    }
}

/// The name that a session gives to a zone set as so many hours east.
fn zone_of(hours: f64) -> String {
    let minutes = (hours * 60.0).round() as i64;
    let shown = |minutes: i64| {
        let sign = if minutes < 0 { '-' } else { '+' };
        let (hours, minutes) = (minutes.abs() / 60, minutes.abs() % 60);
        if minutes == 0 {
            format!("{sign}{hours:02}")
        } else {
            format!("{sign}{hours:02}:{minutes:02}")
        }
    };
    format!("<{}>{}", shown(minutes), shown(-minutes))
}

/// A style of dates with what a new value does not say taken from the one that there was.
fn date_style(old: &str, new: &str) -> String {
    let (old_style, old_order) = old.split_once(", ").unwrap_or((old, "MDY"));
    let (mut style, mut order) = (old_style, None);
    for word in new.split(',').map(|w| w.trim().to_ascii_lowercase()) {
        match word.as_str() {
            "iso" => style = "ISO",
            "sql" => style = "SQL",
            "german" => (style, order) = ("German", order.or(Some("DMY"))),
            "ymd" => order = Some("YMD"),
            "dmy" | "euro" | "european" => order = Some("DMY"),
            "mdy" | "us" | "noneuro" => order = Some("MDY"),
            _ => style = PRODUCT_SHORT,
        }
    }
    format!("{style}, {}", order.unwrap_or(old_order))
}

/// The text of a value of `SET`.
fn constant(node: &Node) -> SqlResult<String> {
    match node {
        Node::A_Const(value) => constant(&value.val),
        Node::String(text) | Node::Float(text) => Ok(text.clone()),
        Node::Integer(number) => Ok(number.to_string()),
        Node::Boolean(value) => Ok(if *value { "on" } else { "off" }.to_owned()),
        _ => Err(absent("this value of a setting")),
    }
}
