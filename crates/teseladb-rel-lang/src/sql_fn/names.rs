//! Translated from src/backend/executor/functions.c of the reference (see NOTICE): the arguments of a function written in
//! SQL, as the names and the parameters of its statements.

use std::rc::Rc;

use teseladb_rel_core::ids::{pg_proc, pg_type};
use teseladb_rel_core::result_type::{self, is_polymorphic};
use teseladb_rel_core::{Oid, Row, Session, SqlError, SqlResult, record, states};
use teseladb_rel_nodes::hooks::{NameHooks, ParseContext};
use teseladb_rel_nodes::pipeline::{ParamTypes, Pipeline};
use teseladb_rel_nodes::typing::describe;
use teseladb_rel_nodes::{
    ColumnRef, FieldSelect, FuncCall, Node, Param, ParamKind, ParamRef, RawStmt, ResTarget,
    SelectStmt,
};

use crate::types;

/// What the statements of a function can name.
#[derive(Clone, Debug)]
pub struct ParseInfo {
    /// The name of the function.
    pub name: String,
    /// Its text.
    pub text: Rc<str>,
    /// The types of its arguments in a call.
    pub types: Vec<Oid>,
    /// Their names.
    names: Vec<Option<String>>,
    /// The collation of the call.
    collation: Oid,
}

impl ParseInfo {
    /// Those of a function that is being defined, whose body is in the text of its command.
    pub fn of_definition(
        name: &str,
        text: &str,
        types: Vec<Oid>,
        names: Vec<Option<String>>,
    ) -> ParseInfo {
        let (name, text) = (name.to_owned(), Rc::from(text));
        ParseInfo { name, text, types, names, collation: Oid::INVALID }
    }

    /// Reads them. `given` are the types of the arguments of the call, which a polymorphic function needs.
    pub fn new(s: &mut Session, row: &Row, given: &[Oid], collation: Oid) -> SqlResult<ParseInfo> {
        let mut types = types::array_column(row, pg_proc::PROARGTYPES, pg_type::OIDOID)?
            .unwrap_or_default()
            .iter()
            .map(|t| t.as_oid())
            .collect::<SqlResult<Vec<_>>>()?;
        for (i, of) in types.iter_mut().enumerate().filter(|(_, t)| is_polymorphic(**t)) {
            match given.get(i) {
                Some(actual) if actual.is_valid() => *of = *actual,
                _ => {
                    let declared = types::format_type(s, *of)?;
                    let message =
                        format!("could not determine actual type of argument declared {declared}");
                    return Err(SqlError::new(states::DATATYPE_MISMATCH, message));
                }
            }
        }
        let mut names = result_type::input_names(row)?;
        if names.len() < types.len() {
            names.clear();
        }
        let name = row.str(pg_proc::PRONAME)?.to_owned();
        let text = Rc::from(row.str(pg_proc::PROSRC)?);
        Ok(ParseInfo { name, text, types, names, collation })
    }

    fn param(&self, s: &mut Session, place: usize, location: i32) -> SqlResult<Node> {
        let paramtype = self.types[place];
        let own = s.type_info(paramtype)?.collation;
        let given = self.collation.is_valid() && own.is_valid();
        Ok(Node::Param(Box::new(Param {
            paramkind: ParamKind::ParamExtern,
            paramid: place as i32 + 1,
            paramtype,
            paramtypmod: -1,
            paramcollid: if given { self.collation } else { own },
            location,
        })))
    }

    fn named(&self, s: &mut Session, name: &str, location: i32) -> SqlResult<Option<Node>> {
        let place = self.names.iter().position(|n| n.as_deref() == Some(name));
        place.map(|p| self.param(s, p, location)).transpose()
    }

    /// A field of an argument, or a function of it written as one.
    fn field(
        &self,
        s: &mut Session,
        param: Node,
        field: &str,
        location: i32,
    ) -> SqlResult<Option<Node>> {
        let of = describe(s, &param)?;
        if types::is_row_type(s, of.oid)? && of.oid != pg_type::RECORDOID {
            let base = types::base_type(s, of.oid)?;
            let desc = record::row_type(s, base, of.modifier)?;
            let mut columns = desc.attributes.iter().enumerate();
            if let Some((i, a)) = columns.find(|(_, a)| !a.dropped && &*a.name == field) {
                return Ok(Some(Node::FieldSelect(Box::new(FieldSelect {
                    arg: Some(param),
                    fieldnum: i as i16 + 1,
                    resulttype: a.type_oid,
                    resulttypmod: a.type_mod,
                    resultcollid: a.collation,
                }))));
            }
        }
        let Node::Param(p) = &param else { return Ok(None) };
        let argument = Node::ParamRef(Box::new(ParamRef { number: p.paramid, location }));
        let call = FuncCall {
            funcname: vec![Node::string(field)],
            args: vec![argument],
            location,
            ..FuncCall::default()
        };
        let val = Some(Node::FuncCall(Box::new(call)));
        let target = Node::ResTarget(Box::new(ResTarget { val, location, ..Default::default() }));
        let select = SelectStmt { target_list: vec![target], ..SelectStmt::default() };
        let raw = RawStmt { stmt: Some(Node::SelectStmt(Box::new(select))), ..RawStmt::default() };
        let context =
            ParseContext { hooks: Some(Rc::new(self.clone())), ..ParseContext::default() };
        let analyze = s.slot::<Pipeline>().analyze;
        let mut params = ParamTypes { types: Vec::new(), fixed: true };
        match context.scope(s, |s| analyze(s, &raw, &self.text, &mut params)) {
            Ok(mut query) => match query.target_list.pop() {
                Some(Node::TargetEntry(entry)) => Ok(entry.expr),
                _ => Ok(None),
            },
            Err(e) if e.code == states::UNDEFINED_FUNCTION => Ok(None),
            Err(e) => Err(e),
        }
    }
}

impl NameHooks for ParseInfo {
    /// The names are `argument`, `argument.field`, `function.argument` and `function.argument.field`, all of them with a
    /// `*` or not. A column of the statement goes before.
    fn post_column_ref(
        &self,
        s: &mut Session,
        name: &ColumnRef,
        found: Option<&Node>,
    ) -> SqlResult<Option<Node>> {
        if found.is_some() || name.fields.len() > 3 {
            return Ok(None);
        }
        let words: Vec<&str> = name.fields.iter().filter_map(Node::as_string).collect();
        let at = name.location;
        let (param, field) = match words[..] {
            [first] => (self.named(s, first, at)?, None),
            [first, second] if first == self.name => match self.named(s, second, at)? {
                Some(param) => (Some(param), None),
                None => (self.named(s, first, at)?, Some(second)),
            },
            [first, second] => (self.named(s, first, at)?, Some(second)),
            [first, second, third] if first == self.name => {
                (self.named(s, second, at)?, Some(third))
            }
            _ => return Ok(None),
        };
        match (param, field) {
            (Some(param), Some(field)) => self.field(s, param, field, at),
            (param, _) => Ok(param),
        }
    }

    fn param_ref(&self, s: &mut Session, param: &ParamRef) -> SqlResult<Option<Node>> {
        let place = usize::try_from(param.number).ok().and_then(|n| n.checked_sub(1));
        match place.filter(|p| *p < self.types.len()) {
            Some(place) => self.param(s, place, param.location).map(Some),
            None => Ok(None),
        }
    }
}
