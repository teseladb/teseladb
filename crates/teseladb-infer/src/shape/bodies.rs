// Origin: 0001ca8a6eb9d6f01a1885656939bee7f60d7484445f4dfe385c5d264bf8f61e
// Origin: 192e8ae496625628e6ebfe329eeeaf70cb5827438096e081690daf6554b58f0d
// Origin: 3961403d1677947644259f534e9a4df21a88e5d60f55ae7aed7a047ba9eb1902
// Origin: a6398f44097df8e45a25ed18cae1c98cd4202a52fdf781118a96715bdc10c491
// Origin: 86383cc928eab59defbf9ab83418b8ce3aa404a984a661e7763c2794181b1a09
// Origin: 368b57cba3eb288812985186f6f074041cf2c3916c7baaec530bff96c84a171a
// Origin: 41a78737fd6a8387e0386773859c2d290a6ccd048926f4954d592f92d112d03d
// Origin: 2dc04a892f3a4013299904f52a8b61c16d341aa922a4949c960a79771d89cbb8
// Origin: 0d3b28ca0e41f14ab0ec477a4805f8de8414256f83a05df71d4ed1991c6cf7dd
// Origin: 38c8760f3bc263ef02675fd7109c9c1fd6ab20151b37d60a176d92ef7349eab3
// Origin: e8d20eefed4f713a10d98ffd55cd86f9d5f5b47d6a74ad901ded67da3fe1b4e5
//! The function bodies of the operators the format defines as functions of other operators (026 FR-090, FR-117),
//! written in the text syntax as the format's operator definitions write them, and the choice of a body for an
//! opset (`OpSchema::GetFunction`).
//!
//! A schema may have several bodies, each for the opsets from its own version on: `Elu` 6 has one from opset 18, and
//! `MeanVarianceNormalization` 13 one for 13 and another for 18. For an opset the body is the newest one not newer
//! than it; when that body is older than the opset, every standard operator it uses must resolve to the same schema at
//! both versions, or the schema has no body at that opset. With no opset the newest body is taken, as the format's
//! inference does. The body is a function with the schema's inputs, outputs and attribute names, importing the
//! schema's domain at the body's version.
//!
//! `MeanVarianceNormalization` 9 builds its nodes in code (`FunctionBodyHelper::BuildNodes`); its nodes are written
//! here in the text syntax, the same nodes with the same attributes.

use teseladb_names::{ONNX_DOMAIN_DEFAULT, ONNX_DOMAIN_STANDARD};

use super::builders::{self, BuildContext};
use super::parser::Parser;
use super::parser::proto::{FunctionText, OpsetText};
use crate::model::{Node, ValueType};
use crate::schema::{self, OpSchema};

/// A body of a schema for the opsets from `opset` on.
struct Body {
    domain: &'static str,
    name: &'static str,
    since: i64,
    opset: i64,
    text: &'static str,
}

const RANGE: &str = r"{
    sub_result = Sub (limit, start)
    sub_result_casted = Cast <to = 1> (sub_result)
    delta_casted = Cast <to = 1> (delta)
    div_result = Div (sub_result_casted, delta_casted)
    ceil_result = Ceil (div_result)
    ceil_result_relu = Relu (ceil_result)
    ceil_result_relu_int = Cast <to = 7> (ceil_result_relu)
    ceil_result_relu_bool = Cast <to = 9> (ceil_result_relu)
    variadic_output, output = Loop (ceil_result_relu_int, ceil_result_relu_bool, start)
      <body = loop_body_attribute (int64 i, bool cond, prev) => (cond_out, current, range) {
        cond_out = Identity (cond)
        current = Add (prev, delta)
        range = Identity (prev)
      }>
}";

const GREATER_OR_EQUAL: &str = r"{
    O1 = Greater (A, B)
    O2 = Equal (A, B)
    C = Or (O1, O2)
}";

const LESS_OR_EQUAL: &str = r"{
    O1 = Less (A, B)
    O2 = Equal (A, B)
    C = Or (O1, O2)
}";

const ELU: &str = r"{
    Alpha = Constant <value_float: float = @alpha>()
    AlphaCast = CastLike (Alpha, X)
    Zero = Constant <value = float {0.0}>()
    ZeroCast = CastLike (Zero, X)
    One = Constant <value = float {1.0}>()
    OneCast = CastLike (One, X)
    XLessThanZero = Less (X, ZeroCast)
    ExpX = Exp (X)
    ExpXSubOne = Sub (ExpX, OneCast)
    AlphaMulExpXSubOne = Mul (AlphaCast, ExpXSubOne)
    Y = Where(XLessThanZero, AlphaMulExpXSubOne, X)
}";

