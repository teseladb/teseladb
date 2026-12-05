// Origin: 41a78737fd6a8387e0386773859c2d290a6ccd048926f4954d592f92d112d03d
// Origin: 2dc04a892f3a4013299904f52a8b61c16d341aa922a4949c960a79771d89cbb8
// Origin: 8f7961807a124d5f1cf1355b1db0560e341746ecda3bb60dae460b4af54502ff
// Origin: de5ed8db265a93b976537fb31dd10cf33c16d3a5479ae5767a8f0b1d92f95479
//! The builders of `RotaryEmbedding` 23 and `Attention` 23 and 24 (026 FR-090, FR-117): each body is written line by
//! line as the format's `FunctionBuilder` adds it, `Const1D` and `Const` included, and `Attention` appends the bias of
//! the mask and the causal bias as `AttentionAppendFunctionCausalMask` does.

use super::{BuildContext, elem_code, int_attr, nodes};
use crate::model::AttrValue;
use crate::shape::parser::proto::NodeText;

/// The nodes of a body written line by line, as the format's `FunctionBuilder` adds them.
fn body_of(lines: &[String]) -> Vec<NodeText> {
    nodes(&format!("{{\n{}\n}}", lines.join("\n")))
}

/// `FunctionBuilder::Const1D` of an integer: a one-element `int64` tensor.
fn const_1d(name: &str, v: i64) -> String {
    format!("{name} = Constant <value = int64[1] {{{v}}}> ()")
}

/// `FunctionBuilder::Const1D` of a float: a one-element `float` tensor.
fn const_1d_float(name: &str, v: f32) -> String {
    format!("{name} = Constant <value = float[1] {{{v:?}}}> ()")
}

/// A float attribute of the call, when it gives one.
fn float_attr(ctx: &BuildContext<'_>, name: &str) -> Option<f32> {
    match ctx.attribute(name) {
        Some(AttrValue::Float(v)) => Some(*v),
        _ => None,
    }
}

/// Element type codes of the format the bodies below name.
const ELEM_FLOAT: i32 = 1;
const ELEM_BOOL: i32 = 9;
const ELEM_FLOAT16: i32 = 10;
const ELEM_DOUBLE: i32 = 11;
const ELEM_BFLOAT16: i32 = 16;
const ELEM_INT64: i32 = 7;

