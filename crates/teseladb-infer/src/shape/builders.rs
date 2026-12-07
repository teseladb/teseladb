// Origin: 192e8ae496625628e6ebfe329eeeaf70cb5827438096e081690daf6554b58f0d
// Origin: 0001ca8a6eb9d6f01a1885656939bee7f60d7484445f4dfe385c5d264bf8f61e
// Origin: 416797c318ff768312171308af1b8b86888be2cd5f5826abd4e264e13e2f98cd
// Origin: 9eae0f2316fa0b82d39d889f77a32d7111e01e658d2d0d65ec8d31f09e9e3306
// Origin: 3961403d1677947644259f534e9a4df21a88e5d60f55ae7aed7a047ba9eb1902
// Origin: 41a78737fd6a8387e0386773859c2d290a6ccd048926f4954d592f92d112d03d
//! The function bodies the format builds in code for each call (026 FR-090, FR-117): its context-dependent builders
//! (`SetContextDependentFunctionBodyBuilder`) and `OpSchema::BuildContextDependentFunction`.
//!
//! A builder reads the call through a [`BuildContext`] (`FunctionBodyBuildContextImpl`): the node's attributes as the
//! node gives them, which inputs and outputs it has, and the type of each input, and writes the body's nodes, or
//! none when it cannot build one (a type it needs is not known). The body is a function with the schema's inputs,
//! outputs and attribute names; it imports the schema's domain at the opset requested, or at the schema's version
//! when none is, whatever builder of the schema made it, as the format does.

use teseladb_names::ONNX_DOMAIN_DEFAULT;

use self::attention::{attention_23, attention_24, rotary_embedding_23};
use super::parser::Parser;
use super::parser::proto::{FunctionText, NodeText, OpsetText};
use crate::model::{AttrValue, Node, ValueType};
use crate::schema::OpSchema;

mod attention;

/// What a builder reads of the call.
pub struct BuildContext<'a> {
    node: &'a Node,
    input_types: &'a [Option<ValueType>],
}

impl<'a> BuildContext<'a> {
    /// The context of a node whose inputs have these types (`None` for a missing input or an unknown type).
    #[must_use]
    pub fn new(node: &'a Node, input_types: &'a [Option<ValueType>]) -> BuildContext<'a> {
        BuildContext { node, input_types }
    }

    /// The value of an attribute the node gives.
    #[must_use]
    pub fn attribute(&self, name: &str) -> Option<&AttrValue> {
        self.node.attribute(name).map(|a| &a.value)
    }

    /// Whether the node has its input `i`.
    #[must_use]
    pub fn has_input(&self, i: usize) -> bool {
        self.node.inputs.get(i).is_some_and(Option::is_some)
    }

    /// Whether the node has its output `i`.
    #[must_use]
    pub fn has_output(&self, i: usize) -> bool {
        self.node.outputs.get(i).is_some_and(Option::is_some)
    }

    /// The type of input `i`, when known.
    #[must_use]
    pub fn input_type(&self, i: usize) -> Option<&ValueType> {
        self.input_types.get(i).and_then(Option::as_ref)
    }
}

