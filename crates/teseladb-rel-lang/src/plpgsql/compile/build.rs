//! Translated from src/pl/plpgsql/src/pl_comp.c of the reference (see NOTICE): the variables of a function while it is
//! compiled.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::ids::{pg_attribute, pg_class, pg_type};
use teseladb_rel_core::record::row_type;
use teseladb_rel_core::{
    Attribute, CacheId, Oid, Session, SqlError, SqlResult, SqlState, TupleDesc, states,
};

use crate::plpgsql::ast::{
    Condition, Field, Function, Record, RowType, Scalar, Several, Slot, TypeClass, VarType,
};
use crate::plpgsql::lexer::{Fields, Named, Names};
use crate::types;

/// A function in the making.
#[derive(Debug, Default)]
pub struct Builder {
    /// What is known of it.
    pub function: Function,
    /// Whether the statements of SQL are checked now and not when they run.
    pub check_syntax: bool,
    /// The text of the function, when it is compiled for the statement that has it.
    pub given_now: Option<String>,
    /// The variables already given to a block.
    given: usize,
}

impl Fields for Builder {
    fn field(&mut self, record: usize, name: &str) -> usize {
        let known = match &self.function.slots[record] {
            Slot::Record(r) => r.fields.iter().copied().find(
                |f| matches!(&self.function.slots[*f], Slot::Field(field) if field.name == name),
            ),
            _ => None,
        };
        known.unwrap_or_else(|| {
            let number = self.add(Slot::Field(Field { name: name.to_owned(), record }));
            if let Slot::Record(r) = &mut self.function.slots[record] {
                r.fields.insert(0, number);
            }
            number
        })
    }
}

/// The type of a variable, from the catalogs.
pub fn var_type(s: &mut Session, oid: Oid, type_mod: i32, collation: Oid) -> SqlResult<VarType> {
    let info = s.type_info(oid)?;
    let name = info.row.str(pg_type::TYPNAME)?.to_owned();
    if !info.row.bool(pg_type::TYPISDEFINED)? {
        let message = format!("type \"{name}\" is only a shell");
        return Err(SqlError::new(states::UNDEFINED_OBJECT, message));
    }
    let class = match info.kind {
        pg_type::TYPTYPE_COMPOSITE => TypeClass::Rec,
        pg_type::TYPTYPE_DOMAIN if types::is_row_type(s, info.base)? => TypeClass::Rec,
        pg_type::TYPTYPE_PSEUDO if oid == pg_type::RECORDOID => TypeClass::Rec,
        pg_type::TYPTYPE_PSEUDO => TypeClass::Pseudo,
        _ => TypeClass::Scalar,
    };
    let kept = info.row.char(pg_type::TYPSTORAGE)? != pg_type::TYPSTORAGE_PLAIN;
    let is_array = match info.kind {
        pg_type::TYPTYPE_BASE => kept && types::element_type(s, oid)?.is_valid(),
        pg_type::TYPTYPE_DOMAIN => {
            let base = types::base_type(s, oid)?;
            kept && info.layout.length == -1 && types::element_type(s, base)?.is_valid()
        }
        _ => false,
    };
    let mut rows = None;
    if class == TypeClass::Rec && oid != pg_type::RECORDOID {
        rows = Some(row_type_now(s, oid)?);
    }
    let of_type = info.collation;
    let collation = if collation.is_valid() && of_type.is_valid() { collation } else { of_type };
    let (kind, rows, written) = (info.kind, RefCell::new(rows), None);
    Ok(VarType { name, oid, class, kind, type_mod, collation, is_array, written, rows })
}

/// What the catalogs say of a type of rows, or of a domain over one.
fn row_type_now(s: &mut Session, oid: Oid) -> SqlResult<RowType> {
    if s.lookup(CacheId::Typeoid, &[oid.into()])?.is_none() {
        let message = format!("type with OID {oid} does not exist");
        return Err(SqlError::new(states::UNDEFINED_OBJECT, message));
    }
    let base = types::base_type(s, oid)?;
    let relation = s.type_info(base)?.relation;
    if !relation.is_valid() {
        let message = format!("type {} is not composite", types::format_type(s, oid)?);
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, message));
    }
    let relation = s.relation(relation)?;
    let (class, changes) = (relation.row.clone(), relation.changes);
    Ok(RowType { changes, oid, class, desc: row_type(s, base, -1)? })
}

impl VarType {
    /// The type of the rows as it is now (`revalidate_rectypeid`): if it is not the one known, its name is looked up again.
    pub fn rows_now(&self, s: &mut Session) -> SqlResult<RowType> {
        let known = self.rows.borrow().clone();
        let known = known.ok_or_else(|| SqlError::internal("a type has no rows"))?;
        if let Ok(now) = row_type_now(s, known.oid)
            && now == known
        {
            return Ok(known);
        }
        let oid = match &self.written {
            Some(name) => types::type_named(s, name)?.0,
            None => known.oid,
        };
        let now = row_type_now(s, oid)?;
        *self.rows.borrow_mut() = Some(now.clone());
        Ok(now)
    }
}