/// `RotaryEmbedding` 23: the input seen as `(batch, sequence, heads, head size)` (a 3D input reshaped with
/// `num_heads`, a 4D one transposed), its first `rotary_embedding_dim` values rotated by the cosine and sine caches
/// (gathered with `position_ids` when the call gives them), in halves or interleaved. Needs the rank of `X`.
pub(super) fn rotary_embedding_23(ctx: &BuildContext<'_>) -> Option<Vec<NodeText>> {
    let interleaved = int_attr(ctx, "interleaved", 0) != 0;
    let rotary_embedding_dim = int_attr(ctx, "rotary_embedding_dim", 0);
    let num_heads = int_attr(ctx, "num_heads", 0);
    let is_4d = match ctx.input_type(0)?.shape.as_ref()?.rank() {
        4 => true,
        3 => false,
        _ => return None,
    };
    let mut b =
        vec![const_1d("Zero1D", 0), const_1d("NumHeads", num_heads), const_1d("NegOne", -1)];
    if is_4d {
        b.push("XIn = Transpose <perm = [0, 2, 1, 3]> (X)".into());
    } else {
        b.push("NewShape = Concat <axis = 0> (Zero1D, Zero1D, NumHeads, NegOne)".into());
        b.push("XIn = Reshape (X, NewShape)".into());
    }
    b.push("HeadSize = Shape <start = 3, end = 4> (XIn)".into());
    b.push(if rotary_embedding_dim > 0 {
        const_1d("RotaryEmbedDim", rotary_embedding_dim)
    } else {
        "RotaryEmbedDim = Identity(HeadSize)".into()
    });
    b.push(const_1d("Two1D", 2));
    b.push("NoRotateLength = Sub(HeadSize, RotaryEmbedDim)".into());
    b.push("RotateSplitLengths = Concat <axis = 0> (RotaryEmbedDim, NoRotateLength)".into());
    b.push("XToRotate, XNoRotate = Split <axis = -1> (XIn, RotateSplitLengths)".into());
    let gather = if ctx.has_input(3) { "Gather" } else { "Identity" };
    let ids = if ctx.has_input(3) { ", position_ids" } else { "" };
    b.push(format!("CosCacheGather = {gather}(cos_cache{ids})"));
    b.push(format!("SinCacheGather = {gather}(sin_cache{ids})"));
    b.push("RotaryEmbedDimHalf = Div(RotaryEmbedDim, Two1D)".into());
    b.push(format!("RotaryEmbedDimHalfInt = Cast <to = {ELEM_INT64}> (RotaryEmbedDimHalf)"));
    for cache in ["Cos", "Sin"] {
        b.push(format!(
            "{cache}CacheSliced = Slice({cache}CacheGather, Zero1D, RotaryEmbedDimHalfInt, Two1D)"
        ));
    }
    for cache in ["Cos", "Sin"] {
        b.push(format!("{cache}CacheUnsqueezed = Unsqueeze({cache}CacheSliced, Two1D)"));
    }
    rotary_rotation(&mut b, interleaved);
    b.push(if is_4d {
        "YTransposed = Transpose <perm = [0, 2, 1, 3]> (XConcat)".into()
    } else {
        "YTransposed = Identity(XConcat)".into()
    });
    b.push("XShape = Shape(X)".into());
    b.push("Y = Reshape(YTransposed, XShape)".into());
    Some(body_of(&b))
}

/// The rotation of `RotaryEmbedding`: `real = cos x1 - sin x2`, `imag = sin x1 + cos x2`, with `x1` and `x2` the two
/// halves of the part to rotate or its even and odd elements, put back in place and joined to the part not rotated.
fn rotary_rotation(b: &mut Vec<String>, interleaved: bool) {
    if interleaved {
        b.push(const_1d("One1D", 1));
        b.push(const_1d("AxesRotaryDim", 3));
        b.push("RotaryEmbedDimInclusive = Add(RotaryEmbedDim, One1D)".into());
        b.push("X1 = Slice(XToRotate, Zero1D, RotaryEmbedDim, AxesRotaryDim, Two1D)".into());
        b.push(
            "X2 = Slice(XToRotate, One1D, RotaryEmbedDimInclusive, AxesRotaryDim, Two1D)".into(),
        );
    } else {
        b.push("X1, X2 = Split <axis = -1, num_outputs = 2> (XToRotate)".into());
    }
    for line in [
        "CosX1 = Mul(CosCacheUnsqueezed, X1)",
        "SinX2 = Mul(SinCacheUnsqueezed, X2)",
        "Real = Sub(CosX1, SinX2)",
        "SinX1 = Mul(SinCacheUnsqueezed, X1)",
        "CosX2 = Mul(CosCacheUnsqueezed, X2)",
        "Imaginary = Add(SinX1, CosX2)",
    ] {
        b.push(line.into());
    }
    if interleaved {
        for line in [
            "RealInterleave = Unsqueeze(Real, NegOne)",
            "ImaginaryInterleave = Unsqueeze(Imaginary, NegOne)",
            "XRotatedInterleavedConcat = Concat <axis = -1> (RealInterleave, ImaginaryInterleave)",
            "XRotatedShape = Shape(XToRotate)",
            "XRotated = Reshape(XRotatedInterleavedConcat, XRotatedShape)",
        ] {
            b.push(line.into());
        }
    } else {
        b.push("XRotated = Concat <axis = -1> (Real, Imaginary)".into());
    }
    b.push("XConcat = Concat <axis = -1> (XRotated, XNoRotate)".into());
}

