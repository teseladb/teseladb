//! The columns of a partition that are those of its parent, which can be in another order. Translated from
//! access/common/attmap.c and `map_variable_attnos` of rewrite/rewriteManip.c of the reference (see NOTICE).

use std::ops::ControlFlow;

use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, TupleDesc, states};

use crate::typing::type_name;
use crate::{CoercionForm, ConvertRowtypeExpr, Flow, Node, Query, Var, Visit, VisitorMut};

/// For each column of the wanted rows, the one it comes from, or 0.
pub type AttributeMap = Vec<i16>;

/// For each column of `wanted`, the column of `given` with its name.
pub fn map_by_name(
    s: &mut Session,
    given: &TupleDesc,
    wanted: &TupleDesc,
    missing_ok: bool,
) -> SqlResult<AttributeMap> {
    let mut map = vec![0; wanted.len()];
    // The two have their columns in the same order most times, so the search goes on from the last one found.
    let mut at = 0;
    for (to, column) in wanted.attributes.iter().enumerate() {
        if column.dropped {
            continue;
        }
        for step in 0..given.len() {
            let from = (at + step) % given.len();
            let source = &given.attributes[from];
            if source.dropped || source.name != column.name {
                continue;
            }
            if source.type_oid != column.type_oid || source.type_mod != column.type_mod {
                return Err(mismatch(
                    s,
                    given,
                    wanted,
                    &column.name,
                    "does not match corresponding attribute of type",
                ));
            }
            map[to] = from as i16 + 1;
            at = from + 1;
            break;
        }
        if map[to] == 0 && !missing_ok {
            return Err(mismatch(s, given, wanted, &column.name, "does not exist in type"));
        }
    }
    Ok(map)
}

fn mismatch(
    s: &mut Session,
    given: &TupleDesc,
    wanted: &TupleDesc,
    column: &str,
    why: &str,
) -> SqlError {
    let (wanted, given) = (type_name(s, wanted.type_oid), type_name(s, given.type_oid));
    SqlError::new(states::DATATYPE_MISMATCH, "could not convert row type")
        .detail(format!("Attribute \"{column}\" of type {wanted} {why} {given}."))
}

/// The same, or `None` when a row of `given` is already one of `wanted`.
pub fn map_by_name_if_needed(
    s: &mut Session,
    given: &TupleDesc,
    wanted: &TupleDesc,
    missing_ok: bool,
) -> SqlResult<Option<AttributeMap>> {
    let map = map_by_name(s, given, wanted, missing_ok)?;
    let same = given.len() == wanted.len()
        && map.iter().enumerate().all(|(i, from)| {
            let source = &given.attributes[i];
            // A column dropped in both is a null in both.
            source.missing.is_none() && (*from == i as i16 + 1 || *from == 0 && source.dropped)
        });
    Ok((!same).then_some(map))
}

/// Changes the columns of a relation in some expressions for those `map` gives, and the whole row for one of `row_type`,
/// if it is valid. Says whether there was a whole row.
pub fn map_variables(
    nodes: &mut impl Visit,
    relation: i32,
    map: &[i16],
    row_type: Oid,
) -> SqlResult<bool> {
    let mut mapper =
        Mapper { relation, map, row_type, level: 0, inside: false, whole_row: false, error: None };
    let _ = nodes.visit_mut(&mut mapper);
    mapper.error.map_or(Ok(mapper.whole_row), Err)
}

struct Mapper<'a> {
    relation: i32,
    map: &'a [i16],
    row_type: Oid,
    level: u32,
    inside: bool,
    whole_row: bool,
    error: Option<SqlError>,
}

impl Mapper<'_> {
    fn is_target(&self, var: &Var) -> bool {
        var.varno == self.relation && var.varlevelsup == self.level
    }

    /// Whether a variable is the whole row and has to be read with another type.
    fn converts(&self, var: &Var) -> bool {
        self.is_target(var)
            && var.varattno == 0
            && self.row_type.is_valid()
            && self.row_type != var.vartype
    }
}

impl VisitorMut for Mapper<'_> {
    fn node(&mut self, node: &mut Node) -> Flow {
        match node {
            Node::Var(var) if self.converts(var) => {
                self.whole_row = true;
                let resulttype = std::mem::replace(&mut var.vartype, self.row_type);
                *node = Node::ConvertRowtypeExpr(Box::new(ConvertRowtypeExpr {
                    arg: Some(std::mem::take(node)),
                    resulttype,
                    convertformat: CoercionForm::CoerceImplicitCast,
                    location: -1,
                }));
            }
            Node::Var(var) if self.is_target(var) => {
                if var.varattno == 0 {
                    self.whole_row = true;
                } else if var.varattno > 0 {
                    match self.map.get(var.varattno as usize - 1) {
                        Some(0) | None => {
                            self.error = Some(SqlError::internal(format!(
                                "unexpected varattno {} in expression to be mapped",
                                var.varattno
                            )));
                            return Flow::Break(());
                        }
                        Some(to) => var.varattno = *to,
                    }
                    if var.varnosyn == self.relation as u32 {
                        var.varattnosyn = var.varattno;
                    }
                }
            }
            Node::Var(_) => {}
            // A row already converted from the parent needs no second conversion on top.
            Node::ConvertRowtypeExpr(convert) if matches!(&convert.arg, Some(Node::Var(var)) if self.converts(var)) =>
            {
                self.whole_row = true;
                if let Some(Node::Var(var)) = &mut convert.arg {
                    var.vartype = self.row_type;
                }
            }
            other => other.visit_children_mut(self)?,
        }
        Flow::Continue(())
    }

    fn enter_query(&mut self, query: &mut Query) -> ControlFlow<(), bool> {
        if std::mem::take(&mut self.inside) {
            return ControlFlow::Continue(true);
        }
        self.level += 1;
        self.inside = true;
        let flow = query.visit_mut(self);
        self.level -= 1;
        flow?;
        ControlFlow::Continue(false)
    }
}
