//! Translated from get_rule_expr and what it calls in utils/adt/ruleutils.c of the reference (see NOTICE): the text of an
//! expression.

use teseladb_rel_catalog::lsyscache::{
    format_type, format_type_be, get_attname, get_base_element_type, get_opclass_input_type,
    get_typ_typrelid, type_is_rowtype,
};
use teseladb_rel_catalog::typcache::rowtype_desc;
use teseladb_rel_core::ids::pg_type::RECORDOID;
use teseladb_rel_core::quote::quote_identifier;
use teseladb_rel_core::{Oid, SqlResult};
use teseladb_rel_nodes::typing::{describe, expr_type};
use teseladb_rel_nodes::{
    BoolExpr, BoolExprType, BoolTestType, CaseExpr, CoercionForm, CurrentOfExpr, InferenceElem,
    MinMaxOp, Node, NullTest, NullTestType, RowCompareExpr, RowExpr, SQLValueFunction,
    SQLValueFunctionOp as Value, ScalarArrayOpExpr, SubLink, SubLinkType, SubPlan, SubscriptingRef,
};

use super::param::title;
use super::simple::is_simple;
use super::writer::{INDENT_VAR, Writer, internal, nth, part};
use crate::analyze::build::strip_implicit_coercions;

const IMPLICIT: CoercionForm = CoercionForm::CoerceImplicitCast;

pub(super) fn oid_of(node: &Node) -> SqlResult<Oid> {
    match node {
        Node::OidItem(oid) => Ok(*oid),
        other => internal(format!("unrecognized node type: {}", other.tag())),
    }
}

