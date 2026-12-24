//! Which functions, operators and types the other server has too: translated from shippable.c.

use teseladb_rel_catalog::dependency::extension_of;
use teseladb_rel_core::{HashMap, Oid, Session, SqlResult};

/// The first identifier that nobody chose by hand: `FirstGenbkiObjectId`.
const FIRST_NOT_BUILT_IN: u32 = 10_000;

/// What a server is said to have.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shippable {
    /// The server.
    pub server: Oid,
    /// The extensions that are there too, with the same version.
    pub extensions: Vec<Oid>,
}

/// What was found of each object, while the catalogs are the same.
#[derive(Default)]
struct Known {
    version: u64,
    found: HashMap<(Oid, Oid, Oid), bool>,
}

/// `is_builtin`: whether every server has an object. The types of the schemas that are not `pg_catalog` are not, for their
/// names need the schema.
pub fn is_built_in(object: Oid) -> bool {
    object.0 < FIRST_NOT_BUILT_IN
}

impl Shippable {
    /// `is_shippable`: whether the server has an object of a catalog.
    pub fn has(&self, s: &mut Session, catalog: Oid, object: Oid) -> SqlResult<bool> {
        if is_built_in(object) {
            return Ok(true);
        }
        if self.extensions.is_empty() {
            return Ok(false);
        }
        let version = s.catalog().version(s);
        let known = s.slot::<Known>();
        if known.version != version {
            *known = Known { version, ..Known::default() };
        }
        let key = (self.server, catalog, object);
        if let Some(found) = known.found.get(&key) {
            return Ok(*found);
        }
        let extension = extension_of(s, catalog, object)?;
        let has = extension.is_valid() && self.extensions.contains(&extension);
        s.slot::<Known>().found.insert(key, has);
        Ok(has)
    }
}
