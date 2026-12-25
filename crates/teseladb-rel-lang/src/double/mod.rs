//! What the tests of this crate use in the place of other crates: the functions that look names up and those of a few
//! types, a very small SQL and an `Spi` over it.

pub mod cases;
mod dump;
mod evaluate;
mod functions;
mod keys;
mod objects;
mod programs;
mod resolve;
pub mod rows;
pub mod shell;
pub mod spi;
pub mod sql;
mod stages;
pub mod store;
mod tell;
pub mod views;

use std::rc::Rc;

use teseladb_rel_catalog::forms::{Form, PgDatabase};
use teseladb_rel_core::FnTable;
use teseladb_rel_core::ids::{pg_attribute, pg_class, pg_language, pg_proc, pg_type};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::services::Isolation;
use teseladb_rel_core::{
    CacheId, Datum, FnCall, Oid, PgFn, Row, Services, Session, SqlError, SqlResult, array::Array,
    states,
};
use teseladb_rel_nodes::explain::Explaining;
use teseladb_rel_nodes::hooks::{Coercer, CommandTag, StatementContext};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{Node, RawStmt, SelectStmt};
use teseladb_rel_testkit::Kit;

use self::spi::TestSpi;

type Value = SqlResult<Option<Datum>>;

/// The procedural language: the first identifier after those of the languages of the initial catalogs.
pub const PLPGSQL: Oid = Oid(pg_language::SQLLANGUAGE_ID.0 + 10_000);

/// The names of SQL of the types whose name in the catalogs is another.
const ALIASES: [(&str, &str); 6] = [
    ("int", "int4"),
    ("integer", "int4"),
    ("bigint", "int8"),
    ("boolean", "bool"),
    ("character varying", "varchar"),
    ("double precision", "float8"),
];

fn scan_name(s: &mut Session, catalog: Oid, column: i16, name: &str) -> SqlResult<Option<Oid>> {
    let rows = s.catalog().scan(s, catalog, &[(column, Datum::text(name))])?;
    rows.first().map(|r| r.oid(1)).transpose()
}

fn undefined(what: &str, name: &str) -> SqlError {
    SqlError::new(states::UNDEFINED_OBJECT, format!("{what} \"{name}\" does not exist"))
}

fn regtypein(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let text = call.arg_str(0)?.trim();
    if text.ends_with('(') {
        let e = SqlError::new(states::SYNTAX_ERROR, "syntax error at or near \"(\"");
        let e = e.at(text, text.len() as i32 - 1);
        return Err(e.within(format!("invalid type name \"{text}\"")));
    }
    let (name, is_array) = text.strip_suffix("[]").map_or((text, false), |n| (n, true));
    let name = name.rsplit('.').next().unwrap_or(name).trim_matches('"');
    let known = ALIASES.iter().find(|(sql, _)| *sql == name).map_or(name, |(_, n)| n);
    let found = scan_name(s, pg_type::TYPE_RELATION_ID, pg_type::TYPNAME, known)?;
    let oid = found.ok_or_else(|| undefined("type", name).at(text, 0))?;
    Ok(Some(if is_array { s.type_info(oid)?.array.into() } else { oid.into() }))
}

fn to_regtypemod(_: &mut Session, _: &mut FnCall<'_>) -> Value {
    Ok(Some((-1i32).into()))
}

fn format_type(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let info = s.type_info(call.arg_oid(0)?)?;
    let name = info.row.str(pg_type::TYPNAME)?;
    if let Some(element) = name.strip_prefix('_') {
        let alias = ALIASES[1..].iter().find(|(_, n)| *n == element).map_or(element, |(a, _)| a);
        return Ok(Some(Datum::text(format!("{alias}[]"))));
    }
    let alias = ALIASES[1..].iter().find(|(_, n)| *n == name).map_or(name, |(a, _)| a);
    Ok(Some(Datum::text(alias)))
}

fn regclassin(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let text = call.arg_str(0)?.replace('"', "");
    let name = text.rsplit('.').next().unwrap_or(&text);
    let found = scan_name(s, pg_class::RELATION_RELATION_ID, pg_class::RELNAME, name)?;
    let oid = found.ok_or_else(|| {
        SqlError::new(states::UNDEFINED_TABLE, format!("relation \"{text}\" does not exist"))
    })?;
    Ok(Some(oid.into()))
}

fn regprocedureout(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let info = s.function(call.arg_oid(0)?)?;
    let mut types = Vec::new();
    for oid in &info.arg_types {
        types.push(crate::types::format_type(s, *oid)?);
    }
    Ok(Some(Datum::text(format!("{}({})", info.name, types.join(",")))))
}

fn quote_ident(_: &mut Session, call: &mut FnCall<'_>) -> Value {
    Ok(Some(call.arg(0)?.clone()))
}

/// The functions of other crates that this one calls, for a session in memory.
pub const FUNCTIONS: [(&str, PgFn); 7] = [
    ("regtypein", regtypein),
    ("to_regtypemod", to_regtypemod),
    ("format_type", format_type),
    ("regclassin", regclassin),
    ("regcollationin", |_, _| Ok(Some(Oid(950).into()))),
    ("regprocedureout", regprocedureout),
    ("quote_ident", quote_ident),
];

