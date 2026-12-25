//! Where the crates of the relational layer meet (036 T013): the functions of all of them, the services of a core and those
//! of a session over it. Nothing else knows them all.

use std::rc::Rc;

use teseladb_rel_catalog::RelCatalog;
use teseladb_rel_catalog::bootstrap::{BOOTSTRAP_SUPERUSER, Initial};
use teseladb_rel_catalog::dependency::LARGE_OBJECTS;
use teseladb_rel_catalog::lease::Host as _;
use teseladb_rel_catalog::lease::Leases;
use teseladb_rel_catalog::namespace::find_default_conversion;
use teseladb_rel_catalog::publication;
use teseladb_rel_catalog::syscache::PREPARED_CHANGE;
use teseladb_rel_core::large_object::LargeObjects;
use teseladb_rel_core::server_file::{ServerFiles, ServerPrograms};
use teseladb_rel_core::services::PreparedEnd;
use teseladb_rel_core::{
    Catalog, FnTable, HashMap, Oid, Relation, Services, Session, SqlError, SqlResult, Store, Txn,
};
use teseladb_rel_ddl::links::Links as DefinitionLinks;
use teseladb_rel_exec::{Published, Publishing, ViewQuery};
use teseladb_rel_lang::links::Links as LanguageLinks;
use teseladb_rel_lang::utility::Command;
use teseladb_rel_lang::{event_trigger, policy};
use teseladb_rel_nodes::explain::Explaining;
use teseladb_rel_nodes::file_rows::FileCopy;
use teseladb_rel_nodes::hooks::{
    CommandTag, ExpressionFacts, OutsideBlocks, SettingName, StatementContext, WrittenNumbers,
};
use teseladb_rel_nodes::pipeline::{Dest, Params, Pipeline, TopLevel, UtilityResult};
use teseladb_rel_nodes::{CmdType, Node, PlannedStmt, PlannedStmtOrigin};
use teseladb_rel_parse::jumble::identify;
use teseladb_rel_plan::explain::explain;
use teseladb_rel_plan::util::clauses::check_functions;
use teseladb_rel_plan::util::const_fold::{
    eval_const_expressions, fix_opfuncids, mutable_after_planning,
};
use teseladb_rel_store::kv::KvSource;
use teseladb_rel_store::temp::TempDisk;
use teseladb_rel_store::{RelStore, command, online};
use teseladb_rel_txn::port::Cluster;
use teseladb_rel_txn::service::Txns;
use teseladb_rel_txn::xact::{block, rmgr};
use teseladb_rel_txn::{locks, prepared, sequence, snapshot, xid};
use teseladb_rel_types::encoding::FindConversion;

use crate::channel::{Channel, Port};
use crate::limits::{self, Limits};
use crate::logical::past::{self, At, Fixed};
use crate::node::alone::{Alone, AloneTxn};
use crate::node::databases;
use crate::node::found::{self, Founder, Founding, Seed};
use crate::node::leases::{self, ClusterLeases, CoreLeases};
use crate::node::queue::Queue;
use crate::node::{self, Peers};
use crate::stat::spi::SessionSpi;
use crate::stat::store::SessionStore;
use crate::txn::{Beats, SessionTxn};
use crate::{copy, dispatch, guc, links, logical, notify, prepare, stat, views};

/// The functions of every crate.
#[must_use]
pub fn functions() -> FnTable {
    let mut table = FnTable::default();
    teseladb_rel_types::register(&mut table);
    teseladb_rel_data::register(&mut table);
    teseladb_rel_ddl::register(&mut table);
    teseladb_rel_catalog::register(&mut table);
    teseladb_rel_parse::register(&mut table);
    teseladb_rel_store::register(&mut table);
    teseladb_rel_lang::register(&mut table);
    teseladb_rel_exec::register(&mut table);
    teseladb_rel_admin::register(&mut table);
    teseladb_rel_parse::register(&mut table);
    teseladb_rel_ddl::register(&mut table);
    for of_txn in [
        xid::functions::FUNCTIONS,
        xid::commit_ts::FUNCTIONS,
        xid::multixact::FUNCTIONS,
        rmgr::FUNCTIONS,
        snapshot::FUNCTIONS,
        locks::functions::FUNCTIONS,
        locks::view::FUNCTIONS,
        sequence::functions::FUNCTIONS,
        prepared::functions::FUNCTIONS,
        teseladb_rel_plan::selfuncs::FUNCTIONS,
        guc::FUNCTIONS,
        views::FUNCTIONS,
        notify::FUNCTIONS,
    ] {
        table.add(of_txn);
    }
    logical::FUNCTIONS.into_iter().for_each(|of_logical| table.add(of_logical));
    stat::FUNCTIONS.into_iter().for_each(|of_stat| table.add(of_stat));
    for extension in teseladb_rel_ext::EXTENSIONS {
        table.add_extension(extension);
    }
    table
}