impl Record {
    /// The type of its rows as it was the last time, `record` for any.
    pub fn type_oid(&self) -> Oid {
        let known = self.var_type.as_ref().and_then(|t| t.rows.borrow().as_ref().map(|r| r.oid));
        known.unwrap_or(pg_type::RECORDOID)
    }

    /// The type of its rows now; `None` for `record`.
    pub fn rows_now(&self, s: &mut Session) -> SqlResult<Option<RowType>> {
        match &self.var_type {
            Some(t) if t.oid != pg_type::RECORDOID => t.rows_now(s).map(Some),
            _ => Ok(None),
        }
    }
}

/// The type of the arrays of a type, or the type itself when it is one already.
pub fn array_of(s: &mut Session, of: &Rc<VarType>) -> SqlResult<Rc<VarType>> {
    if of.is_array {
        return Ok(of.clone());
    }
    let array = s.type_info(of.oid)?.array;
    if !array.is_valid() {
        let name = types::format_type(s, of.oid)?;
        let message = format!("could not find array type for data type {name}");
        return Err(SqlError::new(states::UNDEFINED_OBJECT, message));
    }
    Ok(Rc::new(var_type(s, array, of.type_mod, of.collation)?))
}

impl Function {
    /// Fails if a variable cannot be assigned to.
    pub fn check_assignable(&self, number: usize) -> SqlResult<()> {
        let constant = match &self.slots[number] {
            Slot::Scalar(v) => v.constant.then_some(&v.name),
            Slot::Record(r) => r.constant.then_some(&r.name),
            Slot::Several(_) => None,
            Slot::Field(f) => return self.check_assignable(f.record),
        };
        match constant {
            Some(name) => Err(SqlError::new(
                states::ERROR_IN_ASSIGNMENT,
                format!("variable \"{name}\" is declared CONSTANT"),
            )),
            None => Ok(()),
        }
    }
}

impl Builder {
    /// A function without variables yet.
    pub fn new(function: Function, check_syntax: bool) -> Builder {
        Builder { function, check_syntax, given_now: None, given: 0 }
    }

    /// Adds a variable and gives its number.
    pub fn add(&mut self, slot: Slot) -> usize {
        self.function.slots.push(slot);
        self.function.slots.len() - 1
    }