/// A parser that takes every text but the ones the vectors of the grammar say are wrong.
fn accept(_: &mut Session, text: &str) -> SqlResult<Vec<RawStmt>> {
    let wrong =
        [("Johnny Yuma", 0, "Johnny"), ("1 begin end", 8, "end"), ("SELECT a b c d", 11, "c")];
    let wrong = wrong.into_iter().chain([("select 1)", 8, ")"), ("'x' using 1 using 2", 0, "")]);
    let again = [("1 using 2", 8, "2"), ("r.a := 1 r.b", 10, ".")];
    for (known, at, near) in wrong.chain(again) {
        if text == known {
            let message = format!("syntax error at or near \"{near}\"");
            return Err(SqlError::new(states::SYNTAX_ERROR, message).at(text, at));
        }
    }
    let stmt = Some(Node::SelectStmt(Box::<SelectStmt>::default()));
    Ok(vec![RawStmt { stmt, stmt_location: 0, stmt_len: 0 }])
}

/// A session with the functions and the parser of the tests.
pub fn kit() -> Kit {
    let mut kit = Kit::new(&FUNCTIONS);
    *kit.session.slot::<Pipeline>() = Pipeline { parse: accept, ..Pipeline::default() };
    kit
}

/// A session that runs what `sql` and `spi` understand.
pub fn running() -> (Kit, Rc<TestSpi>) {
    let spi = Rc::new(TestSpi::default());
    let service = spi.clone();
    let all: Vec<_> = FUNCTIONS.into_iter().chain(functions::FUNCTIONS).collect();
    let mut table = FnTable::default();
    table.add(&all);
    crate::register(&mut table);
    let mut kit = Kit::with_table_and(table, move |services| Services { spi: service, ..services });
    let s = &mut kit.session;
    crate::prepare(s);
    add_plpgsql(s);
    // Who can use a schema may depend on who owns the database.
    let database = PgDatabase { oid: s.database, datdba: s.user, ..PgDatabase::default() };
    s.catalog().insert(s, PgDatabase::CATALOG, database.row()).expect("the database");
    *s.slot::<Pipeline>() = Pipeline {
        parse: sql::parse,
        analyze: sql::analyze,
        rewrite: |_, query| Ok(vec![query]),
        plan: sql::plan,
        execute: sql::execute,
        evaluate: sql::evaluate,
        ..Pipeline::default()
    };
    s.slot::<Explaining>().identify = |_, _, _| Ok(());
    *s.slot::<Coercer>() = Coercer(sql::coerce);
    *s.slot::<CommandTag>() = CommandTag(sql::tag);
    s.slot::<StatementContext>().nonatomic = true;
    s.txn().begin(s, Isolation::ReadCommitted, false, false).expect("a transaction");
    (kit, spi)
}

/// Adds the procedural language to the catalogs, as its extension does.
fn add_plpgsql(s: &mut Session) {
    let mut function = |name, arguments: &[_], result| {
        let language = pg_language::CLANGUAGE_ID;
        let row =
            Definition { name, arguments, result, language, body: name, ..Default::default() };
        let oid = row.create(s);
        let row = s.need(CacheId::Procoid, &[oid.into()]).expect("the function");
        let row = row.with(pg_proc::PROBIN, Some("$libdir/plpgsql".into()));
        s.catalog().update(s, pg_proc::PROCEDURE_RELATION_ID, row).expect("the function");
        oid
    };
    let input = pg_proc::PROARGMODE_IN;
    let call = function("plpgsql_call_handler", &[], pg_type::LANGUAGE_HANDLEROID);
    let inline = [("", pg_type::INTERNALOID, input)];
    let inline = function("plpgsql_inline_handler", &inline, pg_type::VOIDOID);
    let validator = [("", pg_type::OIDOID, input)];
    let validator = function("plpgsql_validator", &validator, pg_type::VOIDOID);
    let row = Row(vec![
        Some(PLPGSQL.into()),
        Some("plpgsql".into()),
        Some(Oid(10).into()),
        Some(true.into()),
        Some(true.into()),
        Some(call.into()),
        Some(inline.into()),
        Some(validator.into()),
        None,
    ]);
    s.catalog().insert(s, pg_language::LANGUAGE_RELATION_ID, row).expect("the language");
}

/// What `CREATE FUNCTION` says of a function.
#[derive(Clone, Debug)]
pub struct Definition<'a> {
    /// Its name.
    pub name: &'a str,
    /// The names, the types and the modes of its arguments.
    pub arguments: &'a [(&'a str, Oid, u8)],
    /// The type of its result.
    pub result: Oid,
    /// Whether it returns a set.
    pub set: bool,
    /// `prokind`.
    pub kind: u8,
    /// Its language.
    pub language: Oid,
    /// Whether it is `STABLE`.
    pub stable: bool,
    /// Its text.
    pub body: &'a str,
}

impl Default for Definition<'_> {
    fn default() -> Self {
        Definition {
            name: "f",
            arguments: &[],
            result: pg_type::VOIDOID,
            set: false,
            kind: pg_proc::PROKIND_FUNCTION,
            language: PLPGSQL,
            stable: false,
            body: "",
        }
    }
}

