//! A very small SQL for the tests: expressions over constants and variables, `SELECT` without tables and `VALUES`. Its
//! stages take the place of those of other crates in `Pipeline`.

use std::iter::Peekable;
use std::vec::IntoIter;

use teseladb_rel_core::ids::{pg_proc, pg_type};
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult, TypeInfo, record, states};
use teseladb_rel_nodes::hooks::{ParseContext, RawParseMode};
use teseladb_rel_nodes::pipeline::ParamTypes;
use teseladb_rel_nodes::*;

pub use super::evaluate::{coerce, evaluate};
use super::scan_name;
pub use super::stages::{execute, plan};
use crate::types::{self, Arguments};

#[derive(Clone, Debug, PartialEq)]
pub enum Token {
    Word(String),
    Text(String),
    Number(String),
    Param(i32),
    Symbol(&'static str),
}

const SYMBOLS: [&str; 24] = [
    "::", ":=", "<=", ">=", "<>", "||", "=", "<", ">", "+", "-", "*", "/", "%", "(", ")", "[", "]",
    ",", ".", ";", "!=", "@", "#",
];

fn syntax(text: &str, at: usize, near: &str) -> SqlError {
    let message = if near.is_empty() {
        "syntax error at end of input".to_owned()
    } else {
        format!("syntax error at or near \"{near}\"")
    };
    SqlError::new(states::SYNTAX_ERROR, message).at(text, at as i32)
}

pub fn tokens(text: &str) -> SqlResult<Vec<(Token, usize)>> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(c) = text[at..].chars().next() {
        let rest = &text[at..];
        let until = |stop: fn(char) -> bool| rest.find(stop).unwrap_or(rest.len());
        let (token, len) = if c.is_ascii_whitespace() {
            at += 1;
            continue;
        } else if c.is_ascii_digit() {
            let len = until(|c| !c.is_ascii_digit());
            (Token::Number(rest[..len].to_owned()), len)
        } else if c.is_ascii_alphabetic() || c == '_' {
            let len = until(|c| !c.is_ascii_alphanumeric() && c != '_');
            (Token::Word(rest[..len].to_ascii_lowercase()), len)
        } else if c == '"' {
            let len = rest[1..].find('"').ok_or_else(|| syntax(text, at, rest))?;
            (Token::Word(rest[1..=len].to_owned()), len + 2)
        } else if c == '$' {
            let len = rest[1..].find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len() - 1);
            (Token::Param(rest[1..=len].parse().map_err(|_| syntax(text, at, "$"))?), len + 1)
        } else if c == '\'' {
            let mut len = 1;
            loop {
                len += 1 + rest[len..].find('\'').ok_or_else(|| syntax(text, at, rest))?;
                if !rest[len..].starts_with('\'') {
                    break;
                }
                len += 1;
            }
            (Token::Text(rest[1..len - 1].replace("''", "'")), len)
        } else {
            let known = SYMBOLS.iter().find(|s| rest.starts_with(**s));
            let symbol = known.ok_or_else(|| syntax(text, at, &c.to_string()))?;
            (Token::Symbol(symbol), symbol.len())
        };
        found.push((token, at));
        at += len;
    }
    Ok(found)
}

/// A value being analyzed.
#[derive(Clone, Debug)]
pub struct Typed {
    pub node: Node,
    pub oid: Oid,
    pub type_mod: i32,
}

impl Typed {
    fn new(node: Node, oid: Oid) -> Typed {
        Typed { node, oid, type_mod: -1 }
    }
}

/// A `SELECT` or some `VALUES`: the names of its columns, its rows and its condition.
#[derive(Clone, Debug, Default)]
pub struct Rows {
    pub names: Vec<String>,
    pub rows: Vec<Vec<Typed>>,
    pub condition: Option<Node>,
}

pub struct Reader<'a> {
    pub s: &'a mut Session,
    text: &'a str,
    tokens: Peekable<IntoIter<(Token, usize)>>,
    types: Vec<Oid>,
    context: ParseContext,
}