    /// Adds a variable of a type.
    pub fn variable(
        &mut self,
        s: &mut Session,
        name: &str,
        line: u32,
        var_type: Rc<VarType>,
        names: Option<&mut Names>,
    ) -> SqlResult<usize> {
        match var_type.class {
            TypeClass::Rec => Ok(self.record(name, line, Some(var_type), names)),
            TypeClass::Scalar => {
                let number = self.add(Slot::Scalar(Scalar {
                    name: name.to_owned(),
                    line,
                    constant: false,
                    not_null: false,
                    default: None,
                    var_type,
                    cursor: None,
                    promise: None,
                }));
                if let Some(names) = names {
                    names.add(Named::Var(number), name);
                }
                Ok(number)
            }
            TypeClass::Pseudo => {
                let of = types::format_type(s, var_type.oid)?;
                let message = format!("variable \"{name}\" has pseudo-type {of}");
                Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, message))
            }
        }
    }

    /// Adds a variable of a type of the initial catalogs.
    pub fn builtin(
        &mut self,
        s: &mut Session,
        name: &str,
        line: u32,
        (oid, collation): (Oid, Oid),
        names: &mut Names,
    ) -> SqlResult<usize> {
        let var_type = Rc::new(var_type(s, oid, -1, collation)?);
        self.variable(s, name, line, var_type, Some(names))
    }

    /// Adds a variable that holds rows.
    pub fn record(
        &mut self,
        name: &str,
        line: u32,
        var_type: Option<Rc<VarType>>,
        names: Option<&mut Names>,
    ) -> usize {
        let number = self.add(Slot::Record(Record {
            name: name.to_owned(),
            line,
            constant: false,
            not_null: false,
            default: None,
            var_type,
            fields: Vec::new(),
        }));
        if let Some(names) = names {
            names.add(Named::Rec(number), name);
        }
        number
    }

    /// The row of the results of a function that has several.
    pub fn output_row(&mut self, vars: Vec<usize>) -> usize {
        let mut names = Vec::new();
        let mut attributes = Vec::new();
        for var in &vars {
            let (name, attribute) = match &self.function.slots[*var] {
                Slot::Scalar(v) => {
                    let t = &v.var_type;
                    (&v.name, Attribute::new(&v.name, t.oid, t.type_mod, t.collation))
                }
                Slot::Record(r) => {
                    (&r.name, Attribute::new(&r.name, r.type_oid(), -1, Oid::INVALID))
                }
                _ => continue,
            };
            names.push(name.clone());
            attributes.push(attribute);
        }
        let desc = Some(Rc::new(TupleDesc::new(attributes)));
        self.add(Slot::Several(Several { line: 0, names, vars, desc }))
    }

    /// Forgets the variables added so far, or gives those that a block has to start.
    pub fn take_variables(&mut self) -> Vec<usize> {
        let slots = &self.function.slots;
        let is_var = |i: &usize| match &slots[*i] {
            Slot::Scalar(v) => v.promise.is_none(),
            Slot::Record(_) => true,
            _ => false,
        };
        let found = (self.given..slots.len()).filter(is_var).collect();
        self.given = slots.len();
        found
    }

    /// Fails if a variable cannot be assigned to.
    pub fn check_assignable(&self, number: usize) -> SqlResult<()> {
        self.function.check_assignable(number)
    }

    /// Whether a variable holds rows.
    pub fn is_row(&self, number: usize) -> bool {
        matches!(&self.function.slots[number], Slot::Record(_) | Slot::Several(_))
    }

    fn type_of(&self, number: usize) -> Option<Rc<VarType>> {
        match &self.function.slots[number] {
            Slot::Scalar(v) => Some(v.var_type.clone()),
            Slot::Record(r) => r.var_type.clone(),
            _ => None,
        }
    }

    /// `name%TYPE`
    pub fn type_like(
        &self,
        s: &mut Session,
        names: &Names,
        parts: &[String],
    ) -> SqlResult<Option<Rc<VarType>>> {
        let words: Vec<&str> = parts.iter().map(String::as_str).collect();
        let found = if parts.len() <= 2 { names.find(false, &words) } else { None };
        match found {
            Some((Named::Var(number), _)) => return Ok(self.type_of(number)),
            Some((Named::Rec(number), used)) if used == parts.len() => {
                return Ok(self.type_of(number));
            }
            _ => {}
        }
        let (Some(column), true) = (parts.last(), parts.len() > 1) else {
            let message = format!("variable \"{}\" does not exist", parts.join("."));
            return Err(SqlError::new(states::UNDEFINED_OBJECT, message));
        };
        let table = &parts[..parts.len() - 1];
        let relation = types::relation_named(s, table)?;
        let row = s.lookup(CacheId::Attname, &[relation.into(), column.as_str().into()])?;
        let Some(row) = row else {
            let table = table.last().map_or("", |t| t);
            let message = format!("column \"{column}\" of relation \"{table}\" does not exist");
            return Err(SqlError::new(states::UNDEFINED_COLUMN, message));
        };
        let type_mod = row.need(pg_attribute::ATTTYPMOD)?.as_i32()?;
        let collation = row.oid(pg_attribute::ATTCOLLATION)?;
        let found = var_type(s, row.oid(pg_attribute::ATTTYPID)?, type_mod, collation)?;
        Ok(Some(Rc::new(found)))
    }

    /// `name%ROWTYPE`
    pub fn row_type_of(&self, s: &mut Session, parts: &[String]) -> SqlResult<Rc<VarType>> {
        let relation = types::relation_named(s, parts)?;
        let row = s.need(CacheId::Reloid, &[relation.into()])?;
        let oid = row.oid(pg_class::RELTYPE)?;
        if !oid.is_valid() {
            let name = parts.last().map_or("", |p| p);
            let message = format!("relation \"{name}\" does not have a composite type");
            return Err(SqlError::new(states::WRONG_OBJECT_TYPE, message));
        }
        let written = Some(types::quoted(parts));
        Ok(Rc::new(VarType { written, ..var_type(s, oid, -1, Oid::INVALID)? }))
    }
}

/// The code a text writes with its five characters.
pub fn sqlstate(text: &str) -> Option<SqlState> {
    let code: [u8; 5] = text.as_bytes().try_into().ok()?;
    let valid = code.iter().all(|b| b.is_ascii_digit() || b.is_ascii_uppercase());
    valid.then_some(SqlState(code))
}

fn unknown_condition(name: &str) -> SqlError {
    let message = format!("unrecognized exception condition \"{name}\"");
    SqlError::new(states::UNDEFINED_OBJECT, message)
}

/// The code of the name of a condition, or of a code itself when it is allowed.
pub fn condition_code(name: &str, or_code: bool) -> SqlResult<SqlState> {
    if or_code && let Some(code) = sqlstate(name) {
        return Ok(code);
    }
    let found = states::CONDITIONS.iter().find(|(label, _)| *label == name);
    found.map(|(_, code)| *code).ok_or_else(|| unknown_condition(name))
}

/// The conditions of a name in a handler: a name can be of several codes.
pub fn conditions_named(name: &str) -> SqlResult<Vec<Condition>> {
    if name == "others" {
        return Ok(vec![Condition::Others]);
    }
    let found: Vec<_> = states::CONDITIONS
        .iter()
        .filter(|(label, _)| *label == name)
        .map(|(_, code)| Condition::State(*code))
        .collect();
    if found.is_empty() { Err(unknown_condition(name)) } else { Ok(found) }
}
