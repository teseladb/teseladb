//! The expressions of a part of a plan that works on columns: from the nodes of the plan to what is evaluated over a batch.

use std::fmt;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, AsArray, BooleanArray, new_null_array};
use teseladb_columns::compute::kernels::boolean;
use teseladb_columns::datatypes::{DataType, Schema};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_rel_core::array::Array as SqlArray;
use teseladb_rel_core::columns::{ColumnBuilder, data_type};
use teseladb_rel_core::relation::{ElementLayout, Storage};
use teseladb_rel_core::{Session, SqlError, SqlResult};
use teseladb_rel_nodes::{BoolExprType, BoolTestType, Node, NullTestType, ParamKind, Var};
use teseladb_sqlexec::physical_expr::PhysicalExpr;
use teseladb_sqlexec::physical_expr::expressions::Column;
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError as BatchError};
use teseladb_sqlplan::expr::ColumnarValue;

use super::allowed::{Allowed, find};
use super::kernel::{Values, plain_floats, run};
use crate::expr::{Context, Env, Program};
use crate::lookup::operator_function;
use crate::state::EState;
use crate::typing::{expr_type, need};

/// An expression over the columns of a batch.
#[derive(Clone, Debug)]
pub(super) enum Expr {
    Column(usize, Storage),
    /// A constant or a parameter, worked out once.
    Given(Node, Storage),
    /// The elements of an array that is worked out once.
    Elements(Node, ElementLayout),
    Call(&'static Allowed, Vec<Expr>),
    /// Whether the function is true for some element of the array, or for all of them.
    Each(&'static Allowed, bool, Box<[Expr; 2]>),
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
    IsNull(Box<Expr>, bool),
    Test(Box<Expr>, BoolTestType),
}

impl Expr {
    pub fn storage(&self) -> Storage {
        match self {
            Expr::Column(_, storage) | Expr::Given(_, storage) => *storage,
            Expr::Elements(_, layout) => layout.storage,
            Expr::Call(function, _) => function.result,
            _ => Storage::Bool,
        }
    }

    /// Whether some value can make it fail.
    pub fn fails(&self) -> bool {
        match self {
            Expr::Column(..) | Expr::Given(..) | Expr::Elements(..) => false,
            Expr::Call(function, args) => function.fails() || args.iter().any(Expr::fails),
            Expr::Each(function, _, args) => function.fails() || args.iter().any(Expr::fails),
            Expr::And(args) | Expr::Or(args) => args.iter().any(Expr::fails),
            Expr::Not(arg) | Expr::IsNull(arg, _) | Expr::Test(arg, _) => arg.fails(),
        }
    }
}

/// Where the columns an expression reads are: the place of one in the batch and how it is held.
pub(super) type Places<'a> =
    dyn FnMut(&mut Session, &Var) -> SqlResult<Option<(usize, Storage)>> + 'a;

/// How the values of a type are held, for the types that can be in a batch.
pub(super) fn storage_of(s: &mut Session, node: &Node) -> SqlResult<Storage> {
    let oid = expr_type(s, node)?;
    Ok(match s.type_info(oid)?.layout.storage {
        Storage::Name => Storage::Bytes,
        other => other,
    })
}

/// The expression of a node of the plan; `None` when some part of it is not of the list.
pub(super) fn compile(
    s: &mut Session,
    node: &Node,
    places: &mut Places<'_>,
) -> SqlResult<Option<Expr>> {
    s.check_stack()?;
    Ok(match node {
        Node::Var(var) if var.varattno > 0 && var.varlevelsup == 0 => {
            places(s, var)?.map(|(place, storage)| Expr::Column(place, storage))
        }
        Node::Const(_) => Some(Expr::Given(node.clone(), storage_of(s, node)?)),
        Node::Param(p) if matches!(p.paramkind, ParamKind::ParamExtern | ParamKind::ParamExec) => {
            Some(Expr::Given(node.clone(), storage_of(s, node)?))
        }
        Node::RelabelType(n) => {
            let storage = storage_of(s, node)?;
            compile(s, need(n.arg.as_ref())?, places)?.filter(|arg| arg.storage() == storage)
        }
        Node::OpExpr(n) => {
            let function =
                if n.opfuncid.is_valid() { n.opfuncid } else { operator_function(s, n.opno)? };
            call(s, function, &n.args, n.inputcollid, places)?
        }
        Node::FuncExpr(n) => call(s, n.funcid, &n.args, n.inputcollid, places)?,
        Node::ScalarArrayOpExpr(n) => {
            let [one, array] = &n.args[..] else { return Ok(None) };
            if !matches!(array, Node::Const(_) | Node::Param(_)) {
                return Ok(None);
            }
            let Some(one) = compile(s, one, places)? else { return Ok(None) };
            let of = expr_type(s, array)?;
            let element = s.type_info(of)?.element;
            if !element.is_valid() {
                return Ok(None);
            }
            let layout = s.type_info(element)?.layout;
            let function =
                if n.opfuncid.is_valid() { n.opfuncid } else { operator_function(s, n.opno)? };
            let storages = [one.storage(), layout.storage];
            let Some(function) = find(s, function, &storages, n.inputcollid)? else {
                return Ok(None);
            };
            let array = Expr::Elements(array.clone(), layout);
            Some(Expr::Each(function, n.use_or, Box::new([one, array])))
        }
        Node::BoolExpr(n) => {
            let Some(mut args) = compile_all(s, &n.args, places)? else { return Ok(None) };
            match n.boolop {
                BoolExprType::AndExpr => Some(Expr::And(args)),
                BoolExprType::OrExpr => Some(Expr::Or(args)),
                BoolExprType::NotExpr => args.pop().map(|arg| Expr::Not(Box::new(arg))),
            }
        }
        Node::NullTest(n) if !n.argisrow => {
            let null = n.nulltesttype == NullTestType::IsNull;
            compile(s, need(n.arg.as_ref())?, places)?.map(|a| Expr::IsNull(Box::new(a), null))
        }
        Node::BooleanTest(n) => compile(s, need(n.arg.as_ref())?, places)?
            .map(|arg| Expr::Test(Box::new(arg), n.booltesttype)),
        _ => None,
    })
}

/// All of some expressions, or none.
pub(super) fn compile_all(
    s: &mut Session,
    nodes: &[Node],
    places: &mut Places<'_>,
) -> SqlResult<Option<Vec<Expr>>> {
    let mut all = Vec::with_capacity(nodes.len());
    for node in nodes {
        match compile(s, node, places)? {
            Some(expr) => all.push(expr),
            None => return Ok(None),
        }
    }
    Ok(Some(all))
}

fn call(
    s: &mut Session,
    function: teseladb_rel_core::Oid,
    args: &[Node],
    collation: teseladb_rel_core::Oid,
    places: &mut Places<'_>,
) -> SqlResult<Option<Expr>> {
    let Some(args) = compile_all(s, args, places)? else { return Ok(None) };
    let storages: Vec<_> = args.iter().map(Expr::storage).collect();
    Ok(find(s, function, &storages, collation)?.map(|function| Expr::Call(function, args)))
}

/// An expression with its constants and parameters worked out.
#[derive(Debug)]
enum Bound {
    Column(usize),
    Given(ArrayRef),
    Call(&'static Allowed, Vec<Bound>),
    /// The elements are values by themselves.
    Each(&'static Allowed, bool, Box<Bound>, Option<Vec<ArrayRef>>),
    And(Vec<Bound>),
    Or(Vec<Bound>),
    Not(Box<Bound>),
    IsNull(Box<Bound>, bool),
    Test(Box<Bound>, BoolTestType),
    /// Floats as they are put in order.
    Plain(Box<Bound>),
}

/// Works out the constants and the parameters.
struct Binder<'a> {
    es: &'a Rc<EState>,
    /// Whether bytes are held as `BinaryView`.
    views: bool,
}

impl Binder<'_> {
    fn eval(&self, s: &mut Session, node: &Node) -> SqlResult<Option<teseladb_rel_core::Datum>> {
        Program::new(s, &Env::new(self.es), node)?.eval(s, &Context::new(self.es))
    }

    fn one(
        &self,
        storage: Storage,
        value: Option<&teseladb_rel_core::Datum>,
    ) -> SqlResult<ArrayRef> {
        let mut builder = ColumnBuilder::new(storage, self.views);
        builder.push(value)?;
        Ok(builder.finish())
    }

    fn all(&self, s: &mut Session, list: &[Expr]) -> SqlResult<Vec<Bound>> {
        list.iter().map(|e| self.bind(s, e)).collect()
    }

    fn boxed(&self, s: &mut Session, expr: &Expr) -> SqlResult<Box<Bound>> {
        self.bind(s, expr).map(Box::new)
    }

    fn bind(&self, s: &mut Session, expr: &Expr) -> SqlResult<Bound> {
        Ok(match expr {
            Expr::Column(place, _) => Bound::Column(*place),
            Expr::Given(node, storage) => {
                let value = self.eval(s, node)?;
                Bound::Given(self.one(*storage, value.as_ref())?)
            }
            Expr::Elements(..) => {
                return Err(SqlError::internal("the elements of an array are not one value"));
            }
            Expr::Call(function, args) => Bound::Call(function, self.all(s, args)?),
            Expr::Each(function, any, args) => {
                let [one, Expr::Elements(node, layout)] = &**args else {
                    return Err(SqlError::internal("a comparison with an array has no array"));
                };
                let elements = match self.eval(s, node)? {
                    None => None,
                    Some(array) => {
                        let array = SqlArray::from_datum(&array, *layout)?;
                        let each = |v: &Option<_>| self.one(layout.storage, v.as_ref());
                        Some(array.values.iter().map(each).collect::<SqlResult<_>>()?)
                    }
                };
                Bound::Each(function, *any, self.boxed(s, one)?, elements)
            }
            Expr::And(args) => Bound::And(self.all(s, args)?),
            Expr::Or(args) => Bound::Or(self.all(s, args)?),
            Expr::Not(arg) => Bound::Not(self.boxed(s, arg)?),
            Expr::IsNull(arg, null) => Bound::IsNull(self.boxed(s, arg)?, *null),
            Expr::Test(arg, test) => Bound::Test(self.boxed(s, arg)?, *test),
        })
    }
}

impl Bound {
    fn eval(&self, batch: &RecordBatch) -> Result<Values> {
        Ok(match self {
            Bound::Column(place) => Values::column(batch.column(*place).clone()),
            Bound::Given(array) => Values { array: array.clone(), one: true },
            Bound::Call(function, args) => {
                let args = args.iter().map(|a| a.eval(batch)).collect::<Result<Vec<_>>>()?;
                run(function, &args)?
            }
            Bound::Each(_, _, _, None) => {
                Values { array: new_null_array(&DataType::Boolean, 1), one: true }
            }
            Bound::Each(function, any, one, Some(elements)) => {
                let mut args = [one.eval(batch)?, Values::column(batch_true(1))];
                let length = args[0].array.len();
                // Without elements there is nothing to compare, not even a null.
                let mut all = BooleanArray::from(vec![!any; length]);
                for element in elements {
                    args[1] = Values { array: element.clone(), one: true };
                    let next = run(function, &args)?;
                    all = join(*any, &all, next.array.as_boolean())?;
                }
                Values { array: Rc::new(all), one: args[0].one }
            }
            Bound::And(args) => Bound::fold(args, false, batch)?,
            Bound::Or(args) => Bound::fold(args, true, batch)?,
            Bound::Not(arg) => {
                let arg = arg.eval(batch)?;
                Values { array: Rc::new(boolean::not(arg.array.as_boolean())?), one: arg.one }
            }
            Bound::IsNull(arg, null) => {
                let arg = arg.eval(batch)?;
                let is = if *null {
                    boolean::is_null(&arg.array)
                } else {
                    boolean::is_not_null(&arg.array)
                };
                Values { array: Rc::new(is?), one: arg.one }
            }
            Bound::Test(arg, test) => {
                let arg = arg.eval(batch)?;
                let values = arg.array.as_boolean().iter().map(|v| match test {
                    BoolTestType::IsTrue => v == Some(true),
                    BoolTestType::IsNotTrue => v != Some(true),
                    BoolTestType::IsFalse => v == Some(false),
                    BoolTestType::IsNotFalse => v != Some(false),
                    BoolTestType::IsUnknown => v.is_none(),
                    BoolTestType::IsNotUnknown => v.is_some(),
                });
                let array = BooleanArray::from(values.collect::<Vec<_>>());
                Values { array: Rc::new(array), one: arg.one }
            }
            Bound::Plain(arg) => {
                let arg = arg.eval(batch)?;
                Values { array: plain_floats(&arg.array), one: arg.one }
            }
        })
    }

    fn fold(args: &[Bound], any: bool, batch: &RecordBatch) -> Result<Values> {
        let mut all = batch_true(batch.num_rows()).as_boolean().clone();
        if any {
            all = boolean::not(&all)?;
        }
        for arg in args {
            let arg = arg.eval(batch)?;
            let array = whole(&arg, batch.num_rows())?;
            all = join(any, &all, array.as_boolean())?;
        }
        Ok(Values::column(Rc::new(all)))
    }
}

fn batch_true(rows: usize) -> ArrayRef {
    Rc::new(BooleanArray::from(vec![true; rows]))
}

fn join(any: bool, a: &BooleanArray, b: &BooleanArray) -> Result<BooleanArray> {
    Ok(if any { boolean::or_kleene(a, b) } else { boolean::and_kleene(a, b) }?)
}

/// The column of some values, also when they are one for all the rows.
fn whole(values: &Values, rows: usize) -> Result<ArrayRef> {
    if values.one {
        ScalarValue::try_from_array(&values.array, 0)?.to_array_of_size(rows)
    } else {
        Ok(values.array.clone())
    }
}

/// An expression ready for the operators. Two with the same text are the same.
#[derive(Debug)]
struct Ready {
    bound: Bound,
    result: DataType,
    text: String,
}

impl PartialEq for Ready {
    fn eq(&self, other: &Ready) -> bool {
        self.text == other.text
    }
}

impl Eq for Ready {}

impl Hash for Ready {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.text.hash(state);
    }
}

impl fmt::Display for Ready {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl PhysicalExpr for Ready {
    fn data_type(&self, _: &Schema) -> Result<DataType> {
        Ok(self.result.clone())
    }

