//! The statements the tests read: a list of expressions, or the rows of one function.

use super::lexer::{Token, tokens};
use super::xml::{Table, Xml};

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Null,
    Bool(bool),
    Text(String),
    Number(String),
    Cast(Box<Expr>, TypeName),
    Array(Vec<Expr>),
    Row(Vec<Expr>),
    Call {
        name: String,
        args: Vec<Expr>,
        variadic: bool,
    },
    Operator(String, Vec<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
    /// Whether it is null, or is not.
    IsNull(Box<Expr>, bool),
    /// The bounds of each subscript, and whether it is a slice.
    Subscript(Box<Expr>, Vec<(Option<Expr>, Option<Expr>)>, bool),
    Xml(Box<Xml>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct TypeName {
    pub name: String,
    pub modifiers: Vec<i32>,
    pub array: bool,
}

pub enum Statement {
    List(Vec<Expr>),
    /// `SELECT * FROM f(…)`, with the columns it asks the function for and those it shows, all without any.
    From {
        call: Expr,
        columns: Vec<(String, TypeName)>,
        shown: Vec<String>,
    },
    /// All the columns of `XMLTABLE`.
    Table(Table),
}

/// The name of a type.
pub fn type_name(text: &str) -> Option<TypeName> {
    let mut p = Parser { tokens: tokens(text)?, at: 0 };
    let name = p.type_name()?;
    p.end()?;
    Some(name)
}

pub(super) struct Parser {
    tokens: Vec<Token>,
    at: usize,
}

/// A statement, or `None` when the tests cannot read it.
pub fn statement(text: &str) -> Option<Statement> {
    let mut p = Parser { tokens: tokens(text)?, at: 0 };
    p.word("select").then_some(())?;
    if p.word("c") && p.sign("::") && p.word("text") && p.word("from") && p.word("xmltable") {
        let table = p.table()?;
        p.end()?;
        return Some(Statement::Table(table.into_texts()));
    }
    p.at = 1;
    if let Some(shown) = p.shown() {
        if p.word("xmltable") {
            let table = p.table()?;
            p.end()?;
            return shown.is_empty().then_some(Statement::Table(table));
        }
        let call = p.primary()?;
        let _ = p.word("as");
        let _ = p.name();
        let columns = if p.sign("(") { p.columns()? } else { vec![] };
        p.end()?;
        return matches!(call, Expr::Call { .. }).then_some(Statement::From {
            call,
            columns,
            shown,
        });
    }
    let mut list = Vec::new();
    loop {
        list.push(p.expr(0)?);
        if p.word("as") {
            p.name()?;
        } else if let Some(Token::Name(n)) = p.peek()
            && !matches!(n.as_str(), "from" | "where" | "order" | "group" | "union" | "limit")
        {
            p.at += 1;
        }
        if !p.sign(",") {
            break;
        }
    }
    p.end()?;
    Some(Statement::List(list))
}

const TYPE_WORDS: &[&str] = &[
    "int",
    "integer",
    "int2",
    "int4",
    "int8",
    "smallint",
    "bigint",
    "text",
    "numeric",
    "decimal",
    "varchar",
    "char",
    "name",
    "bool",
    "boolean",
    "date",
    "float8",
    "float4",
    "json",
    "jsonb",
    "jsonpath",
    "xml",
    "tsvector",
    "tsquery",
    "int4range",
    "int8range",
    "numrange",
    "daterange",
    "tsrange",
    "tstzrange",
    "int4multirange",
    "int8multirange",
    "nummultirange",
    "datemultirange",
    "tsmultirange",
    "tstzmultirange",
    "timestamp",
    "timestamptz",
    "interval",
    "time",
    "timetz",
    "bytea",
    "oid",
    "point",
    "bpchar",
    "record",
    "regconfig",
    "regdictionary",
    "uuid",
];

impl Parser {
    /// The names of the columns of a query over one function, none for all of them.
    fn shown(&mut self) -> Option<Vec<String>> {
        let back = self.at;
        let mut names = Vec::new();
        if !self.sign("*") {
            while let Some(name) = self.name() {
                names.push(name);
                if !self.sign(",") {
                    break;
                }
            }
        }
        if self.word("from") {
            return Some(names);
        }
        self.at = back;
        None
    }

    /// The columns after the alias of a function: those that have a type.
    fn columns(&mut self) -> Option<Vec<(String, TypeName)>> {
        let mut columns = Vec::new();
        loop {
            let name = self.name()?;
            if !matches!(self.peek(), Some(Token::Sign(s)) if s == "," || s == ")") {
                columns.push((name, self.type_name()?));
            }
            if self.sign(")") {
                return Some(columns);
            }
            self.sign(",").then_some(())?;
        }
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at)
    }

    pub(super) fn sign(&mut self, s: &str) -> bool {
        let found = matches!(self.peek(), Some(Token::Sign(t)) if t == s);
        self.at += usize::from(found);
        found
    }

    pub(super) fn word(&mut self, w: &str) -> bool {
        let found = matches!(self.peek(), Some(Token::Name(t)) if t == w);
        self.at += usize::from(found);
        found
    }

    pub(super) fn name(&mut self) -> Option<String> {
        let Some(Token::Name(n)) = self.peek() else { return None };
        let n = n.clone();
        self.at += 1;
        Some(n)
    }

    fn end(&mut self) -> Option<()> {
        self.sign(";");
        (self.at == self.tokens.len()).then_some(())
    }

    pub(super) fn type_name(&mut self) -> Option<TypeName> {
        let mut name = self.name()?;
        if name == "pg_catalog" && self.sign(".") {
            name = self.name()?;
        }
        if name == "double" {
            self.word("precision").then_some(())?;
            name = "float8".into();
        }
        let mut modifiers = Vec::new();
        if self.sign("(") {
            loop {
                let Some(Token::Number(n)) = self.peek() else { return None };
                modifiers.push(n.parse().ok()?);
                self.at += 1;
                if self.sign(")") {
                    break;
                }
                self.sign(",").then_some(())?;
            }
        }
        if (name == "timestamp" || name == "time") && self.word("with") {
            (self.word("time") && self.word("zone")).then_some(())?;
            name = format!("{name}tz");
        } else if (name == "timestamp" || name == "time") && self.word("without") {
            (self.word("time") && self.word("zone")).then_some(())?;
        }
        let mut array = false;
        while self.sign("[") {
            if let Some(Token::Number(_)) = self.peek() {
                self.at += 1;
            }
            self.sign("]").then_some(())?;
            array = true;
        }
        Some(TypeName { name, modifiers, array })
    }

    /// The operator that comes next and how strongly it binds.
    fn operator(&self) -> Option<(String, u8)> {
        match self.peek()? {
            Token::Name(n) => match n.as_str() {
                "or" => Some(("or".into(), 1)),
                "and" => Some(("and".into(), 2)),
                "is" => Some(("is".into(), 4)),
                _ => None,
            },
            Token::Sign(s) => {
                let level = match s.as_str() {
                    "(" | ")" | "[" | "]" | "," | ";" | "." | ":" | "::" | ":=" | "=>" => {
                        return None;
                    }
                    "<" | ">" | "=" | "<=" | ">=" | "<>" | "!=" => 5,
                    "+" | "-" => 8,
                    "*" | "/" | "%" => 9,
                    "^" => 10,
                    _ => 7,
                };
                Some((if s == "!=" { "<>".into() } else { s.clone() }, level))
            }
            _ => None,
        }
    }

    pub(super) fn expr(&mut self, least: u8) -> Option<Expr> {
        let mut left =
            if self.word("not") { Expr::Not(Box::new(self.expr(3)?)) } else { self.unary()? };
        while let Some((name, level)) = self.operator() {
            if level < least.max(1) {
                break;
            }
            self.at += 1;
            left = match name.as_str() {
                "is" => {
                    let not = self.word("not");
                    if self.word("document") {
                        self.is_document(left, not)
                    } else {
                        self.word("null").then_some(())?;
                        Expr::IsNull(Box::new(left), !not)
                    }
                }
                "and" => Expr::And(Box::new(left), Box::new(self.expr(level + 1)?)),
                "or" => Expr::Or(Box::new(left), Box::new(self.expr(level + 1)?)),
                _ => Expr::Operator(name, vec![left, self.expr(level + 1)?]),
            };
        }
        Some(left)
    }

    fn unary(&mut self) -> Option<Expr> {
        for sign in ["-", "+", "!!", "~", "@", "@@"] {
            if self.sign(sign) {
                if let (Some(Token::Number(n)), "-") = (self.peek(), sign) {
                    let number = Expr::Number(format!("-{n}"));
                    self.at += 1;
                    return self.postfix(number);
                }
                let level = if sign.len() == 1 && sign != "@" && sign != "~" { 11 } else { 8 };
                let inner = if level == 11 { self.unary()? } else { self.expr(8)? };
                return Some(Expr::Operator(sign.into(), vec![inner]));
            }
        }
        let primary = self.primary()?;
        self.postfix(primary)
    }

    fn postfix(&mut self, mut e: Expr) -> Option<Expr> {
        loop {
            if self.sign("::") {
                e = Expr::Cast(Box::new(e), self.type_name()?);
            } else if self.sign("[") {
                let (mut subscripts, mut slice, mut closed) = (Vec::new(), false, Vec::new());
                loop {
                    let ends = |p: &Parser| matches!(p.peek(), Some(Token::Sign(s)) if s == "]" || s == ":");
                    let first = if ends(self) { None } else { Some(self.expr(0)?) };
                    if self.sign(":") {
                        slice = true;
                        let last = if ends(self) { None } else { Some(self.expr(0)?) };
                        subscripts.push((first, last));
                    } else {
                        closed.push(subscripts.len());
                        subscripts.push((None, first));
                    }
                    self.sign("]").then_some(())?;
                    if !self.sign("[") {
                        break;
                    }
                }
                // In a slice, a subscript without a colon starts at 1.
                for i in closed.into_iter().filter(|_| slice) {
                    subscripts[i].0 = Some(Expr::Number("1".into()));
                }
                e = Expr::Subscript(Box::new(e), subscripts, slice);
            } else {
                return Some(e);
            }
        }
    }

    pub(super) fn list(&mut self, close: &str) -> Option<Vec<Expr>> {
        let mut out = Vec::new();
        if self.sign(close) {
            return Some(out);
        }
        loop {
            out.push(self.expr(0)?);
            if self.sign(close) {
                return Some(out);
            }
            self.sign(",").then_some(())?;
        }
    }

    fn array(&mut self) -> Option<Expr> {
        let mut out = Vec::new();
        while !self.sign("]") {
            if !out.is_empty() {
                self.sign(",").then_some(())?;
            }
            out.push(if self.sign("[") { self.array()? } else { self.expr(0)? });
        }
        Some(Expr::Array(out))
    }

    fn primary(&mut self) -> Option<Expr> {
        let token = self.peek()?.clone();
        self.at += 1;
        match token {
            Token::Text(t) => Some(Expr::Text(t)),
            Token::Number(n) => Some(Expr::Number(n)),
            Token::Sign(s) if s == "(" => {
                let mut list = self.list(")")?;
                if list.len() == 1 { list.pop() } else { Some(Expr::Row(list)) }
            }
            Token::Sign(_) => None,
            Token::Name(n) => self.named(n),
        }
    }

    fn named(&mut self, mut n: String) -> Option<Expr> {
        match n.as_str() {
            "null" => return Some(Expr::Null),
            "true" => return Some(Expr::Bool(true)),
            "false" => return Some(Expr::Bool(false)),
            "array" => {
                self.sign("[").then_some(())?;
                return self.array();
            }
            "row" => {
                self.sign("(").then_some(())?;
                return Some(Expr::Row(self.list(")")?));
            }
            "cast" => {
                self.sign("(").then_some(())?;
                let e = self.expr(0)?;
                self.word("as").then_some(())?;
                let t = self.type_name()?;
                self.sign(")").then_some(())?;
                return Some(Expr::Cast(Box::new(e), t));
            }
            "case" | "select" | "exists" | "coalesce" | "nullif" | "greatest" | "least" => {
                return None;
            }
            _ => {}
        }
        if TYPE_WORDS.contains(&n.as_str()) {
            let back = self.at;
            self.at -= 1;
            if let Some(t) = self.type_name()
                && let Some(Token::Text(text)) = self.peek().cloned()
            {
                self.at += 1;
                return Some(Expr::Cast(Box::new(Expr::Text(text)), t));
            }
            self.at = back;
        }
        if n == "pg_catalog" && self.sign(".") {
            n = self.name()?;
        }
        if !self.sign("(") {
            return None;
        }
        if let "xmlconcat" | "xmlelement" | "xmlforest" | "xmlparse" | "xmlpi" | "xmlroot"
        | "xmlserialize" | "xmlexists" = n.as_str()
        {
            return self.xml(&n);
        }
        let (mut args, mut variadic) = (Vec::new(), false);
        while !self.sign(")") {
            if !args.is_empty() {
                self.sign(",").then_some(())?;
            }
            variadic |= self.word("variadic");
            args.push(self.expr(0)?);
        }
        if matches!(n.as_str(), "xpath" | "xpath_exists") && args.len() == 2 {
            // The one without prefixes is written in SQL.
            let texts = TypeName { name: "text".into(), modifiers: vec![], array: true };
            args.push(Expr::Cast(Box::new(Expr::Text("{}".into())), texts));
        }
        Some(Expr::Call { name: n, args, variadic })
    }
}
