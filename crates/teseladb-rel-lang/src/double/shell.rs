//! A shell over a session in memory with the parser, the catalogs and the functions of the simple types, for the tests of
//! the definitions: it runs the commands of this crate, and enough of those of the others to have what they need.

use std::rc::Rc;

use teseladb_rel_catalog::RelCatalog;
use teseladb_rel_catalog::bootstrap::initial;
use teseladb_rel_catalog::dependency::{
    Deletion, Droppers, drop_by_id, drop_objects, shared_rows_on,
};
use teseladb_rel_catalog::forms::*;
use teseladb_rel_catalog::known::PG_PUBLIC_NAMESPACE;
use teseladb_rel_catalog::lease::{Leases, MemoryHost};
use teseladb_rel_catalog::namespace::{Lookup, access_temp_namespace, range_var_relid};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::{pg_authid, pg_class, pg_constraint as con, pg_language};
use teseladb_rel_core::services::{Isolation, Spi};
use teseladb_rel_core::{
    CacheId, FnTable, Oid, Row, Services, Session, Severity, SqlError, SqlResult, TupleDesc,
};
use teseladb_rel_nodes::hooks::{CommandTag, Definitions, StatementContext};
use teseladb_rel_nodes::partition::partition_desc;
use teseladb_rel_nodes::pipeline::{Dest, Pipeline};
use teseladb_rel_nodes::*;
use teseladb_rel_parse::analyze::state::ParseState;
use teseladb_rel_parse::analyze::type_name::{column_def_collation, typename_type_id_and_mod};
use teseladb_rel_testkit::Kit;

use super::objects::{self, Column, Index};
use super::store::{Others, Shared};
use super::views::{self, Merge};
use super::{keys, resolve, rows, sql, tell};
use crate::function_ddl::{self, NewFunction};
use crate::language::at_level;
use crate::links::Links;
use crate::partition::{self, ensure_indexes};
use crate::tables::{TABLES, WITH_TRIGGERS, open, permit};
use crate::trigger_ddl::{self, Which, clone_row_triggers};
use crate::utility::{self, Command};
use crate::{event_trigger, inheritance, policy};

/// The session and what it said.
pub struct Shell {
    pub kit: Kit,
    /// The statements the commands ran.
    pub merge: Rc<Merge>,
    /// What other transactions do.
    pub others: Rc<Others>,
}

/// The rows of a command, as texts.
#[derive(Default)]
struct Lines(Vec<Row>);

impl Dest for Lines {
    fn start(&mut self, _: &mut Session, _: &Rc<TupleDesc>) -> SqlResult<()> {
        Ok(())
    }

    fn row(&mut self, _: &mut Session, row: &Row) -> SqlResult<bool> {
        self.0.push(row.clone());
        Ok(true)
    }
}

/// The fields of an error or of a notice, as the vectors have them.
fn told(e: &SqlError) -> String {
    let severity = match e.severity {
        Severity::Notice => "NOTICE",
        Severity::Warning => "WARNING",
        Severity::Info => "INFO",
        Severity::Error => "ERROR",
        _ => "?",
    };
    let some = |field: &Option<String>| field.clone().unwrap_or_default();
    let f = &e.fields;
    let fields = [
        severity.to_owned(),
        e.code.as_str().to_owned(),
        e.message.clone(),
        some(&f.detail),
        some(&f.hint),
        f.position.map(|p| p.to_string()).unwrap_or_default(),
        some(&f.schema),
        some(&f.table),
        some(&f.column),
        some(&f.constraint),
    ];
    format!("=> {}", fields.join("\t").trim_end().replace('\n', "\\n"))
}