const HARD_SIGMOID: &str = r"{
    Alpha = Constant <value_float: float = @alpha>()
    AlphaCast = CastLike (Alpha, X)
    Beta = Constant <value_float: float = @beta>()
    BetaCast = CastLike (Beta, X)
    Zero = Constant <value = float {0.0}>()
    ZeroCast = CastLike (Zero, X)
    One = Constant <value = float {1.0}>()
    OneCast = CastLike (One, X)
    AlphaMulX = Mul (X, AlphaCast)
    AlphaMulXAddBeta = Add (AlphaMulX, BetaCast)
    MinOneOrAlphaMulXAddBeta = Min (AlphaMulXAddBeta, OneCast)
    Y = Max(MinOneOrAlphaMulXAddBeta, ZeroCast)
}";

const LEAKY_RELU: &str = r"{
    Alpha = Constant <value_float: float = @alpha>()
    AlphaCast = CastLike (Alpha, X)
    Zero = Constant <value = float {0.0}>()
    ZeroCast = CastLike(Zero, X)
    XLessThanZero = Less(X, ZeroCast)
    AlphaMulX = Mul (AlphaCast, X)
    Y = Where (XLessThanZero, AlphaMulX, X)
}";

const PRELU: &str = r"{
    Zero = Constant <value = float {0.0}>()
    ZeroCast = CastLike(Zero, X)
    XLessThanZero = Less (X, ZeroCast)
    SlopeMulX = Mul (slope, X)
    Y = Where(XLessThanZero, SlopeMulX, X)
}";

const RELU: &str = r"{
    Zero = Constant <value = float {0.0}>()
    ZeroCast = CastLike (Zero, X)
    Y = Max (X, ZeroCast)
}";

const SELU: &str = r"{
    Alpha = Constant <value_float: float = @alpha>()
    AlphaCast = CastLike (Alpha, X)
    Gamma = Constant <value_float: float = @gamma>()
    GammaCast = CastLike (Gamma, X)
    Zero = Constant <value = float {0.0}>()
    ZeroCast = CastLike (Zero, X)
    ExpX = Exp (X)
    AlphaMulExpX = Mul(AlphaCast, ExpX)
    AlphaMulExpXSubAlpha = Sub (AlphaMulExpX, AlphaCast)
    Neg = Mul (GammaCast, AlphaMulExpXSubAlpha)
    Pos = Mul (GammaCast, X)
    XLessThanZero = Less (X, ZeroCast)
    Y = Where(XLessThanZero, Neg, Pos)
}";

const SOFTPLUS: &str = r"{
    exp_x = Exp (X)
    one = Constant <value = float {1.0}>()
    one_cast = CastLike (one, X)
    exp_x_add_one = Add (exp_x, one_cast)
    Y = Log (exp_x_add_one)
}";

const SOFTSIGN: &str = r"{
    One = Constant <value = float {1.0}>()
    OneCast = CastLike (One, input)
    AbsInput = Abs(input)
    OneAddAbsInput = Add (OneCast, AbsInput)
    output = Div(input, OneAddAbsInput)
}";

const THRESHOLDED_RELU: &str = r"{
    Alpha = Constant <value_float: float = @alpha>()
    AlphaCast = CastLike (Alpha, X)
    Zero = Constant <value = float {0.0}>()
    ZeroCast = CastLike (Zero, X)
    AlphaLessThanX = Less(AlphaCast, X)
    Y = Where(AlphaLessThanX, X, ZeroCast)
}";

/// `MeanVarianceNormalization` 9 (built in code by the original) and 13 up to opset 17: the axes as an attribute.
const MVN_AXES_ATTRIBUTE: &str = r"{
    Exponent = Constant <value = float {2.0}>()
    Epsilon = Constant <value = float {1e-9}>()
    X_RM = ReduceMean <axes : ints = @axes> (X)
    EX_squared = Pow (X_RM, Exponent)
    X_squared = Pow (X, Exponent)
    E_Xsquared = ReduceMean <axes : ints = @axes> (X_squared)
    Variance = Sub (E_Xsquared, EX_squared)
    STD = Sqrt (Variance)
    X_variance = Sub (X, X_RM)
    Processed_STD = Add (STD, Epsilon)
    Y = Div (X_variance, Processed_STD)
}";

/// `MeanVarianceNormalization` 13 from opset 18: the axes as an input of `ReduceMean`.
const MVN_AXES_INPUT: &str = r"{
    Exponent = Constant <value = float {2.0}>()
    Epsilon = Constant <value = float {1e-9}>()
    axes = Constant <value_ints: ints = @axes>()
    X_RM = ReduceMean (X, axes)
    EX_squared = Pow (X_RM, Exponent)
    X_squared = Pow (X, Exponent)
    E_Xsquared = ReduceMean (X_squared, axes)
    Variance = Sub (E_Xsquared, EX_squared)
    STD = Sqrt (Variance)
    X_variance = Sub (X, X_RM)
    Processed_STD = Add (STD, Epsilon)
    Y = Div (X_variance, Processed_STD)
}";