    fn nullable(&self, _: &Schema) -> Result<bool> {
        Ok(true)
    }

    fn evaluate(&self, batch: &RecordBatch) -> Result<ColumnarValue> {
        let values = self.bound.eval(batch)?;
        if values.array.data_type() != &self.result {
            return Err(BatchError::Internal(format!(
                "an expression of type {} gave {}",
                self.result,
                values.array.data_type()
            )));
        }
        whole(&values, batch.num_rows()).map(ColumnarValue::Array)
    }

    fn children(&self) -> Vec<&Rc<dyn PhysicalExpr>> {
        Vec::new()
    }

    fn with_new_children(
        self: Rc<Self>,
        _: Vec<Rc<dyn PhysicalExpr>>,
    ) -> Result<Rc<dyn PhysicalExpr>> {
        Ok(self)
    }

    fn fmt_sql(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

/// The type of a column that holds values so.
pub(super) fn type_of(storage: Storage, views: bool) -> DataType {
    match data_type(storage) {
        DataType::Binary if views => DataType::BinaryView,
        other => other,
    }
}

fn ready(expr: &Expr, bound: Bound, views: bool) -> Rc<dyn PhysicalExpr> {
    let result = type_of(expr.storage(), views);
    // What it is worked out from is a part of the text, so that a parameter with another value makes another expression.
    let text = format!("{bound:?}");
    Rc::new(Ready { bound, result, text })
}

/// The expression for an operator, with its constants and parameters worked out now.
pub(super) fn bind(
    s: &mut Session,
    es: &Rc<EState>,
    expr: &Expr,
    views: bool,
) -> SqlResult<Rc<dyn PhysicalExpr>> {
    if let Expr::Column(place, _) = expr {
        return Ok(Rc::new(Column::new(&place.to_string(), *place)));
    }
    let bound = Binder { es, views }.bind(s, expr)?;
    Ok(ready(expr, bound, views))
}

/// The same for what rows are put in order by.
pub(super) fn bind_order(
    s: &mut Session,
    es: &Rc<EState>,
    expr: &Expr,
    views: bool,
) -> SqlResult<Rc<dyn PhysicalExpr>> {
    if !matches!(expr.storage(), Storage::Float4 | Storage::Float8) {
        return bind(s, es, expr, views);
    }
    let bound = Binder { es, views }.bind(s, expr)?;
    Ok(ready(expr, Bound::Plain(Box::new(bound)), views))
}
