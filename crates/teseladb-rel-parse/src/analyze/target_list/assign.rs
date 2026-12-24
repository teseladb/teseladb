//! Translated from the assignments of parser/parse_target.c of the reference (see NOTICE): the value a statement gives to a
//! column, or to a part of it.

use std::collections::VecDeque;

use teseladb_rel_catalog::lsyscache::{
    format_type_be, get_attnum, get_atttypetypmodcoll, get_base_type_and_typmod, get_typ_typrelid,
    get_typcollation,
};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::expr_type;
use teseladb_rel_nodes::{
    A_Indices, Bitmapset, CaseTestExpr, CoercionContext, FieldStore, Node, ResTarget, TargetEntry,
    Var, expr_location,
};

use crate::analyze::build::null_const;
use crate::analyze::coerce::{Coercion, coerce_to_domain, coerce_to_target_type};
use crate::analyze::expr::{cannot_cast, needed, wrong_star};
use crate::analyze::kind::ExprKind;
use crate::analyze::node::{container_subscripts, container_type};
use crate::analyze::relation::column_number;
use crate::analyze::state::ParseState;

const REWRITE: &str = "You will need to rewrite or cast the expression.";

/// The column a statement changes.
#[derive(Debug)]
pub struct Assignment {
    /// Its name.
    pub name: String,
    /// Its number.
    pub number: i16,
    /// The parts of it that change; none for all of it.
    pub indirection: Vec<Node>,
    /// Where it was written.
    pub location: i32,
}

/// Makes a value be of the type of the column it goes to.
pub fn transform_assigned(
    s: &mut Session,
    p: &mut ParseState<'_>,
    expr: Node,
    kind: ExprKind,
    to: Assignment,
) -> SqlResult<Node> {
    let before = std::mem::replace(&mut p.top.expr_kind, kind);
    let result = assigned(s, p, expr, kind, to);
    p.top.expr_kind = before;
    result
}

fn assigned(
    s: &mut Session,
    p: &mut ParseState<'_>,
    mut expr: Node,
    kind: ExprKind,
    to: Assignment,
) -> SqlResult<Node> {
    let Assignment { name, number, indirection, location } = to;
    let refused = |p: &ParseState<'_>, message: String| {
        Err(p.error(states::FEATURE_NOT_SUPPORTED, message, location))
    };
    if number <= 0 {
        return refused(p, format!("cannot assign to system column \"{name}\""));
    }
    let relation = p.top.target_relation.clone();
    let relation = relation.ok_or_else(|| SqlError::internal("a statement changes no table"))?;
    let column = relation.desc.attributes.get(number as usize - 1);
    let column = column.ok_or_else(|| SqlError::internal("a column of the table is missing"))?;
    let (oid, typmod, collation) = (column.type_oid, column.type_mod, column.collation);
    if let Node::SetToDefault(d) = &mut expr {
        (d.type_id, d.type_mod, d.collation) = (oid, typmod, collation);
        match indirection.first() {
            Some(Node::A_Indices(_)) => {
                return refused(p, "cannot set an array element to DEFAULT".to_owned());
            }
            Some(_) => return refused(p, "cannot set a subfield to DEFAULT".to_owned()),
            None => {}
        }
    }
    let from = expr_type(s, &expr)?;
    if !indirection.is_empty() {
        // An `INSERT` puts the parts in a null, and an `UPDATE` in the value there is.
        let base = if kind == ExprKind::InsertTarget {
            null_const(s, oid, typmod, collation)?.into()
        } else {
            let varno = p.top.target_item.as_ref().map_or(0, |i| i.rtindex);
            Var {
                varno,
                varattno: number,
                vartype: oid,
                vartypmod: typmod,
                varcollid: collation,
                varnosyn: varno as u32,
                varattnosyn: number,
                location,
                ..Var::default()
            }
            .into()
        };
        let place = Place { name: &name, subscript: false, oid, typmod, collation };
        let context = CoercionContext::CoercionAssignment;
        let given = Given { steps: indirection.into(), value: expr };
        return Store { context, location }.part(s, p, Some(base), place, given);
    }
    let written = expr_location(&expr);
    let how = Coercion::unwritten(CoercionContext::CoercionAssignment, typmod);
    if let Some(expr) = coerce_to_target_type(s, p, expr, from, oid, how)? {
        return Ok(expr);
    }
    let (to, from) = (format_type_be(s, oid)?, format_type_be(s, from)?);
    let message = format!("column \"{name}\" is of type {to} but expression is of type {from}");
    Err(p.error(states::DATATYPE_MISMATCH, message, written).hint(REWRITE))
}