/// A builder: the nodes of a body for a call, or `None`.
type BuildFn = fn(&BuildContext<'_>) -> Option<Vec<NodeText>>;

/// A builder of a schema for the opsets from `opset` on.
struct Builder {
    name: &'static str,
    since: i64,
    opset: i64,
    build: BuildFn,
}

/// The nodes of a text that the builder writes; the texts of this module parse (the crate's tests build each one).
fn nodes(text: &str) -> Vec<NodeText> {
    let mut p = Parser::new(text);
    p.parse_node_list().expect("a builder's text parses")
}

/// The element type code of a tensor input, when known.
fn elem_code(ctx: &BuildContext<'_>, i: usize) -> Option<i32> {
    ctx.input_type(i).map(|t| t.dtype.format_code())
}

/// `CastLike` 15: `Cast` to the element type of `target_type`.
fn cast_like_15(ctx: &BuildContext<'_>) -> Option<Vec<NodeText>> {
    let to = elem_code(ctx, 1)?;
    Some(nodes(&format!("{{ output = Cast <to = {to}> (input) }}")))
}

/// `CastLike` 19 to 25: the same, with `saturate` from the call.
fn cast_like_19(ctx: &BuildContext<'_>) -> Option<Vec<NodeText>> {
    let to = elem_code(ctx, 1)?;
    Some(nodes(&format!("{{ output = Cast <to = {to}, saturate: int = @saturate> (input) }}")))
}

/// An integer attribute of the call, or a default.
fn int_attr(ctx: &BuildContext<'_>, name: &str, default: i64) -> i64 {
    match ctx.attribute(name) {
        Some(AttrValue::Int(v)) => *v,
        _ => default,
    }
}

/// `Celu` 12: `alpha` as a one-element constant, `Y = alpha * Elu(X / alpha)`.
fn celu_12(ctx: &BuildContext<'_>) -> Option<Vec<NodeText>> {
    let alpha = match ctx.attribute("alpha") {
        Some(AttrValue::Float(v)) => *v,
        _ => CELU_DEFAULT_ALPHA,
    };
    Some(nodes(&format!(
        "{{
            alpha = Constant <value = float[1] {{{alpha:?}}}> ()
            X_alpha = Div (X, alpha)
            Elu_Result = Elu <alpha = 1.0>(X_alpha)
            Y = Mul (alpha, Elu_Result)
        }}"
    )))
}

/// `alpha` of `Celu` when the call does not give it.
const CELU_DEFAULT_ALPHA: f32 = 1.0;

/// `Clip` 13: `Less` and `Where` for each bound the call gives.
fn clip_13(ctx: &BuildContext<'_>) -> Option<Vec<NodeText>> {
    let text = match (ctx.has_input(1), ctx.has_input(2)) {
        (false, false) => "{ output = Identity (input) }",
        (true, false) => {
            "{
                input_less_than_min = Less (input, min)
                output = Where (input_less_than_min, min, input)
            }"
        }
        (false, true) => {
            "{
                input_large_than_max = Less (max, input)
                output = Where (input_large_than_max, max, input)
            }"
        }
        (true, true) => {
            "{
                input_less_than_min = Less (input, min)
                tmp = Where (input_less_than_min, min, input)
                output_large_than_max = Less (max, tmp)
                output = Where (output_large_than_max, max, tmp)
            }"
        }
    };
    Some(nodes(text))
}

/// `Gelu` 20: with `Tanh` when `approximate` is `tanh`, with `Erf` otherwise.
fn gelu_20(ctx: &BuildContext<'_>) -> Option<Vec<NodeText>> {
    let tanh = matches!(ctx.attribute("approximate"), Some(AttrValue::String(s)) if s == b"tanh");
    let text = if tanh {
        "{
            Half = Constant <value = float {0.5}>()
            HalfCast = CastLike (Half, X)
            One = Constant <value = float {1.0}>()
            OneCast = CastLike (One, X)
            TwoOverPi = Constant <value = float {0.63661977236}>()
            TwoOverPiCast = CastLike (TwoOverPi, X)
            C0 = Constant <value = float {0.044715}>()
            C0Cast = CastLike (C0, X)
            SqrtTwoOverPi = Sqrt (TwoOverPiCast)
            Three = Constant <value = float {3.0}>()
            ThreeCast = CastLike (Three, X)
            XCubed = Pow (X, ThreeCast)
            XCubedC0 = Mul (C0Cast, XCubed)
            XC0XCubed = Sum (X, XCubedC0)
            TanhInput = Mul (SqrtTwoOverPi, XC0XCubed)
            ErfApprox = Tanh (TanhInput)
            PhiApprox = Sum (OneCast, ErfApprox)
            MultX = Mul (HalfCast, X)
            Y = Mul (MultX, PhiApprox)
        }"
    } else {
        "{
            Half = Constant <value = float {0.5}>()
            HalfCast = CastLike (Half, X)
            One = Constant <value = float {1.0}>()
            OneCast = CastLike (One, X)
            Two = Constant <value = float {2.0}>()
            TwoCast = CastLike (Two, X)
            SqrtTwo = Sqrt (TwoCast)
            XSqrt = Div (X, SqrtTwo)
            ErfXSqrt = Erf(XSqrt)
            Phi = Sum (OneCast, ErfXSqrt)
            MultX = Mul (HalfCast, X)
            Y = Mul (MultX, Phi)
        }"
    };
    Some(nodes(text))
}