fn vector(element: Oid, values: impl Iterator<Item = Datum>) -> Datum {
    let layout = ElementLayout::builtin(element).expect("a type of the catalogs");
    Array::vector(element, values.map(Some).collect()).to_datum(layout).expect("a short array")
}

impl Definition<'_> {
    /// Its row in `pg_proc`.
    pub fn row(&self, oid: Oid) -> Row {
        let inputs = self.arguments.iter().filter(|a| a.2 != pg_proc::PROARGMODE_OUT);
        let types = vector(pg_type::OIDOID, inputs.clone().map(|a| a.1.into()));
        let all = vector(pg_type::OIDOID, self.arguments.iter().map(|a| a.1.into()));
        let modes = vector(pg_type::CHAROID, self.arguments.iter().map(|a| a.2.into()));
        let names = vector(pg_type::TEXTOID, self.arguments.iter().map(|a| Datum::text(a.0)));
        let mut row = Row(vec![None; pg_proc::NATTS_PG_PROC as usize]);
        let mut set = |column: i16, value: Datum| row.0[column as usize - 1] = Some(value);
        set(pg_proc::OID, oid.into());
        set(pg_proc::PRONAME, Datum::text(self.name));
        set(pg_proc::PRONAMESPACE, Oid(2200).into());
        set(pg_proc::PROOWNER, Oid(10).into());
        set(pg_proc::PROLANG, self.language.into());
        set(pg_proc::PROKIND, self.kind.into());
        set(pg_proc::PROCOST, 100_f32.into());
        set(pg_proc::PROROWS, 0_f32.into());
        set(pg_proc::PROVARIADIC, Oid::INVALID.into());
        set(pg_proc::PROSUPPORT, Oid::INVALID.into());
        set(pg_proc::PROLEAKPROOF, false.into());
        set(pg_proc::PROPARALLEL, pg_proc::PROPARALLEL_UNSAFE.into());
        set(pg_proc::PRONARGDEFAULTS, 0_i16.into());
        set(pg_proc::PROSECDEF, false.into());
        set(pg_proc::PROISSTRICT, false.into());
        set(pg_proc::PRORETSET, self.set.into());
        let volatility =
            if self.stable { pg_proc::PROVOLATILE_STABLE } else { pg_proc::PROVOLATILE_VOLATILE };
        set(pg_proc::PROVOLATILE, volatility.into());
        set(pg_proc::PRONARGS, (inputs.count() as i16).into());
        set(pg_proc::PRORETTYPE, self.result.into());
        set(pg_proc::PROARGTYPES, types);
        if !self.arguments.is_empty() {
            set(pg_proc::PROALLARGTYPES, all);
            set(pg_proc::PROARGMODES, modes);
            set(pg_proc::PROARGNAMES, names);
        }
        set(pg_proc::PROSRC, Datum::text(self.body));
        row
    }

    /// Adds it to the catalogs and gives its identifier.
    pub fn create(&self, s: &mut Session) -> Oid {
        let catalog = s.catalog();
        let oid = catalog.new_oid(s, pg_proc::PROCEDURE_RELATION_ID).expect("an identifier");
        let row = self.row(oid);
        catalog.insert(s, pg_proc::PROCEDURE_RELATION_ID, row).expect("the function");
        oid
    }
}

#[test]
fn the_double_finds_the_types() {
    let mut kit = kit();
    let s = &mut kit.session;
    assert_eq!(crate::types::type_named(s, "int[]").unwrap(), (pg_type::INT4ARRAYOID, -1));
    assert_eq!(crate::types::format_type(s, pg_type::INT4ARRAYOID).unwrap(), "integer[]");
    let class = crate::types::relation_named(s, &["pg_attribute".to_owned()]).unwrap();
    assert_eq!(class, pg_attribute::ATTRIBUTE_RELATION_ID);
}

/// Makes a table and the type of its rows.
pub fn table_with_type(kit: &mut Kit, name: &str, columns: &[(&str, Oid)]) -> Oid {
    let table = kit.table(name, columns, &[]);
    let s = &mut kit.session;
    let catalog = s.catalog();
    let of_catalog =
        s.need(CacheId::Typeoid, &[pg_class::RELATION_RELATION_ROWTYPE_ID.into()]).expect("a type");
    let oid = catalog.new_oid(s, pg_type::TYPE_RELATION_ID).expect("an identifier");
    let of_table = of_catalog
        .with(pg_type::OID, Some(oid.into()))
        .with(pg_type::TYPNAME, Some(name.into()))
        .with(pg_type::TYPRELID, Some(table.into()))
        .with(pg_type::TYPARRAY, Some(Oid::INVALID.into()));
    catalog.insert(s, pg_type::TYPE_RELATION_ID, of_table).expect("the type");
    let class = s.need(CacheId::Reloid, &[table.into()]).expect("the class");
    let class = class.with(pg_class::RELTYPE, Some(oid.into()));
    catalog.update(s, pg_class::RELATION_RELATION_ID, class).expect("the class");
    table
}
