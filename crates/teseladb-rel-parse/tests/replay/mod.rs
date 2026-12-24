//! The changes of the catalogs and of the settings that a file has, done again over a session in memory, so that a statement
//! finds the tables it had in the reference.

#[path = "../../src/analyze/testing.rs"]
mod testing;

use teseladb_rel_catalog::known::PG_CATALOG_NAMESPACE;
use teseladb_rel_catalog::lsyscache::{get_relname_relid, get_type, get_type_io_param};
use teseladb_rel_catalog::namespace::access_temp_namespace;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Datum, Oid, Row, SqlError, SqlResult};
use teseladb_rel_nodes::pipeline::ParamTypes;
use teseladb_rel_nodes::{Node, Query, RawStmt};
use teseladb_rel_testkit::Kit;

/// The text of a value of the file; none for `\N`.
pub fn text(value: &str) -> Option<String> {
    if value == "\\N" {
        return None;
    }
    let (mut read, mut is_escaped) = (String::with_capacity(value.len()), false);
    for c in value.chars() {
        match (is_escaped, c) {
            (false, '\\') => {
                is_escaped = true;
                continue;
            }
            (true, 't') => read.push('\t'),
            (true, 'n') => read.push('\n'),
            (true, 'r') => read.push('\r'),
            (true, '0') => read.push('\0'),
            (_, c) => read.push(c),
        }
        is_escaped = false;
    }
    Some(read)
}

/// What a client reads of an error: its code, message, detail, hint and position, each after a zero.
pub fn error_text(error: SqlError) -> String {
    let hint = error.fields.hint.unwrap_or_default();
    let detail = error.fields.detail.unwrap_or_default();
    let position = error.fields.position.map(|p| p.to_string()).unwrap_or_default();
    format!("{}\0{}\0{detail}\0{hint}\0{position}", error.code.as_str(), error.message)
}

/// A session that follows the changes of a file.
pub struct Replay {
    /// The session.
    pub kit: Kit,
    /// The temporary schemas of the file, each with that of the session.
    temporary: Vec<(String, String)>,
    /// The rows the file has put, which it takes out by their number after `@`.
    added: Vec<String>,
}

impl Replay {
    /// A session with the initial catalogs.
    pub fn new() -> Replay {
        let mut kit = testing::kit();
        teseladb_rel_parse::prepare(&mut kit.session);
        Replay { kit, temporary: Vec::new(), added: Vec::new() }
    }

    fn row(&mut self, catalog: Oid, values: &str) -> SqlResult<Row> {
        let s = &mut self.kit.session;
        let relation = s.relation(catalog)?;
        let mut row = Vec::new();
        for (value, column) in values.split('\t').zip(relation.desc.attributes.iter()) {
            let Some(mut value) = text(value) else {
                row.push(None);
                continue;
            };
            if let Some((_, own)) = self.temporary.iter().find(|(of_file, _)| *of_file == value) {
                value.clone_from(own);
            }
            // Nobody can write an expression of the catalogs.
            if column.type_oid == t::PG_NODE_TREEOID {
                row.push(Some(Datum::from(value.as_str())));
                continue;
            }
            // The functions come as numbers.
            if column.type_oid == t::REGPROCOID {
                row.push(Some(Oid(value.parse().expect("a number")).into()));
                continue;
            }
            let form = get_type(s, column.type_oid)?;
            let args = [
                Some(Datum::from(value.as_str())),
                Some(get_type_io_param(&form).into()),
                Some((-1).into()),
            ];
            row.push(s.call(form.typinput, Oid::INVALID, &args)?);
        }
        if row.len() != relation.desc.len() {
            return Err(SqlError::internal(format!("a row of {} columns", row.len())));
        }
        Ok(Row(row))
    }

    /// Whether a schema is one of the temporary tables, for which the session has its own.
    fn is_temporary(&mut self, values: &str) -> SqlResult<bool> {
        let mut values = values.split('\t').filter_map(text);
        let (oid, name) = (values.next().unwrap_or_default(), values.next().unwrap_or_default());
        let of_tables = name.starts_with("pg_temp_");
        if !of_tables && !name.starts_with("pg_toast_temp_") {
            return Ok(false);
        }
        let own = access_temp_namespace(&mut self.kit.session)?;
        let own = if of_tables { own.schema } else { own.toast };
        self.temporary.push((oid, own.to_string()));
        Ok(true)
    }

    /// Follows a line of the file; `false` when it is not a change.
    pub fn follow(&mut self, line: &str) -> SqlResult<bool> {
        let mut parts = line.splitn(3, '\t');
        let (Some(what), Some(name)) = (parts.next(), parts.next()) else { return Ok(false) };
        let values = parts.next().unwrap_or_default();
        if what == "=" {
            self.kit.session.guc.set(name, &text(values).unwrap_or_default());
            return Ok(true);
        }
        if what != "+" && what != "-" {
            return Ok(what == "#");
        }
        let s = &mut self.kit.session;
        let catalog = get_relname_relid(s, name, PG_CATALOG_NAMESPACE)?;
        let values = match values.strip_prefix('@') {
            Some(number) => self.added[number.parse::<usize>().expect("a number")].clone(),
            None => values.to_owned(),
        };
        if what == "+" {
            self.added.push(values.clone());
        }
        if name == "pg_namespace" && self.is_temporary(&values)? {
            return Ok(true);
        }
        let row = self.row(catalog, &values)?;
        let s = &mut self.kit.session;
        if what == "+" {
            s.catalog().insert(s, catalog, row)?;
        } else {
            s.catalog().delete(s, catalog, &row)?;
        }
        Ok(true)
    }

    /// The query of a statement, or of the one inside a `PREPARE`.
    pub fn analyze(&mut self, text: &str, inside: bool) -> SqlResult<Query> {
        let s = &mut self.kit.session;
        let mut raw = teseladb_rel_parse::parse(s, text)?;
        let mut raw = raw.swap_remove(0);
        if inside && let Some(Node::PrepareStmt(prepare)) = raw.stmt.take() {
            raw = RawStmt { stmt: prepare.query, ..raw };
        }
        let mut params = ParamTypes::default();
        teseladb_rel_parse::analyze::statement::analyze(s, &raw, text, &mut params)
    }
}
