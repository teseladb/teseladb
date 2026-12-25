//! The state of a connection (027 FR-007, FR-011). Everything a process of the reference keeps in variables is here.

use std::any::{Any, TypeId};
use std::cell::Cell;
use std::rc::Rc;

use crate::HashMap;
use crate::catalog_data::ids::{CacheId, pg_language, pg_proc};
use crate::datum::{Datum, Oid};
use crate::error::{SqlError, SqlResult};
use crate::extension::Libraries;
use crate::fmgr::{FnCall, FnInfo, FnState, FnTable, missing};
use crate::guc::GucStore;
use crate::relation::{Relation, TypeInfo};
use crate::row::Row;
use crate::services::{Catalog, Env, Spi, Store, Txn};
use crate::states;

/// The stack a function needs left to call another.
const STACK_RESERVE: usize = 32 * 1024;

/// The first function that does not come with the initial catalogs.
const FIRST_OF_USERS: Oid = Oid(10_000);

/// The services a session is made with.
#[derive(Clone)]
#[allow(missing_docs)]
pub struct Services {
    pub catalog: Rc<dyn Catalog>,
    pub store: Rc<dyn Store>,
    pub txn: Rc<dyn Txn>,
    pub env: Rc<dyn Env>,
    pub spi: Rc<dyn Spi>,
}

/// How the client of a session proved who it is, and who that is, as `method:identity`: `SYSTEM_USER`. `None` when it
/// was not asked. `SET SESSION AUTHORIZATION` does not change it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SystemUser(pub Option<String>);

/// A connection. To use a service, take a copy of its `Rc`: `s.store().scan(s, …)`.
pub struct Session {
    /// The configuration variables.
    pub guc: GucStore,
    /// The role the statements run as.
    pub user: Oid,
    /// The role of the connection, after `SET SESSION AUTHORIZATION`.
    pub session_user: Oid,
    /// The database.
    pub database: Oid,
    services: Services,
    functions: Rc<FnTable>,
    slots: HashMap<TypeId, Box<dyn Any>>,
    /// How many bytes of stack a statement can use, with the version of the settings it was worked out from.
    stack_limit: Cell<Option<(u64, usize)>>,
}

macro_rules! service {
    ($($name:ident: $type:ident),*) => {
        $(/// The service.
        pub fn $name(&self) -> Rc<dyn $type> {
            self.services.$name.clone()
        })*
    };
}

impl Session {
    /// A session of a role in a database.
    pub fn new(services: Services, functions: Rc<FnTable>, user: Oid, database: Oid) -> Session {
        Session {
            guc: GucStore::default(),
            user,
            session_user: user,
            database,
            services,
            functions,
            slots: HashMap::default(),
            stack_limit: Cell::default(),
        }
    }

    service!(catalog: Catalog, store: Store, txn: Txn, env: Env, spi: Spi);

