// Origin: 2d0af568b9086b5a7549e9e4186ae8576a4ba5a30f867e91d577798dd6c08033
// Origin: cab5b81c71ff055e5176a1c0838f8dbaaed49506d410d0899a5cf1dedc6766e9
// Origin: 637951e59982054f3e39d579a3b8fff7095a680eec16ac7156d02976808d6b78
// Origin: efd241b6bfd99466678f26dfa5932f2dfa41f38df397c0f11e29e2c03cda69ba
//! Decoding of the tensors of the format (026 FR-090), from the original's tensor utilities and byte order helpers.
//!
//! A tensor keeps its elements in one of four places: `raw_data` (little-endian bytes, borrowed as they are), a typed
//! field of its type (`float_data`, `int32_data`, `int64_data`, `double_data`, `uint64_data`), which is decoded to
//! little-endian bytes, or another file ([`super::external`]), borrowed from the bytes the caller hands. The shape is
//! checked first: no negative dimension, at most eight, a number of elements that fits, and no more than the format's
//! 2 GiB for a tensor inside the file, as the original checks. Then the data is counted against the shape before
//! anything is decoded or reserved: what is reserved is never more than what the file holds. Bools are normalized to
//! 0 and 1, as the original does when it unpacks them. Data in the field of another type, in two fields at once or in
//! a segment is refused; the original would take one of them.

use std::borrow::Cow;

use super::OnnxError;
use super::external::ExternalInfo;
use super::proto::{Ctx, ElemType, TensorProto, parse_entry_with_presence};
use super::wire::{Reader, Repeated};
use crate::tensor::DataType;
use crate::tensor::shape::MAX_RANK;

/// Largest tensor inside a file: the format's limit of 2 GiB.
const MAX_EMBEDDED_BYTES: usize = 1 << 31;
/// Location of a tensor's data in another file.
const EXTERNAL: i64 = 1;
/// Location of a tensor's data inside the file.
const DEFAULT: i64 = 0;

/// The typed fields of the data of a tensor.
const FLOAT_DATA: u32 = 4;
const INT32_DATA: u32 = 5;
const STRING_DATA: u32 = 6;
const INT64_DATA: u32 = 7;
const RAW_DATA: u32 = 9;
const DOUBLE_DATA: u32 = 10;
const UINT64_DATA: u32 = 11;

/// The fields of a tensor as read.
#[derive(Default)]
struct RawTensor<'a> {
    name: &'a str,
    dims: Vec<i64>,
    data_type: i32,
    raw: Option<&'a [u8]>,
    typed: Vec<(u32, Repeated<'a>)>,
    external: Vec<(&'a str, &'a str)>,
    location: i64,
    segment: bool,
}

/// Reads a tensor.
pub(crate) fn parse_tensor<'a>(
    bytes: &'a [u8],
    ctx: &mut Ctx<'a, '_>,
    depth: usize,
) -> Result<TensorProto<'a>, OnnxError> {
    ctx.count_tensor()?;
    let depth = ctx.deeper(depth)?;
    let mut t = RawTensor::default();
    let mut r = Reader::new(bytes);
    while let Some((field, v)) = r.field()? {
        match field {
            1 => {
                let dims = Repeated::of(v);
                if t.dims.len() + dims.count_varints()? > MAX_RANK {
                    return Err(OnnxError::RankTooLarge {
                        value: t.name.to_string(),
                        rank: MAX_RANK + 1,
                    });
                }
                dims.varints(field, |d| t.dims.push(d as i64))?;
            }
            2 => t.data_type = v.as_i32(field)?,
            3 => t.segment = true,
            8 => t.name = v.as_str(field)?,
            RAW_DATA => {
                if t.raw.replace(v.as_bytes(field)?).is_some() {
                    return Err(OnnxError::DuplicateField { message: "tensor", field: "raw_data" });
                }
            }
            FLOAT_DATA | INT32_DATA | STRING_DATA | INT64_DATA | DOUBLE_DATA | UINT64_DATA => {
                t.typed.push((field, Repeated::of(v)));
            }
            13 => {
                let (key, value) = parse_entry_with_presence(v.as_bytes(field)?, ctx, depth)?;
                let (Some(key), Some(value)) = (key, value) else {
                    return Err(OnnxError::ExternalEntry {
                        tensor: t.name.to_string(),
                        reason: "an entry without its key or its value".into(),
                    });
                };
                t.external.push((key, value));
            }
            14 => t.location = v.as_i64(field)?,
            _ => {}
        }
    }
    decode(t, ctx)
}

/// The number of elements of the tensor's shape, checked.
fn element_count(t: &RawTensor<'_>) -> Result<usize, OnnxError> {
    let mut count = 1usize;
    for &d in &t.dims {
        if d < 0 {
            return Err(OnnxError::NegativeDim { value: t.name.to_string(), dim: d });
        }
        let d = usize::try_from(d)
            .map_err(|_| OnnxError::TensorTooLarge { tensor: t.name.to_string() })?;
        count = count
            .checked_mul(d)
            .filter(|&c| c <= i64::MAX as usize)
            .ok_or_else(|| OnnxError::TensorTooLarge { tensor: t.name.to_string() })?;
    }
    Ok(count)
}

