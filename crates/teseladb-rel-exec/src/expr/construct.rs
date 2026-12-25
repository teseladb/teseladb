//! The steps of the expressions that make a value of many parts: rows, arrays and documents.

use teseladb_rel_core::ids::{pg_proc, pg_type as t};
use teseladb_rel_core::record::{bless, layouts, row_type};
use teseladb_rel_core::subscript::SubscriptCall;
use teseladb_rel_core::{CacheId, Datum, Oid, Session, SqlError, SqlResult, functions, states};
use teseladb_rel_nodes::{
    ArrayCoerceExpr, ArrayExpr, CaseExpr, FieldStore, JsonConstructorType, JsonExprOp, Node,
    RowCompareExpr, RowExpr, SubscriptingRef, XmlExprOp,
};

use super::compile::{Compiler, int_list, oid_list};
use super::subscript::Container;
use super::{Action, Program, Reg, Step, Subscript};
use crate::lookup::{Site, family_compare};
use crate::typing::{describe, expr_type, need, type_name};

impl Compiler<'_> {
    pub(super) fn field_store(
        &mut self,
        s: &mut Session,
        n: &FieldStore,
        out: Reg,
    ) -> SqlResult<()> {
        let desc = row_type(s, n.resulttype, -1)?;
        let first = self.regs(desc.len());
        self.expr(s, need(n.arg.as_ref())?, out)?;
        self.push(Step::FieldDeform { from: out, first, desc: desc.clone() });
        for (value, field) in n.newvals.iter().zip(int_list(&n.fieldnums)?) {
            let Some(attribute) = desc.attribute(field as i16) else {
                return Err(SqlError::internal(format!(
                    "field number {field} is out of range in FieldStore"
                )));
            };
            let given = expr_type(s, value)?;
            if given != attribute.type_oid {
                let (row, has, expects) = (
                    type_name(s, n.resulttype),
                    type_name(s, attribute.type_oid),
                    type_name(s, given),
                );
                return Err(SqlError::new(
                    states::DATATYPE_MISMATCH,
                    format!("attribute {field} of type {row} has wrong type"),
                )
                .detail(format!("Attribute has type {has}, but query expects {expects}.")));
            }
            // The value it replaces is the one under test, for a change of a part of the field.
            let at = first + field as usize - 1;
            let outer = self.case.replace(at);
            let done = self.expr(s, value, at);
            self.case = outer;
            done?;
        }
        let layouts = layouts(s, &desc)?;
        self.push(Step::RowForm { first, desc, layouts, out });
        Ok(())
    }

    /// The steps that write a value as text and read it as another type.
    pub fn io_coerce(&mut self, s: &mut Session, from: Oid, to: Oid, out: Reg) -> SqlResult<()> {
        let output = s.type_info(from)?.io[1];
        let output = Site::new(s, output, Oid::INVALID)?;
        let output = self.site(output);
        let info = s.type_info(to)?;
        // The argument of an input function is the type of the elements, or the type itself without them.
        let parameter = if info.element.is_valid() { info.element } else { to };
        let input = Site::new(s, info.io[0], Oid::INVALID)?;
        let input = self.site(input);
        self.push(Step::IoCoerce { output, input, parameter, soft: self.soft, out });
        Ok(())
    }

    pub(super) fn array_coerce(
        &mut self,
        s: &mut Session,
        n: &ArrayCoerceExpr,
        out: Reg,
    ) -> SqlResult<()> {
        let arg = need(n.arg.as_ref())?;
        self.expr(s, arg, out)?;
        let given = expr_type(s, arg)?;
        let given = super::domain::base_type(s, given)?;
        let from = s.type_info(given)?.element;
        let from = s.type_info(from)?.layout;
        let element = s.type_info(n.resulttype)?.element;
        if !element.is_valid() {
            return Err(SqlError::new(
                states::INVALID_PARAMETER_VALUE,
                "target type is not an array",
            ));
        }
        let map = Program::new(s, self.env, need(n.elemexpr.as_ref())?)?;
        let trivial = matches!(map.steps[..], [Step::CaseValue { .. }]);
        let map = (!trivial).then(|| {
            self.program.machine.programs.push(map);
            self.program.machine.programs.len() - 1
        });
        let to = s.type_info(element)?.layout;
        self.push(Step::ArrayCoerce { from, to, element, map, out });
        Ok(())
    }

    pub(super) fn case_expr(&mut self, s: &mut Session, n: &CaseExpr, out: Reg) -> SqlResult<()> {
        let tested = match &n.arg {
            Some(arg) => {
                let reg = self.reg();
                self.expr(s, arg, reg)?;
                Some(reg)
            }
            None => None,
        };
        let mut jumps = Vec::with_capacity(n.args.len());
        for when in &n.args {
            let Node::CaseWhen(when) = when else {
                return Err(SqlError::internal("a CASE holds something other than WHEN"));
            };
            let outer = std::mem::replace(&mut self.case, tested);
            let done = self.expr(s, need(when.expr.as_ref())?, out);
            self.case = outer;
            done?;
            let next = self.push(Step::JumpIfNotTrue { value: out, to: 0 });
            self.expr(s, need(when.result.as_ref())?, out)?;
            jumps.push(self.push(Step::Jump { to: 0 }));
            self.land(&[next]);
        }
        match &n.defresult {
            Some(value) => self.expr(s, value, out)?,
            None => {
                self.push(Step::Const { value: None, out });
            }
        }
        self.land(&jumps);
        Ok(())
    }

    pub(super) fn array_expr(&mut self, s: &mut Session, n: &ArrayExpr, out: Reg) -> SqlResult<()> {
        let first = self.arguments(s, &n.elements)?;
        let element = n.element_typeid;
        let layout = s.type_info(element)?.layout;
        let (count, nested) = (n.elements.len(), n.multidims);
        self.push(Step::ArrayForm { first, count, element, layout, nested, out });
        Ok(())
    }

    pub(super) fn row_expr(&mut self, s: &mut Session, n: &RowExpr, out: Reg) -> SqlResult<()> {
        let desc = if n.row_typeid == t::RECORDOID {
            let mut attributes = Vec::with_capacity(n.args.len());
            for (i, arg) in n.args.iter().enumerate() {
                let d = describe(s, arg)?;
                let name = n.colnames.get(i).and_then(Node::as_string).unwrap_or("");
                attributes.push(teseladb_rel_core::Attribute::new(
                    name,
                    d.oid,
                    d.modifier,
                    d.collation,
                ));
            }
            bless(s, &teseladb_rel_core::TupleDesc::new(attributes))
        } else {
            row_type(s, n.row_typeid, -1)?
        };
        let first = self.regs(desc.len());
        for (i, (arg, attribute)) in n.args.iter().zip(&desc.attributes).enumerate() {
            if attribute.dropped {
                continue;
            }
            let given = expr_type(s, arg)?;
            if given != attribute.type_oid {
                let (has, wanted) = (type_name(s, given), type_name(s, attribute.type_oid));
                return Err(SqlError::new(
                    states::DATATYPE_MISMATCH,
                    format!("ROW() column has type {has} instead of type {wanted}"),
                ));
            }
            self.expr(s, arg, first + i)?;
        }
        let layouts = layouts(s, &desc)?;
        self.push(Step::RowForm { first, desc, layouts, out });
        Ok(())
    }

    pub(super) fn row_compare(
        &mut self,
        s: &mut Session,
        n: &RowCompareExpr,
        out: Reg,
    ) -> SqlResult<()> {
        let (operators, families) = (oid_list(&n.opnos)?, oid_list(&n.opfamilies)?);
        let collations = oid_list(&n.inputcollids)?;
        let mut steps = Vec::with_capacity(operators.len());
        for (i, (left, right)) in n.largs.iter().zip(&n.rargs).enumerate() {
            let missing = || SqlError::internal("a comparison of rows lacks an operator");
            let operator = *operators.get(i).ok_or_else(missing)?;
            let family = *families.get(i).ok_or_else(missing)?;
            let collation = *collations.get(i).ok_or_else(missing)?;
            let (function, _, left_type, right_type) = family_compare(s, operator, family)?;
            let site = Site::new(s, function, collation)?.typed(
                vec![left_type, right_type],
                t::INT4OID,
                false,
            );
            let site = self.site(site);
            let first = self.regs(2);
            self.expr(s, left, first)?;
            self.expr(s, right, first + 1)?;
            steps.push(self.push(Step::RowCompare { site, first, out, null: 0, done: 0 }));
        }
        if steps.is_empty() {
            self.push(Step::Const { value: Some(0.into()), out });
        }
        let end = self.push(Step::RowCompareEnd { kind: n.cmptype, out });
        for at in steps {
            if let Step::RowCompare { null, done, .. } = &mut self.program.steps[at] {
                (*null, *done) = (end + 1, end);
            }
        }
        Ok(())
    }

    pub(super) fn subscript(
        &mut self,
        s: &mut Session,
        n: &SubscriptingRef,
        out: Reg,
    ) -> SqlResult<()> {
        let assign = n.refassgnexpr.is_some();
        let info = s.type_info(n.refcontainertype)?;
        let handler = info.row.get(t::TYPSUBSCRIPT).map(Datum::as_oid).transpose()?;
        let handler = handler.unwrap_or_default();
        if !handler.is_valid() {
            let name = type_name(s, n.refcontainertype);
            return Err(SqlError::new(
                states::DATATYPE_MISMATCH,
                format!("cannot subscript type {name} because it does not support subscripting"),
            ));
        }
        let arrays =
            [functions::F_ARRAY_SUBSCRIPT_HANDLER, functions::F_RAW_ARRAY_SUBSCRIPT_HANDLER];
        if !arrays.contains(&handler) {
            return self.document_subscript(s, n, handler, out);
        }
        let (upper, lower) = (n.refupperindexpr.len(), n.reflowerindexpr.len());
        let most = teseladb_rel_core::array::MAX_DIMENSIONS;
        if upper > most {
            return Err(SqlError::new(
                states::PROGRAM_LIMIT_EXCEEDED,
                format!(
                    "number of array dimensions ({upper}) exceeds the maximum allowed ({most})"
                ),
            ));
        }
        if lower != 0 && upper != lower {
            return Err(SqlError::internal("upper and lower index lists are not same length"));
        }
        let element = n.refelemtype;
        let layout = s.type_info(element)?.layout;
        let container = Container { length: info.layout.length, element, layout };
        self.expr(s, need(n.refexpr.as_ref())?, out)?;
        let mut jumps = Vec::new();
        if !assign {
            jumps.push(self.push(Step::JumpIfNull { value: out, to: 0 }));
        }
        let first = self.regs(upper + lower);
        let mut given = Vec::with_capacity(upper + lower);
        for (i, index) in n.refupperindexpr.iter().chain(&n.reflowerindexpr).enumerate() {
            given.push(*index != Node::Null);
            if *index != Node::Null {
                self.expr(s, index, first + i)?;
            }
        }
        let count = upper + lower;
        jumps.push(self.push(Step::Subscripts {
            first,
            count,
            given: given.clone(),
            assign,
            out,
            to: 0,
        }));
        let step = |action, given| {
            let slice = lower != 0;
            Step::Subscript(Box::new(Subscript {
                container,
                first,
                upper,
                given,
                slice,
                action,
                out,
            }))
        };
        let Some(value) = &n.refassgnexpr else {
            self.push(step(Action::Fetch, given));
            self.land(&jumps);
            return Ok(());
        };
        let previous = self.reg();
        if changes_a_part(value) {
            self.push(step(Action::Old(previous), given.clone()));
        }
        let replacement = self.reg();
        let outer = self.case.replace(previous);
        let done = self.expr(s, value, replacement);
        self.case = outer;
        done?;
        self.push(step(Action::Assign(replacement), given));
        self.land(&jumps);
        Ok(())
    }

    /// A subscript of a type that is not an array: the function in `typsubscript` of the type reads and changes its values.
    pub(super) fn document_subscript(
        &mut self,
        s: &mut Session,
        n: &SubscriptingRef,
        handler: Oid,
        out: Reg,
    ) -> SqlResult<()> {
        let args = std::iter::once(need(n.refexpr.as_ref())?)
            .chain(&n.refassgnexpr)
            .chain(&n.refupperindexpr);
        let args: Vec<Node> = args.cloned().collect();
        let source = s.need(CacheId::Procoid, &[handler.into()])?;
        if source.str(pg_proc::PROSRC)? == "jsonb_subscript_handler" {
            let name = match n.refassgnexpr {
                Some(_) => "jsonb_set_element",
                None => "jsonb_get_element",
            };
            return self.unlisted(s, name, &args, n.refrestype, out);
        }
        let mut types = Vec::with_capacity(n.refupperindexpr.len());
        for subscript in &n.refupperindexpr {
            types.push(expr_type(s, subscript)?);
        }
        let request = SubscriptCall {
            assign: n.refassgnexpr.is_some(),
            slice: false,
            subscripts: Vec::new(),
            container: n.refcontainertype,
            element: n.refelemtype,
            types,
        };
        let first = self.arguments(s, &args)?;
        self.push(Step::TypeSubscript { handler, request: Box::new(request), first, out });
        Ok(())
    }

    /// The call of a function without a row in `pg_proc`.
    pub fn unlisted(
        &mut self,
        s: &mut Session,
        name: &'static str,
        args: &[Node],
        result: Oid,
        out: Reg,
    ) -> SqlResult<()> {
        let mut types = Vec::with_capacity(args.len());
        for arg in args {
            types.push(expr_type(s, arg)?);
        }
        let first = self.arguments(s, args)?;
        self.push(Step::Unlisted { name, types, result, first, out });
        Ok(())
    }

    pub(super) fn documents(&mut self, s: &mut Session, node: &Node, out: Reg) -> SqlResult<()> {
        match node {
            Node::XmlExpr(n) => {
                let name = match n.op {
                    XmlExprOp::IsXmlconcat => "xmlconcat",
                    XmlExprOp::IsXmlelement => "xmlelement",
                    XmlExprOp::IsXmlforest => "xmlforest",
                    XmlExprOp::IsXmlparse => "xmlparse",
                    XmlExprOp::IsXmlpi => "xmlpi",
                    XmlExprOp::IsXmlroot => "xmlroot",
                    XmlExprOp::IsXmlserialize => "xmlserialize",
                    XmlExprOp::IsDocument => "xml_is_document",
                };
                // The name, the names of the attributes, the options and then every value.
                let names: Vec<&str> = n.arg_names.iter().filter_map(Node::as_string).collect();
                let head = [
                    text(n.name.as_deref().unwrap_or("")),
                    text(&names.join("\0")),
                    integer(n.xmloption as i32),
                    integer(i32::from(n.indent)),
                    integer(n.named_args.len() as i32),
                ];
                let args = [&head[..], &n.named_args, &n.args].concat();
                let result = expr_type(s, node)?;
                self.unlisted(s, name, &args, result, out)
            }
            Node::JsonValueExpr(n) => {
                self.expr(s, need(n.raw_expr.as_ref())?, out)?;
                self.expr(s, need(n.formatted_expr.as_ref())?, out)
            }
            Node::JsonConstructorExpr(n) => {
                let binary =
                    n.returning.as_ref().and_then(|r| r.format.as_ref()).is_some_and(|f| {
                        f.format_type == teseladb_rel_nodes::JsonFormatType::JsFormatJsonb
                    });
                let kind = if binary { t::JSONBOID } else { t::JSONOID };
                let flags = [integer(i32::from(n.absent_on_null)), integer(i32::from(n.unique))];
                match (n.type_, &n.func) {
                    (_, Some(function)) => self.expr(s, function, out)?,
                    (JsonConstructorType::JsctorJsonParse, None) if !n.unique => {
                        self.expr(s, need(n.args.first())?, out)?;
                    }
                    (JsonConstructorType::JsctorJsonSerialize, None) => {
                        self.expr(s, need(n.args.first())?, out)?;
                    }
                    (kind_of, None) => {
                        use JsonConstructorType as K;
                        let name = match (kind_of, binary) {
                            (K::JsctorJsonArray, false) => "json_build_array_worker",
                            (K::JsctorJsonArray, true) => "jsonb_build_array_worker",
                            (K::JsctorJsonObject, false) => "json_build_object_worker",
                            (K::JsctorJsonObject, true) => "jsonb_build_object_worker",
                            (K::JsctorJsonScalar, false) => "datum_to_json",
                            (K::JsctorJsonScalar, true) => "datum_to_jsonb",
                            (K::JsctorJsonParse, false) => "json_parse_unique",
                            (K::JsctorJsonParse, true) => "jsonb_from_text",
                            (other, _) => {
                                return Err(SqlError::internal(format!(
                                    "invalid JsonConstructorExpr type {}",
                                    other as i32
                                )));
                            }
                        };
                        let args = [&flags[..], &n.args].concat();
                        self.unlisted(s, name, &args, kind, out)?;
                    }
                }
                if let Some(coercion) = &n.coercion {
                    let outer = self.case.replace(out);
                    let done = self.expr(s, coercion, out);
                    self.case = outer;
                    done?;
                }
                Ok(())
            }
            Node::JsonIsPredicate(n) => {
                let args = [
                    need(n.expr.as_ref())?.clone(),
                    integer(n.item_type as i32),
                    integer(i32::from(n.unique_keys)),
                    integer(n.expr_base_type.0 as i32),
                ];
                self.unlisted(s, "json_is_predicate", &args, t::BOOLOID, out)
            }
            Node::JsonExpr(n) if n.op == JsonExprOp::JsonTableOp => {
                self.expr(s, need(n.formatted_expr.as_ref())?, out)
            }
            Node::JsonExpr(n) => self.json_expr(s, n, out),
            other => Err(SqlError::internal(format!("unrecognized node type: {}", other.tag()))),
        }
    }
}

/// A constant for a function without a row in `pg_proc`.
pub(super) fn integer(value: i32) -> Node {
    teseladb_rel_nodes::Const {
        consttype: t::INT4OID,
        constvalue: Some(value.into()),
        ..Default::default()
    }
    .into()
}

pub(super) fn text(value: &str) -> Node {
    teseladb_rel_nodes::Const {
        consttype: t::TEXTOID,
        constvalue: Some(value.into()),
        ..Default::default()
    }
    .into()
}

/// Whether an assignment changes a part of the value it replaces, so it needs that value.
fn changes_a_part(value: &Node) -> bool {
    let tests = |n: &Option<Node>| matches!(n, Some(Node::CaseTestExpr(_)));
    match value {
        Node::FieldStore(n) => tests(&n.arg),
        Node::SubscriptingRef(n) => tests(&n.refexpr),
        Node::CoerceToDomain(n) => n.arg.as_ref().is_some_and(changes_a_part),
        Node::RelabelType(n) => n.arg.as_ref().is_some_and(changes_a_part),
        _ => false,
    }
}