/// What the `Attention` builders read of the call.
struct AttentionCall {
    t1: i32,
    softmax_precision: i64,
    is_3d: bool,
    q_num_heads: i64,
    kv_num_heads: i64,
    scale: Option<f32>,
    softcap: f32,
}

impl AttentionCall {
    fn of(ctx: &BuildContext<'_>) -> Option<AttentionCall> {
        let t1 = elem_code(ctx, 0)?;
        let softmax_precision = int_attr(ctx, "softmax_precision", i64::from(t1));
        let precisions = [ELEM_FLOAT, ELEM_BFLOAT16, ELEM_FLOAT16, ELEM_DOUBLE].map(i64::from);
        if !precisions.contains(&softmax_precision) {
            return None;
        }
        let q_num_heads = int_attr(ctx, "q_num_heads", 0);
        let kv_num_heads = int_attr(ctx, "kv_num_heads", 0);
        Some(AttentionCall {
            t1,
            softmax_precision,
            is_3d: q_num_heads > 0 && kv_num_heads > 0,
            q_num_heads,
            kv_num_heads,
            scale: float_attr(ctx, "scale"),
            softcap: float_attr(ctx, "softcap").unwrap_or(0.0),
        })
    }
}

/// `Attention` 23 (`padding` false) and 24 (`padding` true, which pads a short mask and reads `nonpad_kv_seqlen`):
/// scaled dot-product attention with the caches, the mask, the causal bias, grouped heads and the softcap.
fn attention(ctx: &BuildContext<'_>, padding: bool) -> Option<Vec<NodeText>> {
    let call = AttentionCall::of(ctx)?;
    let mut b = Vec::new();
    attention_inputs(&mut b, &call, padding);
    attention_caches(&mut b, ctx);
    attention_mask(&mut b, ctx, padding)?;
    let bias = if padding && ctx.has_input(6) {
        for line in [
            "KVSeqLenExpanded = Unsqueeze(nonpad_kv_seqlen, One1D)",
            "KVSeqLen0D = Squeeze(KVSeqLen)",
            "Zero0D = Constant <value = int64 {0}> ()",
            "One0D = Constant <value = int64 {1}> ()",
            "Range = Range(Zero0D, KVSeqLen0D, One0D)",
            "PaddingMaskBool = Less(Range, KVSeqLenExpanded)",
            "PaddingMaskFloat = Where(PaddingMaskBool, ScalarZero, FloatNegInf)",
            "PaddingMask3D = Unsqueeze(PaddingMaskFloat, One1D)",
            "PaddingMask4D = Unsqueeze(PaddingMask3D, One1D)",
            "AttnBiasCausalPad = Add(AttnBiasCausalOrNot, PaddingMask4D)",
        ] {
            b.push(line.into());
        }
        "AttnBiasCausalPad"
    } else if padding {
        b.push("AttnBiasCausalPad = Identity(AttnBiasCausalOrNot)".into());
        "AttnBiasCausalPad"
    } else {
        "AttnBiasCausalOrNot"
    };
    b.push(format!("AttnBiasT = Cast <to = {}> ({bias})", call.t1));
    attention_heads(&mut b);
    attention_scores(&mut b, ctx, &call);
    Some(body_of(&b))
}

