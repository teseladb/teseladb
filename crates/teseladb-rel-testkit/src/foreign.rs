//! A foreign table over a wrapper of the tests.

use teseladb_rel_core::ids::{
    pg_class, pg_foreign_data_wrapper as w, pg_foreign_server as v, pg_foreign_table as f,
};
use teseladb_rel_core::{Datum, Oid, Row};

use crate::Kit;

/// `boolin`, a function of the initial catalogs that is the handler of the wrapper: its code is what names it.
const HANDLER: Oid = Oid(1242);
/// The owner of the initial catalogs.
const OWNER: Oid = Oid(10);

impl Kit {
    /// Makes a table one of a foreign server, whose wrapper has `boolin` as its handler. The first one makes the server.
    pub fn foreign(&mut self, table: Oid, server: Oid) {
        let s = &mut self.session;
        let catalog = s.catalog();
        let key = [(pg_class::OID, table.into())];
        let class = catalog.scan(s, pg_class::RELATION_RELATION_ID, &key).unwrap()[0]
            .with(pg_class::RELKIND, Some(Datum::Char(pg_class::RELKIND_FOREIGN_TABLE)));
        catalog.update(s, pg_class::RELATION_RELATION_ID, class).unwrap();
        let wrapper = Oid(server.0 + 1);
        let of = |oid: Oid| Some(Datum::from(oid));
        let known = catalog.scan(s, v::FOREIGN_SERVER_RELATION_ID, &[(v::OID, server.into())]);
        if known.unwrap().is_empty() {
            let row = vec![
                of(wrapper),
                Some("wrapper".into()),
                of(OWNER),
                of(HANDLER),
                of(Oid::INVALID),
                of(Oid::INVALID),
                None,
                None,
            ];
            catalog.insert(s, w::FOREIGN_DATA_WRAPPER_RELATION_ID, Row(row)).unwrap();
            let name = Some("server".into());
            let row = vec![of(server), name, of(OWNER), of(wrapper), None, None, None, None];
            catalog.insert(s, v::FOREIGN_SERVER_RELATION_ID, Row(row)).unwrap();
        }
        let row = Row(vec![of(table), of(server), None]);
        catalog.insert(s, f::FOREIGN_TABLE_RELATION_ID, row).unwrap();
    }
}
