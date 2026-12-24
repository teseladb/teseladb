//! The text of an expression for the other server. Everything longer than a column, a constant, a call or a cast goes between
//! parentheses.

use std::rc::Rc;

use teseladb_rel_catalog::known::PG_CATALOG_NAMESPACE;
use teseladb_rel_catalog::lsyscache::{format_type, get_namespace_name, type_is_rowtype};
use teseladb_rel_core::ids::{pg_aggregate, pg_operator, pg_proc, pg_type};
use teseladb_rel_core::quote::{quote_identifier, quote_literal};
use teseladb_rel_core::{CacheId, Oid, Row, SqlError, SqlResult};
use teseladb_rel_data::support::Io;
use teseladb_rel_data::support::call::IoKind;
use teseladb_rel_nodes::{
    Aggref, BoolExprType, CaseExpr, CoercionForm, Const, FuncExpr, Node, NullTest, NullTestType,
    OpExpr, ScalarArrayOpExpr, SortGroupClause, SubscriptingRef, Var,
};
use teseladb_rel_plan::info::target::entry;
use teseladb_rel_plan::info::{Planner, RelId, RootId};
use teseladb_rel_plan::util::expr::expr_type;
use teseladb_rel_plan::util::typcache::type_ops;

use super::super::info::info;
use super::super::shippable::is_built_in;
use super::ship::{is_column_of, sorted_by};

/// When the type of a constant is written after it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Label {
    /// If it would be read as of another type.
    Needed,
    /// The same, but not after a text without a type or a null.
    NotOnText,
    /// Always.
    Always,
}

/// Writes a statement: `deparse_expr_cxt`.
pub struct Deparser<'a, 'b> {
    /// The planner.
    pub p: &'a mut Planner<'b>,
    /// The level of the query.
    pub root: RootId,
    /// The relation that is written.
    pub rel: RelId,
    /// The relation that is read: of a step above the joins, its input.
    pub scan: RelId,
    /// The text.
    pub sql: String,
    /// The values that this side has to send; `None` when the statement is only for its cost to be asked.
    pub params: Option<Vec<Node>>,
}

fn missing() -> SqlError {
    SqlError::internal("an expression without one of its parts")
}

fn need(node: &Option<Node>) -> SqlResult<&Node> {
    node.as_ref().ok_or_else(missing)
}

impl<'a, 'b> Deparser<'a, 'b> {
    /// Ready to write about a relation.
    pub fn new(
        p: &'a mut Planner<'b>,
        root: RootId,
        rel: RelId,
        params: Option<Vec<Node>>,
    ) -> Deparser<'a, 'b> {
        Deparser { p, root, rel, scan: rel, sql: String::new(), params }
    }

    pub(super) fn put(&mut self, text: &str) {
        self.sql.push_str(text);
    }

    /// Several things with a comma between them.
    pub(super) fn list<T>(
        &mut self,
        items: impl IntoIterator<Item = T>,
        mut one: impl FnMut(&mut Self, T) -> SqlResult<()>,
    ) -> SqlResult<()> {
        for (i, item) in items.into_iter().enumerate() {
            if i > 0 {
                self.put(", ");
            }
            one(self, item)?;
        }
        Ok(())
    }

    pub(super) fn exprs(&mut self, nodes: &[Node]) -> SqlResult<()> {
        self.list(nodes, |d, node| d.expr(node))
    }

    /// `deparse_type_name`: the name of a type, with its schema when it is not one that every server has.
    fn type_name(&mut self, type_oid: Oid, modifier: i32) -> SqlResult<String> {
        format_type(self.p.s, type_oid, Some(modifier), !is_built_in(type_oid))
    }

    fn cast(&mut self, type_oid: Oid, modifier: i32) -> SqlResult<()> {
        let name = self.type_name(type_oid, modifier)?;
        self.sql.push_str("::");
        self.sql.push_str(&name);
        Ok(())
    }