/// The inputs seen as `(batch, heads, sequence, head size)` and the scale, `1 / sqrt(head size)` by default.
fn attention_inputs(b: &mut Vec<String>, call: &AttentionCall, padding: bool) {
    b.push("BatchSize = Shape <start = 0, end = 1> (Q)".into());
    b.push("QSeqLen = Shape <start = -2, end = -1> (Q)".into());
    b.push("KVSeqLen = Shape <start = -2, end = -1> (K)".into());
    if call.is_3d {
        b.push(const_1d("QNumHeadsAttr", call.q_num_heads));
        b.push(const_1d("KVNumHeadsAttr", call.kv_num_heads));
        b.push(const_1d("NegOne", -1));
        b.push(
            "QIntermediateShape = Concat <axis = 0> (BatchSize, QSeqLen, QNumHeadsAttr, NegOne)"
                .into(),
        );
        b.push(
            "KVIntermediateShape = Concat <axis = 0> (BatchSize, KVSeqLen, KVNumHeadsAttr, NegOne)"
                .into(),
        );
        b.push("QIntermediate = Reshape (Q, QIntermediateShape)".into());
        b.push("KIntermediate = Reshape (K, KVIntermediateShape)".into());
        b.push("VIntermediate = Reshape (V, KVIntermediateShape)".into());
        for x in ["Q", "K", "V"] {
            b.push(format!("{x}Reshaped = Transpose <perm = [0, 2, 1, 3]> ({x}Intermediate)"));
        }
    } else {
        for x in ["Q", "K", "V"] {
            b.push(format!("{x}Reshaped = Identity({x})"));
        }
    }
    b.push("QNumHeads = Shape <start = 1, end = 2> (QReshaped)".into());
    b.push("KVNumHeads = Shape <start = 1, end = 2> (KReshaped)".into());
    b.push("QKHeadSize = Shape <start = 3, end = 4> (QReshaped)".into());
    b.push(format!("QKHeadSizeF = Cast <to = {ELEM_FLOAT}> (QKHeadSize)"));
    b.push("VHeadSize = Shape <start = 3, end = 4> (VReshaped)".into());
    b.push("SqrtHeadSize = Sqrt(QKHeadSizeF)".into());
    b.push(const_1d("One1D", 1));
    if padding {
        b.push(const_1d("NegOne1D", -1));
    }
    b.push(const_1d_float("One1DF", 1.0));
    b.push(const_1d("Zero1D", 0));
    b.push("CalculatedScale = Div(One1DF, SqrtHeadSize)".into());
    b.push(format!("ScaleF = Constant <value = float {{{:?}}}> ()", call.scale.unwrap_or(1.0)));
    b.push(if call.scale.is_some() {
        "ScaleFactor = Identity(ScaleF)".into()
    } else {
        "ScaleFactor = Identity(CalculatedScale)".into()
    });
    b.push("ScaleFactorSqrt = Sqrt(ScaleFactor)".into());
    b.push(format!("ScaleFactorF = Cast <to = {}> (ScaleFactorSqrt)", call.t1));
}

/// The key and value caches: the past ones, when the call gives them, followed by the new key and value.
fn attention_caches(b: &mut Vec<String>, ctx: &BuildContext<'_>) {
    if ctx.has_input(4) {
        b.push("PresentKey = Concat <axis = 2> (past_key, KReshaped)".into());
        b.push("PastKVSeqLen =  Shape <start = -2, end = -1> (past_key)".into());
    } else {
        b.push("PresentKey = Identity (KReshaped)".into());
        b.push(const_1d("PastKVSeqLen", 0));
    }
    if ctx.has_output(1) {
        b.push("present_key = Identity (PresentKey)".into());
    }
    b.push(if ctx.has_input(5) {
        "PresentValue = Concat <axis = 2> (past_value, VReshaped)".into()
    } else {
        "PresentValue = Identity (VReshaped)".into()
    });
    if ctx.has_output(2) {
        b.push("present_value = Identity (PresentValue)".into());
    }
}