const SHRINK: &str = r"{
    Lambd = Constant <value_float: float = @lambd>()
    LambdCast = CastLike (Lambd, input)
    Bias = Constant <value_float: float = @bias>()
    BiasCast = CastLike (Bias, input)
    Zero = Constant <value = float {0.0}>()
    ZeroCast = CastLike (Zero, input)
    NegLmbda = Neg (LambdCast)
    InputLessThanNegLambda = Less (input, NegLmbda)
    InputAddBias = Add (input, BiasCast)
    InputSubBias = Sub (input, BiasCast)
    LambdaLessThanInput = Less (LambdCast, input)
    InputSubBiasOrZero = Where (LambdaLessThanInput, InputSubBias, ZeroCast)
    output = Where(InputLessThanNegLambda, InputAddBias, InputSubBiasOrZero)
}";

const DYNAMIC_QUANTIZE_LINEAR: &str = r"{
    Q_Min = Constant<value = float {0.0}>()
    Q_Max = Constant<value = float {255.0}>()
    X_Min = ReduceMin <keepdims = 0> (x)
    X_Min_Adjusted = Min (X_Min, Q_Min)
    X_Max = ReduceMax <keepdims = 0> (x)
    X_Max_Adjusted = Max (X_Max, Q_Min)
    X_Range = Sub (X_Max_Adjusted, X_Min_Adjusted)
    Scale = Div (X_Range, Q_Max)
    Min_Scaled = Div (X_Min_Adjusted, Scale)
    Initial_ZeroPoint_FP = Sub (Q_Min, Min_Scaled)
    Clipped_ZeroPoint_FP = Clip (Initial_ZeroPoint_FP, Q_Min, Q_Max)
    Rounded_ZeroPoint_FP = Round (Clipped_ZeroPoint_FP)
    Zeropoint = Cast <to = 2> (Rounded_ZeroPoint_FP)
    y_scale = Identity (Scale)
    y_zero_point = Identity (Zeropoint)
    y = QuantizeLinear (x, Scale, Zeropoint)
}";

const REDUCE_SUM_SQUARE: &str = r"{
    data_square = Mul(data, data)
    reduced = ReduceSum<keepdims: int = @keepdims, noop_with_empty_axes: int = @noop_with_empty_axes>(data_square, axes)
}";

const REDUCE_LOG_SUM: &str = r"{
    reduced_sum = ReduceSum<keepdims: int = @keepdims, noop_with_empty_axes: int = @noop_with_empty_axes>(data, axes)
    reduced = Log (reduced_sum)
}";

const REDUCE_LOG_SUM_EXP: &str = r"{
    data_double = Cast<to = 11>(data)
    data_exp = Exp (data_double)
    reduced_sum = ReduceSum<keepdims: int = @keepdims, noop_with_empty_axes: int = @noop_with_empty_axes>(data_exp, axes)
    reduced_double = Log (reduced_sum)
    reduced = CastLike(reduced_double, data)
}";

const REDUCE_L1: &str = r"{
    data_abs = Abs(data)
    reduced = ReduceSum<keepdims: int = @keepdims, noop_with_empty_axes: int = @noop_with_empty_axes>(data_abs, axes)
}";

const REDUCE_L2: &str = r"{
    data_square = Mul(data, data)
    sum_square = ReduceSum<keepdims: int = @keepdims, noop_with_empty_axes: int = @noop_with_empty_axes>(data_square, axes)
    sum_square_dbl = Cast <to = 1>(sum_square)
    sqrt = Sqrt(sum_square_dbl)
    reduced = CastLike(sqrt, data)
}";

/// A body of the standard domain, written as a literal so that the table needs no function.
macro_rules! body {
    ($name:expr, $since:expr, $opset:expr, $text:expr) => {
        Body { domain: ONNX_DOMAIN_DEFAULT, name: $name, since: $since, opset: $opset, text: $text }
    };
}