impl Shell {
    pub fn new() -> Shell {
        let first = initial().expect("the initial catalogs");
        let versions = Rc::new(Leases::new(Rc::new(MemoryHost::new())));
        let catalog = Rc::new(RelCatalog::new(&first, versions).expect("the catalogs"));
        let mut services = None;
        let merge = Rc::new(Merge::default());
        let spi: Rc<dyn Spi> = merge.clone();
        let others = Rc::new(Others::default());
        let mut kit = Kit::with_catalogs(&[], first.tables, |given| {
            let store = Rc::new(Shared { inner: given.store.clone(), others: others.clone() });
            let given = Services { catalog, store, spi: spi.clone(), ..given };
            services = Some(given.clone());
            given
        });
        let mut functions = FnTable::default();
        teseladb_rel_types::register(&mut functions);
        teseladb_rel_catalog::register(&mut functions);
        crate::register(&mut functions);
        functions.add(&tell::FUNCTIONS);
        functions.add(&views::FUNCTIONS);
        functions.add(&keys::FUNCTIONS);
        let (user, database) = (kit.session.user, kit.session.database);
        let services = services.expect("the services");
        let mut session =
            teseladb_rel_testkit::session(services, Rc::new(functions), user, database);
        let s = &mut session;
        teseladb_rel_types::prepare(s);
        teseladb_rel_parse::prepare(s);
        crate::prepare(s);
        s.slot::<Pipeline>().evaluate = sql::evaluate;
        s.slot::<Pipeline>().deparse = |s, node, table, _| resolve::written(s, node, table);
        *s.slot::<CommandTag>() = CommandTag(sql::tag);
        *s.slot::<Definitions>() = Definitions(resolve::define);
        *s.slot::<Links>() = Links {
            clone_index: objects::clone_index,
            clone_foreign_keys: |_, _, _| Ok(()),
            detach_foreign_keys: |_, _, _| Ok(()),
            partition_text: keys::partition_text,
            drop_identity: |_, _, _| Ok(()),
            shell_type: objects::shell_type,
            ..Links::default()
        };
        views::install(s);
        s.txn().begin(s, Isolation::ReadCommitted, false, false).expect("a transaction");
        super::add_plpgsql(s);
        super::programs::open_schema(s).expect("the schema");
        s.txn().commit(s).expect("the end");
        let droppers = &mut s.slot::<Droppers>().by_catalog;
        droppers.insert(PgClass::CATALOG, objects::drop_relation);
        for of in [PgEventTrigger::CATALOG, PgType::CATALOG, PgConstraint::CATALOG] {
            droppers.insert(of, |s, of, _| drop_by_id(s, of));
        }
        kit.session = session;
        Shell { kit, merge, others }
    }

    /// Runs a statement in a transaction of its own. Gives its rows, its notices and its error.
    pub fn run(&mut self, text: &str) -> Vec<String> {
        let s = &mut self.kit.session;
        self.kit.notices.borrow_mut().clear();
        s.txn().begin(s, Isolation::ReadCommitted, false, false).expect("a transaction");
        let result = match text.strip_prefix('\\') {
            Some("texts") => Ok(self.merge.told()),
            Some(asked) => super::dump::run(s, asked),
            None => {
                self.merge.texts.borrow_mut().clear();
                statement(s, text)
            }
        };
        let mut out: Vec<String> = Vec::new();
        for notice in self.kit.notices.borrow().iter() {
            if !matches!(notice.severity, Severity::Debug(_)) {
                out.push(told(notice));
            }
        }
        match result {
            Ok(rows) => {
                out.extend(rows.iter().map(|r| match r.strip_prefix("TAG\t") {
                    Some(_) => format!("=> {r}"),
                    None => format!("=> ROW\t{r}").trim_end().to_owned(),
                }));
                s.txn().commit(s).expect("the end");
            }
            Err(error) => {
                out.push(told(&error));
                s.txn().rollback(s).expect("the end");
                // The session puts back the variables of what did not end.
                s.guc.clear("search_path");
            }
        }
        out
    }
}

/// Runs a statement. Gives the tag of the ones that fill a relation.
fn statement(s: &mut Session, text: &str) -> SqlResult<Vec<String>> {
    s.slot::<StatementContext>().text = Some(text.into());
    let parsed = teseladb_rel_parse::parse(s, text)?;
    let [raw] = &parsed[..] else { panic!("one statement: {text}") };
    let command = raw.stmt.as_ref().expect("a statement");
    let analyzed = views::analyzed(s, command, text)?;
    let tagged = analyzed.is_some() || matches!(command, Node::RefreshMatViewStmt(_));
    let command = analyzed.as_ref().unwrap_or(command);
    let mut tag = String::new();
    event_trigger::around(s, command, |s| {
        tag = run(s, command, text)?;
        Ok(())
    })?;
    Ok(tagged.then(|| format!("TAG\t{tag}")).into_iter().collect())
}