    /// `deparseExpr`.
    pub(super) fn expr(&mut self, node: &Node) -> SqlResult<()> {
        self.p.s.check_stack()?;
        match node {
            Node::Null => Ok(()),
            Node::Var(v) => self.var(v),
            Node::Const(c) => self.constant(c, Label::Needed),
            Node::Param(n) => self.param(node, n.paramtype, n.paramtypmod),
            Node::SubscriptingRef(r) => self.subscript(r),
            Node::FuncExpr(e) => self.function(e),
            Node::OpExpr(e) => self.operator(e),
            Node::DistinctExpr(e) => {
                let [left, right] = &e.args[..] else { return Err(missing()) };
                self.put("(");
                self.expr(left)?;
                self.put(" IS DISTINCT FROM ");
                self.expr(right)?;
                self.put(")");
                Ok(())
            }
            Node::ScalarArrayOpExpr(e) => self.array_operator(e),
            Node::RelabelType(r) => {
                self.expr(need(&r.arg)?)?;
                self.written_cast(r.relabelformat, r.resulttype, r.resulttypmod)
            }
            Node::ArrayCoerceExpr(e) => {
                self.expr(need(&e.arg)?)?;
                self.written_cast(e.coerceformat, e.resulttype, e.resulttypmod)
            }
            Node::BoolExpr(b) => self.logic(b.boolop, &b.args),
            Node::NullTest(n) => self.null_test(n),
            Node::CaseExpr(e) => self.case(e),
            Node::ArrayExpr(a) => {
                self.put("ARRAY[");
                self.exprs(&a.elements)?;
                self.put("]");
                // Without elements there is nothing to tell its type by.
                if a.elements.is_empty() { self.cast(a.array_typeid, -1) } else { Ok(()) }
            }
            Node::Aggref(e) => self.aggregate(e),
            _ => Err(SqlError::internal("unsupported expression type for deparse")),
        }
    }

    /// A cast, unless nobody wrote it.
    fn written_cast(&mut self, form: CoercionForm, to: Oid, modifier: i32) -> SqlResult<()> {
        if form == CoercionForm::CoerceImplicitCast { Ok(()) } else { self.cast(to, modifier) }
    }

    /// Whether the columns need the name of their table.
    pub(super) fn qualifies(&self) -> bool {
        self.p.st[self.scan].relids.len() > 1
    }

    fn var(&mut self, var: &Var) -> SqlResult<()> {
        if let Some((relation, column)) = self.subquery_column(var, self.scan)? {
            self.put(&format!("s{relation}.c{column}"));
            return Ok(());
        }
        if is_column_of(var, &self.p.st[self.scan].relids) {
            let table = self.p.st[self.root].rte(var.varno)?.relid;
            let qualifies = self.qualifies();
            return self.column(var.varno, var.varattno, table, qualifies);
        }
        self.param(&var.clone().into(), var.vartype, var.vartypmod)
    }

    /// `is_subquery_var` and `get_relation_column_alias_ids`: the names of a column that comes from a relation written as a
    /// subquery.
    fn subquery_column(&self, var: &Var, rel: RelId) -> SqlResult<Option<(i32, usize)>> {
        if !self.p.st[rel].is_join() {
            return Ok(None);
        }
        let kept = info(self.p, rel)?;
        if !usize::try_from(var.varno).is_ok_and(|n| kept.lower_subquery_rels.contains(n)) {
            return Ok(None);
        }
        let sides = kept.sides()?;
        let is_outer = is_column_of(var, &self.p.st[sides.outer].relids);
        let (side, is_subquery) = if is_outer {
            (sides.outer, sides.subquery.0)
        } else {
            (sides.inner, sides.subquery.1)
        };
        if !is_subquery {
            return self.subquery_column(var, side);
        }
        let same = |e: &Node| matches!(e, Node::Var(v) if v.varno == var.varno && v.varattno == var.varattno);
        let at = self.p.st[side].reltarget.exprs.iter().position(same);
        let at =
            at.ok_or_else(|| SqlError::internal("unexpected expression in subquery output"))?;
        Ok(Some((info(self.p, side)?.relation_index, at + 1)))
    }

    /// `deparseParam`: a value of this side. When the statement is only for its cost to be asked, it is something the planner
    /// there takes as a constant it does not know.
    fn param(&mut self, node: &Node, type_oid: Oid, modifier: i32) -> SqlResult<()> {
        let name = self.type_name(type_oid, modifier)?;
        let Some(params) = &mut self.params else {
            self.put(&format!("((SELECT null::{name})::{name})"));
            return Ok(());
        };
        let at = params.iter().position(|known| known == node).unwrap_or_else(|| {
            params.push(node.clone());
            params.len() - 1
        });
        // The type goes with its name: its identifier can be another one there.
        self.put(&format!("${}::{name}", at + 1));
        Ok(())
    }

