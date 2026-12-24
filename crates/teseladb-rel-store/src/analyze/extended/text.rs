//! Translated from utils/adt/pg_ndistinct.c and utils/adt/pg_dependencies.c of the reference (see NOTICE): the texts of the
//! statistics of several columns, which are JSON, and the functions of their types.

use std::borrow::Cow;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::extended_stats::{
    Dependencies, Dependency, Distinct, DistinctItem, MOST_COLUMNS, McvList,
};
use teseladb_rel_core::functions as f;
use teseladb_rel_core::ids::pg_type::{BOOLOID, TEXTOID};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_data::json::lexer::{Lexer, Token};
use teseladb_rel_data::json::parse::{Visitor, parse};
use teseladb_rel_data::support::{Fail, Read, finish, soft};
use teseladb_rel_types::float::parse_f64;
use teseladb_rel_types::numutils::{parse_i16, parse_i32};

const ATTRIBUTES: &str = "attributes";
const DISTINCT: &str = "ndistinct";
const DEPENDENCY: &str = "dependency";
const DEGREE: &str = "degree";

type Result = SqlResult<Option<Datum>>;

/// What comes next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Expect {
    Start,
    Item,
    Key,
    Numbers,
    Number,
    /// The value of a key, by its place among them.
    Value(usize),
    End,
}

/// The columns of an item and the values of its other keys.
#[derive(Clone, Debug, Default)]
struct Found {
    columns: Option<Vec<i16>>,
    values: [Option<f64>; 2],
}

/// Reads the items of one of the two types.
struct Items<'t> {
    text: &'t str,
    type_name: &'static str,
    /// The keys besides that of the columns.
    keys: &'static [&'static str],
    expect: Expect,
    open: Found,
    items: Vec<(Vec<i16>, [f64; 2])>,
    /// Whether the error is of what the text says and not of its form.
    told: bool,
}

fn malformed(type_name: &str, text: &str, detail: String) -> SqlError {
    let message = format!("malformed {type_name}: \"{text}\"");
    SqlError::new(states::INVALID_TEXT_REPRESENTATION, message).detail(detail)
}

fn list(columns: &[i16]) -> String {
    columns.iter().map(i16::to_string).collect::<Vec<_>>().join(", ")
}

impl Items<'_> {
    fn wrong<T>(&mut self, detail: impl Into<String>) -> Read<T> {
        self.told = true;
        soft(malformed(self.type_name, self.text, detail.into()))
    }

    /// An error of who tells it, not of the text.
    fn unexpected<T>(&mut self, what: &str) -> Read<T> {
        self.told = true;
        let text = format!(
            "{what} of \"{}\" found in unexpected parse state: {:?}.",
            self.type_name, self.expect
        );
        Err(Fail::Hard(SqlError::internal(text)))
    }

    fn has_degree(&self) -> bool {
        self.keys.len() > 1
    }

    fn column(&mut self, text: &str) -> Read<()> {
        let Ok(number) = parse_i16(text) else {
            return self.wrong(format!("Key \"{ATTRIBUTES}\" has an incorrect value."));
        };
        if number == 0 || number < -(MOST_COLUMNS as i16) {
            let text = format!("Invalid \"{ATTRIBUTES}\" element has been found: {number}.");
            return self.wrong(text);
        }
        let columns = self.open.columns.get_or_insert_default();
        if let Some(before) = columns.last().copied() {
            // The columns go up, and then the expressions go down.
            let follows = if before > 0 { number > before || number < 0 } else { number < before };
            if !follows {
                return self.wrong(format!(
                    "Invalid \"{ATTRIBUTES}\" element has been found: {number} cannot follow {before}."
                ));
            }
        }
        columns.push(number);
        Ok(())
    }

    fn value(&mut self, place: usize, text: &str) -> Read<()> {
        let key = self.keys[place];
        let read = match key {
            DISTINCT => parse_i32(text).map(f64::from),
            DEPENDENCY => parse_i16(text).map(f64::from),
            _ => parse_f64(text),
        };
        let Ok(value) = read else {
            return self.wrong(format!("Key \"{key}\" has an incorrect value."));
        };
        if key == DEPENDENCY && (value == 0.0 || value < -(MOST_COLUMNS as f64)) {
            return self.wrong(format!("Key \"{key}\" has an incorrect value: {value}."));
        }
        self.open.values[place] = Some(value);
        self.expect = Expect::Key;
        Ok(())
    }
}

