//! The dictionaries and the configurations of the tests, made from the statements that make them in the reference.

use teseladb_rel_core::ids::{pg_proc, pg_ts_config, pg_ts_config_map, pg_ts_dict, pg_ts_template};
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Row, Session, SqlError, SqlResult, states};

use super::Test;
use crate::fts::dict::snowball::setup_script;

const CATALOG: Oid = Oid(11);
const PUBLIC: Oid = Oid(2200);

fn text(value: impl Into<String>) -> Option<Datum> {
    Some(value.into().into())
}

/// The functions of the crate of the catalogs that find a name.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("regdictionaryin", |s, c| named(s, c, Oid(3600), "text search dictionary")),
        ("regconfigin", |s, c| named(s, c, Oid(3602), "text search configuration")),
        ("regnamespacein", |s, c| named(s, c, Oid(2615), "schema")),
        ("pg_ts_parser_is_visible", |_, _| Ok(Some(true.into()))),
    ]);
}

/// The identifier of a name without a schema.
fn named(s: &mut Session, call: &FnCall<'_>, catalog: Oid, what: &str) -> SqlResult<Option<Datum>> {
    let name = call.arg_str(0)?.trim_matches('"').trim_start_matches("pg_catalog.").to_owned();
    let rows = s.catalog().scan(s, catalog, &[(2, name.as_str().into())])?;
    rows.first().map(|row| Ok(Some(row.oid(1)?.into()))).unwrap_or_else(|| {
        let message = format!("{what} \"{name}\" does not exist");
        Err(SqlError::new(states::UNDEFINED_OBJECT, message))
    })
}

impl Test {
    /// A session with the dictionaries and the configurations of a new cluster, and those of some other statements.
    pub fn with_search(statements: &str) -> Test {
        let mut test = Test::new();
        test.snowball_functions();
        test.search_statements(&setup_script(), CATALOG);
        test.search_statements(statements, PUBLIC);
        test
    }

    /// The functions of the library, from the row of a function that is like them.
    fn snowball_functions(&mut self) {
        use teseladb_rel_core::functions::F_TS_LEXIZE;
        for (oid, name, arguments) in
            [(90_001, "dsnowball_init", 1), (90_002, "dsnowball_lexize", 4)]
        {
            let like = self.s().need(teseladb_rel_core::CacheId::Procoid, &[F_TS_LEXIZE.into()]);
            let types = teseladb_rel_testkit::vector(Oid(26), &vec![Oid(2281); arguments]);
            let Row(values) = like
                .expect("a function")
                .with(pg_proc::OID, Some(Oid(oid).into()))
                .with(pg_proc::PRONAME, text(name))
                .with(pg_proc::PROSRC, text(name))
                .with(pg_proc::PROBIN, text("$libdir/dict_snowball"))
                .with(pg_proc::PROLANG, Some(Oid(13).into()))
                .with(pg_proc::PROARGTYPES, Some(types));
            self.kit.rows(pg_proc::PROCEDURE_RELATION_ID, vec![values.to_vec()]);
        }
        let row =
            vec![Some(Oid(90_003)), None, Some(CATALOG), Some(Oid(90_001)), Some(Oid(90_002))];
        let mut row: Vec<Option<Datum>> = row.into_iter().map(|o| o.map(Datum::from)).collect();
        row[1] = text("snowball");
        self.kit.rows(pg_ts_template::TSTEMPLATE_RELATION_ID, vec![row]);
    }

    fn named_row(&mut self, catalog: Oid, name: &str) -> std::rc::Rc<Row> {
        let s = self.s();
        let rows = s.catalog().scan(s, catalog, &[(2, name.into())]).unwrap();
        rows.first().unwrap_or_else(|| panic!("{name}")).clone()
    }