/// What the node gives to a core.
pub struct Place {
    /// The cluster as the core itself uses it, for no session.
    pub cluster: Rc<dyn Cluster>,
    /// The nodes.
    pub peers: Rc<dyn Peers>,
    /// The number of the core among those of the cluster.
    pub holder: u64,
    /// Where the keys that the nodes share begin.
    pub root: Vec<u8>,
    /// What opens the files of the server.
    pub files: ServerFiles,
    /// What runs its programs.
    pub programs: ServerPrograms,
}

/// The services the sessions of a core share.
pub struct Core {
    place: Place,
    functions: Rc<FnTable>,
    catalog: Rc<RelCatalog>,
    /// The catalogs of before, for the changes that are read later.
    history: Rc<RelCatalog>,
    store: RelStore,
    leases: Rc<CoreLeases>,
    /// What the variables are before anybody changes them.
    boot: Rc<HashMap<Rc<str>, Rc<str>>>,
    /// What it knows of the limits of its databases.
    limits: Rc<Limits>,
    /// When it was made.
    made: i64,
}

impl Core {
    /// The services of a core, with the catalogs as a new cluster has them.
    ///
    /// # Errors
    ///
    /// The catalogs do not fit together.
    pub fn new(place: Place, initial: &Initial) -> SqlResult<Core> {
        let source = Rc::new(Txns::new(place.cluster.clone()));
        let host = Rc::new(ClusterLeases::new(
            place.cluster.clone(),
            place.peers.clone(),
            source.clone(),
            place.holder,
            place.root.clone(),
        ));
        let leases = Rc::new(Leases::new(host.clone()));
        Ok(Core {
            functions: Rc::new(functions()),
            catalog: Rc::new(RelCatalog::new(initial, leases.clone())?),
            history: Rc::new(RelCatalog::new(initial, Rc::new(Fixed))?),
            store: RelStore::new(source),
            leases: Rc::new(CoreLeases::new(leases, host)),
            boot: Rc::new(guc::boot_values()),
            limits: Rc::default(),
            made: logical::admin::time_of(&*place.cluster),
            place,
        })
    }

    /// The same services, where what is only of a session goes to a disk when it does not fit in memory.
    #[must_use]
    pub fn with_disk(self, disk: Rc<dyn TempDisk>) -> Core {
        let source = Rc::new(Txns::new(self.place.cluster.clone()));
        Core { store: RelStore::with_disk(source, disk), ..self }
    }

    /// Makes the cluster if it is not made: the rows of its catalogs, those the core was made with. Gives whether it made
    /// it. A node calls it before it takes its first client.
    ///
    /// # Errors
    ///
    /// The ranges do not answer.
    pub fn found(
        &self,
        initial: &Initial,
        cluster: Rc<dyn Cluster>,
        port: Rc<dyn Port>,
    ) -> SqlResult<bool> {
        let txns = Rc::new(Txns::new(cluster));
        let store = RelStore::new(txns.clone());
        let founding = Rc::new(Founding::new(initial)?);
        let mut own = self.own(port.clone(), Oid::INVALID, store, txns.clone(), founding);
        own.slot::<Beats>().0 = Some(txns.clone());
        let host = self.leases.host.clone();
        let session = self.in_memory(port);
        Founder { initial, session: &session, source: txns, host }.found(&mut own)
    }

    /// Whether somebody made the cluster.
    ///
    /// # Errors
    ///
    /// The ranges do not answer.
    pub fn is_made(&self, s: &mut Session) -> SqlResult<bool> {
        Ok(self.leases.host.committed(s, Oid::INVALID)? > 0)
    }

    /// The rows each database of a new cluster begins with.
    ///
    /// # Errors
    ///
    /// A statement of the system fails.
    pub fn seed(&self, initial: &Initial, port: Rc<dyn Port>) -> SqlResult<Seed> {
        found::seed(initial, &self.in_memory(port))
    }

