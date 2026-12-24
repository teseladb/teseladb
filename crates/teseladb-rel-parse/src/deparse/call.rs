//! Translated from get_oper_expr, get_func_expr, get_agg_expr and get_windowfunc_expr of utils/adt/ruleutils.c of the
//! reference (see NOTICE): the text of the calls.

use teseladb_rel_catalog::lsyscache::format_type;
use teseladb_rel_core::ids::pg_aggregate::AGGKIND_NORMAL;
use teseladb_rel_core::quote::quote_identifier;
use teseladb_rel_core::{Oid, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::{describe, expr_type};
use teseladb_rel_nodes::{
    AGGSPLITOP_COMBINE, AGGSPLITOP_SKIPFINAL, Aggref, CoercionForm, FuncExpr, Node,
    PARSER_IGNORE_NULLS, WindowFunc,
};

use super::objects::CalledFunction;
use super::simple::looks_like_function;
use super::writer::{Writer, internal, nth, part};
use crate::analyze::agg::get_aggregate_argtypes;

/// The most arguments a function takes.
const MAX_ARGS: usize = 100;

/// How a constructor of JSON writes the aggregate it is made with.
#[derive(Clone, Copy)]
pub(super) struct JsonCall<'a> {
    pub name: &'a str,
    pub options: &'a str,
    /// Whether it takes a key and a value.
    pub is_object: bool,
}