impl<'q> Writer<'q, '_> {
    /// `::` and a type.
    pub fn type_label(&mut self, oid: Oid, modifier: i32) -> SqlResult<()> {
        let name = format_type(self.s, oid, Some(modifier), false)?;
        self.put("::");
        self.put(&name);
        Ok(())
    }

    pub fn quoted(&mut self, name: &str) {
        let quoted = quote_identifier(self.s, name);
        self.put(&quoted);
    }

    pub fn collate(&mut self, collation: Oid) -> SqlResult<()> {
        let name = self.collation_name(collation)?;
        self.put(" COLLATE ");
        self.put(&name);
        Ok(())
    }

    /// A part that can be missing.
    pub fn maybe(&mut self, node: &'q Option<Node>, implicit: bool) -> SqlResult<()> {
        match node {
            Some(node) => self.expr(node, implicit),
            None => Ok(()),
        }
    }

    pub fn list(&mut self, nodes: &'q [Node], implicit: bool) -> SqlResult<()> {
        for (place, node) in nodes.iter().enumerate() {
            if place > 0 {
                self.put(", ");
            }
            self.expr(node, implicit)?;
        }
        Ok(())
    }

    /// `get_rule_expr_toplevel`: something alone in a list, where a whole row has to say that it is one value.
    pub fn alone(&mut self, node: &'q Node, implicit: bool) -> SqlResult<()> {
        match node {
            Node::Var(var) => self.variable(var, 0, true).map(|_| ()),
            node => self.expr(node, implicit),
        }
    }

    pub fn list_alone(&mut self, nodes: &'q [Node], implicit: bool) -> SqlResult<()> {
        for (place, node) in nodes.iter().enumerate() {
            if place > 0 {
                self.put(", ");
            }
            self.alone(node, implicit)?;
        }
        Ok(())
    }

    /// `get_rule_expr_paren`: a part of `parent`, between parentheses if they are needed and the rest has none.
    pub fn inner(&mut self, node: &'q Node, implicit: bool, parent: &'q Node) -> SqlResult<()> {
        let flags = self.at.flags;
        let needed = flags.paren && !is_simple(self, node, parent, flags)?;
        if needed {
            self.put("(");
        }
        self.expr(node, implicit)?;
        if needed {
            self.put(")");
        }
        Ok(())
    }

    /// An expression with parentheses around, unless only the needed ones are written.
    fn guarded(&mut self, write: impl FnOnce(&mut Self) -> SqlResult<()>) -> SqlResult<()> {
        self.open();
        write(self)?;
        self.close();
        Ok(())
    }

    fn call(&mut self, name: &str, args: &'q [Node]) -> SqlResult<()> {
        self.put(name);
        self.put("(");
        self.list(args, true)?;
        self.put(")");
        Ok(())
    }

    /// A conversion, which is only written when it was or when the implicit ones are asked for.
    fn conversion(
        &mut self,
        node: &'q Node,
        (arg, form): (&'q Option<Node>, CoercionForm),
        (oid, modifier): (Oid, i32),
        implicit: bool,
    ) -> SqlResult<()> {
        let arg = part(arg)?;
        if form == IMPLICIT && !implicit {
            return self.inner(arg, false, node);
        }
        self.coercion(arg, oid, modifier, node)
    }

    /// `get_rule_expr`: with `implicit` it writes the outermost conversion even when nobody wrote it.
    pub fn expr(&mut self, node: &'q Node, implicit: bool) -> SqlResult<()> {
        self.s.check()?;
        self.s.check_stack()?;
        match node {
            Node::Var(var) => self.variable(var, 0, false).map(|_| ()),
            Node::Const(value) => self.constant(value, 0),
            Node::Param(param) => self.param(param),
            Node::Aggref(call) => self.aggregate(call, call),
            Node::GroupingFunc(call) => self.call("GROUPING", &call.args),
            Node::WindowFunc(call) => self.window_call(call, None),
            Node::MergeSupportFunc(_) => {
                self.put("MERGE_ACTION()");
                Ok(())
            }
            Node::SubscriptingRef(of) => self.subscripting(node, of, implicit),
            Node::FuncExpr(call) => self.function(node, call, implicit),
            Node::NamedArgExpr(arg) => {
                self.quoted(arg.name.as_deref().unwrap_or_default());
                self.put(" => ");
                self.maybe(&arg.arg, implicit)
            }
            Node::OpExpr(op) => self.operator(node, op.opno, &op.args),
            Node::DistinctExpr(op) => self.guarded(|w| {
                w.inner(nth(&op.args, 0)?, true, node)?;
                w.put(" IS DISTINCT FROM ");
                w.inner(nth(&op.args, 1)?, true, node)
            }),
            Node::NullIfExpr(op) => self.call("NULLIF", &op.args),
            Node::ScalarArrayOpExpr(op) => self.guarded(|w| w.array_operator(node, op)),
            Node::BoolExpr(of) => self.boolean(node, of),
            Node::SubLink(link) => self.sublink(node, link),
            Node::SubPlan(sub) => self.subplan(node, sub, implicit),
            Node::AlternativeSubPlan(all) => {
                self.put("(alternatives: ");
                for (place, sub) in all.subplans.iter().enumerate() {
                    let Node::SubPlan(sub) = sub else {
                        return internal(format!("unrecognized node type: {}", sub.tag()));
                    };
                    if place > 0 {
                        self.put(" or ");
                    }
                    self.put(&title(sub));
                }
                self.put(")");
                Ok(())
            }
            Node::FieldSelect(select) => {
                let arg = part(&select.arg)?;
                let bare = matches!(arg, Node::SubscriptingRef(_) | Node::FieldSelect(_));
                self.put(if bare { "" } else { "(" });
                self.expr(arg, true)?;
                self.put(if bare { "" } else { ")" });
                let name = self.field_name(arg, select.fieldnum, 0)?;
                self.put(".");
                self.quoted(&name);
                Ok(())
            }
            Node::FieldStore(store) => {
                // There is no syntax for it: the new values, which is what matters in an `EXPLAIN`.
                let bare = store.newvals.len() == 1;
                self.put(if bare { "" } else { "ROW(" });
                self.list(&store.newvals, implicit)?;
                self.put(if bare { "" } else { ")" });
                Ok(())
            }
            Node::RelabelType(c) => {
                let to = (c.resulttype, c.resulttypmod);
                self.conversion(node, (&c.arg, c.relabelformat), to, implicit)
            }
            Node::CoerceViaIO(c) => {
                self.conversion(node, (&c.arg, c.coerceformat), (c.resulttype, -1), implicit)
            }
            Node::ArrayCoerceExpr(c) => {
                let to = (c.resulttype, c.resulttypmod);
                self.conversion(node, (&c.arg, c.coerceformat), to, implicit)
            }
            Node::ConvertRowtypeExpr(c) => {
                self.conversion(node, (&c.arg, c.convertformat), (c.resulttype, -1), implicit)
            }
            Node::CoerceToDomain(c) if c.coercionformat == IMPLICIT && !implicit => {
                self.maybe(&c.arg, false)
            }
            Node::CoerceToDomain(c) => {
                self.coercion(part(&c.arg)?, c.resulttype, c.resulttypmod, node)
            }
            Node::CollateExpr(c) => self.guarded(|w| {
                w.inner(part(&c.arg)?, implicit, node)?;
                w.collate(c.coll_oid)
            }),
            Node::CaseExpr(case) => self.case(case),
            Node::CaseTestExpr(_) => {
                self.put("CASE_TEST_EXPR");
                Ok(())
            }
            Node::ArrayExpr(array) => {
                self.put("ARRAY[");
                self.list(&array.elements, true)?;
                self.put("]");
                if array.elements.is_empty() {
                    self.type_label(array.array_typeid, -1)?;
                }
                Ok(())
            }
            Node::RowExpr(row) => self.row(row),
            Node::RowCompareExpr(compare) => self.row_comparison(compare),
            Node::CoalesceExpr(of) => self.call("COALESCE", &of.args),
            Node::MinMaxExpr(of) => {
                let name = if of.op == MinMaxOp::IsGreatest { "GREATEST" } else { "LEAST" };
                self.call(name, &of.args)
            }
            Node::SQLValueFunction(value) => {
                self.value_function(value);
                Ok(())
            }
            Node::XmlExpr(xml) => self.xml(node, xml),
            Node::NullTest(test) => self.guarded(|w| w.null_test(node, test)),
            Node::BooleanTest(test) => self.guarded(|w| {
                w.inner(part(&test.arg)?, false, node)?;
                w.put(match test.booltesttype {
                    BoolTestType::IsTrue => " IS TRUE",
                    BoolTestType::IsNotTrue => " IS NOT TRUE",
                    BoolTestType::IsFalse => " IS FALSE",
                    BoolTestType::IsNotFalse => " IS NOT FALSE",
                    BoolTestType::IsUnknown => " IS UNKNOWN",
                    BoolTestType::IsNotUnknown => " IS NOT UNKNOWN",
                });
                Ok(())
            }),
            Node::CoerceToDomainValue(_) => {
                self.put("VALUE");
                Ok(())
            }
            Node::SetToDefault(_) => {
                self.put("DEFAULT");
                Ok(())
            }
            Node::CurrentOfExpr(of) => {
                self.current_of(of);
                Ok(())
            }
            Node::NextValueExpr(next) => {
                let name = self.relation_name(next.seqid, false)?;
                self.put("nextval(");
                self.literal(&name);
                self.put(")");
                Ok(())
            }
            Node::InferenceElem(element) => self.inference(element),
            Node::ReturningExpr(of) => self.maybe(&of.retexpr, implicit),
            Node::PartitionBoundSpec(spec) => self.partition_bound(spec),
            Node::JsonValueExpr(value) => {
                self.maybe(&value.raw_expr, false)?;
                self.json_format(value.format.as_deref());
                Ok(())
            }
            Node::JsonConstructorExpr(of) => self.json_constructor(of),
            Node::JsonIsPredicate(is) => self.guarded(|w| w.is_json(node, is)),
            Node::JsonExpr(of) => self.json_expr(of, implicit),
            Node::List(nodes) => self.list(nodes, implicit),
            Node::TableFunc(of) => self.table_function(of, implicit),
            Node::Null => Ok(()),
            other => internal(format!("unrecognized node type: {}", other.tag())),
        }
    }

    fn subscripting(
        &mut self,
        node: &'q Node,
        of: &'q SubscriptingRef,
        implicit: bool,
    ) -> SqlResult<()> {
        let container = part(&of.refexpr)?;
        if matches!(container, Node::CaseTestExpr(_)) {
            // One of several assignments to the same column: only what is assigned.
            return self.maybe(&of.refassgnexpr, implicit);
        }
        let bare = matches!(container, Node::Var(_) | Node::FieldSelect(_));
        self.put(if bare { "" } else { "(" });
        self.expr(container, implicit)?;
        self.put(if bare { "" } else { ")" });
        if of.refassgnexpr.is_none() {
            return self.subscripts(of);
        }
        let assigned = self.indirection(node)?;
        self.put(" := ");
        self.expr(assigned, implicit)
    }

    /// `printSubscripts`.
    fn subscripts(&mut self, of: &'q SubscriptingRef) -> SqlResult<()> {
        for (place, upper) in of.refupperindexpr.iter().enumerate() {
            self.put("[");
            // The lower bound, if there are, and what is missing of `[a:b]` writes nothing.
            if let Some(lower) = of.reflowerindexpr.get(place) {
                self.expr(lower, false)?;
                self.put(":");
            }
            self.expr(upper, false)?;
            self.put("]");
        }
        Ok(())
    }

    /// `processIndirection`: the fields and the subscripts of what is assigned, and what it is.
    pub fn indirection(&mut self, mut node: &'q Node) -> SqlResult<&'q Node> {
        // The conversion to a domain that is just over the value.
        let mut domain = None;
        loop {
            node = match node {
                Node::FieldStore(store) => {
                    let table = get_typ_typrelid(self.s, store.resulttype)?;
                    if !table.is_valid() {
                        let name = format_type_be(self.s, store.resulttype)?;
                        return internal(format!(
                            "argument type {name} of FieldStore is not a tuple type"
                        ));
                    }
                    let Node::IntItem(number) = nth(&store.fieldnums, 0)? else {
                        return internal("a field is not a number");
                    };
                    let number = i16::try_from(*number).unwrap_or(0);
                    let name = get_attname(self.s, table, number, false)?.unwrap_or_default();
                    self.put(".");
                    self.quoted(&name);
                    nth(&store.newvals, 0)?
                }
                Node::SubscriptingRef(of) => {
                    let Some(assigned) = &of.refassgnexpr else { break };
                    self.subscripts(of)?;
                    assigned
                }
                Node::CoerceToDomain(c) => {
                    domain = Some((node, &c.arg));
                    if c.coercionformat != IMPLICIT {
                        break;
                    }
                    part(&c.arg)?
                }
                _ => break,
            };
        }
        match domain {
            Some((over, Some(arg))) if std::ptr::eq(arg, node) => Ok(over),
            _ => Ok(node),
        }
    }

    fn array_operator(&mut self, node: &'q Node, op: &'q ScalarArrayOpExpr) -> SqlResult<()> {
        let (left, right) = (nth(&op.args, 0)?, nth(&op.args, 1)?);
        self.inner(left, true, node)?;
        let of = (expr_type(self.s, left)?, expr_type(self.s, right)?);
        let element = get_base_element_type(self.s, of.1)?;
        let name = self.operator_name(op.opno, of.0, element)?;
        self.put(&format!(" {name} {} (", if op.use_or { "ANY" } else { "ALL" }));
        self.inner(right, true, node)?;
        // Without a conversion it would be taken for `= ANY (subquery)`.
        let is_query = |l: &SubLink| l.sub_link_type == SubLinkType::ExprSublink;
        if matches!(right, Node::SubLink(link) if is_query(link)) {
            let is = describe(self.s, right)?;
            self.type_label(is.oid, is.modifier)?;
        }
        self.put(")");
        Ok(())
    }

    fn boolean(&mut self, node: &'q Node, of: &'q BoolExpr) -> SqlResult<()> {
        self.guarded(|w| {
            let word = match of.boolop {
                BoolExprType::AndExpr => " AND ",
                BoolExprType::OrExpr => " OR ",
                BoolExprType::NotExpr => {
                    w.put("NOT ");
                    return w.inner(nth(&of.args, 0)?, false, node);
                }
            };
            for (place, arg) in of.args.iter().enumerate() {
                if place > 0 {
                    w.put(word);
                }
                w.inner(arg, false, node)?;
            }
            Ok(())
        })
    }

    /// A subquery that is already a plan: `EXPLAIN` shows the plan apart.
    fn subplan(&mut self, node: &'q Node, sub: &'q SubPlan, implicit: bool) -> SqlResult<()> {
        self.put(match sub.sub_link_type {
            SubLinkType::ExistsSublink => "EXISTS(",
            SubLinkType::AllSublink => "(ALL ",
            SubLinkType::AnySublink => "(ANY ",
            SubLinkType::RowcompareSublink | SubLinkType::ExprSublink => "(",
            SubLinkType::MultiexprSublink => "(rescan ",
            SubLinkType::ArraySublink => "ARRAY(",
            SubLinkType::CteSublink => "CTE(",
        });
        match &sub.testexpr {
            Some(test) => {
                // Its parameters are the columns of the subquery.
                let mut space = (*self.here()?).clone();
                if let Some(place) = &mut space.place {
                    let mut ancestors = place.ancestors.to_vec();
                    ancestors.push(node);
                    place.ancestors = std::rc::Rc::new(ancestors);
                }
                self.with_space(0, space, |w| w.expr(test, implicit))?;
            }
            None => self.put(&title(sub)),
        }
        self.put(")");
        Ok(())
    }

    fn case(&mut self, case: &'q CaseExpr) -> SqlResult<()> {
        self.keyword("CASE", 0, INDENT_VAR, 0);
        if let Some(arg) = &case.arg {
            self.put(" ");
            self.expr(arg, true)?;
        }
        let space = |w: &mut Self| {
            if !w.at.flags.indent {
                w.put(" ");
            }
        };
        for when in &case.args {
            let Node::CaseWhen(when) = when else {
                return internal(format!("unrecognized node type: {}", when.tag()));
            };
            let mut test = part(&when.expr)?;
            if case.arg.is_some() {
                // What was written is only the right side of `CaseTestExpr = value`.
                if let Node::OpExpr(op) = test
                    && let [left, right] = &op.args[..]
                    && matches!(strip_implicit_coercions(left), Node::CaseTestExpr(_))
                {
                    test = right;
                }
            }
            space(self);
            self.keyword("WHEN ", 0, 0, 0);
            self.expr(test, false)?;
            self.put(" THEN ");
            self.maybe(&when.result, true)?;
        }
        space(self);
        self.keyword("ELSE ", 0, 0, 0);
        self.maybe(&case.defresult, true)?;
        space(self);
        self.keyword("END", -INDENT_VAR, 0, 0);
        Ok(())
    }

    fn row(&mut self, row: &'q RowExpr) -> SqlResult<()> {
        let desc = match row.row_typeid {
            RECORDOID => None,
            oid => Some(rowtype_desc(self.s, oid, -1)?),
        };
        let dropped = |place: usize| {
            let columns = desc.as_ref().map_or(&[][..], |desc| &desc.attributes);
            columns.get(place).is_some_and(|a| a.dropped)
        };
        let count = desc.as_ref().map_or(0, |desc| desc.attributes.len()).max(row.args.len());
        self.put("ROW(");
        let mut separator = "";
        for place in (0..count).filter(|place| !dropped(*place)) {
            self.put(separator);
            separator = ", ";
            match row.args.get(place) {
                // Always `ROW(…)`: with one column, the parentheses alone are nothing.
                Some(arg) => self.alone(arg, true)?,
                // A column added to the type after the row was written.
                None => self.put("NULL"),
            }
        }
        self.put(")");
        if row.row_format == CoercionForm::CoerceExplicitCast {
            self.type_label(row.row_typeid, -1)?;
        }
        Ok(())
    }

    fn row_comparison(&mut self, compare: &'q RowCompareExpr) -> SqlResult<()> {
        self.put("(ROW(");
        self.list_alone(&compare.largs, true)?;
        let name = self.row_operator(compare)?;
        self.put(&format!(") {name} ROW("));
        self.list_alone(&compare.rargs, true)?;
        self.put("))");
        Ok(())
    }

    /// The operator of a comparison of rows, taken from the first columns.
    pub fn row_operator(&mut self, compare: &RowCompareExpr) -> SqlResult<String> {
        let left = expr_type(self.s, nth(&compare.largs, 0)?)?;
        let right = expr_type(self.s, nth(&compare.rargs, 0)?)?;
        self.operator_name(oid_of(nth(&compare.opnos, 0)?)?, left, right)
    }

    fn value_function(&mut self, value: &SQLValueFunction) {
        let (name, sized) = match value.op {
            Value::SvfopCurrentDate => ("CURRENT_DATE", false),
            Value::SvfopCurrentTime => ("CURRENT_TIME", false),
            Value::SvfopCurrentTimeN => ("CURRENT_TIME", true),
            Value::SvfopCurrentTimestamp => ("CURRENT_TIMESTAMP", false),
            Value::SvfopCurrentTimestampN => ("CURRENT_TIMESTAMP", true),
            Value::SvfopLocaltime => ("LOCALTIME", false),
            Value::SvfopLocaltimeN => ("LOCALTIME", true),
            Value::SvfopLocaltimestamp => ("LOCALTIMESTAMP", false),
            Value::SvfopLocaltimestampN => ("LOCALTIMESTAMP", true),
            Value::SvfopCurrentRole => ("CURRENT_ROLE", false),
            Value::SvfopCurrentUser => ("CURRENT_USER", false),
            Value::SvfopUser => ("USER", false),
            Value::SvfopSessionUser => ("SESSION_USER", false),
            Value::SvfopCurrentCatalog => ("CURRENT_CATALOG", false),
            Value::SvfopCurrentSchema => ("CURRENT_SCHEMA", false),
        };
        self.put(name);
        if sized {
            self.put(&format!("({})", value.typmod));
        }
    }

    fn null_test(&mut self, node: &'q Node, test: &'q NullTest) -> SqlResult<()> {
        let arg = part(&test.arg)?;
        self.inner(arg, true, node)?;
        // For a row `IS NULL` would look at its columns.
        let whole = !test.argisrow && {
            let of = expr_type(self.s, arg)?;
            type_is_rowtype(self.s, of)?
        };
        self.put(match (test.nulltesttype, whole) {
            (NullTestType::IsNull, false) => " IS NULL",
            (NullTestType::IsNotNull, false) => " IS NOT NULL",
            (NullTestType::IsNull, true) => " IS NOT DISTINCT FROM NULL",
            (NullTestType::IsNotNull, true) => " IS DISTINCT FROM NULL",
        });
        Ok(())
    }

    fn current_of(&mut self, of: &CurrentOfExpr) {
        self.put("CURRENT OF ");
        match &of.cursor_name {
            Some(name) => self.quoted(name),
            None => self.put(&format!("${}", of.cursor_param)),
        }
    }

    fn inference(&mut self, element: &'q InferenceElem) -> SqlResult<()> {
        let expr = part(&element.expr)?;
        // Here a column cannot go with its table.
        let before = std::mem::replace(&mut self.at.prefix, false);
        let bare = match expr {
            Node::Var(_) => true,
            Node::FuncExpr(call) => call.funcformat == CoercionForm::CoerceExplicitCall,
            _ => false,
        };
        self.put(if bare { "" } else { "(" });
        self.expr(expr, false)?;
        self.put(if bare { "" } else { ")" });
        self.at.prefix = before;
        if element.infercollid.is_valid() {
            self.collate(element.infercollid)?;
        }
        if element.inferopclass.is_valid() {
            let of = get_opclass_input_type(self.s, element.inferopclass)?;
            self.opclass(element.inferopclass, of)?;
        }
        Ok(())
    }

    /// `get_sublink_expr`: a subquery.
    fn sublink(&mut self, node: &'q Node, link: &'q SubLink) -> SqlResult<()> {
        let is_array = link.sub_link_type == SubLinkType::ArraySublink;
        self.put(if is_array { "ARRAY(" } else { "(" });
        let mut operator = String::new();
        match &link.testexpr {
            None => {}
            Some(Node::OpExpr(op)) => {
                self.inner(nth(&op.args, 0)?, true, node)?;
                operator = self.name_of_comparison(op.opno, &op.args)?;
            }
            Some(Node::BoolExpr(of)) => {
                self.put("(");
                for (place, column) in of.args.iter().enumerate() {
                    let Node::OpExpr(op) = column else {
                        return internal(format!("unrecognized node type: {}", column.tag()));
                    };
                    if place > 0 {
                        self.put(", ");
                    } else {
                        operator = self.name_of_comparison(op.opno, &op.args)?;
                    }
                    self.expr(nth(&op.args, 0)?, true)?;
                }
                self.put(")");
            }
            Some(Node::RowCompareExpr(compare)) => {
                self.put("(");
                self.list(&compare.largs, true)?;
                operator = self.row_operator(compare)?;
                self.put(")");
            }
            Some(other) => {
                return internal(format!("unrecognized testexpr type: {}", other.tag()));
            }
        }
        let needed = match link.sub_link_type {
            SubLinkType::ExistsSublink => {
                self.put("EXISTS ");
                true
            }
            SubLinkType::AnySublink if operator == "=" => {
                self.put(" IN ");
                true
            }
            SubLinkType::AnySublink => {
                self.put(&format!(" {operator} ANY "));
                true
            }
            SubLinkType::AllSublink => {
                self.put(&format!(" {operator} ALL "));
                true
            }
            SubLinkType::RowcompareSublink => {
                self.put(&format!(" {operator} "));
                true
            }
            SubLinkType::ExprSublink
            | SubLinkType::MultiexprSublink
            | SubLinkType::ArraySublink => false,
            SubLinkType::CteSublink => return internal("unrecognized sublink type: 7"),
        };
        let Some(Node::Query(query)) = &link.subselect else {
            return internal("a subquery is not analyzed");
        };
        self.put(if needed { "(" } else { "" });
        self.subquery(query, None, false)?;
        self.put(if needed { "))" } else { ")" });
        Ok(())
    }

    fn name_of_comparison(&mut self, operator: Oid, args: &[Node]) -> SqlResult<String> {
        let left = expr_type(self.s, nth(args, 0)?)?;
        let right = expr_type(self.s, nth(args, 1)?)?;
        self.operator_name(operator, left, right)
    }
}