    /// Makes the sessions whose rows are in memory.
    fn in_memory(
        &self,
        port: Rc<dyn Port>,
    ) -> impl Fn(Oid, &Rc<Alone>, Rc<dyn Catalog>) -> SqlResult<Session> {
        move |database, alone, catalog| {
            let txn = Rc::new(AloneTxn(alone.clone()));
            Ok(self.own(port.clone(), database, RelStore::new(alone.clone()), txn, catalog))
        }
    }

    /// A session of the node itself, with every stage.
    fn own(
        &self,
        port: Rc<dyn Port>,
        database: Oid,
        store: RelStore,
        txn: Rc<dyn Txn>,
        catalog: Rc<dyn Catalog>,
    ) -> Session {
        let channel = Rc::new(Channel::new(port));
        let services = Services {
            catalog,
            store: Rc::new(store.clone()),
            txn,
            env: channel.clone(),
            spi: teseladb_rel_exec::spi(),
        };
        let functions = self.functions.clone();
        let mut session = Session::new(services, functions, BOOTSTRAP_SUPERUSER, database);
        channel.attach(&mut session);
        store.install(&mut session);
        fill(&mut session, &self.boot, self.place.files, self.place.programs);
        session
    }

    /// The leases of the core.
    #[must_use]
    pub fn leases(&self) -> &Rc<CoreLeases> {
        &self.leases
    }

    /// The nodes.
    #[must_use]
    pub fn peers(&self) -> &Rc<dyn Peers> {
        &self.place.peers
    }

    /// Where the keys that the nodes share begin.
    #[must_use]
    pub fn root(&self) -> &[u8] {
        &self.place.root
    }

    /// A session for a client that comes in, over a cluster of its own. It is of the first role and of no database until its
    /// start says others.
    #[must_use]
    pub fn session(&self, cluster: Rc<dyn Cluster>, port: Rc<dyn Port>) -> (Session, Rc<Txns>) {
        self.session_among(cluster, self.place.peers.clone(), port)
    }

    /// The same with its own way to the nodes, which looks at the session while it waits for them.
    #[must_use]
    pub fn session_among(
        &self,
        cluster: Rc<dyn Cluster>,
        peers: Rc<dyn Peers>,
        port: Rc<dyn Port>,
    ) -> (Session, Rc<Txns>) {
        let ends: [(_, PreparedEnd); 2] =
            [(PREPARED_CHANGE, leases::end_prepared), (stat::PREPARED, stat::end_prepared)];
        let txns = Rc::new(Txns::new(cluster.clone()).ending(&ends));
        let channel = Rc::new(Channel::new(port));
        let catalog: Rc<dyn Catalog> = self.catalog.clone();
        let store: Rc<dyn Store> = Rc::new(SessionStore(Rc::new(self.store.clone())));
        let services = Services {
            catalog,
            store,
            txn: Rc::new(SessionTxn(txns.clone())),
            env: channel.clone(),
            spi: Rc::new(SessionSpi(teseladb_rel_exec::spi())),
        };
        let mut session =
            Session::new(services, self.functions.clone(), BOOTSTRAP_SUPERUSER, Oid::INVALID);
        let s = &mut session;
        channel.attach(s);
        s.slot::<Beats>().0 = Some(txns.clone());
        node::attach(s, peers.clone());
        leases::attach(s, self.leases.clone());
        let host = self.leases.host.clone();
        databases::attach(
            s,
            databases::Place { cluster: cluster.clone(), source: txns.clone(), host },
        );
        logical::node::attach(s, cluster.clone(), self.place.root.clone());
        let (of, root) = (cluster.clone(), self.place.root.clone());
        let source: Rc<dyn KvSource> = txns.clone();
        let queue = move |database, backend| -> Rc<dyn notify::Bus> {
            let who = (database, backend);
            Rc::new(Queue::new(of.clone(), peers.clone(), source.clone(), root.clone(), who))
        };
        notify::attach_later(s, Rc::new(queue));
        logical::admin::attach(s, self.made);
        past::attach(s, self.past(cluster, channel));
        self.store.install(s);
        stat::install(s);
        limits::attach(s, self.limits.clone());
        fill(s, &self.boot, self.place.files, self.place.programs);
        (session, txns)
    }