    /// `deparseConst`.
    pub(super) fn constant(&mut self, c: &Const, label: Label) -> SqlResult<()> {
        let Some(value) = &c.constvalue else {
            self.put("NULL");
            if label == Label::NotOnText {
                return Ok(());
            }
            return self.cast(c.consttype, c.consttypmod);
        };
        let mut output = Io::new(self.p.s, c.consttype, IoKind::Output)?;
        let text = output.write(self.p.s, value)?;
        let text = String::from_utf8_lossy(&text).into_owned();
        let (mut has_fraction, mut is_text) = (false, false);
        match c.consttype {
            pg_type::INT2OID
            | pg_type::INT4OID
            | pg_type::INT8OID
            | pg_type::OIDOID
            | pg_type::FLOAT4OID
            | pg_type::FLOAT8OID
            | pg_type::NUMERICOID => {
                let is_number = |b: u8| b.is_ascii_digit() || b"+-eE.".contains(&b);
                if !text.bytes().all(is_number) {
                    self.put(&format!("'{text}'"));
                } else if text.starts_with(['+', '-']) {
                    self.put(&format!("({text})"));
                } else {
                    self.put(&text);
                }
                has_fraction = text.bytes().all(is_number) && text.contains(['e', 'E', '.']);
            }
            pg_type::BITOID | pg_type::VARBITOID => self.put(&format!("B'{text}'")),
            pg_type::BOOLOID => self.put(if text == "t" { "true" } else { "false" }),
            _ => {
                self.put(&quote_literal(&text));
                is_text = true;
            }
        }
        let needs = match c.consttype {
            pg_type::BOOLOID | pg_type::INT4OID | pg_type::UNKNOWNOID => false,
            pg_type::NUMERICOID => !has_fraction || c.consttypmod >= 0,
            _ => label != Label::NotOnText || !is_text,
        };
        if needs || label == Label::Always {
            return self.cast(c.consttype, c.consttypmod);
        }
        Ok(())
    }

    fn subscript(&mut self, r: &SubscriptingRef) -> SqlResult<()> {
        self.put("(");
        let of = need(&r.refexpr)?;
        // After a cast, the brackets would be part of the name of the type.
        if matches!(of, Node::Var(_)) {
            self.expr(of)?;
        } else {
            self.put("(");
            self.expr(of)?;
            self.put(")");
        }
        for (i, upper) in r.refupperindexpr.iter().enumerate() {
            self.put("[");
            if let Some(lower) = r.reflowerindexpr.get(i) {
                self.expr(lower)?;
                self.put(":");
            }
            self.expr(upper)?;
            self.put("]");
        }
        self.put(")");
        Ok(())
    }

    fn function(&mut self, e: &FuncExpr) -> SqlResult<()> {
        let first = || e.args.first().ok_or_else(missing);
        match e.funcformat {
            CoercionForm::CoerceImplicitCast => return self.expr(first()?),
            CoercionForm::CoerceExplicitCast => {
                self.expr(first()?)?;
                return self.cast(e.funcresulttype, length_of_cast(e));
            }
            _ => {}
        }
        self.function_name(e.funcid)?;
        self.put("(");
        let last = e.args.len().saturating_sub(1);
        self.list(e.args.iter().enumerate(), |d, (i, arg)| {
            if e.funcvariadic && i == last {
                d.put("VARIADIC ");
            }
            d.expr(arg)
        })?;
        self.put(")");
        Ok(())
    }

    fn schema_name(&mut self, schema: Oid) -> SqlResult<String> {
        let name = get_namespace_name(self.p.s, schema)?.ok_or_else(|| {
            SqlError::internal(format!("cache lookup failed for schema {schema}"))
        })?;
        Ok(quote_identifier(self.p.s, &name))
    }

    /// `appendFunctionName`.
    fn function_name(&mut self, function: Oid) -> SqlResult<()> {
        let row = self.p.s.need(CacheId::Procoid, &[function.into()])?;
        let schema = row.oid(pg_proc::PRONAMESPACE)?;
        if schema != PG_CATALOG_NAMESPACE {
            let schema = self.schema_name(schema)?;
            self.put(&format!("{schema}."));
        }
        let name = quote_identifier(self.p.s, row.str(pg_proc::PRONAME)?);
        self.put(&name);
        Ok(())
    }