/// Every body written in the text syntax, by schema and opset.
const BODIES: &[Body] = &[
    body!("Range", 11, 11, RANGE),
    body!("GreaterOrEqual", 12, 12, GREATER_OR_EQUAL),
    body!("GreaterOrEqual", 16, 16, GREATER_OR_EQUAL),
    body!("LessOrEqual", 12, 12, LESS_OR_EQUAL),
    body!("LessOrEqual", 16, 16, LESS_OR_EQUAL),
    body!("Elu", 6, 18, ELU),
    body!("Elu", 22, 18, ELU),
    body!("HardSigmoid", 6, 18, HARD_SIGMOID),
    body!("HardSigmoid", 22, 18, HARD_SIGMOID),
    body!("LeakyRelu", 16, 16, LEAKY_RELU),
    body!("PRelu", 16, 16, PRELU),
    body!("Relu", 14, 18, RELU),
    body!("Selu", 6, 18, SELU),
    body!("Selu", 22, 18, SELU),
    body!("Softplus", 1, 18, SOFTPLUS),
    body!("Softplus", 22, 18, SOFTPLUS),
    body!("Softsign", 1, 18, SOFTSIGN),
    body!("Softsign", 22, 18, SOFTSIGN),
    body!("ThresholdedRelu", 10, 18, THRESHOLDED_RELU),
    body!("ThresholdedRelu", 22, 18, THRESHOLDED_RELU),
    body!("MeanVarianceNormalization", 9, 9, MVN_AXES_ATTRIBUTE),
    body!("MeanVarianceNormalization", 13, 13, MVN_AXES_ATTRIBUTE),
    body!("MeanVarianceNormalization", 13, 18, MVN_AXES_INPUT),
    body!("Shrink", 9, 18, SHRINK),
    body!("DynamicQuantizeLinear", 11, 11, DYNAMIC_QUANTIZE_LINEAR),
    body!("ReduceL1", 18, 18, REDUCE_L1),
    body!("ReduceL2", 18, 18, REDUCE_L2),
    body!("ReduceLogSum", 18, 18, REDUCE_LOG_SUM),
    body!("ReduceLogSumExp", 18, 18, REDUCE_LOG_SUM_EXP),
    body!("ReduceSumSquare", 18, 18, REDUCE_SUM_SQUARE),
];

/// The bodies of a schema, oldest first.
fn bodies_of(s: &OpSchema) -> impl Iterator<Item = &'static Body> {
    BODIES
        .iter()
        .filter(move |b| b.domain == s.domain && b.name == s.name && b.since == s.since_version)
}

/// Whether a schema has a body written in the text syntax for some opset.
#[must_use]
pub fn has_function(s: &OpSchema) -> bool {
    bodies_of(s).next().is_some()
}

/// The body of a schema for an opset of its domain (`OpSchema::GetFunction`): the newest body not newer than
/// `requested`, valid at it, or the newest body when `requested` is `None`.
///
/// # Panics
///
/// Never for the bodies of this table, which parse (the crate's tests parse each one).
#[must_use]
pub fn function_body(s: &OpSchema, requested: Option<i64>) -> Option<FunctionText> {
    let chosen = match requested {
        None => bodies_of(s).last()?,
        Some(v) => {
            let b = bodies_of(s).filter(|b| b.opset <= v).last()?;
            let f = parse_body(s, b);
            return valid_at(&f, v, b.opset).then_some(f);
        }
    };
    Some(parse_body(s, chosen))
}

/// The body of a node from its schema, as the original's `Node::TryGetFunctionProto` takes it: the one the schema
/// builds for the call when it has a builder, else the one written in the text syntax for the node's opset.
#[must_use]
pub fn schema_body(node: &Node, input_types: &[Option<ValueType>]) -> Option<FunctionText> {
    let s = schema::schema(&node.op_type, node.version, &node.domain)?.schema;
    if builders::has_context_function(s) {
        return builders::context_body(
            s,
            Some(node.version),
            &BuildContext::new(node, input_types),
        );
    }
    function_body(s, Some(node.version))
}

fn parse_body(s: &OpSchema, b: &Body) -> FunctionText {
    let mut p = Parser::new(b.text);
    // The texts of this module parse: every_text_body_parses_into_a_function_of_its_schema builds each one.
    let nodes = p.parse_node_list().expect("the body of a schema parses");
    FunctionText {
        domain: s.domain.to_string(),
        name: s.name.to_string(),
        inputs: s.inputs.iter().map(|i| i.name.to_string()).collect(),
        outputs: s.outputs.iter().map(|o| o.name.to_string()).collect(),
        attribute: s.attributes.iter().map(|a| a.name.to_string()).collect(),
        opset_import: vec![OpsetText { domain: s.domain.to_string(), version: b.opset }],
        nodes,
        ..FunctionText::default()
    }
}

/// `ValidateReferencedOpsInFunction`: every standard operator of the body resolves to the same schema at the opset
/// requested and at the body's.
fn valid_at(f: &FunctionText, requested: i64, since: i64) -> bool {
    if requested == since {
        return true;
    }
    f.nodes
        .iter()
        .filter(|n| n.domain == ONNX_DOMAIN_DEFAULT || n.domain == ONNX_DOMAIN_STANDARD)
        .all(|n| {
            let at = |v| {
                schema::schema(&n.op_type, v, ONNX_DOMAIN_DEFAULT)
                    .map(|r| std::ptr::from_ref(r.schema))
            };
            at(requested) == at(since)
        })
}