    /// What makes a session of before for one of a client.
    fn past(&self, cluster: Rc<dyn Cluster>, env: Rc<Channel>) -> past::Make {
        let (catalog, functions) = (self.history.clone(), self.functions.clone());
        let (files, programs) = (self.place.files, self.place.programs);
        let boot = self.boot.clone();
        Rc::new(move |mark| {
            let txns = Rc::new(Txns::new(cluster.clone()));
            let ranges: Rc<dyn KvSource> = Rc::new(At { ranges: txns.clone(), mark });
            let store = RelStore::new(ranges.clone());
            let services = Services {
                catalog: catalog.clone(),
                store: Rc::new(store.clone()),
                txn: txns,
                env: env.clone(),
                spi: teseladb_rel_exec::spi(),
            };
            let functions = functions.clone();
            let mut session = Session::new(services, functions, BOOTSTRAP_SUPERUSER, Oid::INVALID);
            store.install(&mut session);
            fill(&mut session, &boot, files, programs);
            (session, ranges)
        })
    }
}

/// Fills the slots of a session: what each crate gives to the others.
fn fill(
    s: &mut Session,
    boot: &Rc<HashMap<Rc<str>, Rc<str>>>,
    files: ServerFiles,
    programs: ServerPrograms,
) {
    s.guc.set_boot(boot.clone());
    *s.slot::<ServerFiles>() = files;
    *s.slot::<ServerPrograms>() = programs;
    *s.slot::<FileCopy>() = copy::FILES;
    *s.slot::<LargeObjects>() = LARGE_OBJECTS;
    *s.slot::<OutsideBlocks>() = OutsideBlocks(block::prevent_in_transaction_block);
    *s.slot::<CommandTag>() = CommandTag(dispatch::command_tag);
    *s.slot::<WrittenNumbers>() = guc::WRITTEN;
    guc::install(s);
    *s.slot::<SettingName>() = SettingName(guc::check_name);
    *s.slot::<ExpressionFacts>() =
        ExpressionFacts { mutable: mutable_after_planning, functions: check_functions };
    teseladb_rel_types::prepare(s);
    teseladb_rel_data::prepare(s);
    teseladb_rel_parse::prepare(s);
    teseladb_rel_plan::prepare(s);
    teseladb_rel_lang::prepare(s);
    stat::install_functions(s);
    teseladb_rel_ext::prepare(s);
    teseladb_rel_ddl::install(s);
    s.slot::<LanguageLinks>().prepared_select = prepare::selected;
    s.slot::<LanguageLinks>().partition_text = teseladb_rel_parse::deparse::partition_text;
    *s.slot::<DefinitionLinks>() = DefinitionLinks {
        prepare_index: online::prepare,
        fill_index: online::build,
        leave_index: online::leave,
        renew_index: teseladb_rel_store::build::renew_index,
        orders_table: teseladb_rel_store::size::orders_table,
        truncate_triggers: teseladb_rel_exec::truncating,
        database_use: databases::users,
        stop_session: databases::stop,
        copy_database: databases::copy,
        forget_database: databases::forget,
    };
    *s.slot::<Publishing>() = Publishing(published);
    *s.slot::<ViewQuery>() = ViewQuery(teseladb_rel_parse::rewrite::view_query);
    *s.slot::<FindConversion>() = FindConversion(find_default_conversion);
    *s.slot::<links::Links>() = links::Links {
        reads_backward: teseladb_rel_exec::reads_backward,
        check_permissions: teseladb_rel_exec::check_permissions,
        argument: prepare::argument::argument,
        row_security: |s, table| {
            Ok(policy::status(s, table, Oid::INVALID, false)? == policy::Status::Enabled)
        },
        reset_sequences: |s| {
            sequence::reset(s);
            Ok(())
        },
        column_default: teseladb_rel_parse::rewrite::column_default,
        is_new_table: teseladb_rel_store::is_new_table,
        before_commit: teseladb_rel_ddl::table::on_commit::before_commit,
    };
    let stages = Pipeline {
        prepare: |s, node| {
            let mut node = eval_const_expressions(s, None, None, node)?;
            fix_opfuncids(s, &mut node)?;
            Ok(node)
        },
        execute: stat::workers::execute,
        evaluate: teseladb_rel_exec::evaluate,
        insert: teseladb_rel_exec::insert,
        utility,
        ..*s.slot::<Pipeline>()
    };
    dispatch::install(s, stages);
    *s.slot::<Explaining>() = Explaining {
        identify,
        prepared: |s, stmt, _, text| prepare::plans(s, stmt, text).map(|(_, p, v)| (p, v)),
        settings: guc::show_of_plans,
        ..*s.slot::<Explaining>()
    };
}