/// The nodes of `Softmax` (`log` false) or `LogSoftmax` (`log` true) over `axis`; `axes_input` is the form of
/// `ReduceMax` from opset 18, whose axes are an input.
fn softmax_family(ctx: &BuildContext<'_>, log: bool, axes_input: bool) -> Vec<NodeText> {
    let axis = int_attr(ctx, "axis", -1);
    let reduce_max = if axes_input {
        "X_ReduceMax = ReduceMax <keepdims = 1> (input, axes)".to_string()
    } else {
        format!("X_ReduceMax = ReduceMax <keepdims = 1, axes = [{axis}]> (input)")
    };
    let tail = if log {
        "X_Log = Log (X_ReduceSum)
         output = Sub (X_Sub, X_Log)"
    } else {
        "output = Div (X_Exp, X_ReduceSum)"
    };
    nodes(&format!(
        "{{
            axes = Constant <value = int64[1] {{{axis}}}> ()
            {reduce_max}
            X_Sub = Sub (input, X_ReduceMax)
            X_Exp = Exp (X_Sub)
            X_ReduceSum = ReduceSum <keepdims = 1> (X_Exp, axes)
            {tail}
        }}"
    ))
}

/// `Softmax` 13 up to opset 17.
fn softmax_13(ctx: &BuildContext<'_>) -> Option<Vec<NodeText>> {
    Some(softmax_family(ctx, false, false))
}

/// `Softmax` 13 from opset 18.
fn softmax_18(ctx: &BuildContext<'_>) -> Option<Vec<NodeText>> {
    Some(softmax_family(ctx, false, true))
}

/// `LogSoftmax` 13 up to opset 17.
fn log_softmax_13(ctx: &BuildContext<'_>) -> Option<Vec<NodeText>> {
    Some(softmax_family(ctx, true, false))
}

/// `LogSoftmax` 13 from opset 18.
fn log_softmax_18(ctx: &BuildContext<'_>) -> Option<Vec<NodeText>> {
    Some(softmax_family(ctx, true, true))
}

/// `epsilon` of `LayerNormalization` when the call does not give it.
const LAYER_NORM_DEFAULT_EPSILON: f32 = 1e-5;
/// Element type codes `stash_type` may take: float and bfloat16.
const STASH_FLOAT: i64 = 1;
const STASH_BFLOAT16: i64 = 16;