fn run(s: &mut Session, command: &Node, text: &str) -> SqlResult<String> {
    match command {
        Node::CreateStmt(n) => {
            let table = crate::tables::address(create_table(s, n, text)?);
            event_trigger::collect(s, table, ObjectAddress::default(), command)
        }
        Node::IndexStmt(n) => {
            let index = crate::tables::address(create_index(s, n, text)?);
            event_trigger::collect(s, index, ObjectAddress::default(), command)
        }
        Node::InsertStmt(_) | Node::UpdateStmt(_) | Node::DeleteStmt(_) => {
            rows::statement(s, command, text)
        }
        Node::AlterTableStmt(n) => {
            event_trigger::alter_table_start(s, command);
            alter(s, n, text)?;
            event_trigger::alter_table_end(s);
            Ok(())
        }
        Node::DropStmt(n) => drop_named(s, n),
        Node::GrantStmt(n) if !n.is_grant => keys::revoke(s, n),
        // Nobody asks here for the privileges on a table.
        Node::GrantStmt(_) => Ok(()),
        Node::DropOwnedStmt(n) => drop_owned(s, n),
        // The functions of the event triggers are not run in their language here.
        Node::CreateFunctionStmt(n) if tell::is_one(n) => create_function(s, n),
        Node::CreateRoleStmt(n) => create_role(s, n),
        Node::VariableSetStmt(n) => {
            let Some(Node::A_Const(c)) = n.args.first() else { panic!("{n:?}") };
            let name = c.val.as_string().expect("a value").to_owned();
            if n.name.as_deref() == Some("role") {
                // The first superuser of the reference is not called as the one here.
                s.user = match &*name {
                    "ref" => Oid(pg_authid::BOOTSTRAP_SUPERUSERID as u32),
                    name => s.need(CacheId::Authname, &[name.into()])?.oid(1)?,
                };
            } else {
                s.guc.set(n.name.as_deref().expect("a name"), &name);
            }
            Ok(())
        }
        other => {
            let plan = PlannedStmt { utility_stmt: Some(other.clone()), ..PlannedStmt::default() };
            let command = Command { plan: &plan, text, params: &Vec::new().into(), atomic: false };
            // As the session does with what is outside a transaction block.
            let done =
                at_level(s, false, |s| utility::process(s, &command, &mut Lines::default()))?;
            return Ok(done.unwrap_or_else(|| panic!("{other:?}")).tag);
        }
    }?;
    Ok(String::new())
}

fn create_role(s: &mut Session, n: &CreateRoleStmt) -> SqlResult<()> {
    let oid = s.catalog().new_oid(s, PgAuthid::CATALOG)?;
    let on = |name: &str| {
        n.options.iter().any(|o| {
            matches!(o, Node::DefElem(d) if d.defname.as_deref() == Some(name)
            && matches!(&d.arg, Some(Node::Boolean(true))))
        })
    };
    let row = PgAuthid {
        oid,
        rolname: n.role.clone().expect("a name"),
        rolsuper: on("superuser"),
        rolbypassrls: on("bypassrls"),
        rolinherit: true,
        rolconnlimit: -1,
        ..PgAuthid::default()
    };
    s.catalog().insert(s, PgAuthid::CATALOG, row.row())
}

fn create_function(s: &mut Session, n: &CreateFunctionStmt) -> SqlResult<()> {
    let name = n.funcname.last().and_then(Node::as_string).expect("a name");
    let of = n.return_type.as_ref().expect("a result");
    let form = PgProc {
        proname: name.to_owned(),
        pronamespace: PG_PUBLIC_NAMESPACE,
        proowner: s.user,
        prolang: pg_language::INTERNALLANGUAGE_ID,
        prokind: b'f',
        provolatile: b'v',
        proparallel: b'u',
        prorettype: typename_type_id_and_mod(s, of, None)?.0,
        prosrc: name.to_owned(),
        ..PgProc::default()
    };
    function_ddl::define(s, NewFunction { form, ..NewFunction::default() }).map(|_| ())
}

