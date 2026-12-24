//! A session with the functions of an extension, to call them by the name they have in their library.

use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::fmgr::SetState;
use teseladb_rel_core::ids::{pg_class, pg_language, pg_type};
use teseladb_rel_core::index_support::{Extra, Support};
use teseladb_rel_core::{
    Datum, Extension, FnCall, FnInfo, FnState, FnTable, Oid, PgFn, Row, Services, SqlResult,
    TupleDesc, functions,
};
use teseladb_rel_data::support::Io;
use teseladb_rel_data::support::call::IoKind;
use teseladb_rel_testkit::Kit;

/// The functions of an extension and a session to call them in.
pub struct Library {
    extension: &'static Extension,
    /// The session.
    pub kit: Kit,
}

/// A text.
pub fn text(value: &str) -> Option<Datum> {
    Some(Datum::text(value))
}

/// The text in upper case a character at a time, as the vectors were made: one that would be several stays.
fn upper(text: &str) -> String {
    let one = |c: char| match (c.to_uppercase().next(), c.to_uppercase().count()) {
        (Some(upper), 1) => upper,
        _ => c,
    };
    text.chars().map(one).collect()
}

/// What a function that asks something of two values answers.
pub fn asks(library: &mut Library, function: &str, args: [&Datum; 2]) -> bool {
    let args = args.map(|a| Some(a.clone()));
    library.call(function, &args, &[]).unwrap().unwrap().as_bool().unwrap()
}

/// An integer.
pub fn int(value: i32) -> Option<Datum> {
    Some(value.into())
}

impl Library {
    /// The functions of this extension.
    pub fn new(extension: &'static Extension) -> Library {
        Library::with(extension, |services| services)
    }

    /// The same with some of the services of the session changed.
    pub fn with(
        extension: &'static Extension,
        change: impl FnOnce(Services) -> Services,
    ) -> Library {
        // The two that the vectors were made without the rules of a language for.
        let server: &[(&'static str, PgFn)] = &[
            ("upper", |_, c| Ok(Some(Datum::text(upper(c.arg_str(0)?))))),
            ("bttextcmp", |_, c| Ok(Some((c.arg_bytes(0)?.cmp(c.arg_bytes(1)?) as i32).into()))),
        ];
        let mut table = FnTable::default();
        teseladb_rel_types::register(&mut table);
        teseladb_rel_data::register(&mut table);
        teseladb_rel_catalog::register(&mut table);
        table.add(server);
        table.add_extension(extension);
        Library { extension, kit: Kit::with_table_and(table, change) }
    }

    /// Whether the scripts say that a function is not called with a null.
    fn strict(&self, name: &str) -> bool {
        let named = format!("'{name}'");
        let statements = self.extension.scripts.iter().flat_map(|(_, script)| script.split(';'));
        let mut of_function = statements.filter(|statement| {
            let Some((before, after)) = statement.split_once("'MODULE_PATHNAME'") else {
                return false;
            };
            let own = || before.split_once("FUNCTION ").map(|(_, rest)| rest.trim_start());
            match after.trim_start().strip_prefix(',') {
                Some(after) => after.trim_start().starts_with(&named),
                None => own().and_then(|rest| rest.split(['(', ' ']).next()) == Some(name),
            }
        });
        of_function.any(|statement| statement.contains("STRICT"))
    }

    fn info(&self, name: &str, types: &[Oid]) -> FnInfo {
        let function = self.extension.functions.iter().find(|(n, _)| *n == name);
        FnInfo {
            oid: Oid::INVALID,
            name: name.into(),
            source: name.into(),
            language: pg_language::CLANGUAGE_ID,
            strict: self.strict(name),
            returns_set: false,
            arg_types: types.to_vec(),
            result_type: Oid::INVALID,
            variadic: false,
            function: function.map(|(_, f)| *f),
        }
    }

    /// Calls a support function of a class of operators with a struct and gives its result and the struct after it.
    pub fn support<T: 'static>(
        &mut self,
        name: &str,
        args: &[Option<Datum>],
        collation: Oid,
        options: &Extra,
        data: T,
    ) -> SqlResult<(Option<Datum>, T)> {
        let info = self.info(name, &[]);
        let support = Rc::new(Support { options: options.clone(), data: RefCell::new(data) });
        let mut state = FnState { context: Some(support.clone()), ..FnState::default() };
        let mut call = FnCall { args, collation, info: &info, state: &mut state };
        let result = self.kit.session.invoke(&mut call)?;
        drop(state);
        let support = Rc::try_unwrap(support).ok().expect("the struct of the call");
        Ok((result, support.data.into_inner()))
    }

    /// Calls a function.
    pub fn call(
        &mut self,
        name: &str,
        args: &[Option<Datum>],
        types: &[Oid],
    ) -> SqlResult<Option<Datum>> {
        let info = self.info(name, types);
        let mut state = FnState::default();
        let mut call = FnCall { args, collation: Oid::INVALID, info: &info, state: &mut state };
        self.kit.session.invoke(&mut call)
    }

    /// Calls a function and writes its result: a null is `-`, and an array of texts goes between braces.
    pub fn text(&mut self, name: &str, args: &[Option<Datum>], types: &[Oid]) -> String {
        let Some(value) = self.call(name, args, types).unwrap() else { return "-".to_owned() };
        if let Ok(int) = value.as_i32() {
            return int.to_string();
        }
        if name == "daitch_mokotoff" {
            let layout = self.kit.session.type_info(pg_type::TEXTOID).unwrap().layout;
            let codes = Array::from_datum(&value, layout).unwrap().values;
            let codes: Vec<&str> =
                codes.iter().map(|c| c.as_ref().unwrap().as_str().unwrap()).collect();
            return format!("{{{}}}", codes.join(","));
        }
        value.as_str().unwrap().to_owned()
    }