impl<'q> Writer<'q, '_> {
    /// `get_oper_expr`.
    pub fn operator(&mut self, node: &'q Node, operator: Oid, args: &'q [Node]) -> SqlResult<()> {
        self.open();
        if let [left, right] = args {
            self.inner(left, true, node)?;
            let of = (expr_type(self.s, left)?, expr_type(self.s, right)?);
            let name = self.operator_name(operator, of.0, of.1)?;
            self.put(&format!(" {name} "));
            self.inner(right, true, node)?;
        } else {
            let arg = nth(args, 0)?;
            let of = expr_type(self.s, arg)?;
            let name = self.operator_name(operator, Oid::INVALID, of)?;
            self.put(&format!("{name} "));
            self.inner(arg, true, node)?;
        }
        self.close();
        Ok(())
    }

    /// The types of some arguments and the names of those that have one.
    fn arguments(&mut self, args: &[Node]) -> SqlResult<(Vec<Oid>, Vec<String>)> {
        if args.len() > MAX_ARGS {
            return Err(SqlError::new(states::TOO_MANY_ARGUMENTS, "too many arguments"));
        }
        let mut types = Vec::with_capacity(args.len());
        let mut names = Vec::new();
        for arg in args {
            if let Node::NamedArgExpr(named) = arg {
                names.push(named.name.clone().unwrap_or_default());
            }
            types.push(expr_type(self.s, arg)?);
        }
        Ok((types, names))
    }

    /// `get_func_expr`.
    pub fn function(
        &mut self,
        node: &'q Node,
        call: &'q FuncExpr,
        implicit: bool,
    ) -> SqlResult<()> {
        match call.funcformat {
            CoercionForm::CoerceImplicitCast if !implicit => {
                return self.inner(nth(&call.args, 0)?, false, node);
            }
            CoercionForm::CoerceExplicitCast | CoercionForm::CoerceImplicitCast => {
                let modifier = describe(self.s, node)?.modifier;
                return self.coercion(nth(&call.args, 0)?, call.funcresulttype, modifier, node);
            }
            CoercionForm::CoerceSqlSyntax if self.sql_syntax(node, call)? => return Ok(()),
            _ => {}
        }
        let (types, names) = self.arguments(&call.args)?;
        let name = self.function_name(CalledFunction {
            oid: call.funcid,
            types: &types,
            names: &names,
            variadic: call.funcvariadic,
            in_group_by: self.at.in_group_by,
        })?;
        self.put(&name);
        self.put("(");
        for (place, arg) in call.args.iter().enumerate() {
            if place > 0 {
                self.put(", ");
            }
            if call.funcvariadic && place + 1 == call.args.len() {
                self.put("VARIADIC ");
            }
            self.expr(arg, true)?;
        }
        self.put(")");
        Ok(())
    }

    /// `get_rule_expr_funccall`: an expression where only a call can go.
    pub fn as_call(&mut self, node: &'q Node, implicit: bool) -> SqlResult<()> {
        if looks_like_function(node) {
            return self.expr(node, implicit);
        }
        self.put("CAST(");
        self.expr(node, false)?;
        let is = describe(self.s, node)?;
        let name = format_type(self.s, is.oid, Some(is.modifier), false)?;
        self.put(&format!(" AS {name})"));
        Ok(())
    }

    /// `get_agg_expr`: an aggregate. In a plan that joins the states of others, `original` is the one it shows.
    pub fn aggregate(&mut self, call: &'q Aggref, original: &'q Aggref) -> SqlResult<()> {
        self.aggregate_as(call, original, None)
    }

    pub fn aggregate_as(
        &mut self,
        call: &'q Aggref,
        original: &'q Aggref,
        json: Option<JsonCall<'_>>,
    ) -> SqlResult<()> {
        if call.aggsplit as i32 & AGGSPLITOP_COMBINE != 0 {
            // Its argument is the partial aggregate of a plan under this one: what it is of is there.
            let Node::TargetEntry(entry) = nth(&call.args, 0)? else {
                return internal("an argument of an aggregate is not a column");
            };
            return self.resolve(part(&entry.expr)?, &mut |w, node| match node {
                Node::Aggref(partial) => w.aggregate(partial, original),
                _ => internal("combining Aggref does not point to an Aggref"),
            });
        }
        if original.aggsplit as i32 & AGGSPLITOP_SKIPFINAL != 0 {
            self.put("PARTIAL ");
        }
        let types = get_aggregate_argtypes(call)?;
        let name = match json {
            Some(json) => json.name.to_owned(),
            None => self.function_name(CalledFunction {
                oid: call.aggfnoid,
                types: &types,
                names: &[],
                variadic: call.aggvariadic,
                in_group_by: self.at.in_group_by,
            })?,
        };
        self.put(&name);
        self.put(if call.aggdistinct.is_empty() { "(" } else { "(DISTINCT " });
        if call.aggkind != AGGKIND_NORMAL {
            self.list(&call.aggdirectargs, true)?;
            self.put(") WITHIN GROUP (ORDER BY ");
            self.order_by(&call.aggorder, &call.args, false)?;
        } else {
            if call.aggstar {
                self.put("*");
            } else {
                self.aggregate_args(call, types.len(), json)?;
            }
            if !call.aggorder.is_empty() {
                self.put(" ORDER BY ");
                self.order_by(&call.aggorder, &call.args, false)?;
            }
        }
        self.put(json.map_or("", |json| json.options));
        self.filter(&call.aggfilter)?;
        self.put(")");
        Ok(())
    }

    fn aggregate_args(
        &mut self,
        call: &'q Aggref,
        count: usize,
        json: Option<JsonCall<'_>>,
    ) -> SqlResult<()> {
        let is_object = json.is_some_and(|json| json.is_object);
        let shown = call.args.iter().filter_map(|arg| match arg {
            Node::TargetEntry(entry) if !entry.resjunk => Some(entry),
            _ => None,
        });
        for (place, entry) in shown.enumerate() {
            if is_object && place > 1 {
                // What tells to take the nulls away and to look for repeated keys is in the options.
                break;
            }
            if place > 0 {
                self.put(if is_object { " : " } else { ", " });
            }
            if call.aggvariadic && json.is_none() && place + 1 == count {
                self.put("VARIADIC ");
            }
            self.expr(part(&entry.expr)?, true)?;
        }
        Ok(())
    }

    fn filter(&mut self, filter: &'q Option<Node>) -> SqlResult<()> {
        if let Some(filter) = filter {
            self.put(") FILTER (WHERE ");
            self.expr(filter, false)?;
        }
        Ok(())
    }

    /// `get_windowfunc_expr`.
    pub fn window_call(
        &mut self,
        call: &'q WindowFunc,
        json: Option<JsonCall<'_>>,
    ) -> SqlResult<()> {
        let (types, names) = self.arguments(&call.args)?;
        let name = match json {
            Some(json) => json.name.to_owned(),
            None => self.function_name(CalledFunction {
                oid: call.winfnoid,
                types: &types,
                names: &names,
                variadic: false,
                in_group_by: self.at.in_group_by,
            })?,
        };
        self.put(&name);
        self.put("(");
        if call.winstar {
            self.put("*");
        } else if json.is_some_and(|json| json.is_object) {
            self.expr(nth(&call.args, 0)?, false)?;
            self.put(" : ");
            self.expr(nth(&call.args, 1)?, false)?;
        } else {
            self.list(&call.args, true)?;
        }
        self.put(json.map_or("", |json| json.options));
        self.filter(&call.aggfilter)?;
        self.put(") ");
        if call.ignore_nulls == PARSER_IGNORE_NULLS {
            self.put("IGNORE NULLS ");
        }
        self.put("OVER ");
        self.window_of(call.winref)
    }

    /// The window of a call: its name or, without one, how it is.
    fn window_of(&mut self, number: u32) -> SqlResult<()> {
        let windows = self.at.windows;
        let own = windows.iter().find_map(|node| match node {
            Node::WindowClause(window) if window.winref == number => Some(window),
            _ => None,
        });
        if let Some(window) = own {
            return match &window.name {
                Some(name) => {
                    self.quoted(name);
                    Ok(())
                }
                None => self.window(window, self.at.targets),
            };
        }
        // In a plan, one of those over this one.
        let planned = self.at.spaces.iter().rev().filter_map(|space| space.place.as_ref());
        let name = planned.filter(|_| windows.is_empty()).find_map(|place| match place.plan {
            Node::WindowAgg(plan) if plan.winref == number => Some(plan.winname.as_deref()),
            _ => None,
        });
        match name {
            Some(name) => {
                let quoted = quote_identifier(self.s, name.unwrap_or_default());
                self.put(&quoted);
                Ok(())
            }
            None => internal(format!("could not find window clause for winref {number}")),
        }
    }
}