fn columns_of(s: &mut Session, parent: Oid) -> SqlResult<Vec<Column>> {
    let table = s.relation(parent)?;
    let own = teseladb_rel_catalog::relcache::constraints(s, parent)?;
    let mut columns = Vec::new();
    for (number, a) in (1i16..).zip(&table.desc.attributes) {
        if a.dropped {
            continue;
        }
        let of = own.iter().find(|c| {
            c.contype == con::CONSTRAINT_NOTNULL
                && c.conkey.as_ref().is_some_and(|k| k.contains(&number))
        });
        columns.push(Column {
            name: a.name.to_string(),
            of: a.type_oid,
            typmod: a.type_mod,
            collation: a.collation,
            not_null: of.map(|c| c.conname.clone()),
            generated: a.generated,
            local: false,
            inherited: 1,
        });
    }
    Ok(columns)
}

fn own_column(s: &mut Session, table: &str, d: &ColumnDef, text: &str) -> SqlResult<Column> {
    let name = d.colname.clone().expect("a name");
    let of = d.type_name.as_ref().expect("a type");
    let (of, typmod) = typename_type_id_and_mod(s, of, Some(text))?;
    let kinds: Vec<&Constraint> = d
        .constraints
        .iter()
        .filter_map(|c| if let Node::Constraint(c) = c { Some(&**c) } else { None })
        .collect();
    let has = |kind| kinds.iter().any(|c| c.contype == kind);
    let not_null = has(ConstrType::ConstrNotnull) || has(ConstrType::ConstrPrimary);
    Ok(Column {
        collation: column_def_collation(s, d, of, Some(text))?,
        of,
        typmod,
        not_null: not_null.then(|| format!("{table}_{name}_not_null")),
        generated: if has(ConstrType::ConstrGenerated) { b's' } else { 0 },
        local: true,
        inherited: 0,
        name,
    })
}

