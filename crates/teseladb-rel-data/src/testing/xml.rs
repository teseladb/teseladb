//! The syntax of XML in the statements of the tests, and the calls the executor makes for it.

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Datum, FnState, Oid};

use super::eval::{Eval, Stop, Typed};
use super::parser::{Expr, Parser, TypeName};
use super::{Test, Value, describe};

/// A construct that is not a call of a function of the catalog.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Xml {
    /// How the executor finds its function.
    function: &'static str,
    name: String,
    /// The arguments with a name.
    named: Vec<(String, Expr)>,
    args: Vec<Expr>,
    /// The type its arguments are given as; a text without a type is `text` when it takes any.
    takes: Oid,
    is_content: bool,
    indents: bool,
    result: Option<TypeName>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Column {
    name: String,
    /// The number of the row has none.
    of: Option<TypeName>,
    path: Option<Expr>,
    default: Option<Expr>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Table {
    document: Expr,
    rows: Expr,
    /// The default one has no name.
    spaces: Vec<(Option<String>, Expr)>,
    columns: Vec<Column>,
    /// The columns are shown as texts.
    as_text: bool,
}

impl Table {
    pub(super) fn into_texts(self) -> Table {
        Table { as_text: true, ..self }
    }
}

impl Parser {
    fn labelled(&mut self) -> Option<Vec<(String, Expr)>> {
        let mut out = Vec::new();
        loop {
            let value = self.expr(0)?;
            self.word("as").then_some(())?;
            out.push((self.name()?, value));
            if self.sign(")") {
                return Some(out);
            }
            self.sign(",").then_some(())?;
        }
    }

    /// Whether what comes is `content` and not `document`.
    fn is_content(&mut self) -> Option<bool> {
        if self.word("content") { Some(true) } else { self.word("document").then_some(false) }
    }

    /// A construct, after its name and its parenthesis.
    pub(super) fn xml(&mut self, name: &str) -> Option<Expr> {
        let mut x = Xml { takes: t::XMLOID, ..Xml::default() };
        match name {
            "xmlconcat" => {
                x.function = "xmlconcat";
                x.args = self.list(")")?;
            }
            "xmlelement" => {
                (x.function, x.takes) = ("xmlelement", t::ANYOID);
                self.word("name").then_some(())?;
                x.name = self.name()?;
                while !self.sign(")") {
                    self.sign(",").then_some(())?;
                    if x.args.is_empty() && x.named.is_empty() && self.word("xmlattributes") {
                        self.sign("(").then_some(())?;
                        x.named = self.labelled()?;
                    } else {
                        x.args.push(self.expr(0)?);
                    }
                }
            }
            "xmlforest" => {
                (x.function, x.takes) = ("xmlforest", t::ANYOID);
                x.named = self.labelled()?;
            }
            "xmlparse" => {
                (x.function, x.takes) = ("xmlparse", t::TEXTOID);
                x.is_content = self.is_content()?;
                let text = self.expr(0)?;
                let keeps = self.word("preserve");
                (!keeps && !self.word("strip") || self.word("whitespace")).then_some(())?;
                x.args = vec![text, Expr::Bool(keeps)];
                self.sign(")").then_some(())?;
            }
            "xmlpi" => {
                (x.function, x.takes) = ("xmlpi", t::TEXTOID);
                self.word("name").then_some(())?;
                x.name = self.name()?;
                if self.sign(",") {
                    x.args.push(self.expr(0)?);
                }
                self.sign(")").then_some(())?;
            }
            "xmlroot" => {
                x.function = "xmlroot";
                let value = self.expr(0)?;
                (self.sign(",") && self.word("version")).then_some(())?;
                let version = if self.word("no") {
                    self.word("value").then_some(())?;
                    Expr::Null
                } else {
                    self.expr(0)?
                };
                let mut standalone = 3;
                if self.sign(",") {
                    self.word("standalone").then_some(())?;
                    standalone = match self.word("no") {
                        true if self.word("value") => 2,
                        true => 1,
                        false => self.word("yes").then_some(0)?,
                    };
                }
                x.args = vec![value, version, Expr::Number(standalone.to_string())];
                self.sign(")").then_some(())?;
            }
            "xmlserialize" => {
                x.function = "xmlserialize";
                x.is_content = self.is_content()?;
                x.args.push(self.expr(0)?);
                self.word("as").then_some(())?;
                x.result = Some(self.type_name()?);
                x.indents = !self.word("no") && self.word("indent") || {
                    self.word("indent");
                    false
                };
                self.sign(")").then_some(())?;
            }
            "xmlexists" => {
                let path = self.expr(0)?;
                self.word("passing").then_some(())?;
                let document = self.passed()?;
                self.sign(")").then_some(())?;
                let args = vec![path, document];
                return Some(Expr::Call { name: name.into(), args, variadic: false });
            }
            _ => return None,
        }
        Some(Expr::Xml(Box::new(x)))
    }

    pub(super) fn is_document(&mut self, value: Expr, not: bool) -> Expr {
        let test = Xml { function: "xml_is_document", takes: t::XMLOID, ..Xml::default() };
        let test = Expr::Xml(Box::new(Xml { args: vec![value], ..test }));
        if not { Expr::Not(Box::new(test)) } else { test }
    }

    fn how_passed(&mut self) -> Option<()> {
        (!self.word("by") || self.word("ref") || self.word("value")).then_some(())
    }

    fn passed(&mut self) -> Option<Expr> {
        self.how_passed()?;
        let document = self.expr(0)?;
        self.how_passed()?;
        Some(document)
    }

    /// `XMLTABLE`, after its name.
    pub(super) fn table(&mut self) -> Option<Table> {
        self.sign("(").then_some(())?;
        let mut spaces = Vec::new();
        if self.word("xmlnamespaces") {
            self.sign("(").then_some(())?;
            loop {
                if self.word("default") {
                    spaces.push((None, self.expr(0)?));
                } else {
                    let uri = self.expr(0)?;
                    self.word("as").then_some(())?;
                    spaces.push((Some(self.name()?), uri));
                }
                if self.sign(")") {
                    break;
                }
                self.sign(",").then_some(())?;
            }
            self.sign(",").then_some(())?;
        }
        let rows = self.expr(0)?;
        self.word("passing").then_some(())?;
        let document = self.passed()?;
        self.word("columns").then_some(())?;
        let mut columns = Vec::new();
        loop {
            let name = self.name()?;
            let mut column = Column { name, of: None, path: None, default: None };
            if self.word("for") {
                self.word("ordinality").then_some(())?;
            } else {
                column.of = Some(self.type_name()?);
                loop {
                    if self.word("path") {
                        column.path = Some(self.expr(0)?);
                    } else if self.word("default") {
                        column.default = Some(self.expr(0)?);
                    } else {
                        break;
                    }
                }
            }
            columns.push(column);
            if self.sign(")") {
                return Some(Table { document, rows, spaces, columns, as_text: false });
            }
            self.sign(",").then_some(())?;
        }
    }
}

impl Test {
    pub(super) fn xml(&mut self, x: &Xml) -> Eval<Typed> {
        let mut names = Vec::new();
        for (name, _) in &x.named {
            names.push(self.xml_name(name)?);
        }
        let name = self.xml_name(&x.name)?;
        let numbers = [i32::from(x.is_content), i32::from(x.indents), x.named.len() as i32];
        let texts = [name.as_str().into(), names.join("\0").as_str().into()].map(Some);
        let mut types = vec![t::TEXTOID, t::TEXTOID, t::INT4OID, t::INT4OID, t::INT4OID];
        let mut args: Vec<Value> = texts.into_iter().collect();
        args.extend(numbers.map(|n| Some(Datum::from(n))));
        for e in x.named.iter().map(|named| &named.1).chain(&x.args) {
            let (mut of, mut value) = self.one(e)?;
            if of == t::UNKNOWNOID {
                let is_first = args.len() == 5;
                let takes_text = x.takes == t::ANYOID || x.function == "xmlroot" && !is_first;
                let wanted = if takes_text { t::TEXTOID } else { x.takes };
                value = self.cast((of, value), wanted, -1)?;
                of = wanted;
            }
            types.push(of);
            args.push(value);
        }
        let result = match x.function {
            "xml_is_document" => t::BOOLOID,
            _ => t::XMLOID,
        };
        let value = self.named(x.function, &types, &args, result, &mut FnState::default())?;
        let Some(name) = &x.result else { return Ok((result, value)) };
        let (oid, type_mod) = self.resolve(name)?;
        Ok((oid, self.cast((t::TEXTOID, value), oid, type_mod)?))
    }

    /// The name the analysis gives to an element.
    fn xml_name(&mut self, name: &str) -> Eval<String> {
        let hook = self.s().slot::<teseladb_rel_nodes::hooks::XmlNames>().0;
        Ok(hook(name, false)?)
    }

    /// The rows of `XMLTABLE`, with what the executor puts in them.
    pub(super) fn xml_table(&mut self, table: &Table) -> Eval<Vec<Vec<Typed>>> {
        let text = |test: &mut Test, e: &Expr| {
            let value = test.one(e)?;
            test.cast(value, t::TEXTOID, -1)
        };
        let document = self.one(&table.document)?;
        let document = self.cast(document, t::XMLOID, -1)?;
        let count = Some(Datum::from(table.spaces.len() as i32));
        let mut args = vec![document, text(self, &table.rows)?, count];
        for (name, uri) in &table.spaces {
            args.extend([name.as_deref().map(Datum::from), text(self, uri)?]);
        }
        let mut types = Vec::new();
        for column in &table.columns {
            let Some(name) = &column.of else {
                types.push((t::INT4OID, -1));
                args.extend([None, Some(t::INT4OID.into())]);
                continue;
            };
            let resolved = self.resolve(name)?;
            types.push(resolved);
            let path = match &column.path {
                Some(path) => text(self, path)?,
                None => Some(column.name.as_str().into()),
            };
            args.extend([path, Some(resolved.0.into())]);
        }
        let mut state = FnState::default();
        self.named("xmltable", &[], &args, t::RECORDOID, &mut state)?;
        let mut out = Vec::new();
        for (n, row) in state.set.rows.take().unwrap_or_default().into_iter().enumerate() {
            let mut cells = Vec::new();
            for ((value, column), (oid, type_mod)) in
                row.0.into_iter().zip(&table.columns).zip(&types)
            {
                let value = match (value, &column.default) {
                    _ if column.of.is_none() => Some((n as i32 + 1).into()),
                    (Some(text), _) => Some(self.read_mod(*oid, text.as_str()?, *type_mod)?),
                    (None, Some(default)) => {
                        let value = self.one(default)?;
                        self.cast(value, *oid, *type_mod)?
                    }
                    (None, None) => None,
                };
                cells.push((if table.as_text { t::TEXTOID } else { *oid }, value));
            }
            out.push(cells);
        }
        Ok(out)
    }
}

/// What a statement gives: its warnings after `~`, and its rows after `>` or its error after `!`, with the sign in each of
/// their lines.
fn exact(test: &mut Test, sql: &str) -> Vec<String> {
    let mut rest = sql.trim_start();
    let mut settings = Vec::new();
    while let Some((setting, after)) = rest.strip_prefix("set ").and_then(|r| r.split_once(';')) {
        let (name, value) = setting.split_once('=').expect("a setting");
        settings.push((name, test.s().guc.get(name).unwrap_or_default().to_owned()));
        test.s().guc.set(name, value);
        rest = after.trim_start();
    }
    // What makes the cursor `c`, which is there for the tests.
    let rest = rest.strip_prefix("begin; ").and_then(|r| r.rsplit_once("; ")).map_or(rest, |r| {
        let spi = test.s().spi();
        let plan = spi.prepare(test.s(), "select * from test1", &[]).unwrap();
        spi.open(test.s(), Some("c"), &plan, &[], true).unwrap();
        r.1
    });
    test.kit.notices.borrow_mut().clear();
    let given = test.run(rest);
    for (name, value) in settings {
        test.s().guc.set(name, value.as_str());
    }
    let mut out = Vec::new();
    let mut add = |sign: char, text: String| {
        out.extend(text.split('\n').map(|line| format!("{sign}{line}")));
    };
    for notice in test.kit.notices.take() {
        add('~', describe(notice));
    }
    match given {
        Ok(rows) => rows.into_iter().for_each(|row| add('>', row)),
        Err(Stop::Failed(e)) => add('!', describe(e)),
        Err(Stop::Unsupported(what)) => add('?', what),
    }
    out
}

/// Runs the cases of a file, which are written with all the lines of their answers. When the first one is a statement with
/// `$$`, the others are what goes in its place.
pub fn check_exact(test: &mut Test, text: &str) {
    let mut cases = text.trim_end_matches('\n').split("\n%%\n").peekable();
    let frame = cases.next_if(|first| first.contains("$$")).unwrap_or("$$");
    let is_framed = frame != "$$";
    let mut wrong = Vec::new();
    let mut count = 0;
    for case in cases {
        count += 1;
        let is_answer = |line: &&str| line.starts_with(['>', '!', '~']);
        let statement: Vec<&str> = case.split('\n').take_while(|line| !is_answer(line)).collect();
        let wanted: Vec<&str> = case.split('\n').skip(statement.len()).collect();
        let statement = statement.join("\n");
        let put = if is_framed { statement.replace('\'', "''") } else { statement.clone() };
        let given = exact(test, &frame.replace("$$", &put));
        if given != wanted {
            wrong.push(format!("%%\n{statement}\n  wanted {wanted:?}\n  given  {given:?}"));
        }
    }
    assert!(count > 0, "there are no cases");
    assert!(wrong.is_empty(), "{} of {count} are wrong:\n{}\n%%", wrong.len(), wrong.join("\n"));
}