/// Makes a column of an `UPDATE` be the assignment to a column of the table.
pub fn update_target(
    s: &mut Session,
    p: &mut ParseState<'_>,
    entry: &mut TargetEntry,
    to: Assignment,
) -> SqlResult<()> {
    let (name, number) = (to.name.clone(), to.number);
    let expr = needed(entry.expr.take())?;
    entry.expr = Some(transform_assigned(s, p, expr, ExprKind::UpdateTarget, to)?);
    entry.resno = number;
    entry.resname = Some(name);
    Ok(())
}

/// What a value goes to: a column or a part of one.
#[derive(Clone, Copy, Debug)]
pub struct Place<'a> {
    /// The name of the column or of the field.
    pub name: &'a str,
    /// Whether it is an element.
    pub subscript: bool,
    /// Its type.
    pub oid: Oid,
    /// The modifier of its type.
    pub typmod: i32,
    /// Its collation.
    pub collation: Oid,
}

/// The value of a variable after changing a part of it, for the assignments of a language.
pub fn transform_assignment_indirection(
    s: &mut Session,
    p: &mut ParseState<'_>,
    base: Node,
    to: Place<'_>,
    indirection: Vec<Node>,
    value: Node,
    location: i32,
) -> SqlResult<Node> {
    let store = Store { context: CoercionContext::CoercionPlpgsql, location };
    store.part(s, p, Some(base), to, Given { steps: indirection.into(), value })
}

/// A value with the way to the part it goes to.
struct Given {
    steps: VecDeque<Node>,
    value: Node,
}

/// How a value is kept in a part of another.
#[derive(Clone, Copy)]
struct Store {
    context: CoercionContext,
    location: i32,
}

impl Store {
    fn part(
        self,
        s: &mut Session,
        p: &mut ParseState<'_>,
        base: Option<Node>,
        to: Place<'_>,
        mut given: Given,
    ) -> SqlResult<Node> {
        s.check_stack()?;
        let mut subscripts = Vec::new();
        // Inside a part, the value there is when the statement runs.
        let base = base.or_else(|| {
            let test =
                CaseTestExpr { type_id: to.oid, type_mod: to.typmod, collation: to.collation };
            (!given.steps.is_empty()).then(|| test.into())
        });
        while let Some(step) = given.steps.pop_front() {
            match step {
                Node::A_Indices(indices) => subscripts.push(*indices),
                Node::A_Star(_) => return Err(wrong_star(p, self.location)),
                field if subscripts.is_empty() => {
                    return self.field(s, p, base, to, &field, given);
                }
                field => {
                    given.steps.push_front(field);
                    break;
                }
            }
        }
        if !subscripts.is_empty() {
            return self.element(s, p, base, to, subscripts, given);
        }
        let value = given.value;
        let from = expr_type(s, &value)?;
        let how = Coercion::unwritten(self.context, to.typmod);
        if let Some(value) = coerce_to_target_type(s, p, value, from, to.oid, how)? {
            return Ok(value);
        }
        let (of, from) = (format_type_be(s, to.oid)?, format_type_be(s, from)?);
        let what = match to.subscript {
            true => format!("subscripted assignment to \"{}\" requires type {of}", to.name),
            false => format!("subfield \"{}\" is of type {of}", to.name),
        };
        let message = format!("{what} but expression is of type {from}");
        Err(p.error(states::DATATYPE_MISMATCH, message, self.location).hint(REWRITE))
    }