/// What a change of a table needs for its publications to send it.
fn published(s: &mut Session, table: &Rc<Relation>, command: CmdType) -> SqlResult<Published> {
    let desc = publication::relation_desc(s, table)?;
    Ok(if command == CmdType::CmdUpdate {
        Published {
            sent: desc.actions.update,
            filters: desc.rf_valid_for_update,
            columns: desc.cols_valid_for_update,
            generated: desc.gencols_valid_for_update,
        }
    } else {
        Published {
            sent: desc.actions.delete,
            filters: desc.rf_valid_for_delete,
            columns: desc.cols_valid_for_delete,
            generated: desc.gencols_valid_for_delete,
        }
    })
}

/// The commands that the session does not run itself, with their event triggers when they come from a client or a function: the
/// steps of another command have none.
fn utility(
    s: &mut Session,
    plan: &PlannedStmt,
    text: &str,
    params: Params,
    dest: &mut dyn Dest,
) -> SqlResult<UtilityResult> {
    let Some(node) = &plan.utility_stmt else {
        return Err(SqlError::internal("a command came without its statement"));
    };
    if plan.plan_origin == PlannedStmtOrigin::PlanStmtInternal {
        return command(s, plan, node, text, params, dest);
    }
    let top = s.slot::<TopLevel>().0;
    event_trigger::around(s, node, |s| {
        // The functions of the triggers ran statements of theirs.
        s.slot::<TopLevel>().0 = top;
        command(s, plan, node, text, params, dest)
    })
}

/// Runs a command, which is of one of three crates.
fn command(
    s: &mut Session,
    plan: &PlannedStmt,
    node: &Node,
    text: &str,
    params: Params,
    dest: &mut dyn Dest,
) -> SqlResult<UtilityResult> {
    let top = s.slot::<TopLevel>().0;
    // Only what the client sends outside a block can end its transaction, and what that runs.
    let nonatomic = if top {
        !block::is_in_transaction_block(s, top)
    } else {
        s.slot::<StatementContext>().nonatomic
    };
    let before = std::mem::replace(&mut s.slot::<StatementContext>().nonatomic, nonatomic);
    let command = Command { plan, text, params: &params, atomic: !nonatomic };
    let done = teseladb_rel_lang::utility::process(s, &command, dest);
    s.slot::<StatementContext>().nonatomic = before;
    if let Some(result) = done? {
        s.slot::<TopLevel>().0 = false;
        return Ok(result);
    }
    if let Node::VacuumStmt(_) | Node::RepackStmt(_) = node {
        s.slot::<TopLevel>().0 = false;
        command::run(s, node, text, top)?;
        s.txn().command_counter_increment(s)?;
        return Ok(UtilityResult { tag: dispatch::command_tag(node).to_owned() });
    }
    if let Node::LockStmt(stmt) = node {
        // Outside a block the lock would be let go at once.
        block::require_transaction_block(s, top, "LOCK TABLE")?;
        teseladb_rel_exec::lock_tables(s, stmt)?;
        return Ok(UtilityResult { tag: "LOCK TABLE".to_owned() });
    }
    if let Node::ConstraintsSetStmt(stmt) = node {
        block::warn_no_transaction_block(s, top, "SET CONSTRAINTS");
        teseladb_rel_exec::set_constraints(s, stmt)?;
        return Ok(UtilityResult { tag: "SET CONSTRAINTS".to_owned() });
    }
    if let Node::ExplainStmt(stmt) = node {
        explain(s, stmt, text, &params, dest)?;
        return Ok(UtilityResult { tag: dispatch::command_tag(node).to_owned() });
    }
    if logical::subscription::command(s, node, text, top)?.is_some() {
        return Ok(UtilityResult { tag: dispatch::command_tag(node).to_owned() });
    }
    if let Node::TruncateStmt(stmt) = node {
        return logical::log::emptying(s, stmt, |s| {
            teseladb_rel_ddl::process_utility(s, plan, text, params, dest)
        });
    }
    teseladb_rel_ddl::process_utility(s, plan, text, params, dest)
}