/// `AttentionAppendFunctionCausalMask`: the bias of the mask (a boolean mask as zero or minus infinity, padded to
/// the total sequence with minus infinity when `padding`) and the causal bias when `is_causal`; `None` when the
/// mask's type is not known.
fn attention_mask(b: &mut Vec<String>, ctx: &BuildContext<'_>, padding: bool) -> Option<()> {
    b.push("NewKVSeqLen =  Shape <start = -2, end = -1> (PresentKey)".into());
    b.push("AttnBiasShape = Concat <axis = 0> (QSeqLen, NewKVSeqLen)".into());
    b.push(const_1d_float("FloatNegInf", f32::NEG_INFINITY));
    b.push(const_1d_float("ScalarZero", 0.0));
    if ctx.has_input(3) {
        b.push(if elem_code(ctx, 3)? == ELEM_BOOL {
            "AttnBiasShort = Where(attn_mask, ScalarZero, FloatNegInf)".into()
        } else {
            "AttnBiasShort = Identity(attn_mask)".into()
        });
        if padding {
            for line in [
                "MaskKVSeqLen = Shape <start = -1> (attn_mask)",
                "PaddingKVSeqLen = Sub(NewKVSeqLen, MaskKVSeqLen)",
                "Pads = Concat <axis = 0> (Zero1D, PaddingKVSeqLen)",
                "FloatNegInfCast = CastLike(FloatNegInf, AttnBiasShort)",
                "AttnBias = Pad(AttnBiasShort, Pads, FloatNegInfCast, NegOne1D)",
            ] {
                b.push(line.into());
            }
        } else {
            b.push("AttnBias = Identity(AttnBiasShort)".into());
        }
    } else {
        b.push("AttnBias = ConstantOfShape(AttnBiasShape)".into());
    }
    if int_attr(ctx, "is_causal", 0) == 1 {
        b.push(const_1d("Zero", 0));
        b.push(const_1d("One", 1));
        for line in [
            "ZeroNoDim = Squeeze(Zero, Zero)",
            "OneNoDim = Squeeze(One, Zero)",
            "SequenceLength = Gather(AttnBiasShape, ZeroNoDim)",
            "TotalSequenceLength = Gather(AttnBiasShape, OneNoDim)",
            "RangeRow = Range(ZeroNoDim, SequenceLength, OneNoDim)",
            "RangeRow2D = Unsqueeze(RangeRow, One)",
            "RangeCol = Range(ZeroNoDim, TotalSequenceLength, OneNoDim)",
            "RangeCol2D = Unsqueeze(RangeCol, Zero)",
            "RangeRow2DPast = Add(RangeRow2D, PastKVSeqLen)",
            "BoolMaskTri = Less(RangeRow2DPast, RangeCol2D)",
            "MaskTri = Where(BoolMaskTri, FloatNegInf, ScalarZero)",
            "AttnBiasCausalOrNot = Add(AttnBias, MaskTri)",
        ] {
            b.push(line.into());
        }
    } else {
        b.push("AttnBiasCausalOrNot = Identity(AttnBias)".into());
    }
    Some(())
}

/// Grouped heads: the key and value heads repeated up to the query heads when they divide them.
fn attention_heads(b: &mut Vec<String>) {
    b.push("NGQACond1 = Equal(QNumHeads, KVNumHeads)".into());
    b.push("GQACond1 = Not(NGQACond1)".into());
    b.push("DivNumHeads = Div(QNumHeads, KVNumHeads)".into());
    b.push(format!("IDivNumHeads = Cast <to = {ELEM_INT64}> (DivNumHeads)"));
    for line in [
        "RemainderNumHeads = Mod(QNumHeads, KVNumHeads)",
        "GQACond2 = Equal(RemainderNumHeads, Zero1D)",
        "GQACond = And(GQACond1, GQACond2)",
        "InterleaveDim = Where(GQACond, IDivNumHeads, One1D)",
    ] {
        b.push(line.into());
    }
    b.push(const_1d("Two1D", 2));
    for line in [
        "KUnsqueezed = Unsqueeze(PresentKey, Two1D)",
        "VUnsqueezed = Unsqueeze(PresentValue, Two1D)",
        "KExpandShape = Concat <axis = 0> (BatchSize, KVNumHeads, InterleaveDim, NewKVSeqLen, QKHeadSize)",
        "KExpanded = Expand(KUnsqueezed, KExpandShape)",
        "VExpandShape = Concat <axis = 0> (BatchSize, KVNumHeads, InterleaveDim, NewKVSeqLen, VHeadSize)",
        "VExpanded = Expand(VUnsqueezed, VExpandShape)",
        "KAttentionShape = Concat <axis = 0> (BatchSize, QNumHeads, NewKVSeqLen, QKHeadSize)",
        "VAttentionShape = Concat <axis = 0> (BatchSize, QNumHeads, NewKVSeqLen, VHeadSize)",
        "KAttentionInput = Reshape(KExpanded, KAttentionShape)",
        "VAttentionInput = Reshape(VExpanded, VAttentionShape)",
    ] {
        b.push(line.into());
    }
}

