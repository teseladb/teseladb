//! What the tests of the planner write in place of the functions of the node: `get_field`, the function a field
//! of a subdocument is read with, as an expression to compare and not to run.

use std::rc::Rc;

use crate::common::Result;
use crate::common::error::_exec_err as exec_err;
use crate::expr::expr::ScalarFunction;
use crate::expr::{
    ColumnarValue, Expr, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, Volatility, lit,
};
use teseladb_columns::datatypes::DataType;

/// Reads a field of a subdocument: `expr.field("name")` is `get_field(expr, 'name')`.
pub(crate) trait FieldAccessor {
    fn field(self, name: &str) -> Expr;
}

impl FieldAccessor for Expr {
    fn field(self, name: &str) -> Expr {
        Expr::ScalarFunction(ScalarFunction::new_udf(get_field(), vec![self, lit(name)]))
    }
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct GetField {
    signature: Signature,
}

impl ScalarUDFImpl for GetField {
    fn name(&self) -> &str {
        "get_field"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Ok(DataType::Null)
    }

    fn invoke_with_args(&self, _args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        exec_err!("get_field of the tests is not run")
    }
}

fn get_field() -> Rc<ScalarUDF> {
    Rc::new(ScalarUDF::new_from_impl(GetField {
        signature: Signature::variadic_any(Volatility::Immutable),
    }))
}