    fn field(
        self,
        s: &mut Session,
        p: &mut ParseState<'_>,
        base: Option<Node>,
        to: Place<'_>,
        field: &Node,
        given: Given,
    ) -> SqlResult<Node> {
        let location = self.location;
        let field = field.as_string().unwrap_or_default();
        let (row, row_typmod) = get_base_type_and_typmod(s, to.oid, to.typmod)?;
        let relation = get_typ_typrelid(s, row)?;
        let name = to.name;
        if !relation.is_valid() {
            let of = format_type_be(s, to.oid)?;
            let message = format!(
                "cannot assign to field \"{field}\" of column \"{name}\" because its type {of} is not a composite type"
            );
            return Err(p.error(states::DATATYPE_MISMATCH, message, location));
        }
        let number = get_attnum(s, relation, field)?;
        if number == 0 {
            let of = format_type_be(s, to.oid)?;
            let message = format!(
                "cannot assign to field \"{field}\" of column \"{name}\" because there is no such column in data type {of}"
            );
            return Err(p.error(states::UNDEFINED_COLUMN, message, location));
        }
        if number < 0 {
            let message = format!("cannot assign to system column \"{field}\"");
            return Err(p.error(states::UNDEFINED_COLUMN, message, location));
        }
        let (oid, typmod, collation) = get_atttypetypmodcoll(s, relation, number)?;
        let inner = Place { name: field, subscript: false, oid, typmod, collation };
        let value = self.part(s, p, None, inner, given)?;
        let made = FieldStore {
            arg: base,
            newvals: vec![value],
            fieldnums: vec![Node::IntItem(i32::from(number))],
            resulttype: row,
        };
        if row == to.oid {
            return Ok(made.into());
        }
        let context = CoercionContext::CoercionImplicit;
        let how = Coercion { location, ..Coercion::unwritten(context, row_typmod) };
        coerce_to_domain(s, made.into(), (row, row_typmod), to.oid, how, false)
    }

    fn element(
        self,
        s: &mut Session,
        p: &mut ParseState<'_>,
        base: Option<Node>,
        to: Place<'_>,
        subscripts: Vec<A_Indices>,
        given: Given,
    ) -> SqlResult<Node> {
        let (container, typmod) = container_type(s, to.oid, to.typmod)?;
        let mut made = container_subscripts(s, p, base, (container, typmod), subscripts, true)?;
        let collation =
            if container == to.oid { to.collation } else { get_typcollation(s, container)? };
        let element = Place {
            name: to.name,
            subscript: true,
            oid: made.refrestype,
            typmod: made.reftypmod,
            collation,
        };
        made.refassgnexpr = Some(self.part(s, p, None, element, given)?);
        made.refrestype = container;
        made.reftypmod = typmod;
        let made = made.into();
        if container == to.oid {
            return Ok(made);
        }
        let from = expr_type(s, &made)?;
        let how = Coercion::unwritten(self.context, to.typmod);
        match coerce_to_target_type(s, p, made, from, to.oid, how)? {
            Some(made) => Ok(made),
            None => Err(cannot_cast(s, p, from, to.oid, self.location)?),
        }
    }
}

/// The columns an `INSERT` gives, with their numbers: all of them when none is written.
pub fn check_insert_targets(
    p: &ParseState<'_>,
    columns: Vec<Node>,
) -> SqlResult<Vec<(ResTarget, i16)>> {
    let relation = p.top.target_relation.as_ref();
    let relation = relation.ok_or_else(|| SqlError::internal("a statement changes no table"))?;
    if columns.is_empty() {
        let all = relation.desc.attributes.iter().zip(1i16..).filter(|(a, _)| !a.dropped);
        let column = |(a, number): (&teseladb_rel_core::Attribute, i16)| {
            let name = Some(a.name.to_string());
            (ResTarget { name, location: -1, ..ResTarget::default() }, number)
        };
        return Ok(all.map(column).collect());
    }
    let (mut whole, mut partial) = (Bitmapset::new(), Bitmapset::new());
    let mut found = Vec::with_capacity(columns.len());
    for column in columns {
        let Node::ResTarget(column) = column else {
            return Err(SqlError::internal("a column of an INSERT is not one"));
        };
        let name = column.name.as_deref().unwrap_or_default();
        let number = column_number(relation, name, false).ok_or_else(|| {
            let message =
                format!("column \"{name}\" of relation \"{}\" does not exist", relation.name);
            p.error(states::UNDEFINED_COLUMN, message, column.location)
        })?;
        let member = number as usize;
        let is_whole = column.indirection.is_empty();
        if whole.contains(member) || (is_whole && partial.contains(member)) {
            let message = format!("column \"{name}\" specified more than once");
            return Err(p.error(states::DUPLICATE_COLUMN, message, column.location));
        }
        // Several parts of one column can be given.
        if is_whole {
            whole.insert(member)
        } else {
            partial.insert(member)
        };
        found.push((*column, number));
    }
    Ok(found)
}