/// The typed field that holds the elements of a type.
fn typed_field(elem: ElemType) -> u32 {
    match elem {
        ElemType::Tensor(DataType::F32) => FLOAT_DATA,
        ElemType::Tensor(DataType::F64) => DOUBLE_DATA,
        ElemType::Tensor(DataType::I64) => INT64_DATA,
        ElemType::Tensor(DataType::U32 | DataType::U64) => UINT64_DATA,
        ElemType::Tensor(
            DataType::Bool
            | DataType::I8
            | DataType::U8
            | DataType::I16
            | DataType::U16
            | DataType::I32,
        )
        | ElemType::Float16
        | ElemType::BFloat16 => INT32_DATA,
    }
}

fn decode<'a>(t: RawTensor<'a>, ctx: &Ctx<'a, '_>) -> Result<TensorProto<'a>, OnnxError> {
    let name = t.name;
    let elem = ElemType::of(t.data_type, name)?;
    let count = element_count(&t)?;
    let bytes = count
        .checked_mul(elem.size())
        .ok_or_else(|| OnnxError::TensorTooLarge { tensor: name.to_string() })?;
    let wrong_field = || OnnxError::TensorDataField { tensor: name.to_string() };
    if t.segment {
        return Err(wrong_field());
    }
    let data: Cow<'a, [u8]> = match t.location {
        EXTERNAL => {
            if t.raw.is_some() || !t.typed.is_empty() {
                return Err(wrong_field());
            }
            let info = ExternalInfo::from_entries(name, &t.external)?;
            let span = info.resolve(name, ctx.files)?;
            check_len(name, bytes, span.len())?;
            Cow::Borrowed(span)
        }
        DEFAULT => {
            if bytes > MAX_EMBEDDED_BYTES {
                return Err(OnnxError::TensorTooLarge { tensor: name.to_string() });
            }
            if !t.external.is_empty() {
                return Err(wrong_field());
            }
            match (t.raw, t.typed.as_slice()) {
                (Some(raw), []) => {
                    check_len(name, bytes, raw.len())?;
                    Cow::Borrowed(raw)
                }
                (None, typed) => Cow::Owned(decode_typed(name, elem, count, typed)?),
                (Some(_), _) => return Err(wrong_field()),
            }
        }
        _ => return Err(wrong_field()),
    };
    let data = if elem == ElemType::Tensor(DataType::Bool) { normalize_bools(data) } else { data };
    Ok(TensorProto { name, elem, dims: t.dims, data })
}

fn check_len(name: &str, expected: usize, actual: usize) -> Result<(), OnnxError> {
    if expected == actual {
        Ok(())
    } else {
        Err(OnnxError::TensorDataMismatch { tensor: name.to_string(), expected, actual })
    }
}

/// The elements of the typed fields as little-endian bytes. Their number is counted before anything is reserved.
fn decode_typed(
    name: &str,
    elem: ElemType,
    count: usize,
    typed: &[(u32, Repeated<'_>)],
) -> Result<Vec<u8>, OnnxError> {
    let field = typed_field(elem);
    if typed.iter().any(|(f, _)| *f != field) {
        return Err(OnnxError::TensorDataField { tensor: name.to_string() });
    }
    let parts = typed.iter().map(|(_, r)| r);
    let present = match field {
        FLOAT_DATA => parts.map(|r| r.count_fixed(field, 4)).sum::<Result<usize, _>>()?,
        DOUBLE_DATA => parts.map(|r| r.count_fixed(field, 8)).sum::<Result<usize, _>>()?,
        _ => parts.map(Repeated::count_varints).sum::<Result<usize, _>>()?,
    };
    if present != count {
        return Err(OnnxError::TensorDataMismatch {
            tensor: name.to_string(),
            expected: count,
            actual: present,
        });
    }
    let size = elem.size();
    let mut out = Vec::with_capacity(count * size);
    for (_, r) in typed {
        match field {
            FLOAT_DATA => r.fixed(field, 4, |b| out.extend_from_slice(b))?,
            DOUBLE_DATA => r.fixed(field, 8, |b| out.extend_from_slice(b))?,
            // An int32 element is written sign-extended to 64 bits and holds a narrower type in its low bytes.
            _ => r.varints(field, |v| out.extend_from_slice(&v.to_le_bytes()[..size]))?,
        }
    }
    Ok(out)
}

/// Bools as 0 and 1: any other byte is true.
fn normalize_bools(data: Cow<'_, [u8]>) -> Cow<'_, [u8]> {
    if data.iter().all(|&b| b <= 1) {
        data
    } else {
        Cow::Owned(data.iter().map(|&b| u8::from(b != 0)).collect())
    }
}