/// `LayerNormalization` 17: the input seen as 2D around `axis`, normalized over its second dimension in the type of
/// `stash_type`; `reduce_axes_input` is the form of `ReduceMean` from opset 18.
fn layer_normalization(ctx: &BuildContext<'_>, reduce_axes_input: bool) -> Option<Vec<NodeText>> {
    let t = elem_code(ctx, 0)?;
    let u = int_attr(ctx, "stash_type", STASH_FLOAT);
    if u != STASH_FLOAT && u != STASH_BFLOAT16 {
        return None;
    }
    let axis = int_attr(ctx, "axis", -1);
    let epsilon = match ctx.attribute("epsilon") {
        Some(AttrValue::Float(v)) => *v,
        _ => LAYER_NORM_DEFAULT_EPSILON,
    };
    let reduced_axes = if axis >= 0 { "Sub (Rank, Axis1D)" } else { "Neg (Axis1D)" };
    let means = if reduce_axes_input {
        "Axes_1 = Constant <value = int64[1] {1}> ()
         Mean2D = ReduceMean (XU, Axes_1)
         Square = Mul (XU, XU)
         MeanOfSquare = ReduceMean (Square, Axes_1)"
    } else {
        "Mean2D = ReduceMean <axes = [1]> (XU)
         Square = Mul (XU, XU)
         MeanOfSquare = ReduceMean <axes = [1]> (Square)"
    };
    let bias = if ctx.has_input(2) {
        "B2D = Flatten <axis = 0> (B)
         Biased = Add (Scaled, B2D)"
    } else {
        "Biased = Identity (Scaled)"
    };
    let mean = if ctx.has_output(1) { "Mean = Reshape (Mean2D, ReducedShape)" } else { "" };
    let inv =
        if ctx.has_output(2) { "InvStdDev = Reshape (InvStdDev2D, ReducedShape)" } else { "" };
    Some(nodes(&format!(
        "{{
            FloatEpsilon = Constant <value = float {{{epsilon:?}}}> ()
            Epsilon = Cast <to = {u}> (FloatEpsilon)
            XShape = Shape (X)
            Rank = Size (XShape)
            Zero1D = Constant <value = int64[1] {{0}}> ()
            Axis1D = Constant <value = int64[1] {{{axis}}}> ()
            PrefixShape = Slice (XShape, Zero1D, Axis1D)
            NumReducedAxes = {reduced_axes}
            SuffixShape = ConstantOfShape <value = int64[1] {{1}}> (NumReducedAxes)
            ReducedShape = Concat <axis = 0> (PrefixShape, SuffixShape)
            X2D = Flatten <axis = {axis}> (X)
            XU = Cast <to = {u}> (X2D)
            {means}
            SquareOfMean = Mul (Mean2D, Mean2D)
            Var = Sub (MeanOfSquare, SquareOfMean)
            VarPlusEpsilon = Add (Var, Epsilon)
            StdDev = Sqrt (VarPlusEpsilon)
            Deviation = Sub (XU, Mean2D)
            Normalized = Div (Deviation, StdDev)
            NormalizedT = Cast <to = {t}> (Normalized)
            Scale2D = Flatten <axis = 0> (Scale)
            Scaled = Mul (NormalizedT, Scale2D)
            {bias}
            Y = Reshape (Biased, XShape)
            InvStdDev2D = Reciprocal (StdDev)
            {mean}
            {inv}
        }}"
    )))
}

fn layer_normalization_17(ctx: &BuildContext<'_>) -> Option<Vec<NodeText>> {
    layer_normalization(ctx, false)
}

fn layer_normalization_18(ctx: &BuildContext<'_>) -> Option<Vec<NodeText>> {
    layer_normalization(ctx, true)
}

/// Element type codes `stash_type` of `RMSNormalization` may also take: float16 and double.
const STASH_FLOAT16: i64 = 10;
const STASH_DOUBLE: i64 = 11;