/// The second argument of an input function.
pub(super) fn io_param(info: &TypeInfo) -> Oid {
    if info.element.is_valid() { info.element } else { info.oid }
}

pub(super) fn constant(value: Option<Datum>, oid: Oid) -> Typed {
    let node = Const { consttype: oid, consttypmod: -1, constvalue: value, ..Const::default() };
    Typed::new(Node::Const(Box::new(node)), oid)
}

pub(super) fn through_text(arg: Node, to: Oid) -> Typed {
    let node = CoerceViaIO { arg: Some(arg), resulttype: to, ..CoerceViaIO::default() };
    Typed::new(Node::CoerceViaIO(Box::new(node)), to)
}

const ARITHMETIC: [(&str, &str); 5] =
    [("+", "pl"), ("-", "mi"), ("*", "mul"), ("/", "div"), ("%", "mod")];
const COMPARISON: [(&str, &str); 7] =
    [("=", "eq"), ("<>", "ne"), ("!=", "ne"), ("<=", "le"), (">=", "ge"), ("<", "lt"), (">", "gt")];

impl<'a> Reader<'a> {
    pub fn new(s: &'a mut Session, text: &'a str, types: &[Oid]) -> SqlResult<Reader<'a>> {
        let context = s.slot::<ParseContext>().clone();
        let tokens = tokens(text)?.into_iter().peekable();
        Ok(Reader { s, text, tokens, types: types.to_vec(), context })
    }

    fn at(&mut self) -> usize {
        self.tokens.peek().map_or(self.text.len(), |t| t.1)
    }

    fn wrong<T>(&mut self) -> SqlResult<T> {
        let at = self.at();
        let end = self.tokens.nth(1).map_or(self.text.len(), |t| t.1);
        Err(syntax(self.text, at, self.text[at.min(end)..end].trim_end()))
    }

    fn take(&mut self, symbol: &str) -> bool {
        self.tokens.next_if(|t| matches!(t.0, Token::Symbol(s) if s == symbol)).is_some()
    }

    fn word(&mut self, word: &str) -> bool {
        self.tokens.next_if(|t| matches!(&t.0, Token::Word(w) if w == word)).is_some()
    }

    fn need(&mut self, symbol: &str) -> SqlResult<()> {
        if self.take(symbol) { Ok(()) } else { self.wrong() }
    }

    pub fn end(&mut self) -> SqlResult<()> {
        self.take(";");
        if self.tokens.peek().is_none() { Ok(()) } else { self.wrong() }
    }

    /// The same, for one of the statements of the text.
    fn of_statement(mut self, raw: &RawStmt) -> Reader<'a> {
        let start = raw.stmt_location as usize;
        let end = if raw.stmt_len > 0 { start + raw.stmt_len as usize } else { usize::MAX };
        let inside: Vec<_> = self.tokens.filter(|t| (start..end).contains(&t.1)).collect();
        self.tokens = inside.into_iter().peekable();
        self
    }

    /// Reads a `SELECT` or some `VALUES`.
    pub fn rows(&mut self) -> SqlResult<Rows> {
        if self.word("values") {
            let mut rows = Vec::new();
            loop {
                self.need("(")?;
                rows.push(self.list(")")?);
                if !self.take(",") {
                    break;
                }
            }
            let names = (1..=rows[0].len()).map(|i| format!("column{i}")).collect();
            return Ok(Rows { names, rows, condition: None });
        }
        if !self.word("select") {
            return self.wrong();
        }
        self.targets()
    }

    /// Reads what goes after `SELECT`.
    pub fn targets(&mut self) -> SqlResult<Rows> {
        let (mut names, mut row) = (Vec::new(), Vec::new());
        loop {
            let first = self.tokens.peek().cloned();
            let mut value = self.expression()?;
            if value.oid == pg_type::UNKNOWNOID {
                value = self.convert(value, pg_type::TEXTOID)?;
            }
            let alias = if self.word("as") {
                match self.tokens.next() {
                    Some((Token::Word(w), _)) => Some(w),
                    _ => return self.wrong(),
                }
            } else {
                None
            };
            let own = match (&value.node, first) {
                (Node::Param(_) | Node::FuncExpr(_), Some((Token::Word(w), _))) => Some(w),
                _ => None,
            };
            names.push(alias.or(own).unwrap_or_else(|| "?column?".to_owned()));
            row.push(value);
            if !self.take(",") {
                break;
            }
        }
        let condition = if self.word("where") { Some(self.expression()?.node) } else { None };
        Ok(Rows { names, rows: vec![row], condition })
    }

    fn list(&mut self, close: &str) -> SqlResult<Vec<Typed>> {
        let mut values = Vec::new();
        if self.take(close) {
            return Ok(values);
        }
        loop {
            let mut value = self.expression()?;
            if value.oid == pg_type::UNKNOWNOID {
                value = self.convert(value, pg_type::TEXTOID)?;
            }
            values.push(value);
            if self.take(close) {
                return Ok(values);
            }
            self.need(",")?;
        }
    }

    pub fn expression(&mut self) -> SqlResult<Typed> {
        let mut left = self.conjunction()?;
        while self.word("or") {
            let right = self.conjunction()?;
            left = logic(BoolExprType::OrExpr, vec![left, right]);
        }
        Ok(left)
    }

    fn conjunction(&mut self) -> SqlResult<Typed> {
        let mut left = self.negation()?;
        while self.word("and") {
            let right = self.negation()?;
            left = logic(BoolExprType::AndExpr, vec![left, right]);
        }
        Ok(left)
    }

    fn negation(&mut self) -> SqlResult<Typed> {
        if self.word("not") {
            let arg = self.negation()?;
            return Ok(logic(BoolExprType::NotExpr, vec![arg]));
        }
        let left = self.binary(0)?;
        if self.word("in") {
            self.need("(")?;
            let mut any = Vec::new();
            for value in self.list(")")? {
                any.push(self.operator("=", left.clone(), value)?);
            }
            return Ok(logic(BoolExprType::OrExpr, any));
        }
        if !self.word("is") {
            return Ok(left);
        }
        let nulltesttype =
            if self.word("not") { NullTestType::IsNotNull } else { NullTestType::IsNull };
        if !self.word("null") {
            return self.wrong();
        }
        let test = NullTest { arg: Some(left.node), nulltesttype, ..NullTest::default() };
        Ok(Typed::new(Node::NullTest(Box::new(test)), pg_type::BOOLOID))
    }

    fn binary(&mut self, level: usize) -> SqlResult<Typed> {
        const LEVELS: [&[&str]; 4] =
            [&["=", "<>", "!=", "<=", ">=", "<", ">"], &["||"], &["+", "-"], &["*", "/", "%"]];
        let Some(symbols) = LEVELS.get(level) else { return self.unary() };
        let mut left = self.binary(level + 1)?;
        while let Some(symbol) = symbols.iter().find(|s| self.take(s)) {
            let right = self.binary(level + 1)?;
            left = self.operator(symbol, left, right)?;
        }
        Ok(left)
    }

    fn operator(&mut self, symbol: &str, left: Typed, right: Typed) -> SqlResult<Typed> {
        use pg_type::{BOOLOID, INT4OID, TEXTOID, UNKNOWNOID};
        let named =
            |list: &[(&str, &'static str)]| list.iter().find(|o| o.0 == symbol).map(|o| o.1);
        let of = match (left.oid, right.oid) {
            _ if symbol == "||" => TEXTOID,
            (UNKNOWNOID, UNKNOWNOID) => TEXTOID,
            (UNKNOWNOID, other) | (other, _) => other,
        };
        let prefix = match of {
            INT4OID => "int4",
            BOOLOID => "bool",
            _ => "text",
        };
        let (left, right) = (self.convert(left, of)?, self.convert(right, of)?);
        let (name, result) = match (named(&ARITHMETIC), named(&COMPARISON)) {
            (Some(name), _) => (format!("{prefix}{name}"), INT4OID),
            (_, Some(name)) => (format!("{prefix}{name}"), BOOLOID),
            _ => ("textcat".to_owned(), TEXTOID),
        };
        let function = function_named(self.s, &name)?;
        let args = vec![left.node, right.node];
        let node = OpExpr { opfuncid: function, opresulttype: result, args, ..OpExpr::default() };
        Ok(Typed::new(Node::OpExpr(Box::new(node)), result))
    }

    pub fn convert(&mut self, value: Typed, to: Oid) -> SqlResult<Typed> {
        if value.oid == to {
            return Ok(value);
        }
        let of_table = self.s.type_info(to)?.relation.is_valid();
        match &value.node {
            Node::RowExpr(r) if of_table => {
                let desc = record::row_type(self.s, to, -1)?;
                let mut row = r.clone();
                row.row_typeid = to;
                for (arg, column) in row.args.iter_mut().zip(&desc.attributes) {
                    if type_of(arg) != column.type_oid {
                        *arg = through_text(arg.clone(), column.type_oid).node;
                    }
                }
                Ok(Typed::new(Node::RowExpr(row), to))
            }
            Node::Const(c) if value.oid == pg_type::UNKNOWNOID => {
                let info = self.s.type_info(to)?;
                let args =
                    [c.constvalue.clone(), Some(io_param(&info).into()), Some((-1i32).into())];
                let read = self.s.call(info.io[0], Oid::INVALID, &args);
                Ok(constant(read.map_err(|e| e.at(self.text, c.location))?, to))
            }
            _ => Ok(through_text(value.node, to)),
        }
    }

    fn unary(&mut self) -> SqlResult<Typed> {
        if self.take("-") {
            let value = self.unary()?;
            return self.operator("-", constant(Some(0.into()), pg_type::INT4OID), value);
        }
        let mut value = self.primary()?;
        while self.take("::") {
            let at = self.at();
            let Some((Token::Word(mut name), _)) = self.tokens.next() else { return self.wrong() };
            if self.take("[") {
                self.need("]")?;
                name.push_str("[]");
            }
            let (oid, _) = types::type_named(self.s, &name).map_err(|mut e| {
                e.fields.position = None;
                e.at(self.text, at as i32)
            })?;
            value = self.convert(value, oid)?;
        }
        Ok(value)
    }

    fn primary(&mut self) -> SqlResult<Typed> {
        let Some((token, at)) = self.tokens.peek().cloned() else { return self.wrong() };
        if self.take("(") {
            let mut values = self.list(")")?;
            return if values.len() == 1 { Ok(values.remove(0)) } else { Ok(row(values)) };
        }
        if matches!(token, Token::Symbol(_)) {
            return self.wrong();
        }
        self.tokens.next();
        Ok(match token {
            Token::Number(n) => {
                let n: i32 = n.parse().map_err(|_| syntax(self.text, at, &n))?;
                constant(Some(n.into()), pg_type::INT4OID)
            }
            Token::Text(text) => {
                let value = constant(Some(Datum::text(text)), pg_type::UNKNOWNOID);
                match value.node {
                    Node::Const(mut c) => {
                        c.location = at as i32;
                        Typed::new(Node::Const(c), pg_type::UNKNOWNOID)
                    }
                    other => panic!("{other:?}"),
                }
            }
            Token::Param(number) => self.param(number, at)?,
            Token::Word(word) => match &*word {
                "null" => constant(None, pg_type::UNKNOWNOID),
                "true" | "false" => constant(Some((word == "true").into()), pg_type::BOOLOID),
                "row" if self.take("(") => row(self.list(")")?),
                "array" if self.take("[") => {
                    let elements = self.list("]")?;
                    let element = elements.first().map_or(pg_type::TEXTOID, |e| e.oid);
                    let array_typeid = self.s.type_info(element)?.array;
                    let node = ArrayExpr {
                        array_typeid,
                        element_typeid: element,
                        elements: elements.into_iter().map(|e| e.node).collect(),
                        ..ArrayExpr::default()
                    };
                    Typed::new(Node::ArrayExpr(Box::new(node)), array_typeid)
                }
                _ if self.take("(") => {
                    let args = self.list(")")?;
                    self.called(&word, args)?
                }
                _ => self.name(word, at)?,
            },
            Token::Symbol(_) => return self.wrong(),
        })
    }

    fn param(&mut self, number: i32, location: usize) -> SqlResult<Typed> {
        let node = ParamRef { number, location: location as i32 };
        if let Some(hooks) = self.context.hooks.clone()
            && let Some(found) = hooks.param_ref(self.s, &node)?
        {
            return Ok(of_param(found));
        }
        let given = usize::try_from(number - 1).ok().and_then(|n| self.types.get(n).copied());
        let Some(paramtype) = given.filter(|t| t.is_valid()) else {
            let error = SqlError::new(
                states::UNDEFINED_PARAMETER,
                format!("there is no parameter ${number}"),
            );
            return Err(error.at(self.text, location as i32));
        };
        let node = Param { paramid: number, paramtype, paramtypmod: -1, ..Param::default() };
        Ok(of_param(Node::Param(Box::new(node))))
    }

    /// A function with arguments that need no conversion but the constants.
    fn called(&mut self, name: &str, args: Vec<Typed>) -> SqlResult<Typed> {
        let funcid = function_named(self.s, name)?;
        let mut funcresulttype = self.s.function(funcid)?.result_type;
        if types::is_polymorphic(funcresulttype) {
            let given: Vec<_> = args.iter().map(|a| a.oid).collect();
            funcresulttype = match funcresulttype {
                pg_type::ANYARRAYOID => self.s.type_info(given[0])?.array,
                _ => given[0],
            };
        }
        let args = args.into_iter().map(|a| a.node).collect();
        let node = FuncExpr { funcid, funcresulttype, args, ..FuncExpr::default() };
        Ok(Typed::new(Node::FuncExpr(Box::new(node)), funcresulttype))
    }

    fn name(&mut self, first: String, location: usize) -> SqlResult<Typed> {
        let mut words = vec![first];
        while self.take(".") {
            match self.tokens.next() {
                Some((Token::Word(w), _)) => words.push(w),
                _ => return self.wrong(),
            }
        }
        let fields = words.iter().map(|w| Node::String(w.clone())).collect();
        let node = ColumnRef { fields, location: location as i32 };
        if let Some(hooks) = self.context.hooks.clone() {
            let found = match hooks.pre_column_ref(self.s, &node)? {
                Some(found) => Some(found),
                None => hooks.post_column_ref(self.s, &node, None)?,
            };
            if let Some(found) = found {
                return Ok(of_param(found));
            }
        }
        let error = if words.len() == 1 {
            let message = format!("column \"{}\" does not exist", words[0]);
            SqlError::new(states::UNDEFINED_COLUMN, message)
        } else {
            let message = format!("missing FROM-clause entry for table \"{}\"", words[0]);
            SqlError::new(states::UNDEFINED_TABLE, message)
        };
        Err(error.at(self.text, location as i32))
    }

    /// Reads an assignment. The value becomes one of the type of the target, unless both have rows.
    pub fn assignment(&mut self) -> SqlResult<Rows> {
        let target = self.primary()?;
        if !self.take(":=") {
            self.need("=")?;
        }
        let value = self.expression()?;
        let has_rows = |s: &mut Session, oid| types::is_row_type(s, oid);
        let value = if has_rows(self.s, target.oid)? && has_rows(self.s, value.oid)? {
            value
        } else {
            self.convert(value, target.oid)?
        };
        Ok(Rows { names: vec![String::new()], rows: vec![vec![value]], condition: None })
    }
}

fn of_param(node: Node) -> Typed {
    match &node {
        Node::Param(p) => {
            let (oid, type_mod) = (p.paramtype, p.paramtypmod);
            Typed { node, oid, type_mod }
        }
        other => {
            let oid = type_of(other);
            Typed::new(node, oid)
        }
    }
}

fn logic(boolop: BoolExprType, args: Vec<Typed>) -> Typed {
    let args = args.into_iter().map(|a| a.node).collect();
    let node = BoolExpr { boolop, args, location: -1 };
    Typed::new(Node::BoolExpr(Box::new(node)), pg_type::BOOLOID)
}

fn row(values: Vec<Typed>) -> Typed {
    let colnames = (1..=values.len()).map(|i| Node::String(format!("f{i}"))).collect();
    let args = values.into_iter().map(|v| v.node).collect();
    let node = RowExpr { args, row_typeid: pg_type::RECORDOID, colnames, ..RowExpr::default() };
    Typed::new(Node::RowExpr(Box::new(node)), pg_type::RECORDOID)
}

/// The type of an expression of this SQL.
pub fn type_of(node: &Node) -> Oid {
    match node {
        Node::Const(n) => n.consttype,
        Node::Param(n) => n.paramtype,
        Node::Var(n) => n.vartype,
        Node::OpExpr(n) => n.opresulttype,
        Node::FuncExpr(n) => n.funcresulttype,
        Node::CoerceViaIO(n) => n.resulttype,
        Node::CoerceToDomain(n) => n.resulttype,
        Node::RowExpr(n) => n.row_typeid,
        Node::ArrayExpr(n) => n.array_typeid,
        Node::FieldSelect(n) => n.resulttype,
        Node::BoolExpr(_) | Node::NullTest(_) => pg_type::BOOLOID,
        other => panic!("{other:?}"),
    }
}

/// `Pipeline::parse`: only what a statement is.
pub fn parse(s: &mut Session, text: &str) -> SqlResult<Vec<RawStmt>> {
    let mode = s.slot::<ParseContext>().mode;
    let mut list = tokens(text)?;
    if mode != RawParseMode::Default {
        return Ok(vec![statement(mode, text, &list)?]);
    }
    let mut found: Vec<RawStmt> = Vec::new();
    while !list.is_empty() {
        let end = list.iter().position(|t| t.0 == Token::Symbol(";")).unwrap_or(list.len());
        let rest = list.split_off((end + 1).min(list.len()));
        let after = list.pop_if(|t| t.0 == Token::Symbol(";"));
        if let Some((_, start)) = list.first() {
            let start = *start;
            let mut raw = statement(mode, text, &list)?;
            raw.stmt_location = start as i32;
            raw.stmt_len = after.map_or(0, |a| a.1 - start) as i32;
            found.push(raw);
        }
        list = rest;
    }
    Ok(found)
}

fn statement(mode: RawParseMode, text: &str, list: &[(Token, usize)]) -> SqlResult<RawStmt> {
    let (mut depth, mut commas, mut has_where) = (0, 0, false);
    let is_into = |t: &(Token, usize)| matches!(&t.0, Token::Word(w) if &**w == "into");
    for (token, at) in list {
        match token {
            Token::Symbol(")") if depth == 0 => return Err(syntax(text, *at, ")")),
            Token::Symbol("(" | "[") => depth += 1,
            Token::Symbol(")" | "]") => depth -= 1,
            Token::Symbol(",") if depth == 0 => commas += 1,
            Token::Word(w) if matches!(&**w, "where" | "from") => has_where = true,
            _ => {}
        }
    }
    let first = match list.first() {
        Some((Token::Word(w), _)) => &**w,
        _ => "",
    };
    let nothing = || Node::String(String::new());
    let mut select = SelectStmt {
        target_list: (0..=commas).map(|_| nothing()).collect(),
        where_clause: has_where.then(nothing),
        into_clause: list.iter().any(is_into).then(Default::default),
        ..SelectStmt::default()
    };
    let assign = |nnames| {
        let val = Some(Box::new(select.clone()));
        Node::PLAssignStmt(Box::new(PLAssignStmt { nnames, val, ..PLAssignStmt::default() }))
    };
    let stmt = match (mode, first) {
        (RawParseMode::PlpgsqlAssign1, _) => assign(1),
        (RawParseMode::PlpgsqlAssign2, _) => assign(2),
        (RawParseMode::PlpgsqlAssign3, _) => assign(3),
        (RawParseMode::PlpgsqlExpr, _) | (_, "select") => Node::SelectStmt(Box::new(select)),
        (_, "values") => {
            select.values_lists.push(nothing());
            Node::SelectStmt(Box::new(select))
        }
        (_, "insert") => Node::InsertStmt(Box::default()),
        (_, "update") => Node::UpdateStmt(Box::default()),
        (_, "delete") => Node::DeleteStmt(Box::default()),
        (_, "copy") => Node::CopyStmt(Box::default()),
        (_, "commit" | "rollback" | "begin") => Node::TransactionStmt(Box::default()),
        (_, "call") => Node::CallStmt(Box::default()),
        (_, "create") if list.iter().any(|t| matches!(&t.0, Token::Word(w) if &**w == "as")) => {
            Node::CreateTableAsStmt(Box::default())
        }
        (_, "create" | "alter" | "do") => Node::DoStmt(Box::default()),
        _ => return Err(syntax(text, list.first().map_or(0, |t| t.1), first)),
    };
    Ok(RawStmt { stmt: Some(stmt), stmt_location: 0, stmt_len: 0 })
}

/// The call of a `CALL`: its function with the input arguments, and the output ones.
pub fn call(s: &mut Session, text: &str, types: &[Oid]) -> SqlResult<CallStmt> {
    let mut reader = Reader::new(s, text, types)?;
    reader.word("call");
    let value = reader.expression()?;
    reader.end()?;
    let Node::FuncExpr(mut function) = value.node else { panic!("a CALL of something else") };
    let row = s.need(teseladb_rel_core::CacheId::Procoid, &[function.funcid.into()])?;
    let arguments = Arguments::of(&row)?;
    let given: Vec<_> = std::mem::take(&mut function.args).into_iter().enumerate().collect();
    let pick = |wanted: fn(&Arguments, usize) -> bool| -> Vec<Node> {
        given.iter().filter(|(i, _)| wanted(&arguments, *i)).map(|(_, n)| n.clone()).collect()
    };
    function.args = pick(Arguments::is_input);
    let outargs = pick(Arguments::is_output);
    Ok(CallStmt { funccall: None, funcexpr: Some(function), outargs })
}

/// `Pipeline::analyze`
pub fn analyze(
    s: &mut Session,
    raw: &RawStmt,
    text: &str,
    params: &mut ParamTypes,
) -> SqlResult<Query> {
    if matches!(raw.stmt, Some(Node::CallStmt(_))) {
        let call = call(s, text, &params.types)?;
        let utility_stmt = Some(Node::CallStmt(Box::new(call)));
        return Ok(Query { command_type: CmdType::CmdUtility, utility_stmt, ..Query::default() });
    }
    let mode = s.slot::<ParseContext>().mode;
    let query = Query { can_set_tag: true, ..Query::default() };
    match &raw.stmt {
        Some(Node::InsertStmt(_)) => {
            return Ok(Query { command_type: CmdType::CmdInsert, ..query });
        }
        Some(command @ Node::TransactionStmt(_)) => {
            let utility_stmt = Some(command.clone());
            return Ok(Query { command_type: CmdType::CmdUtility, utility_stmt, ..query });
        }
        _ => {}
    }
    if let Some(Node::SelectStmt(select)) = &raw.stmt
        && let [Node::ResTarget(target)] = &select.target_list[..]
        && let Some(Node::FuncCall(call)) = &target.val
    {
        // A tree made by a hook: a function of one argument.
        let name = call.funcname[0].as_string().expect("a name");
        let Node::ParamRef(argument) = &call.args[0] else { panic!("{call:?}") };
        let mut reader = Reader::new(s, "", &params.types)?;
        let argument = reader.param(argument.number, 0)?;
        let expr = Some(reader.called(name, vec![argument])?.node);
        let entry = TargetEntry { expr, resno: 1, ..TargetEntry::default() };
        let target_list = vec![Node::TargetEntry(Box::new(entry))];
        return Ok(Query { command_type: CmdType::CmdSelect, target_list, ..query });
    }
    let mut reader = Reader::new(s, text, &params.types)?.of_statement(raw);
    let mut rows = match (mode, &raw.stmt) {
        (RawParseMode::PlpgsqlExpr, _) => reader.targets()?,
        (_, Some(Node::PLAssignStmt(_))) => reader.assignment()?,
        _ => reader.rows()?,
    };
    reader.end()?;
    let mut rtable = Vec::new();
    if rows.rows.len() > 1 {
        // The rows of a `VALUES` are a table, and its columns are those of the query.
        let column = |(i, of): (usize, &Typed)| {
            let var = Var { varno: 1, varattno: i as i16 + 1, vartype: of.oid, ..Var::default() };
            Typed::new(Node::Var(Box::new(var)), of.oid)
        };
        let columns: Vec<_> = rows.rows[0].iter().enumerate().map(column).collect();
        let list = |row: Vec<Typed>| Node::List(row.into_iter().map(|v| v.node).collect());
        let values_lists = std::mem::replace(&mut rows.rows, vec![columns]);
        rtable.push(Node::RangeTblEntry(Box::new(RangeTblEntry {
            rtekind: RTEKind::RteValues,
            values_lists: values_lists.into_iter().map(list).collect(),
            ..RangeTblEntry::default()
        })));
    }
    let targets = rows.rows.into_iter().next().unwrap_or_default().into_iter().zip(rows.names);
    let target = |(i, (value, name)): (usize, (Typed, String))| {
        let resno = i as i16 + 1;
        let expr = Some(value.node);
        let entry = TargetEntry { expr, resno, resname: Some(name), ..TargetEntry::default() };
        Node::TargetEntry(Box::new(entry))
    };
    let target_list = targets.enumerate().map(target).collect();
    let from = rows.condition.map(|c| Box::new(FromExpr { fromlist: Vec::new(), quals: Some(c) }));
    Ok(Query { command_type: CmdType::CmdSelect, target_list, rtable, jointree: from, ..query })
}

/// `CommandTag`
pub fn tag(command: &Node) -> &'static str {
    match command {
        Node::PlannedStmt(plan) => plan.utility_stmt.as_ref().map_or("???", tag),
        Node::TransactionStmt(_) => "COMMIT",
        Node::CopyStmt(_) => "COPY",
        Node::InsertStmt(_) => "INSERT",
        Node::CreateStmt(_) => "CREATE TABLE",
        Node::IndexStmt(_) => "CREATE INDEX",
        Node::CreateTrigStmt(_) => "CREATE TRIGGER",
        Node::RenameStmt(n) if n.rename_type == ObjectType::ObjectTrigger => "ALTER TRIGGER",
        Node::AlterTableStmt(_) => "ALTER TABLE",
        Node::RefreshMatViewStmt(_) => "REFRESH MATERIALIZED VIEW",
        Node::CreateTableAsStmt(n) if n.objtype == ObjectType::ObjectMatview => {
            "CREATE MATERIALIZED VIEW"
        }
        Node::CreateTableAsStmt(n) if n.is_select_into => "SELECT INTO",
        Node::CreateTableAsStmt(_) => "CREATE TABLE AS",
        Node::CreatePolicyStmt(_) => "CREATE POLICY",
        Node::AlterPolicyStmt(_) => "ALTER POLICY",
        Node::DropStmt(n) => match n.remove_type {
            ObjectType::ObjectTable => "DROP TABLE",
            ObjectType::ObjectTrigger => "DROP TRIGGER",
            ObjectType::ObjectPolicy => "DROP POLICY",
            _ => "???",
        },
        _ => "???",
    }
}

/// The function of a name.
pub fn function_named(s: &mut Session, name: &str) -> SqlResult<Oid> {
    let catalog = pg_proc::PROCEDURE_RELATION_ID;
    let found = scan_name(s, catalog, pg_proc::PRONAME, name)?;
    found.ok_or_else(|| {
        let message = format!("function {name} does not exist");
        SqlError::new(states::UNDEFINED_FUNCTION, message)
    })
}

/// The function defined last.
pub fn last_function(s: &mut Session) -> Oid {
    let catalog = s.catalog();
    let rows = catalog.scan(s, pg_proc::PROCEDURE_RELATION_ID, &[]).expect("the functions");
    rows.iter().filter_map(|r| r.oid(pg_proc::OID).ok()).max().expect("a function")
}