/// The scores `Q K^T` scaled, capped with `softcap`, biased, through `Softmax` in `softmax_precision`, times `V`;
/// `qk_matmul_output` at the step `qk_matmul_output_mode` names, and `Y` back in 3D for a 3D call.
fn attention_scores(b: &mut Vec<String>, ctx: &BuildContext<'_>, call: &AttentionCall) {
    let t1 = call.t1;
    b.push("KTranspose = Transpose <perm = [0, 1, 3, 2]> (KAttentionInput)".into());
    b.push("QScaled = Mul(QReshaped, ScaleFactorF)".into());
    b.push("KScaled = Mul(KTranspose, ScaleFactorF)".into());
    b.push("QKAttnWeight = MatMul(QScaled, KScaled)".into());
    b.push(format!("QKAttnCast = Cast <to = {t1}> (QKAttnWeight)"));
    let capped = call.softcap != 0.0;
    if capped {
        b.push(const_1d_float("Softcap", call.softcap));
        b.push(format!("SoftcapF = Cast <to = {t1}> (Softcap)"));
        b.push("SoftcapDiv = Div(QKAttnCast, SoftcapF)".into());
        b.push("SoftcapTanh = Tanh(SoftcapDiv)".into());
        b.push("QKAttnSoftcapped = Mul(SoftcapTanh, SoftcapF)".into());
        b.push("QKAttnWeightSoftcap = Add(QKAttnSoftcapped, AttnBiasT)".into());
    } else {
        b.push("QKAttnWeightSoftcap = Add(QKAttnCast, AttnBiasT)".into());
    }
    b.push(format!("SoftmaxCast = Cast <to = {}> (QKAttnWeightSoftcap)", call.softmax_precision));
    b.push("AttnWeightSoftmax = Softmax (SoftmaxCast)".into());
    b.push(format!("SoftmaxOut = Cast <to = {t1}> (AttnWeightSoftmax)"));
    if ctx.has_output(3) {
        let source = match int_attr(ctx, "qk_matmul_output_mode", 0) {
            1 if capped => "QKAttnSoftcapped",
            1 => "QKAttnCast",
            2 => "QKAttnWeightSoftcap",
            3 => "AttnWeightSoftmax",
            _ => "QKAttnWeight",
        };
        b.push(format!("qk_matmul_output = Identity({source})"));
    }
    b.push("YPreReshape = MatMul(SoftmaxOut, VAttentionInput)".into());
    if call.is_3d {
        b.push("YTranspose = Transpose <perm = [0, 2, 1, 3]> (YPreReshape)".into());
        b.push("YNewShape = Concat <axis = 0> (Zero1D, Zero1D, NegOne)".into());
        b.push("Y = Reshape(YTranspose, YNewShape)".into());
    } else {
        b.push("Y = Identity(YPreReshape)".into());
    }
}

pub(super) fn attention_23(ctx: &BuildContext<'_>) -> Option<Vec<NodeText>> {
    attention(ctx, false)
}

pub(super) fn attention_24(ctx: &BuildContext<'_>) -> Option<Vec<NodeText>> {
    attention(ctx, true)
}