impl<'a> Visitor<'a> for Items<'_> {
    fn object_start(&mut self, _: &mut Session, _: &Lexer<'a>) -> Read<()> {
        match self.expect {
            Expect::Item => {
                self.expect = Expect::Key;
                self.open = Found::default();
                Ok(())
            }
            Expect::Start => self.wrong("Initial element must be an array."),
            Expect::Key => self.wrong("A key was expected."),
            Expect::Numbers => self
                .wrong(format!("Value of \"{ATTRIBUTES}\" must be an array of attribute numbers.")),
            Expect::Number => self.wrong("Attribute lists can only contain attribute numbers."),
            Expect::Value(i) => {
                self.wrong(format!("Value of \"{}\" must be an integer.", self.keys[i]))
            }
            Expect::End => self.unexpected("object start"),
        }
    }

    fn object_end(&mut self, _: &mut Session, _: &Lexer<'a>) -> Read<()> {
        if self.expect != Expect::Key {
            return self.unexpected("object end");
        }
        let open = std::mem::take(&mut self.open);
        let Some(mut columns) = open.columns else {
            return self.wrong(format!("Item must contain \"{ATTRIBUTES}\" key."));
        };
        let mut values = [0.0; 2];
        for (i, key) in self.keys.iter().enumerate() {
            let Some(value) = open.values[i] else {
                return self.wrong(format!("Item must contain \"{key}\" key."));
            };
            values[i] = value;
        }
        let (least, most, what) = if self.has_degree() {
            (1, MOST_COLUMNS - 1, "elements")
        } else {
            (2, MOST_COLUMNS, "attributes")
        };
        if !(least..=most).contains(&columns.len()) {
            return self.wrong(format!(
                "The \"{ATTRIBUTES}\" key must contain an array of at least {least} and no more than {most} {what}."
            ));
        }
        if self.has_degree() {
            let dependent = values[0] as i16;
            if columns.contains(&dependent) {
                return self.wrong(format!(
                    "Item \"{DEPENDENCY}\" with value {dependent} has been found in the \"{ATTRIBUTES}\" list."
                ));
            }
            columns.push(dependent);
        }
        self.items.push((columns, values));
        self.expect = Expect::Item;
        Ok(())
    }

    fn array_start(&mut self, _: &mut Session, _: &Lexer<'a>) -> Read<()> {
        self.expect = match self.expect {
            Expect::Numbers => Expect::Number,
            Expect::Start => Expect::Item,
            _ => return self.wrong("Array has been found at an unexpected location."),
        };
        Ok(())
    }

    fn array_end(&mut self, _: &mut Session, _: &Lexer<'a>) -> Read<()> {
        self.expect = match self.expect {
            Expect::Number if self.open.columns.as_ref().is_some_and(|c| !c.is_empty()) => {
                Expect::Key
            }
            Expect::Number => {
                return self.wrong(format!("The \"{ATTRIBUTES}\" key must be a non-empty array."));
            }
            Expect::Item if !self.items.is_empty() => Expect::End,
            Expect::Item => return self.wrong("Item array cannot be empty."),
            _ => return self.unexpected("array end"),
        };
        Ok(())
    }

    fn field_start(
        &mut self,
        _: &mut Session,
        _: &Lexer<'a>,
        name: Cow<'a, [u8]>,
        _: bool,
    ) -> Read<()> {
        let place = self.keys.iter().position(|key| key.as_bytes() == &*name);
        let (key, seen) = match place {
            Some(i) => (self.keys[i], self.open.values[i].is_some()),
            None if &*name == ATTRIBUTES.as_bytes() => (ATTRIBUTES, self.open.columns.is_some()),
            None => {
                let keys = if self.has_degree() {
                    format!("\"{ATTRIBUTES}\", \"{DEPENDENCY}\", and \"{DEGREE}\"")
                } else {
                    format!("\"{ATTRIBUTES}\" and \"{DISTINCT}\"")
                };
                return self.wrong(format!("Only allowed keys are {keys}."));
            }
        };
        if seen {
            return self.wrong(format!("Multiple \"{key}\" keys are not allowed."));
        }
        self.expect = place.map_or(Expect::Numbers, Expect::Value);
        Ok(())
    }

    fn element_start(&mut self, _: &mut Session, _: &Lexer<'a>, null: bool) -> Read<()> {
        match self.expect {
            Expect::Number if null => self.wrong("Attribute number array cannot be null."),
            Expect::Item if null => self.wrong("Item list elements cannot be null."),
            Expect::Number | Expect::Item => Ok(()),
            _ => self.unexpected("array element start"),
        }
    }

    fn scalar(
        &mut self,
        _: &mut Session,
        _: &Lexer<'a>,
        text: Cow<'a, [u8]>,
        _: Token,
    ) -> Read<()> {
        let text = String::from_utf8_lossy(&text);
        match self.expect {
            Expect::Number => self.column(&text),
            Expect::Value(place) => self.value(place, &text),
            _ => self.wrong("Unexpected scalar has been found."),
        }
    }
}