    /// Calls a function whose result is of a type of the server and writes it as the server does: a null is `-`.
    pub fn written(&mut self, name: &str, args: &[Option<Datum>], result: Oid) -> String {
        match self.call(name, args, &[]).unwrap() {
            Some(value) => self.write(result, &value),
            None => "-".to_owned(),
        }
    }

    /// The text of a value of a type of the server.
    pub fn write(&mut self, type_oid: Oid, value: &Datum) -> String {
        let s = &mut self.kit.session;
        let text = Io::new(s, type_oid, IoKind::Output).unwrap().write(s, value).unwrap();
        String::from_utf8(text.to_vec()).unwrap()
    }

    /// A value of a type of the server from its text.
    pub fn read(&mut self, type_oid: Oid, text: &str) -> Datum {
        let s = &mut self.kit.session;
        let mut input = Io::new(s, type_oid, IoKind::Input).unwrap();
        input.read(s, Some(text.as_bytes()), -1).unwrap().unwrap()
    }

    /// Calls a function that finds something in its context.
    pub fn call_with(
        &mut self,
        name: &str,
        args: &[Option<Datum>],
        context: Rc<dyn Any>,
    ) -> SqlResult<Option<Datum>> {
        let info = FnInfo { strict: false, ..self.info(name, &[]) };
        let mut state = FnState { context: Some(context), ..FnState::default() };
        let mut call = FnCall { args, collation: Oid::INVALID, info: &info, state: &mut state };
        self.kit.session.invoke(&mut call)
    }

    /// The rows of a function that gives one in each call.
    pub fn rows(&mut self, name: &str, args: &[Option<Datum>]) -> SqlResult<Vec<Option<Datum>>> {
        let info = FnInfo { returns_set: true, ..self.info(name, &[]) };
        let mut state = FnState::default();
        let mut rows = Vec::new();
        loop {
            let mut call = FnCall { args, collation: Oid::INVALID, info: &info, state: &mut state };
            let row = self.kit.session.invoke(&mut call)?;
            if state.set.done {
                return Ok(rows);
            }
            rows.push(row);
        }
    }

    /// Calls a function that gives a table, with the columns that the statement expects.
    pub fn table(
        &mut self,
        name: &str,
        args: &[Option<Datum>],
        function: Oid,
        expected: Option<TupleDesc>,
    ) -> SqlResult<(Option<Rc<TupleDesc>>, Vec<Row>)> {
        let info = FnInfo { returns_set: true, oid: function, ..self.info(name, &[]) };
        let set = SetState { desc: expected.map(Rc::new), ..SetState::default() };
        let mut state = FnState { set, ..FnState::default() };
        let mut call = FnCall { args, collation: Oid::INVALID, info: &info, state: &mut state };
        assert_eq!(self.kit.session.invoke(&mut call)?, None);
        Ok((state.set.desc, state.set.rows.expect("the rows of the table")))
    }

    /// Adds a type made from another, with some columns of its row changed.
    pub fn add_type(&mut self, from: Oid, set: &[(i16, Datum)]) -> Oid {
        let s = &mut self.kit.session;
        let oid = s.catalog().new_oid(s, pg_type::TYPE_RELATION_ID).unwrap();
        let row = (*s.type_info(from).unwrap().row).clone().with(pg_type::OID, Some(oid.into()));
        let row = set.iter().fold(row, |row, (at, value)| row.with(*at, Some(value.clone())));
        s.catalog().insert(s, pg_type::TYPE_RELATION_ID, row).unwrap();
        oid
    }

    /// Adds a composite type.
    pub fn composite(&mut self, name: &str, columns: &[(&str, Oid)]) -> Oid {
        let table = self.kit.table(name, columns, &[]);
        let oid = self.add_type(
            pg_type::INT4OID,
            &[
                (pg_type::TYPNAME, name.into()),
                (pg_type::TYPRELID, table.into()),
                (pg_type::TYPLEN, (-1i16).into()),
                (pg_type::TYPBYVAL, false.into()),
                (pg_type::TYPALIGN, b'd'.into()),
                (pg_type::TYPTYPE, pg_type::TYPTYPE_COMPOSITE.into()),
                (pg_type::TYPINPUT, functions::F_RECORD_IN.into()),
                (pg_type::TYPOUTPUT, functions::F_RECORD_OUT.into()),
            ],
        );
        let s = &mut self.kit.session;
        let relation = pg_class::RELATION_RELATION_ID;
        let row =
            s.catalog().scan(s, relation, &[(pg_class::OID, table.into())]).unwrap().remove(0);
        s.catalog().update(s, relation, row.with(pg_class::RELTYPE, Some(oid.into()))).unwrap();
        oid
    }

    /// Adds a domain over a type.
    pub fn domain(&mut self, name: &str, base: Oid) -> Oid {
        self.add_type(
            base,
            &[
                (pg_type::TYPNAME, name.into()),
                (pg_type::TYPRELID, Oid::INVALID.into()),
                (pg_type::TYPTYPE, pg_type::TYPTYPE_DOMAIN.into()),
                (pg_type::TYPBASETYPE, base.into()),
            ],
        )
    }
}