fn create_table(s: &mut Session, n: &CreateStmt, text: &str) -> SqlResult<Oid> {
    let name = n.relation.as_ref().and_then(|r| r.relname.clone()).expect("a name");
    let mut parents = Vec::new();
    for parent in &n.inh_relations {
        let Node::RangeVar(parent) = parent else { panic!("{parent:?}") };
        parents.push(open(s, parent, 4)?);
    }
    let mut columns: Vec<Column> = Vec::new();
    for parent in &parents {
        for column in columns_of(s, parent.oid)? {
            match columns.iter_mut().find(|c| c.name == column.name) {
                Some(known) => known.inherited += 1,
                None => columns.push(column),
            }
        }
    }
    let mut keys: Vec<(Vec<String>, bool, Option<String>)> = Vec::new();
    let mut checks = Vec::new();
    let mut defaults = Vec::new();
    for element in &n.table_elts {
        match element {
            Node::ColumnDef(d) => {
                let column = own_column(s, &name, d, text)?;
                for c in &d.constraints {
                    if let Node::Constraint(c) = c {
                        let name = column.name.clone();
                        match c.contype {
                            ConstrType::ConstrPrimary => keys.push((vec![name], true, None)),
                            ConstrType::ConstrUnique => keys.push((vec![name], false, None)),
                            ConstrType::ConstrCheck => checks.push((**c).clone()),
                            ConstrType::ConstrDefault => defaults.push((name, c.raw_expr.clone())),
                            _ => {}
                        }
                    }
                }
                match columns.iter_mut().find(|c| c.name == column.name) {
                    Some(known) => known.local = true,
                    None => columns.push(column),
                }
            }
            Node::Constraint(c) if c.contype == ConstrType::ConstrCheck => {
                checks.push((**c).clone());
            }
            Node::Constraint(c) => {
                let of = c.keys.iter().filter_map(Node::as_string).map(str::to_owned).collect();
                keys.push((of, c.contype == ConstrType::ConstrPrimary, c.conname.clone()));
            }
            other => panic!("{other:?}"),
        }
    }
    for (of, primary, _) in &keys {
        for column in columns.iter_mut().filter(|c| *primary && of.contains(&c.name)) {
            let constraint = format!("{name}_{}_not_null", column.name);
            column.not_null.get_or_insert(constraint);
        }
    }
    let kind = match n.partspec {
        Some(_) => pg_class::RELKIND_PARTITIONED_TABLE,
        None => pg_class::RELKIND_RELATION,
    };
    let is_temporary = n.relation.as_ref().is_some_and(|r| r.relpersistence == b't');
    let schema = if is_temporary { access_temp_namespace(s)?.schema } else { PG_PUBLIC_NAMESPACE };
    let table = objects::relation_in(s, schema, &name, kind, &columns)?;
    for (name, value) in defaults {
        let number = columns.iter().position(|c| c.name == name).expect("a column") as i16 + 1;
        s.slot::<rows::Kept>().defaults.insert((table, number), value.expect("a value"));
    }
    let owner = ObjectAddress::new(PgNamespace::CATALOG, PG_PUBLIC_NAMESPACE);
    let how = teseladb_rel_catalog::dependency::DependencyType::Normal;
    teseladb_rel_catalog::dependency::record(s, crate::tables::address(table), owner, how)?;
    if let Some(bound) = &n.partbound {
        let parent = parents[0].oid;
        let transform = s.slot::<teseladb_rel_nodes::definitions::Definitions>().partition_bound;
        partition::define_bound(s, table, parent, bound, text)?;
        let given = transform(s, parent, bound, text)?;
        let kept = teseladb_rel_nodes::partition::partition_bound(s, table)?.expect("a bound");
        assert_eq!(to_text(&given), to_text(&*kept));
    }
    let of: Vec<Oid> = parents.iter().map(|p| p.oid).collect();
    inheritance::store_parents(s, table, &of, n.partbound.is_some())?;
    if let Some(spec) = &n.partspec {
        partition::define_key(s, table, spec, text)?;
    }
    for parent in &of {
        for check in teseladb_rel_catalog::relcache::constraints(s, *parent)? {
            if check.contype == con::CONSTRAINT_CHECK && !check.connoinherit {
                let expr = from_text::<Node>(check.conbin.as_ref().expect("a condition"));
                let mut expr = vec![expr.expect("a condition")];
                expr = partition_map(s, expr, table, *parent)?;
                objects::check(s, table, &check.conname, &expr[0], (false, 1, false))?;
            }
        }
    }
    for check in &checks {
        let relation = s.relation(table)?;
        let mut p = ParseState { text: Some(text), ..ParseState::default() };
        let raw = check.raw_expr.as_ref().expect("a condition");
        let expr = resolve::expression(s, &mut p, raw, &[(relation, None)])?;
        let given = check.conname.clone().unwrap_or_else(|| format!("{name}_check"));
        objects::check(s, table, &given, &expr, (true, 0, check.is_no_inherit))?;
    }
    if n.partbound.is_some() {
        ensure_indexes(s, of[0], table)?;
        clone_row_triggers(s, of[0], table)?;
    }
    for (of, primary, name) in keys {
        let place = |k: &String| columns.iter().position(|c| c.name == *k).expect("a column");
        let given = Index {
            name,
            columns: of.iter().map(|k| place(k) as i16 + 1).collect(),
            unique: true,
            primary,
            constraint: true,
            valid: true,
            cloned: false,
            predicate: None,
        };
        objects::index(s, table, &given)?;
    }
    Ok(table)
}

fn partition_map(
    s: &mut Session,
    mut exprs: Vec<Node>,
    to: Oid,
    from: Oid,
) -> SqlResult<Vec<Node>> {
    let (from, to) = (s.relation(from)?, s.relation(to)?);
    let map = teseladb_rel_nodes::partition::map_by_name(s, &to.desc, &from.desc, false)?;
    let row_type = to.row.oid(pg_class::RELTYPE)?;
    teseladb_rel_nodes::partition::map_variables(&mut exprs, 1, &map, row_type)?;
    Ok(exprs)
}

fn create_index(s: &mut Session, n: &IndexStmt, text: &str) -> SqlResult<Oid> {
    let var = n.relation.as_ref().expect("a table");
    let table = open(s, var, 5)?;
    let mut columns = Vec::new();
    for element in &n.index_params {
        let Node::IndexElem(element) = element else { panic!("{element:?}") };
        let name = element.name.as_deref().expect("a column");
        let at = table.desc.attributes.iter().position(|a| *a.name == *name);
        columns.push(at.expect("a column") as i16 + 1);
    }
    let partitioned = table.kind == pg_class::RELKIND_PARTITIONED_TABLE;
    let partitions =
        if partitioned { partition_desc(s, table.oid, true)?.oids.clone() } else { Vec::new() };
    let predicate = match &n.where_clause {
        Some(raw) => {
            let mut p = ParseState { text: Some(text), ..ParseState::default() };
            let expr = resolve::expression(s, &mut p, raw, &[(table.clone(), None)])?;
            Some(to_text(&Node::List(vec![expr])))
        }
        None => None,
    };
    let given = Index {
        predicate,
        name: n.idxname.clone(),
        columns,
        unique: n.unique,
        valid: var.inh || partitions.is_empty(),
        ..Index::default()
    };
    let (index, _) = objects::index(s, table.oid, &given)?;
    if var.inh {
        for partition in partitions {
            ensure_indexes(s, table.oid, partition)?;
        }
    }
    Ok(index)
}