/// The items of a text, which are not empty.
fn items(
    s: &mut Session,
    text: &str,
    type_name: &'static str,
    keys: &'static [&'static str],
) -> Read<Vec<(Vec<i16>, [f64; 2])>> {
    let mut items = Items {
        text,
        type_name,
        keys,
        expect: Expect::Start,
        open: Found::default(),
        items: Vec::new(),
        told: false,
    };
    let mut lex = Lexer::new(text.as_bytes(), true);
    match parse(s, &mut lex, &mut items) {
        Ok(()) => Ok(items.items),
        Err(Fail::Soft(_)) if !items.told => {
            soft(malformed(type_name, text, "Input data must be valid JSON.".into()))
        }
        Err(e) => Err(e),
    }
}

/// `build_mvndistinct`.
pub fn read_distinct(s: &mut Session, text: &str) -> Read<Distinct> {
    const NAME: &str = "pg_ndistinct";
    let items = items(s, text, NAME, &[DISTINCT])?;
    for (i, (columns, _)) in items.iter().enumerate() {
        if items[..i].iter().any(|(before, _)| before == columns) {
            return soft(malformed(
                NAME,
                text,
                format!("Duplicated \"{ATTRIBUTES}\" array has been found: [{}].", list(columns)),
            ));
        }
    }
    let longest = items.iter().rev().map(|(columns, _)| columns).max_by_key(|c| c.len());
    let longest = longest.cloned().unwrap_or_default();
    for (columns, _) in &items {
        if columns.iter().any(|column| !longest.contains(column)) {
            return soft(malformed(
                NAME,
                text,
                format!(
                    "\"{ATTRIBUTES}\" array [{}] must be a subset of array [{}].",
                    list(columns),
                    list(&longest)
                ),
            ));
        }
    }
    let item =
        |(columns, values): (Vec<i16>, [f64; 2])| DistinctItem { distinct: values[0], columns };
    Ok(Distinct(items.into_iter().map(item).collect()))
}

/// `build_mvdependencies`.
pub fn read_dependencies(s: &mut Session, text: &str) -> Read<Dependencies> {
    const NAME: &str = "pg_dependencies";
    let items = items(s, text, NAME, &[DEPENDENCY, DEGREE])?;
    for (i, (columns, _)) in items.iter().enumerate() {
        if items[..i].iter().any(|(before, _)| before == columns)
            && let Some((dependent, others)) = columns.split_last()
        {
            return soft(malformed(
                NAME,
                text,
                format!(
                    "Duplicated \"{ATTRIBUTES}\" array has been found: [{}] for key \"{DEPENDENCY}\" and value {dependent}.",
                    list(others)
                ),
            ));
        }
    }
    let item = |(columns, values): (Vec<i16>, [f64; 2])| Dependency { degree: values[1], columns };
    Ok(Dependencies(items.into_iter().map(item).collect()))
}