    /// Runs `CREATE` and `ALTER TEXT SEARCH`.
    fn search_statements(&mut self, statements: &str, schema: Oid) {
        for statement in statements.split(";\n") {
            let words: Vec<&str> = statement
                .split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | ',' | '='))
                .filter(|w| !w.is_empty())
                .collect();
            match words.as_slice() {
                ["CREATE", "TEXT", "SEARCH", "DICTIONARY", name, _, template, options @ ..] => {
                    self.create_dictionary(schema, name, template, options);
                }
                ["CREATE", "TEXT", "SEARCH", "CONFIGURATION", name, how, from] => {
                    self.create_configuration(schema, name, how, from);
                }
                ["ALTER", "TEXT", "SEARCH", "CONFIGURATION", name, rest @ ..] => {
                    self.alter_configuration(name, rest);
                }
                [] | ["COMMENT", ..] | ["CREATE", "FUNCTION", ..] | [_, _, _, "TEMPLATE", ..] => {}
                _ => panic!("{statement}"),
            }
        }
    }

    fn create_dictionary(&mut self, schema: Oid, name: &str, template: &str, options: &[&str]) {
        let template = self.named_row(pg_ts_template::TSTEMPLATE_RELATION_ID, template);
        let oid = self.new_oid();
        let options: Vec<String> = options
            .chunks(2)
            .map(|o| format!("{} = '{}'", o[0].to_lowercase(), o[1].trim_matches('\'')))
            .collect();
        let row = vec![
            Some(oid.into()),
            text(name),
            Some(schema.into()),
            Some(Oid(10).into()),
            Some(template.oid(pg_ts_template::OID).unwrap().into()),
            text(options.join(", ")),
        ];
        self.kit.rows(pg_ts_dict::TSDICTIONARY_RELATION_ID, vec![row]);
    }

    fn new_oid(&mut self) -> Oid {
        self.next_oid += 1;
        Oid(self.next_oid)
    }

    fn create_configuration(&mut self, schema: Oid, name: &str, how: &str, from: &str) {
        let oid = self.new_oid();
        // There is only one parser.
        let row = vec![
            Some(oid.into()),
            text(name),
            Some(schema.into()),
            Some(Oid(10).into()),
            Some(Oid(3722).into()),
        ];
        self.kit.rows(pg_ts_config::TSCONFIG_RELATION_ID, vec![row]);
        if how.eq_ignore_ascii_case("copy") {
            let from = self.named_row(pg_ts_config::TSCONFIG_RELATION_ID, from);
            let from = from.oid(pg_ts_config::OID).unwrap();
            for (token, dictionaries) in self.mappings(from) {
                self.map_token(oid, token, &dictionaries);
            }
        }
    }

    /// The dictionaries of each kind of word of a configuration, in their order.
    fn mappings(&mut self, configuration: Oid) -> std::collections::BTreeMap<i32, Vec<Oid>> {
        let s = self.s();
        let filter = [(pg_ts_config_map::MAPCFG, configuration.into())];
        let rows = s.catalog().scan(s, pg_ts_config_map::TSCONFIG_MAP_RELATION_ID, &filter);
        let mut found = std::collections::BTreeMap::<i32, Vec<(i32, Oid)>>::new();
        for row in rows.unwrap() {
            let number = |at| row.need(at).unwrap().as_i32().unwrap();
            let dictionary = row.oid(pg_ts_config_map::MAPDICT).unwrap();
            let place = (number(pg_ts_config_map::MAPSEQNO), dictionary);
            found.entry(number(pg_ts_config_map::MAPTOKENTYPE)).or_default().push(place);
        }
        let sorted = |mut places: Vec<(i32, Oid)>| {
            places.sort_unstable();
            places.into_iter().map(|p| p.1).collect()
        };
        found.into_iter().map(|(token, places)| (token, sorted(places))).collect()
    }

    fn map_token(&mut self, configuration: Oid, token: i32, dictionaries: &[Oid]) {
        let row = |(n, dictionary): (usize, &Oid)| {
            let n = n as i32 + 1;
            vec![
                Some(configuration.into()),
                Some(token.into()),
                Some(n.into()),
                Some((*dictionary).into()),
            ]
        };
        let rows = dictionaries.iter().enumerate().map(row).collect();
        self.kit.rows(pg_ts_config_map::TSCONFIG_MAP_RELATION_ID, rows);
    }

    fn delete_mapping(&mut self, configuration: Oid, token: i32) {
        let s = self.s();
        let filter = [
            (pg_ts_config_map::MAPCFG, configuration.into()),
            (pg_ts_config_map::MAPTOKENTYPE, token.into()),
        ];
        let catalog = pg_ts_config_map::TSCONFIG_MAP_RELATION_ID;
        for row in s.catalog().scan(s, catalog, &filter).unwrap() {
            s.catalog().delete(s, catalog, &row).unwrap();
        }
    }

    fn alter_configuration(&mut self, name: &str, words: &[&str]) {
        let configuration = self.named_row(pg_ts_config::TSCONFIG_RELATION_ID, name);
        let configuration = configuration.oid(pg_ts_config::OID).unwrap();
        let with = words.iter().position(|w| *w == "WITH").expect("WITH");
        let mut oids = Vec::new();
        for name in &words[with + 1..] {
            let row = self.named_row(pg_ts_dict::TSDICTIONARY_RELATION_ID, name);
            oids.push(row.oid(pg_ts_dict::OID).unwrap());
        }
        for name in &words[3..with] {
            let token = crate::fts::parser::KINDS.iter().position(|(kind, _)| kind == name);
            let token = token.unwrap_or_else(|| panic!("{name}")) as i32 + 1;
            self.delete_mapping(configuration, token);
            self.map_token(configuration, token, &oids);
        }
    }
}