const PARTITIONED: [u8; 2] =
    [pg_class::RELKIND_PARTITIONED_TABLE, pg_class::RELKIND_PARTITIONED_INDEX];

fn alter(s: &mut Session, n: &AlterTableStmt, text: &str) -> SqlResult<()> {
    let var = n.relation.as_ref().expect("a table");
    let index = n.objtype == ObjectType::ObjectIndex;
    let table = if index {
        let oid = range_var_relid(s, var, Lookup::default(), None)?;
        s.relation(oid)?
    } else {
        open(s, var, 8)?
    };
    event_trigger::alter_table_relation(s, table.oid);
    for command in &n.cmds {
        event_trigger::alter_table_change(s);
        let Node::AlterTableCmd(command) = command else { panic!("{command:?}") };
        use AlterTableType as A;
        let partition = match &command.def {
            Some(Node::PartitionCmd(p)) => Some(&**p),
            _ => None,
        };
        let parent = match &command.def {
            Some(Node::RangeVar(p)) => Some(&**p),
            _ => None,
        };
        let named = command.name.as_deref().unwrap_or_default();
        let (which, fires, action) = match command.subtype {
            A::AtAddConstraint => {
                let Some(Node::Constraint(c)) = &command.def else { panic!("{command:?}") };
                assert_eq!(c.contype, ConstrType::ConstrForeign);
                keys::add(s, &table, c)?;
                continue;
            }
            A::AtAttachPartition => {
                permit(s, "ATTACH PARTITION", &table, &PARTITIONED)?;
                let mut command = partition.expect("a partition").clone();
                // What the analysis of the statement does.
                if table.kind == pg_class::RELKIND_PARTITIONED_TABLE
                    && let Some(bound) = &mut command.bound
                {
                    **bound = partition::transform_bound(s, table.oid, bound, text)?;
                }
                let (_, checks) = partition::attach(s, table.oid, &command, text)?;
                checks.iter().try_for_each(|c| c.check(s))?;
                continue;
            }
            A::AtDetachPartition => {
                permit(s, "DETACH PARTITION", &table, &PARTITIONED[..1])?;
                let command = partition.expect("a partition");
                let name = command.name.as_ref().expect("a name");
                partition::detach(s, table.oid, name, command.concurrent)?;
                continue;
            }
            A::AtDetachPartitionFinalize => {
                permit(s, "DETACH PARTITION ... FINALIZE", &table, &PARTITIONED[..1])?;
                let name = partition.and_then(|p| p.name.as_ref()).expect("a name");
                partition::detach_finalize(s, table.oid, name)?;
                continue;
            }
            A::AtAddInherit => {
                permit(s, "INHERIT", &table, &TABLES[..1])?;
                inheritance::check_can_change(&table)?;
                inheritance::add_parent(s, &table, parent.expect("a parent"))?;
                continue;
            }
            A::AtDropInherit => {
                permit(s, "NO INHERIT", &table, &TABLES[..1])?;
                inheritance::check_can_change(&table)?;
                inheritance::drop_parent(s, &table, parent.expect("a parent"))?;
                continue;
            }
            A::AtEnableRowSecurity => {
                policy::enable(s, &table, true)?;
                continue;
            }
            A::AtDisableRowSecurity => {
                policy::enable(s, &table, false)?;
                continue;
            }
            A::AtForceRowSecurity => {
                policy::force(s, &table, true)?;
                continue;
            }
            A::AtNoForceRowSecurity => {
                policy::force(s, &table, false)?;
                continue;
            }
            A::AtEnableTrig => (Which::Named(named), b'O', "ENABLE TRIGGER"),
            A::AtEnableAlwaysTrig => (Which::Named(named), b'A', "ENABLE ALWAYS TRIGGER"),
            A::AtEnableReplicaTrig => (Which::Named(named), b'R', "ENABLE REPLICA TRIGGER"),
            A::AtDisableTrig => (Which::Named(named), b'D', "DISABLE TRIGGER"),
            A::AtEnableTrigAll | A::AtEnableTrigUser => (Which::All, b'O', "ENABLE TRIGGER"),
            A::AtDisableTrigAll | A::AtDisableTrigUser => (Which::All, b'D', "DISABLE TRIGGER"),
            other => panic!("{other:?}"),
        };
        let user = matches!(command.subtype, A::AtEnableTrigUser | A::AtDisableTrigUser);
        permit(s, action, &table, &WITH_TRIGGERS)?;
        trigger_ddl::enable_disable(s, &table, which, fires, user, var.inh, 6)?;
    }
    Ok(())
}