fn ndistinct_in(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let read = read_distinct(s, c.arg_str(0)?).map(|v| Some(v.to_datum()));
    finish(c, read)
}

fn dependencies_in(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let read = read_dependencies(s, c.arg_str(0)?).map(|v| Some(v.to_datum()));
    finish(c, read)
}

fn ndistinct_out(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let item = |item: &DistinctItem| {
        let (columns, distinct) = (list(&item.columns), item.distinct as i32);
        format!("{{\"{ATTRIBUTES}\": [{columns}], \"{DISTINCT}\": {distinct}}}")
    };
    let items: Vec<_> = Distinct::from_datum(c.arg(0)?)?.0.iter().map(item).collect();
    Ok(Some(format!("[{}]", items.join(", ")).into()))
}

/// A number with six decimals.
fn fixed(number: f64) -> String {
    match number {
        f64::INFINITY => "Infinity".into(),
        f64::NEG_INFINITY => "-Infinity".into(),
        _ => format!("{number:.6}"),
    }
}

fn dependencies_out(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let item = |item: &Dependency| {
        let (dependent, others) = item.columns.split_last().unwrap_or((&0, &[]));
        format!(
            "{{\"{ATTRIBUTES}\": [{}], \"{DEPENDENCY}\": {dependent}, \"{DEGREE}\": {}}}",
            list(others),
            fixed(item.degree)
        )
    };
    let items: Vec<_> = Dependencies::from_datum(c.arg(0)?)?.0.iter().map(item).collect();
    Ok(Some(format!("[{}]", items.join(", ")).into()))
}

/// A value of these types cannot be read from a client.
fn refuse(type_name: &str) -> Result {
    Err(SqlError::unsupported(format!("cannot accept a value of type {type_name}")))
}

fn send(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    s.call(f::F_BYTEASEND, Oid::INVALID, c.args)
}

fn mcv_list_out(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    s.call(f::F_BYTEAOUT, Oid::INVALID, c.args)
}

/// `pg_stats_ext_mcvlist_items`.
fn mcv_list_items(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let list = McvList::from_datum(s, c.arg(0)?)?;
    let layout = |of| ElementLayout::builtin(of).ok_or_else(|| SqlError::internal("no layout"));
    let (text, boolean) = (layout(TEXTOID)?, layout(BOOLOID)?);
    let mut rows = Vec::with_capacity(list.items.len());
    for (i, item) in list.items.iter().enumerate() {
        let mut texts = Vec::with_capacity(item.values.len());
        for (type_oid, value) in list.types.iter().zip(&item.values) {
            texts.push(match value {
                Some(value) => {
                    let out = s.type_info(*type_oid)?.io[1];
                    s.call(out, Oid::INVALID, &[Some(value.clone())])?
                }
                None => None,
            });
        }
        let nulls = item.values.iter().map(|v| Some(v.is_none().into())).collect();
        rows.push(Row(vec![
            Some((i as i32).into()),
            Some(Array::vector(TEXTOID, texts).to_datum(text)?),
            Some(Array::vector(BOOLOID, nulls).to_datum(boolean)?),
            Some(item.frequency.into()),
            Some(item.base_frequency.into()),
        ]));
    }
    c.state.set.rows = Some(rows);
    Ok(None)
}

/// Registers the functions.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("pg_ndistinct_in", ndistinct_in),
        ("pg_ndistinct_out", ndistinct_out),
        ("pg_ndistinct_recv", |_, _| refuse("pg_ndistinct")),
        ("pg_ndistinct_send", send),
        ("pg_dependencies_in", dependencies_in),
        ("pg_dependencies_out", dependencies_out),
        ("pg_dependencies_recv", |_, _| refuse("pg_dependencies")),
        ("pg_dependencies_send", send),
        ("pg_mcv_list_in", |_, _| refuse("pg_mcv_list")),
        ("pg_mcv_list_out", mcv_list_out),
        ("pg_mcv_list_recv", |_, _| refuse("pg_mcv_list")),
        ("pg_mcv_list_send", send),
        ("pg_stats_ext_mcvlist_items", mcv_list_items),
    ]);
}