    fn operator_row(&mut self, operator: Oid) -> SqlResult<Rc<Row>> {
        self.p.s.need(CacheId::Operoid, &[operator.into()])
    }

    /// `deparseOperatorName`.
    fn operator_name(&mut self, row: &Row) -> SqlResult<()> {
        let (schema, name) =
            (row.oid(pg_operator::OPRNAMESPACE)?, row.str(pg_operator::OPRNAME)?.to_owned());
        if schema == PG_CATALOG_NAMESPACE {
            self.put(&name);
            return Ok(());
        }
        let schema = self.schema_name(schema)?;
        self.put(&format!("OPERATOR({schema}.{name})"));
        Ok(())
    }

    /// Whether an expression is written as only the name of a column of the other server.
    fn is_plain_column(&self, node: &Node) -> bool {
        let node = match node {
            Node::RelabelType(r) if r.relabelformat == CoercionForm::CoerceImplicitCast => {
                r.arg.as_ref().unwrap_or(node)
            }
            _ => node,
        };
        matches!(node, Node::Var(v) if is_column_of(v, &self.p.st[self.scan].relids))
    }

    /// A side of an operator. A constant compared with a column goes without its type, so that the other server gives it the
    /// one the column has there, which can be another one.
    fn operand(&mut self, node: &Node, other: Option<&Node>) -> SqlResult<()> {
        if let (Node::Const(c), Some(other)) = (node, other)
            && self.is_plain_column(other)
        {
            return self.constant(c, Label::NotOnText);
        }
        self.expr(node)
    }

    fn operator(&mut self, e: &OpExpr) -> SqlResult<()> {
        let row = self.operator_row(e.opno)?;
        self.put("(");
        match &e.args[..] {
            [right] => {
                self.operator_name(&row)?;
                self.put(" ");
                self.expr(right)?;
            }
            [left, right] => {
                let is_same = expr_type(self.p.s, left)? == expr_type(self.p.s, right)?;
                self.operand(left, is_same.then_some(right))?;
                self.put(" ");
                self.operator_name(&row)?;
                self.put(" ");
                // Of two constants only the first one could go without its type.
                let is_first = matches!(left, Node::Const(_));
                self.operand(right, (is_same && !is_first).then_some(left))?;
            }
            _ => return Err(missing()),
        }
        self.put(")");
        Ok(())
    }

    fn array_operator(&mut self, e: &ScalarArrayOpExpr) -> SqlResult<()> {
        let [left, right] = &e.args[..] else { return Err(missing()) };
        let row = self.operator_row(e.opno)?;
        self.put("(");
        self.expr(left)?;
        self.put(" ");
        self.operator_name(&row)?;
        self.put(if e.use_or { " ANY (" } else { " ALL (" });
        self.expr(right)?;
        self.put("))");
        Ok(())
    }

    fn logic(&mut self, kind: BoolExprType, args: &[Node]) -> SqlResult<()> {
        let between = match kind {
            BoolExprType::NotExpr => {
                self.put("(NOT ");
                self.expr(args.first().ok_or_else(missing)?)?;
                self.put(")");
                return Ok(());
            }
            BoolExprType::AndExpr => " AND ",
            BoolExprType::OrExpr => " OR ",
        };
        self.put("(");
        for (i, arg) in args.iter().enumerate() {
            if i > 0 {
                self.put(between);
            }
            self.expr(arg)?;
        }
        self.put(")");
        Ok(())
    }

    fn null_test(&mut self, n: &NullTest) -> SqlResult<()> {
        let arg = need(&n.arg)?;
        self.put("(");
        self.expr(arg)?;
        // `IS NULL` of a row looks at each of its columns.
        let of = expr_type(self.p.s, arg)?;
        let is_plain = n.argisrow || !type_is_rowtype(self.p.s, of)?;
        self.put(match (is_plain, n.nulltesttype == NullTestType::IsNull) {
            (true, true) => " IS NULL)",
            (true, false) => " IS NOT NULL)",
            (false, true) => " IS NOT DISTINCT FROM NULL)",
            (false, false) => " IS DISTINCT FROM NULL)",
        });
        Ok(())
    }

