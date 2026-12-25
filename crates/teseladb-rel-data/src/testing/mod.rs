//! A session for the tests, with the few functions of the scalar types they need.

mod calls;
pub mod eval;
mod lexer;
mod parser;
mod scalars;
mod search;
mod types;
pub mod xml;

use std::rc::Rc;

use teseladb_rel_core::fmgr::AggState;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::row::TupleDesc;
use teseladb_rel_core::{
    Datum, FnCall, FnInfo, FnState, FnTable, Oid, Session, SqlError, SqlResult,
};
use teseladb_rel_testkit::Kit;

use crate::support::call::{Io, IoKind};

pub type Value = Option<Datum>;

pub struct Test {
    pub kit: Kit,
    /// The columns a query asks a function for, and then those it gave.
    pub columns: Option<Rc<TupleDesc>>,
    /// The last identifier given to a dictionary or to a configuration.
    next_oid: u32,
}

/// `Kit` takes the functions as a list, and the table of the crate does not give one: the tests call through this.
pub fn table() -> FnTable {
    let mut table = FnTable::default();
    teseladb_rel_types::register(&mut table);
    scalars::register(&mut table);
    search::register(&mut table);
    crate::register(&mut table);
    table
}

impl Test {
    pub fn new() -> Test {
        let mut kit = Kit::with_table(table());
        // The reference that gave the answers has a database with the collation of a new cluster, and not `C`.
        kit.session.database = Oid::INVALID;
        teseladb_rel_types::prepare(&mut kit.session);
        crate::prepare(&mut kit.session);
        Test { kit, columns: None, next_oid: 91_000 }
    }

    /// The same session with a service that runs the queries of the functions.
    pub fn with_spi(self, spi: Rc<dyn teseladb_rel_core::services::Spi>) -> Test {
        self.with_spi_and(spi, |_| {})
    }

    /// The same, with some functions of other crates.
    pub fn with_spi_and(
        mut self,
        spi: Rc<dyn teseladb_rel_core::services::Spi>,
        others: impl FnOnce(&mut FnTable),
    ) -> Test {
        let mut table = table();
        others(&mut table);
        let s = self.s();
        let services = teseladb_rel_core::session::Services {
            catalog: s.catalog(),
            store: s.store(),
            txn: s.txn(),
            env: s.env(),
            spi,
        };
        let guc = s.guc.clone();
        *s = teseladb_rel_testkit::session(services, Rc::new(table), s.user, s.database);
        s.guc = guc;
        teseladb_rel_types::prepare(s);
        crate::prepare(s);
        self
    }

    pub fn s(&mut self) -> &mut Session {
        &mut self.kit.session
    }

    /// A value from its text.
    pub fn read(&mut self, type_oid: Oid, text: &str) -> SqlResult<Datum> {
        self.read_mod(type_oid, text, -1)
    }

    pub fn read_mod(&mut self, type_oid: Oid, text: &str, type_mod: i32) -> SqlResult<Datum> {
        let mut io = Io::new(self.s(), type_oid, IoKind::Input)?;
        let value = io.read(self.s(), Some(text.as_bytes()), type_mod).map_err(SqlError::from)?;
        Ok(value.expect("a value"))
    }

    pub fn val(&mut self, type_oid: Oid, text: &str) -> Value {
        Some(self.read(type_oid, text).unwrap_or_else(|e| panic!("{text}: {e:?}")))
    }

    /// The text of a value, or `NULL`.
    pub fn show(&mut self, type_oid: Oid, value: &Value) -> String {
        let Some(value) = value else { return "NULL".into() };
        let mut io = Io::new(self.s(), type_oid, IoKind::Output).unwrap();
        String::from_utf8(io.write(self.s(), value).unwrap().to_vec()).unwrap()
    }

    /// What the binary form of a value reads back as.
    pub fn through_binary(&mut self, type_oid: Oid, text: &str) -> String {
        let value = self.val(type_oid, text).unwrap();
        let mut send = Io::new(self.s(), type_oid, IoKind::Send).unwrap();
        let bytes = send.write(self.s(), &value).unwrap();
        let mut receive = Io::new(self.s(), type_oid, IoKind::Receive).unwrap();
        let back = receive.read(self.s(), Some(&bytes), -1).map_err(SqlError::from).unwrap();
        assert_eq!(back, Some(value));
        self.show(type_oid, &back)
    }

    fn info(&mut self, function: Oid, types: &[Oid]) -> FnInfo {
        let info = self.s().function(function).unwrap();
        FnInfo { arg_types: types.to_vec(), ..(*info).clone() }
    }

    /// Calls a function with arguments of these types.
    pub fn call(&mut self, function: Oid, types: &[Oid], args: &[Value]) -> SqlResult<Value> {
        let info = self.info(function, types);
        self.kit.session.invoke(&mut FnCall {
            args,
            collation: t_default_collation(),
            info: &info,
            state: &mut FnState::default(),
        })
    }

