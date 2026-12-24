//! Translated from src/pl/plpgsql/src/pl_comp.c of the reference (see NOTICE): the names of a query that are variables of
//! the function it is in.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::NameHooks;
use teseladb_rel_nodes::{ColumnRef, Node, Param, ParamKind, ParamRef};

use crate::plpgsql::ast::{Conflict, Function, Slot};
use crate::plpgsql::lexer::{Named, Names};

/// The type, the modifier and the collation of a variable; an error for a field of a record without rows yet.
pub type SlotType = SqlResult<(Oid, i32, Oid)>;

/// The variables a query can name.
pub struct Variables {
    /// The function.
    pub function: Rc<Function>,
    /// The text of the query.
    pub text: String,
    /// The names in sight at the place of the query.
    pub names: Names,
    /// The types of the variables now.
    pub types: Vec<SlotType>,
    /// The variables the query names.
    pub used: RefCell<BTreeSet<usize>>,
}

/// A part of the name of a column; `None` for `*`.
fn part(node: &Node) -> Option<&str> {
    match node {
        Node::String(name) => Some(name),
        _ => None,
    }
}

impl Variables {
    /// The variables the query names, in order.
    pub fn used(&self) -> Vec<usize> {
        self.used.borrow().iter().copied().collect()
    }

    fn param(&self, slot: usize, location: i32) -> SqlResult<Node> {
        let (paramtype, paramtypmod, paramcollid) = self.types[slot].clone()?;
        self.used.borrow_mut().insert(slot);
        Ok(Node::Param(Box::new(Param {
            paramkind: ParamKind::ParamExtern,
            paramid: slot as i32 + 1,
            paramtype,
            paramtypmod,
            paramcollid,
            location,
        })))
    }

    fn resolve(&self, name: &ColumnRef, no_field_fails: bool) -> SqlResult<Option<Node>> {
        let parts: Vec<Option<&str>> = name.fields.iter().map(part).collect();
        // How many names a scalar, a whole row and the record of a field have.
        let (scalar, whole, field) = match parts[..] {
            [Some(_)] => (1, 1, 0),
            [Some(_), None] => (0, 1, 0),
            [Some(_), Some(_)] => (2, 2, 1),
            [Some(_), Some(_), None] => (0, 2, 0),
            [Some(_), Some(_), Some(_)] => (0, 0, 2),
            _ => return Ok(None),
        };
        let words: Vec<&str> = parts.iter().map(|p| p.unwrap_or("*")).collect();
        match self.names.find(false, &words) {
            Some((Named::Var(slot), used)) if used == scalar => {
                self.param(slot, name.location).map(Some)
            }
            Some((Named::Rec(slot), used)) if used == whole => {
                self.param(slot, name.location).map(Some)
            }
            Some((Named::Rec(slot), used)) if used == field => {
                let wanted = words[words.len() - 1];
                let slots = &self.function.slots;
                let fields = match &slots[slot] {
                    Slot::Record(r) => &r.fields[..],
                    _ => &[],
                };
                let known = |f: &&usize| matches!(&slots[**f], Slot::Field(f) if f.name == wanted);
                match fields.iter().find(known) {
                    Some(field) => self.param(*field, name.location).map(Some),
                    // The reader of the function makes every field it sees, so this one was written as a word of SQL.
                    None if no_field_fails => Err(SqlError::new(
                        states::SYNTAX_ERROR,
                        format!("field name \"{wanted}\" is a reserved key word"),
                    )
                    .at(&self.text, name.location)
                    .hint("Use double quotes to quote it.")),
                    None => Ok(None),
                }
            }
            _ => Ok(None),
        }
    }
}

impl NameHooks for Variables {
    fn pre_column_ref(&self, _: &mut Session, name: &ColumnRef) -> SqlResult<Option<Node>> {
        match self.function.conflict {
            Conflict::Variable => self.resolve(name, false),
            _ => Ok(None),
        }
    }

    fn post_column_ref(
        &self,
        _: &mut Session,
        name: &ColumnRef,
        found: Option<&Node>,
    ) -> SqlResult<Option<Node>> {
        let skip = match self.function.conflict {
            Conflict::Variable => true,
            Conflict::Column => found.is_some(),
            Conflict::Error => false,
        };
        if skip {
            return Ok(None);
        }
        let mine = self.resolve(name, found.is_none())?;
        if mine.is_some() && found.is_some() {
            let parts: Vec<_> = name.fields.iter().map(|f| part(f).unwrap_or("*")).collect();
            let message = format!("column reference \"{}\" is ambiguous", parts.join("."));
            let detail = "It could refer to either a PL/pgSQL variable or a table column.";
            let error = SqlError::new(states::AMBIGUOUS_COLUMN, message).detail(detail);
            return Err(error.at(&self.text, name.location));
        }
        Ok(mine)
    }

    fn param_ref(&self, _: &mut Session, param: &ParamRef) -> SqlResult<Option<Node>> {
        match self.names.find(false, &[&format!("${}", param.number)]) {
            Some((Named::Var(slot) | Named::Rec(slot), _)) => {
                self.param(slot, param.location).map(Some)
            }
            _ => Ok(None),
        }
    }
}