fn drop_named(s: &mut Session, n: &DropStmt) -> SqlResult<()> {
    let mut found = Vec::new();
    for object in &n.objects {
        if n.remove_type == ObjectType::ObjectEventTrigger {
            let name = object.as_string().expect("a name");
            let trigger = event_trigger::trigger_oid(s, name, false)?;
            found.push(ObjectAddress::new(PgEventTrigger::CATALOG, trigger));
            continue;
        }
        let Node::List(names) = object else { panic!("{object:?}") };
        let names: Vec<&str> = names.iter().filter_map(Node::as_string).collect();
        let class = |s: &mut Session, name: &str| -> SqlResult<Oid> {
            let var = RangeVar { relname: Some(name.to_owned()), inh: true, ..RangeVar::default() };
            open(s, &var, 8).map(|r| r.oid)
        };
        found.push(match n.remove_type {
            ObjectType::ObjectTrigger => {
                let table = class(s, names[0])?;
                let trigger = trigger_ddl::trigger_oid(s, table, names[1], false)?;
                ObjectAddress::new(PgTrigger::CATALOG, trigger)
            }
            ObjectType::ObjectPolicy => {
                let table = class(s, names[0])?;
                let policy = policy::policy_oid(s, table, names[1], false)?;
                ObjectAddress::new(PgPolicy::CATALOG, policy)
            }
            _ => crate::tables::address(class(s, names[0])?),
        });
    }
    let cascade = n.behavior == DropBehavior::DropCascade;
    drop_objects(s, &found, Deletion { cascade, ..Deletion::default() })
}

/// Of what the roles have, only their place in the policies.
fn drop_owned(s: &mut Session, n: &DropOwnedStmt) -> SqlResult<()> {
    let mut found = Vec::new();
    for role in &n.roles {
        let Node::RoleSpec(role) = role else { panic!("{role:?}") };
        let role = teseladb_rel_catalog::acl::rolespec_oid(s, role, false)?;
        let rows = shared_rows_on(s, PgAuthid::CATALOG, role)?;
        for row in rows.iter().filter(|r| r.classid == PgPolicy::CATALOG) {
            if !policy::remove_role(s, role, row.objid)? {
                found.push(ObjectAddress::new(row.classid, row.objid));
            }
        }
    }
    drop_objects(s, &found, Deletion::default())
}

/// Runs the statements of a file with the answers of the reference, and says which ones differ.
pub fn compare(vectors: &str) {
    let mut shell = Shell::new();
    let mut lines = vectors.lines().peekable();
    let mut wrong = Vec::new();
    while let Some(text) = lines.next() {
        if text == "-- case" {
            shell = Shell::new();
            continue;
        }
        let mut wanted = Vec::new();
        while let Some(line) = lines.next_if(|l| l.starts_with("=> ")) {
            wanted.push(line.trim_end().to_owned());
        }
        let got = shell.run(text);
        if got != wanted {
            let show = |l: &[String]| l.join("\n    ");
            wrong.push(format!(
                "{text}\n  wanted\n    {}\n  got\n    {}",
                show(&wanted),
                show(&got)
            ));
        }
    }
    assert!(wrong.is_empty(), "{} differ\n{}", wrong.len(), wrong.join("\n"));
}
