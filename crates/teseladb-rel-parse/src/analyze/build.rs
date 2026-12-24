//! Translated from the pieces of nodes/makefuncs.c and nodes/nodeFuncs.c of the reference (see NOTICE) that the analysis
//! uses to make expressions.

use teseladb_rel_catalog::lsyscache::get_type;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Datum, Oid, Session, SqlResult};
use teseladb_rel_nodes::typing::describe;
use teseladb_rel_nodes::{CoercionForm, Const, Flow, FuncExpr, Node, RelabelType, Visitor};

/// A constant `int4`.
pub fn int4_const(value: i32) -> Const {
    Const {
        consttype: t::INT4OID,
        consttypmod: -1,
        constcollid: Oid::INVALID,
        constlen: 4,
        constvalue: Some(value.into()),
        constbyval: true,
        location: -1,
    }
}

/// A constant `bool`.
pub fn bool_const(value: bool) -> Const {
    Const {
        consttype: t::BOOLOID,
        constlen: 1,
        constvalue: Some(Datum::from(value)),
        ..int4_const(0)
    }
}

/// The null of a type.
pub fn null_const(s: &mut Session, oid: Oid, typmod: i32, collation: Oid) -> SqlResult<Const> {
    let form = get_type(s, oid)?;
    Ok(Const {
        consttype: oid,
        consttypmod: typmod,
        constcollid: collation,
        constlen: i32::from(form.typlen),
        constvalue: None,
        constbyval: form.typbyval,
        location: -1,
    })
}

/// A call to a function that does not give rows.
pub fn func_expr(function: Oid, result: Oid, args: Vec<Node>, form: CoercionForm) -> FuncExpr {
    FuncExpr {
        funcid: function,
        funcresulttype: result,
        funcformat: form,
        args,
        location: -1,
        ..FuncExpr::default()
    }
}

/// An expression seen as of another type, without its collation.
pub fn relabel(arg: Node, oid: Oid, form: CoercionForm, location: i32) -> RelabelType {
    RelabelType {
        arg: Some(arg),
        resulttype: oid,
        resulttypmod: -1,
        resultcollid: Oid::INVALID,
        relabelformat: form,
        location,
    }
}

/// Sees an expression as of a type, a modifier and a collation, with as few nodes as possible.
pub fn apply_relabel_type(
    s: &mut Session,
    mut arg: Node,
    (oid, typmod, collation): (Oid, i32, Oid),
    form: CoercionForm,
    location: i32,
) -> SqlResult<Node> {
    while let Node::RelabelType(r) = arg {
        match r.arg {
            Some(inner) => arg = inner,
            None => return Err(teseladb_rel_core::SqlError::internal("a relabel lacks its value")),
        }
    }
    if let Node::Const(c) = &mut arg {
        c.consttype = oid;
        c.consttypmod = typmod;
        c.constcollid = collation;
        return Ok(arg);
    }
    let own = describe(s, &arg)?;
    if (own.oid, own.modifier, own.collation) == (oid, typmod, collation) {
        return Ok(arg);
    }
    let label = relabel(arg, oid, form, location);
    Ok(RelabelType { resulttypmod: typmod, resultcollid: collation, ..label }.into())
}

struct ReturnsSet;

impl Visitor for ReturnsSet {
    fn node(&mut self, node: &Node) -> Flow {
        match node {
            Node::FuncExpr(f) if f.funcretset => Flow::Break(()),
            Node::OpExpr(o) if o.opretset => Flow::Break(()),
            // Their arguments were checked already.
            Node::Aggref(_) | Node::GroupingFunc(_) | Node::WindowFunc(_) => Flow::Continue(()),
            _ => node.visit_children(self),
        }
    }

    fn enter_query(&mut self, _: &teseladb_rel_nodes::Query) -> std::ops::ControlFlow<(), bool> {
        std::ops::ControlFlow::Continue(false)
    }
}

/// Whether an expression gives rows.
pub fn returns_set(node: &Node) -> bool {
    ReturnsSet.node(node).is_break()
}

/// An expression without the conversions no one wrote.
pub fn strip_implicit_coercions(mut node: &Node) -> &Node {
    let hidden = |form: CoercionForm| form == CoercionForm::CoerceImplicitCast;
    loop {
        let inner = match node {
            Node::FuncExpr(f) if hidden(f.funcformat) => f.args.first(),
            Node::RelabelType(r) if hidden(r.relabelformat) => r.arg.as_ref(),
            Node::CoerceViaIO(c) if hidden(c.coerceformat) => c.arg.as_ref(),
            Node::ArrayCoerceExpr(a) if hidden(a.coerceformat) => a.arg.as_ref(),
            Node::ConvertRowtypeExpr(c) if hidden(c.convertformat) => c.arg.as_ref(),
            Node::CoerceToDomain(c) if hidden(c.coercionformat) => c.arg.as_ref(),
            _ => None,
        };
        match inner {
            Some(inner) => node = inner,
            None => return node,
        }
    }
}