    /// What a module keeps in the session, made on first use. Each module has its own type.
    pub fn slot<T: Default + 'static>(&mut self) -> &mut T {
        let slot = self.slots.entry(TypeId::of::<T>()).or_insert_with(|| Box::new(T::default()));
        match slot.downcast_mut::<T>() {
            Some(slot) => slot,
            None => unreachable!("a slot is kept under its own type"),
        }
    }

    /// Sends a notice.
    pub fn notice(&self, notice: SqlError) {
        self.services.env.notice(notice);
    }

    /// Gives the core to others when the turn is over; fails if the statement was cancelled.
    pub fn check(&self) -> SqlResult<()> {
        self.services.env.check()
    }

    /// Fails before the stack ends.
    pub fn check_stack(&self) -> SqlResult<()> {
        let env = &self.services.env;
        let is_within = match env.stack_used() {
            Some(used) => used <= self.stack_limit(),
            None => env.stack_left() > STACK_RESERVE,
        };
        if is_within {
            return Ok(());
        }
        Err(SqlError::new(states::STATEMENT_TOO_COMPLEX, "stack depth limit exceeded")
            .hint(format!("Increase the configuration parameter \"max_stack_depth\" (currently {}kB), after ensuring the platform's stack depth limit is adequate.", self.stack_setting())))
    }

    /// The most `max_stack_depth` can be with the stack there is, in kilobytes; `None` when it is not known.
    pub fn deepest_stack(&self) -> Option<usize> {
        let env = &self.services.env;
        let used = env.stack_used()?;
        Some((used + env.stack_left()).saturating_sub(STACK_RESERVE) >> 10)
    }

    /// The bytes that `max_stack_depth` lets a statement use, and never more than there are.
    fn stack_limit(&self) -> usize {
        let version = self.guc.version();
        if let Some((of, limit)) = self.stack_limit.get()
            && of == version
        {
            return limit;
        }
        let set = usize::try_from(self.stack_setting()).unwrap_or(usize::MAX);
        let limit = self.deepest_stack().map_or(set, |most| set.min(most)).saturating_mul(1 << 10);
        self.stack_limit.set(Some((version, limit)));
        limit
    }

    /// The setting `max_stack_depth`, in kilobytes.
    fn stack_setting(&self) -> u64 {
        const INITIAL: u64 = 2048;
        let Some(text) = self.guc.get("max_stack_depth") else { return INITIAL };
        let text = text.trim();
        let digits = text.find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len());
        let (number, unit) = text.split_at(digits);
        let scale = match unit.trim() {
            "MB" => 1 << 10,
            "GB" => 1 << 20,
            _ => 1,
        };
        number.parse::<u64>().map_or(INITIAL, |number| number.saturating_mul(scale))
    }

    /// A row of a cache.
    pub fn lookup(&mut self, cache: CacheId, keys: &[Datum]) -> SqlResult<Option<Rc<Row>>> {
        self.catalog().lookup(self, cache, keys)
    }

    /// A row of a cache that has to be there.
    pub fn need(&mut self, cache: CacheId, keys: &[Datum]) -> SqlResult<Rc<Row>> {
        self.lookup(cache, keys)?.ok_or_else(|| {
            SqlError::internal(format!("cache lookup failed for {cache:?} {keys:?}"))
        })
    }

    /// A relation that has to be there.
    pub fn relation(&mut self, oid: Oid) -> SqlResult<Rc<Relation>> {
        self.catalog()
            .relation(self, oid)?
            .ok_or_else(|| SqlError::internal(format!("could not open relation with OID {oid}")))
    }

    /// A type that has to be there.
    pub fn type_info(&mut self, oid: Oid) -> SqlResult<Rc<TypeInfo>> {
        self.catalog()
            .type_info(self, oid)?
            .ok_or_else(|| SqlError::internal(format!("cache lookup failed for type {oid}")))
    }

    /// A value of a type as one of another with the same bytes: an `integer` and an `oid` have the same and are held apart.
    pub fn relabel(&mut self, value: Datum, to: Oid) -> SqlResult<Datum> {
        match value {
            Datum::Int4(_)
            | Datum::Int8(_)
            | Datum::Oid(_)
            | Datum::Float4(_)
            | Datum::Float8(_) => Ok(value.held_as(self.type_info(to)?.layout.storage)),
            same => Ok(same),
        }
    }

    /// What a call needs of a function, with the types `pg_proc` declares.
    pub fn function(&mut self, oid: Oid) -> SqlResult<Rc<FnInfo>> {
        let version = self.catalog().version(self);
        let cache = self.slot::<FnCache>();
        if cache.version != version {
            *cache = FnCache { version, functions: HashMap::default() };
        }
        if let Some(info) = cache.functions.get(&oid) {
            return Ok(info.clone());
        }
        let row = self.need(CacheId::Procoid, &[oid.into()])?;
        let language = row.oid(pg_proc::PROLANG)?;
        if language == pg_language::CLANGUAGE_ID {
            self.load_library(row.str(pg_proc::PROBIN)?)?;
        }
        let source = row.str(pg_proc::PROSRC)?;
        let types = row.need(pg_proc::PROARGTYPES)?.as_bytes()?;
        // One a user defines can run as its owner or with its own variables, which the languages see to.
        let is_plain = oid < FIRST_OF_USERS
            || !row.bool(pg_proc::PROSECDEF)? && row.get(pg_proc::PROCONFIG).is_none();
        let info = Rc::new(FnInfo {
            oid,
            name: Rc::from(row.str(pg_proc::PRONAME)?),
            source: Rc::from(source),
            language,
            strict: row.bool(pg_proc::PROISSTRICT)?,
            returns_set: row.bool(pg_proc::PRORETSET)?,
            arg_types: oid_vector(types)?,
            result_type: row.oid(pg_proc::PRORETTYPE)?,
            variadic: false,
            function: match language {
                _ if !is_plain => Some(|s, call| s.spi().call(s, call)),
                pg_language::INTERNALLANGUAGE_ID => self.functions.get(source),
                pg_language::CLANGUAGE_ID => {
                    self.functions.in_library(row.str(pg_proc::PROBIN)?, source).flatten()
                }
                _ => None,
            },
        });
        self.slot::<FnCache>().functions.insert(oid, info.clone());
        Ok(info)
    }

    /// Loads a library, if it is not already. `false` if there is no library of that name.
    pub fn load_library(&mut self, file: &str) -> SqlResult<bool> {
        let Some(library) = self.functions.library(file) else { return Ok(false) };
        let libraries = self.slot::<Libraries>();
        if libraries.loaded.contains(&library) {
            return Ok(true);
        }
        libraries.loaded.push(library);
        let on_load = libraries.on_load;
        let functions = self.functions.clone();
        let extension = functions.extensions().iter().find(|e| e.library == library);
        match (on_load, extension) {
            (Some(on_load), Some(extension)) => on_load(self, extension).map(|()| true),
            _ => Ok(true),
        }
    }

    /// Calls a function once.
    pub fn call(
        &mut self,
        function: Oid,
        collation: Oid,
        args: &[Option<Datum>],
    ) -> SqlResult<Option<Datum>> {
        let info = self.function(function)?;
        self.invoke(&mut FnCall { args, collation, info: &info, state: &mut FnState::default() })
    }

    /// Makes a call.
    pub fn invoke(&mut self, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
        if call.info.strict && call.args.iter().any(Option::is_none) {
            return Ok(None);
        }
        match call.info.function {
            Some(function) => function(self, call),
            None if matches!(
                call.info.language,
                pg_language::INTERNALLANGUAGE_ID | pg_language::CLANGUAGE_ID
            ) =>
            {
                Err(missing(call.info))
            }
            None => self.spi().call(self, call),
        }
    }

    /// The same session with other functions written in Rust: those of its node and the ones of a library of tests.
    #[must_use]
    pub fn with_functions(self, functions: Rc<FnTable>) -> Session {
        Session { functions, ..self }
    }

    /// The functions written in Rust.
    pub fn functions(&self) -> &FnTable {
        &self.functions
    }
}

#[derive(Default)]
struct FnCache {
    version: u64,
    functions: HashMap<Oid, Rc<FnInfo>>,
}

/// The identifiers of an `oidvector` or of an array of `oid` without nulls.
pub fn oid_vector(bytes: &[u8]) -> SqlResult<Vec<Oid>> {
    let layout = crate::relation::ElementLayout::builtin(crate::ids::pg_type::OIDOID)
        .ok_or_else(|| SqlError::internal("the layout of oid is missing"))?;
    let array = crate::array::Array::from_datum(&Datum::bytes(bytes), layout)?;
    array.values.into_iter().flatten().map(|v| v.as_oid()).collect()
}
