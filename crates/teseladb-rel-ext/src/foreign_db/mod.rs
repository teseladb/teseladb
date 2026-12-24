//! The tables of other servers of the same kind, read and changed through a connection. Translated from the wrapper of
//! contrib/ of the reference (see NOTICE).

pub mod connection;
pub mod deparse;
pub mod info;
pub mod options;
pub mod plan;
pub mod run;
pub mod shippable;

use std::rc::Rc;

use teseladb_names::rel::foreign_db as names;
use teseladb_rel_core::extension::SettingKind;
use teseladb_rel_core::foreign_sample::ForeignSamples;
use teseladb_rel_core::{Extension, PgFn, Session, Setting, SqlError};
use teseladb_rel_exec::foreign::ForeignAccesses;
use teseladb_rel_nodes::foreign_import::{SchemaImports, TableTruncates};
use teseladb_rel_plan::foreign::ForeignPlanners;

/// What the planner and the executor find under the name of the handler.
pub struct ForeignDb;

/// The extension.
pub static EXTENSION: Extension = Extension {
    name: names::NAME,
    control: names::CONTROL,
    scripts: names::SCRIPTS,
    library: names::NAME,
    functions: FUNCTIONS,
    settings: &[Setting {
        name: names::APPLICATION_NAME,
        short: "Sets the application name to be used on the remote server.",
        long: None,
        kind: SettingKind::Text(""),
        context: "user",
    }],
};

use connection::functions;

const FUNCTIONS: &[(&str, PgFn)] = &[
    // The routines are found by the name of this one.
    (names::HANDLER, |_, _| Err(SqlError::internal("the handler of a wrapper is not called"))),
    (names::VALIDATOR, options::validate),
    (names::CONNECTIONS, functions::first_connections),
    (names::CONNECTIONS_1_2, functions::last_connections),
    (names::DISCONNECT, functions::disconnect_one),
    (names::DISCONNECT_ALL, functions::disconnect_all),
    (names::CONNECTION, functions::connection),
];

/// Leaves the wrapper in a session.
pub(crate) fn prepare(s: &mut Session) {
    let wrapper = Rc::new(ForeignDb);
    s.slot::<ForeignPlanners>().add(names::HANDLER, wrapper.clone());
    s.slot::<ForeignAccesses>().add(names::HANDLER, wrapper.clone());
    s.slot::<ForeignSamples>().add(names::HANDLER, wrapper);
    s.slot::<SchemaImports>().add(names::HANDLER, run::import::import_schema);
    s.slot::<TableTruncates>().add(names::HANDLER, run::import::leave_empty);
}