    fn case(&mut self, e: &CaseExpr) -> SqlResult<()> {
        self.put("(CASE");
        if let Some(arg) = &e.arg {
            self.put(" ");
            self.expr(arg)?;
        }
        for when in &e.args {
            let Node::CaseWhen(when) = when else { return Err(missing()) };
            self.put(" WHEN ");
            match (need(&when.expr)?, &e.arg) {
                (condition, None) => self.expr(condition)?,
                // Only what the argument is compared with.
                (Node::OpExpr(e), Some(_)) => self.expr(e.args.get(1).ok_or_else(missing)?)?,
                _ => return Err(missing()),
            }
            self.put(" THEN ");
            self.expr(need(&when.result)?)?;
        }
        if let Some(other) = &e.defresult {
            self.put(" ELSE ");
            self.expr(other)?;
        }
        self.put(" END)");
        Ok(())
    }

    fn aggregate(&mut self, e: &Aggref) -> SqlResult<()> {
        self.function_name(e.aggfnoid)?;
        self.put(if e.aggdistinct.is_empty() { "(" } else { "(DISTINCT " });
        if e.aggkind == pg_aggregate::AGGKIND_NORMAL {
            if e.aggstar {
                self.put("*");
            }
            let last = e.args.len().saturating_sub(1);
            let args = e.args.iter().enumerate();
            let args = args.filter_map(|(i, a)| Some((i, entry(a)?))).filter(|(_, a)| !a.resjunk);
            self.list(args, |d, (i, arg)| {
                if e.aggvariadic && i == last {
                    d.put("VARIADIC ");
                }
                d.expr(need(&arg.expr)?)
            })?;
            if !e.aggorder.is_empty() {
                self.put(" ORDER BY ");
                self.aggregate_order(e)?;
            }
        } else {
            self.exprs(&e.aggdirectargs)?;
            self.put(") WITHIN GROUP (ORDER BY ");
            self.aggregate_order(e)?;
        }
        if let Some(filter) = &e.aggfilter {
            self.put(") FILTER (WHERE ");
            self.expr(filter)?;
        }
        self.put(")");
        Ok(())
    }

    /// `appendAggOrderBy`.
    fn aggregate_order(&mut self, e: &Aggref) -> SqlResult<()> {
        self.list(&e.aggorder, |d, clause| {
            let Node::SortGroupClause(clause) = clause else { return Err(missing()) };
            let SortGroupClause { tle_sort_group_ref, sortop, nulls_first, .. } = **clause;
            let sorted = sorted_by(tle_sort_group_ref, &e.args)?;
            d.sorted(sorted)?;
            let of = expr_type(d.p.s, sorted)?;
            d.order(sortop, of, nulls_first)
        })
    }

    /// `deparseSortGroupClause` of what is not a number of column.
    fn sorted(&mut self, node: &Node) -> SqlResult<()> {
        match node {
            // Without its type it would be the number of a column.
            Node::Const(c) => self.constant(c, Label::Always),
            Node::Var(v) => self.var(v),
            node => {
                self.put("(");
                self.expr(node)?;
                self.put(")");
                Ok(())
            }
        }
    }

    /// `appendOrderBySuffix`.
    pub(super) fn order(&mut self, operator: Oid, of: Oid, nulls_first: bool) -> SqlResult<()> {
        let ops = type_ops(self.p.s, of)?;
        if operator == ops.lt {
            self.put(" ASC");
        } else if operator == ops.gt {
            self.put(" DESC");
        } else {
            self.put(" USING ");
            let row = self.operator_row(operator)?;
            self.operator_name(&row)?;
        }
        self.put(if nulls_first { " NULLS FIRST" } else { " NULLS LAST" });
        Ok(())
    }
}

/// `exprIsLengthCoercion`: the modifier that a cast gives to its type, -1 when it gives none.
fn length_of_cast(e: &FuncExpr) -> i32 {
    let (2..=3, Some(Node::Const(c))) = (e.args.len(), e.args.get(1)) else { return -1 };
    let value = c.constvalue.as_ref().filter(|_| c.consttype == pg_type::INT4OID);
    value.and_then(|v| v.as_i32().ok()).unwrap_or(-1)
}