/// `RMSNormalization` 23: the input divided by the root of the mean of its squares over the axes from `axis` on,
/// in the type of `stash_type`, times `scale`.
fn rms_normalization_23(ctx: &BuildContext<'_>) -> Option<Vec<NodeText>> {
    let t = elem_code(ctx, 0)?;
    let u = int_attr(ctx, "stash_type", STASH_FLOAT);
    if ![STASH_FLOAT, STASH_BFLOAT16, STASH_FLOAT16, STASH_DOUBLE].contains(&u) {
        return None;
    }
    let axis = int_attr(ctx, "axis", -1);
    let epsilon = match ctx.attribute("epsilon") {
        Some(AttrValue::Float(v)) => *v,
        _ => LAYER_NORM_DEFAULT_EPSILON,
    };
    let pos_axis = if axis >= 0 { "Identity (Axis)" } else { "Add (Rank, Axis)" };
    Some(nodes(&format!(
        "{{
            FloatEpsilon = Constant <value = float {{{epsilon:?}}}> ()
            Epsilon = Cast <to = {u}> (FloatEpsilon)
            XShape = Shape (X)
            Rank = Size (XShape)
            Axis = Constant <value = int64 {{{axis}}}> ()
            PosAxis = {pos_axis}
            One = Constant <value = int64 {{1}}> ()
            ReduceAxes = Range(PosAxis, Rank, One)
            XU = Cast <to = {u}> (X)
            XSquared = Mul (XU, XU)
            XSquaredMean = ReduceMean (XSquared, ReduceAxes)
            MeanSquareEpsilon = Add (XSquaredMean, Epsilon)
            RMS = Sqrt (MeanSquareEpsilon)
            Normalized = Div (XU, RMS)
            NormalizedT = Cast <to = {t}> (Normalized)
            Y = Mul (NormalizedT, scale)
        }}"
    )))
}

/// A builder, written as a literal so that the table needs no function.
macro_rules! builder {
    ($name:expr, $since:expr, $opset:expr, $build:expr) => {
        Builder { name: $name, since: $since, opset: $opset, build: $build }
    };
}

/// Every builder, by schema and opset.
const BUILDERS: &[Builder] = &[
    builder!("Attention", 23, 23, attention_23),
    builder!("Attention", 24, 24, attention_24),
    builder!("CastLike", 15, 15, cast_like_15),
    builder!("CastLike", 19, 19, cast_like_19),
    builder!("CastLike", 21, 21, cast_like_19),
    builder!("CastLike", 23, 23, cast_like_19),
    builder!("CastLike", 24, 24, cast_like_19),
    builder!("CastLike", 25, 25, cast_like_19),
    builder!("Celu", 12, 12, celu_12),
    builder!("Clip", 13, 13, clip_13),
    builder!("Gelu", 20, 20, gelu_20),
    builder!("LayerNormalization", 17, 17, layer_normalization_17),
    builder!("LayerNormalization", 17, 18, layer_normalization_18),
    builder!("LogSoftmax", 13, 13, log_softmax_13),
    builder!("RMSNormalization", 23, 23, rms_normalization_23),
    builder!("RotaryEmbedding", 23, 23, rotary_embedding_23),
    builder!("LogSoftmax", 13, 18, log_softmax_18),
    builder!("Softmax", 13, 13, softmax_13),
    builder!("Softmax", 13, 18, softmax_18),
];

fn builders_of(s: &OpSchema) -> impl Iterator<Item = &'static Builder> {
    BUILDERS.iter().filter(move |b| {
        s.domain == ONNX_DOMAIN_DEFAULT && b.name == s.name && b.since == s.since_version
    })
}

/// Whether a schema builds its body for each call.
#[must_use]
pub fn has_context_function(s: &OpSchema) -> bool {
    builders_of(s).next().is_some()
}

/// The body of a call (`OpSchema::BuildContextDependentFunction`): the newest builder not newer than `requested`
/// (the schema's version when `None`), or `None` when there is none or it cannot build the body.
#[must_use]
pub fn context_body(
    s: &OpSchema,
    requested: Option<i64>,
    ctx: &BuildContext<'_>,
) -> Option<FunctionText> {
    let version = requested.unwrap_or(s.since_version);
    let b = builders_of(s).filter(|b| b.opset <= version).last()?;
    let nodes = (b.build)(ctx)?;
    Some(FunctionText {
        domain: s.domain.to_string(),
        name: s.name.to_string(),
        inputs: s.inputs.iter().map(|i| i.name.to_string()).collect(),
        outputs: s.outputs.iter().map(|o| o.name.to_string()).collect(),
        attribute: s.attributes.iter().map(|a| a.name.to_string()).collect(),
        opset_import: vec![OpsetText { domain: s.domain.to_string(), version }],
        nodes,
        ..FunctionText::default()
    })
}
