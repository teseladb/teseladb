//! What the wrappers do for the commands, in slots of the session, by the name in the code of the handler of the wrapper.
//!
//! `IMPORT FOREIGN SCHEMA`: the wrappers write the `CREATE FOREIGN TABLE` of the tables of a server, which the crate of the
//! commands runs. `TRUNCATE`: a wrapper leaves empty all the tables of a server at once.

use std::rc::Rc;

use teseladb_rel_core::{HashMap, Oid, Relation, Session, SqlResult};

use crate::{DropBehavior, ImportForeignSchemaStmt, ImportForeignSchemaType, Node};

/// The commands that make the tables of a schema of this server.
pub type ImportSchema = fn(&mut Session, &ImportForeignSchemaStmt, Oid) -> SqlResult<Vec<String>>;

/// The wrappers that can do it.
#[derive(Clone, Debug, Default)]
pub struct SchemaImports(HashMap<&'static str, ImportSchema>);

impl SchemaImports {
    /// Adds a wrapper.
    pub fn add(&mut self, handler: &'static str, import: ImportSchema) {
        self.0.insert(handler, import);
    }
    /// That of a handler, if its wrapper can do it.
    pub fn of(&self, handler: &str) -> Option<ImportSchema> {
        self.0.get(handler).copied()
    }
}

/// Leaves empty some tables of the same server, and starts their sequences again if it is asked:
/// `ExecForeignTruncate`.
pub type TruncateTables = fn(&mut Session, &[Rc<Relation>], DropBehavior, bool) -> SqlResult<()>;

/// The wrappers that can do it.
#[derive(Clone, Debug, Default)]
pub struct TableTruncates(HashMap<&'static str, TruncateTables>);

impl TableTruncates {
    /// Adds a wrapper.
    pub fn add(&mut self, handler: &'static str, truncate: TruncateTables) {
        self.0.insert(handler, truncate);
    }
    /// That of a handler, if its wrapper can do it.
    pub fn of(&self, handler: &str) -> Option<TruncateTables> {
        self.0.get(handler).copied()
    }
}

/// Whether the statement asks for a table of the server: `IsImportableForeignTable`.
pub fn is_asked(stmt: &ImportForeignSchemaStmt, table: &str) -> bool {
    let listed = || {
        stmt.table_list
            .iter()
            .any(|n| matches!(n, Node::RangeVar(name) if name.relname.as_deref() == Some(table)))
    };
    match stmt.list_type {
        ImportForeignSchemaType::FdwImportSchemaAll => true,
        ImportForeignSchemaType::FdwImportSchemaLimitTo => listed(),
        ImportForeignSchemaType::FdwImportSchemaExcept => !listed(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RangeVar;

    #[test]
    fn the_list_says_which_tables_are_asked_for() {
        let name = RangeVar { relname: Some("one".into()), ..RangeVar::default() };
        let mut stmt =
            ImportForeignSchemaStmt { table_list: vec![name.into()], ..Default::default() };
        for (kind, one, two) in [
            (ImportForeignSchemaType::FdwImportSchemaAll, true, true),
            (ImportForeignSchemaType::FdwImportSchemaLimitTo, true, false),
            (ImportForeignSchemaType::FdwImportSchemaExcept, false, true),
        ] {
            stmt.list_type = kind;
            assert_eq!((is_asked(&stmt, "one"), is_asked(&stmt, "two")), (one, two));
        }
    }

    #[test]
    fn a_wrapper_is_found_by_its_handler() {
        let mut imports = SchemaImports::default();
        imports.add("handler", |_, _, _| Ok(Vec::new()));
        assert!(imports.of("handler").is_some());
        assert!(imports.of("other").is_none());
        let mut truncates = TableTruncates::default();
        truncates.add("handler", |_, _, _, _| Ok(()));
        assert!(truncates.of("handler").is_some());
        assert!(truncates.of("other").is_none());
    }
}
