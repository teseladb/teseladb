//! A session in memory over the catalogs, with the functions of the simple types.

use std::rc::Rc;

use teseladb_rel_catalog::RelCatalog;
use teseladb_rel_catalog::bootstrap::initial;
use teseladb_rel_catalog::lease::{Leases, MemoryHost};
use teseladb_rel_core::{FnTable, Services};
use teseladb_rel_testkit::Kit;

/// A session with the initial catalogs.
pub fn kit() -> Kit {
    let initial = initial().expect("the initial catalogs");
    let versions = Rc::new(Leases::new(Rc::new(MemoryHost::new())));
    let catalog = Rc::new(RelCatalog::new(&initial, versions).expect("the catalogs"));
    let mut services = None;
    let mut kit = Kit::with_catalogs(&[], initial.tables, |given| {
        let given = Services { catalog, ..given };
        services = Some(given.clone());
        given
    });
    let mut functions = FnTable::default();
    teseladb_rel_types::register(&mut functions);
    teseladb_rel_data::register(&mut functions);
    teseladb_rel_parse::register(&mut functions);
    let (user, database) = (kit.session.user, kit.session.database);
    let services = services.expect("the services");
    let mut session = teseladb_rel_testkit::session(services, Rc::new(functions), user, database);
    teseladb_rel_types::prepare(&mut session);
    kit.session = session;
    kit
}