    /// Calls a function with arguments given as text, and gives the text of the result.
    pub fn f(&mut self, function: Oid, args: &[(Oid, &str)], result: Oid) -> String {
        match self.try_f(function, args) {
            Ok(value) => self.show(result, &value),
            Err(e) => describe(e),
        }
    }

    pub fn try_f(&mut self, function: Oid, args: &[(Oid, &str)]) -> SqlResult<Value> {
        let types: Vec<Oid> = args.iter().map(|a| a.0).collect();
        let values: Vec<Value> = args.iter().map(|(t, v)| self.arg(*t, v)).collect();
        self.call(function, &types, &values)
    }

    fn arg(&mut self, type_oid: Oid, text: &str) -> Value {
        if text == "NULL" { None } else { self.val(type_oid, text) }
    }

    /// Calls a function the evaluator of expressions finds by its name, which is not in `pg_proc`.
    pub fn named(
        &mut self,
        name: &str,
        types: &[Oid],
        args: &[Value],
        result: Oid,
        state: &mut FnState,
    ) -> SqlResult<Value> {
        let some = self.s().function(teseladb_rel_core::functions::F_TO_JSON)?;
        let info = FnInfo {
            name: name.into(),
            source: name.into(),
            strict: false,
            arg_types: types.to_vec(),
            result_type: result,
            function: Some(table().get(name).expect(name)),
            ..(*some).clone()
        };
        let collation = t_default_collation();
        self.kit.session.invoke(&mut FnCall { args, collation, info: &info, state })
    }

    /// The state of an aggregate over some rows of arguments.
    pub fn aggregate(
        &mut self,
        transition: Oid,
        types: &[Oid],
        rows: &[Vec<Value>],
    ) -> SqlResult<(FnState, Value)> {
        let mut state = FnState { agg: Some(agg_state(&types[1..])), ..FnState::default() };
        let info = self.info(transition, types);
        let mut value = None;
        for row in rows {
            let args: Vec<Value> = std::iter::once(value).chain(row.iter().cloned()).collect();
            let mut call = FnCall {
                args: &args,
                collation: t_default_collation(),
                info: &info,
                state: &mut state,
            };
            value = self.kit.session.invoke(&mut call)?;
        }
        Ok((state, value))
    }

    /// Calls the function that ends an aggregate, or any other over its state.
    pub fn over_state(
        &mut self,
        function: Oid,
        state: &mut FnState,
        args: &[Value],
    ) -> SqlResult<Value> {
        let info = self.s().function(function)?;
        let info = FnInfo { strict: false, ..(*info).clone() };
        self.kit.session.invoke(&mut FnCall {
            args,
            collation: t_default_collation(),
            info: &info,
            state,
        })
    }
}

pub fn agg_state(types: &[Oid]) -> AggState {
    AggState { internal: None, input_types: types.to_vec(), direct_args: 0, window: false }
}

fn t_default_collation() -> Oid {
    Oid(100)
}

/// The message of an error with its detail and its hint.
pub fn describe(e: SqlError) -> String {
    let mut out = e.message;
    for (name, field) in [("DETAIL", e.fields.detail), ("HINT", e.fields.hint)] {
        if let Some(text) = field {
            out.push_str(&format!(" {name}: {text}"));
        }
    }
    out
}

/// The functions of `pg_proc` this crate has to have, by the files they come from.
#[test]
fn every_function_of_the_specification_is_registered() {
    let missing = expected_functions()
        .into_iter()
        .filter(|name| table().get(name).is_none())
        .collect::<Vec<_>>();
    assert!(missing.is_empty(), "{} are missing: {}", missing.len(), missing.join(" "));
}

/// The names in `functions.txt`, which has a line for each file: its name, a colon and its functions. A function whose
/// arguments are nodes of the planner or of the parser is after a bar, with the reason in the import list.
fn expected_functions() -> Vec<&'static str> {
    include_str!("functions.txt")
        .lines()
        .filter_map(|l| l.split_once(':'))
        .flat_map(|(_, names)| names.split('|').next().unwrap_or("").split_whitespace())
        .collect()
}

#[test]
fn the_expected_functions_are_of_the_catalog() {
    let mut test = Test::new();
    let rows = test.s().catalog();
    let filter = [(teseladb_rel_core::ids::pg_proc::PROLANG, Oid(12).into())];
    let rows = rows
        .scan(test.s(), teseladb_rel_core::ids::pg_proc::PROCEDURE_RELATION_ID, &filter)
        .unwrap();
    let known: std::collections::BTreeSet<String> = rows
        .iter()
        .map(|r| r.str(teseladb_rel_core::ids::pg_proc::PROSRC).unwrap().to_owned())
        .collect();
    for name in expected_functions() {
        assert!(known.contains(name), "{name} is not in the catalog");
    }
    assert_eq!(test.show(t::INT4OID, &Some(5.into())), "5");
}
