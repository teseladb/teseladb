// Origin: 50040eb855f5e096f228c83cb2fab146638c88f35cb950740109a438729e3b37
// Origin: cdea57adc9fbd1599ec3a95653ee1c2ca186bb6aa882ba25fe23dd8734db57a6
// Origin: 6638899b14dfe91a9abafdd2e6a63f337a69db6ff819a04037c675b03dacf420
// Origin: c0b3f8f946776763996ab15c20321a7683a91cac0e4413de1e5f21d2b77fa3c1
//! Tests of the reader of the format (026 T209, FR-090).
//!
//! First the original's tests of tensor decoding and external data, translated: the offset and length of external
//! data, a tensor unpacked from each of its fields, bools normalized to 0 and 1, tensors with external data, the
//! validation of an external location, the data size against the shape, and the decoding of the typed fields to
//! little-endian bytes (the original's tests of byte order, whose swapping has no counterpart: the reader reads
//! little-endian on any host). An external location is a plain file name here, where the original takes a path inside
//! the model's directory (`contracts/graph-runtime.md`; T210): the cases with subdirectories are refused. The string
//! tensors of the original are refused too, being outside the executor's types. Then the original's model loading
//! tests about domains, opsets and local functions. Then the executor's own cases of T209 and a mutation test.

use std::borrow::Cow;

use super::build::*;
use super::external::{ExternalInfo, validate_location};
use super::wire::Writer;
use super::{
    AttributeKind, AttributeValue, DimProto, ElemType, ExternalFiles, ExternalRefusal, Limits,
    Model, NoExternalFiles, OnnxError, TensorProto, read_model,
};
use crate::tensor::DataType;
use teseladb_names::{ONNX_DOMAIN_CONTRIB, ONNX_DOMAIN_ML, ONNX_DOMAIN_STANDARD};

/// External files handed by name, each with its bytes or a refusal.
struct Files<'a>(Vec<(&'static str, Result<&'a [u8], ExternalRefusal>)>);

impl<'a> ExternalFiles<'a> for Files<'a> {
    fn file(&self, name: &str) -> Result<&'a [u8], ExternalRefusal> {
        self.0.iter().find(|(n, _)| *n == name).map_or(Err(ExternalRefusal::Missing), |(_, f)| *f)
    }
}

fn opset13() -> Writer {
    opset("", 13)
}

/// A model whose graph reads the weight `w`.
fn model_with_initializer(t: &Writer) -> Vec<u8> {
    let g = graph(
        "g",
        &[node("Identity", &["w"], &["y"])],
        std::slice::from_ref(t),
        &[],
        &[value_info("y", FLOAT, &[])],
    );
    model(8, &[opset13()], &g).finish()
}

fn read<'a>(bytes: &'a [u8], files: &dyn ExternalFiles<'a>) -> Result<Model<'a>, OnnxError> {
    read_model(bytes, &Limits::default(), files)
}

fn read_initializer<'a>(
    bytes: &'a [u8],
    files: &dyn ExternalFiles<'a>,
) -> Result<TensorProto<'a>, OnnxError> {
    read(bytes, files).map(|m| m.graph.initializers[0].clone())
}

// TensorProtoUtilsTest.ParseExternalDataInfoOffsetAndLength.

fn parse_offset_and_length(offset: &str, length: &str) -> Result<(u64, Option<u64>), String> {
    let entries = [("location", "test.bin"), ("offset", offset), ("length", length)];
    ExternalInfo::from_entries("t", &entries)
        .map(|i| (i.offset, i.length))
        .map_err(|e| e.to_string())
}

#[test]
fn parse_external_data_info_offset_and_length() {
    assert_eq!(parse_offset_and_length("0", "0"), Ok((0, Some(0))));
    assert_eq!(parse_offset_and_length("0", "1024"), Ok((0, Some(1024))));
    assert_eq!(parse_offset_and_length("0", &u64::MAX.to_string()), Ok((0, Some(u64::MAX))));
    assert_eq!(parse_offset_and_length("1024", "1024"), Ok((1024, Some(1024))));
    assert_eq!(
        parse_offset_and_length(&i64::MAX.to_string(), "1024"),
        Ok((i64::MAX as u64, Some(1024)))
    );
    let two_to_the_65th = "36893488147419103232";
    assert!(parse_offset_and_length(two_to_the_65th, "0").unwrap_err().contains("failed to parse"));
    assert!(parse_offset_and_length("0", two_to_the_65th).unwrap_err().contains("failed to parse"));
    // Text that is not a decimal number, signs included.
    assert!(parse_offset_and_length("-1", "0").is_err());
    assert!(parse_offset_and_length("0x10", "0").is_err());
    // A key the format does not have, a key without its value, and no location.
    assert!(
        ExternalInfo::from_entries("t", &[("location", "a.bin"), ("prepacked_x", "1")]).is_err()
    );
    assert!(ExternalInfo::from_entries("t", &[("offset", "0")]).is_err());
}

// TensorProtoUtilsTest.UnpackTensor.

#[test]
fn unpack_tensor() {
    let mut t = Writer::new();
    t.packed_ints(1, &[1]).int(2, i64::from(BOOL)).packed_ints(5, &[1]).string(8, "w");
    let file = model_with_initializer(&t);
    let w = read_initializer(&file, &NoExternalFiles).unwrap();
    assert_eq!(w.elem, ElemType::Tensor(DataType::Bool));
    assert_eq!(&*w.data, [1]);

    for (elem, size) in [(FLOAT, 4usize), (DOUBLE, 8)] {
        let raw: Vec<u8> = if size == 4 {
            f32_bytes(&[1.1, 2.2, 3.3, 4.4])
        } else {
            [1.1f64, 2.2, 3.3, 4.4].iter().flat_map(|v| v.to_le_bytes()).collect()
        };
        let file = model_with_initializer(&tensor_raw("w", elem, &[4], &raw));
        let w = read_initializer(&file, &NoExternalFiles).unwrap();
        assert_eq!(&*w.data, raw.as_slice());
        assert!(matches!(w.data, Cow::Borrowed(_)), "raw data is not copied");
    }

    // A string tensor: outside the executor's types.
    let mut s = Writer::new();
    s.packed_ints(1, &[2]).int(2, i64::from(STRING)).string(6, "a").string(6, "b").string(8, "w");
    let file = model_with_initializer(&s);
    assert_eq!(
        read_initializer(&file, &NoExternalFiles),
        Err(OnnxError::UnsupportedElementType { value: "w".into(), code: STRING })
    );
}

// TensorProtoUtilsTest.UnpackBoolTensorWithRawDataNormalizesToZeroOne.

#[test]
fn unpack_bool_tensor_with_raw_data_normalizes_to_zero_one() {
    let file = model_with_initializer(&tensor_raw("w", BOOL, &[4], &[0x00, 0x01, 0x02, 0xFF]));
    let w = read_initializer(&file, &NoExternalFiles).unwrap();
    assert_eq!(&*w.data, [0, 1, 1, 1]);
}

// TensorProtoUtilsTest.UnpackTensorWithExternalData.

fn unpack_external(elem: i32, data: &[u8]) {
    let t = tensor_external("w", elem, &[4], &[("location", "tensor.bin")]);
    let file = model_with_initializer(&t);
    let files = Files(vec![("tensor.bin", Ok(data))]);
    let w = read_initializer(&file, &files).unwrap();
    assert_eq!(&*w.data, data);
    assert!(matches!(w.data, Cow::Borrowed(_)), "external data is not copied");
}

#[test]
fn unpack_tensor_with_external_data() {
    unpack_external(FLOAT, &f32_bytes(&[1.0, 2.0, 3.0, 4.0]));
    let doubles: Vec<u8> = [1.0f64, 2.0, 3.0, 4.0].iter().flat_map(|v| v.to_le_bytes()).collect();
    unpack_external(DOUBLE, &doubles);
    let ints: Vec<u8> = [1i32, 2, 3, 4].iter().flat_map(|v| v.to_le_bytes()).collect();
    unpack_external(INT32, &ints);
    unpack_external(INT8, &[1, 2, 3, 4]);
    // binary16 0, 1, 2, 3 and bfloat16 0, 1, 2, 3.
    unpack_external(FLOAT16, &[0x00, 0x00, 0x00, 0x3c, 0x00, 0x40, 0x00, 0x42]);
    unpack_external(BFLOAT16, &[0x00, 0x00, 0x80, 0x3f, 0x00, 0x40, 0x40, 0x40]);
    unpack_external(BOOL, &[1, 0, 0, 1]);
}

// TensorProtoUtilsTest.UnpackBoolTensorWithExternalDataNormalizesToZeroOne.

#[test]
fn unpack_bool_tensor_with_external_data_normalizes_to_zero_one() {
    let t = tensor_external("w", BOOL, &[4], &[("location", "bool.bin")]);
    let file = model_with_initializer(&t);
    let data = [0x00u8, 0x01, 0x02, 0xFF];
    let files = Files(vec![("bool.bin", Ok(&data[..]))]);
    assert_eq!(&*read_initializer(&file, &files).unwrap().data, [0, 1, 1, 1]);
}

// PathValidationTest.ValidateExternalDataPath and GetExtDataFromTensorProtoTest.

#[test]
fn validate_external_data_path() {
    assert_eq!(validate_location("data.bin"), Ok(()));
    assert_eq!(validate_location("data..bin"), Ok(()));
    assert_eq!(validate_location(""), Err("empty location"));
    assert_eq!(validate_location("../data.bin"), Err("path separator"));
    assert_eq!(validate_location("/data.bin"), Err("absolute path"));
    assert_eq!(validate_location("C:\\data.bin"), Err("absolute path"));
    assert_eq!(validate_location("C:data.bin"), Err("absolute path"));
    // The original takes a subdirectory of the model's directory; the executor's caller hands plain names only.
    assert_eq!(validate_location("sub/data.bin"), Err("path separator"));
    assert_eq!(validate_location("sub\\data.bin"), Err("path separator"));
    assert_eq!(validate_location("./data.bin"), Err("path separator"));
    assert_eq!(validate_location("a/../data.bin"), Err("path separator"));
    assert_eq!(validate_location(".."), Err("directory"));
    assert_eq!(validate_location("."), Err("directory"));
    assert_eq!(validate_location("data\0.bin"), Err("control character"));
    assert_eq!(validate_location("\\data.bin"), Err("absolute path"));
    assert_eq!(validate_location(&"d".repeat(256)), Err("too long"));
    assert_eq!(validate_location(&"d".repeat(255)), Ok(()));
}

/// Empty `offset` and `length` entries are left to their defaults; a number with other characters than digits is
/// refused with its key.
#[test]
fn external_entries_skip_empty_numbers_and_refuse_ones_that_are_not_decimal() {
    let info =
        ExternalInfo::from_entries("w", &[("location", "w.bin"), ("offset", ""), ("length", "")])
            .expect("read");
    assert_eq!((info.offset, info.length), (0, None));
    for value in ["-1", "0x10", "1 "] {
        let e = ExternalInfo::from_entries("w", &[("location", "w.bin"), ("offset", value)])
            .expect_err("refused");
        assert_eq!(
            e,
            OnnxError::ExternalEntry {
                tensor: "w".into(),
                reason: "failed to parse value of 'offset'".into()
            }
        );
    }
}

#[test]
fn rejects_absolute_and_escaping_external_paths() {
    for (location, reason) in [
        ("/etc/passwd", "absolute path"),
        ("../escape.bin", "path separator"),
        ("*/_ORT_MEM_ADDR_/*", "path separator"),
    ] {
        let t = tensor_external(
            "abs_external",
            FLOAT,
            &[2],
            &[("location", location), ("offset", "0"), ("length", "8")],
        );
        let file = model_with_initializer(&t);
        assert_eq!(
            read_initializer(&file, &NoExternalFiles),
            Err(OnnxError::ExternalLocation {
                tensor: "abs_external".into(),
                location: location.into(),
                reason
            })
        );
    }
}

#[test]
fn a_link_or_a_missing_file_refused_by_the_caller_is_refused_with_the_tensor() {
    for refusal in [ExternalRefusal::Missing, ExternalRefusal::NotARegularFile] {
        let t = tensor_external("w", FLOAT, &[1], &[("location", "link.bin")]);
        let file = model_with_initializer(&t);
        let files = Files(vec![("link.bin", Err(refusal))]);
        assert_eq!(
            read_initializer(&file, &files),
            Err(OnnxError::ExternalRefused {
                tensor: "w".into(),
                location: "link.bin".into(),
                refusal
            })
        );
    }
}

// TensorProtoDataSizeShapeValidationTest.

fn tensor_with(name: &str, elem: i32, dims: &[i64], fill: impl FnOnce(&mut Writer)) -> Vec<u8> {
    let mut t = Writer::new();
    t.packed_ints(1, dims).int(2, i64::from(elem)).string(8, name);
    fill(&mut t);
    model_with_initializer(&t)
}

#[test]
fn data_size_valid_raw_and_typed_and_zero_elements() {
    let file = tensor_with("valid_raw", FLOAT, &[2, 2], |t| {
        t.bytes(9, &[0; 16]);
    });
    assert_eq!(read_initializer(&file, &NoExternalFiles).unwrap().data.len(), 16);
    let file = tensor_with("valid_typed", FLOAT, &[3], |t| {
        t.packed_floats(4, &[1.0, 2.0, 3.0]);
    });
    assert_eq!(
        &*read_initializer(&file, &NoExternalFiles).unwrap().data,
        f32_bytes(&[1.0, 2.0, 3.0])
    );
    let file = tensor_with("zero_elem", FLOAT, &[0, 5], |_| {});
    assert!(read_initializer(&file, &NoExternalFiles).unwrap().data.is_empty());
}

#[test]
fn data_size_large_dims_without_their_data_rejected() {
    let file = tensor_with("malicious_no_data", FLOAT, &[10000, 10000], |_| {});
    assert_eq!(
        read_initializer(&file, &NoExternalFiles),
        Err(OnnxError::TensorDataMismatch {
            tensor: "malicious_no_data".into(),
            expected: 100_000_000,
            actual: 0
        })
    );
    let file = tensor_with("malicious_small_raw", FLOAT, &[10000, 10000], |t| {
        t.bytes(9, &[0; 4]);
    });
    assert_eq!(
        read_initializer(&file, &NoExternalFiles),
        Err(OnnxError::TensorDataMismatch {
            tensor: "malicious_small_raw".into(),
            expected: 400_000_000,
            actual: 4
        })
    );
    let file = tensor_with("malicious_small_typed", FLOAT, &[10000, 10000], |t| {
        t.packed_floats(4, &[1.0]);
    });
    assert_eq!(
        read_initializer(&file, &NoExternalFiles),
        Err(OnnxError::TensorDataMismatch {
            tensor: "malicious_small_typed".into(),
            expected: 100_000_000,
            actual: 1
        })
    );
}

/// The original's `ShapeInferenceDataPropagationTest.RejectsMalformed*`: the axes of an Unsqueeze of 10000 values with
/// one, the shape of a Reshape of 2 with one, the indices of a Gather of none with two. The original refuses them
/// before its inference reads them; the reader refuses them when it loads the model.
#[test]
fn data_size_malformed_int64_initializers_rejected() {
    for (name, dims, values, expected) in [
        ("axes", &[10_000i64][..], &[0i64][..], 10_000),
        ("shape", &[2][..], &[6][..], 2),
        ("indices", &[][..], &[0, 1][..], 1),
    ] {
        let file = tensor_with(name, INT64, dims, |t| {
            t.packed_ints(7, values);
        });
        assert_eq!(
            read_initializer(&file, &NoExternalFiles),
            Err(OnnxError::TensorDataMismatch {
                tensor: name.into(),
                expected,
                actual: values.len()
            }),
            "{name}"
        );
    }
}

// TensorProtoDataSizeShapeValidationTest.UnpackInitializerDataRejectsInlineRawDataShapeMismatch
#[test]
fn data_size_inline_raw_data_shape_mismatch_rejected() {
    let file = tensor_with("inline_raw_mismatch", FLOAT, &[2], |t| {
        t.bytes(9, &1.0f32.to_le_bytes());
    });
    assert_eq!(
        read_initializer(&file, &NoExternalFiles),
        Err(OnnxError::TensorDataMismatch {
            tensor: "inline_raw_mismatch".into(),
            expected: 8,
            actual: 4
        })
    );
}

#[test]
fn data_size_embedded_tensor_over_2_gib_rejected() {
    let file = tensor_with("too_large", FLOAT, &[536_870_913], |_| {});
    let err = read_initializer(&file, &NoExternalFiles).unwrap_err();
    assert_eq!(err, OnnxError::TensorTooLarge { tensor: "too_large".into() });
    assert!(err.to_string().contains("exceeds the 2147483648 byte limit"));
}

#[test]
fn data_size_string_tensors_rejected() {
    for dims in [[2i64], [100]] {
        let file = tensor_with("strings", STRING, &dims, |t| {
            t.string(6, "hello").string(6, "world");
        });
        assert_eq!(
            read_initializer(&file, &NoExternalFiles),
            Err(OnnxError::UnsupportedElementType { value: "strings".into(), code: STRING })
        );
    }
}

#[test]
fn data_size_negative_dims_rejected() {
    let file = tensor_with("negative_dims", FLOAT, &[-1, 10], |_| {});
    let err = read_initializer(&file, &NoExternalFiles).unwrap_err();
    assert_eq!(err, OnnxError::NegativeDim { value: "negative_dims".into(), dim: -1 });
    assert!(err.to_string().contains("negative dimensions"));
}

#[test]
fn external_data_file_too_small_or_offset_past_its_end() {
    let data = f32_bytes(&[1.0, 2.0, 3.0, 4.0]);
    let files = Files(vec![("ext.bin", Ok(&data[..]))]);
    let t = tensor_external("malicious_external", FLOAT, &[1000], &[("location", "ext.bin")]);
    let file = model_with_initializer(&t);
    assert_eq!(
        read_initializer(&file, &files),
        Err(OnnxError::TensorDataMismatch {
            tensor: "malicious_external".into(),
            expected: 4000,
            actual: 16
        })
    );
    let t = tensor_external(
        "offset_external",
        FLOAT,
        &[4],
        &[("location", "ext.bin"), ("offset", "8")],
    );
    let file = model_with_initializer(&t);
    assert_eq!(
        read_initializer(&file, &files),
        Err(OnnxError::TensorDataMismatch {
            tensor: "offset_external".into(),
            expected: 16,
            actual: 8
        })
    );
    let t = tensor_external(
        "span",
        FLOAT,
        &[4],
        &[("location", "ext.bin"), ("offset", "8"), ("length", "16")],
    );
    let file = model_with_initializer(&t);
    let err = read_initializer(&file, &files).unwrap_err();
    assert_eq!(
        err,
        OnnxError::ExternalOutOfBounds {
            tensor: "span".into(),
            location: "ext.bin".into(),
            offset: 8,
            length: 16,
            file_len: 16
        }
    );
    // The contract's refusal names the file (`contracts/onnx-import.md`, «Rechazos»).
    assert_eq!(
        err.to_string(),
        "external data of tensor 'span' at 'ext.bin': offset 8 and length 16 are out of bounds of a file of 16 bytes"
    );
    let t = tensor_external("far", FLOAT, &[0], &[("location", "ext.bin"), ("offset", "17")]);
    let file = model_with_initializer(&t);
    assert!(matches!(read_initializer(&file, &files), Err(OnnxError::ExternalOutOfBounds { .. })));
    // A length whose end does not fit in the sizes of memory is past the end of the file too.
    let entries = [("location", "ext.bin"), ("offset", "8"), ("length", "18446744073709551615")];
    let file = model_with_initializer(&tensor_external("huge", FLOAT, &[4], &entries));
    assert!(matches!(read_initializer(&file, &files), Err(OnnxError::ExternalOutOfBounds { .. })));
    let t = tensor_external("valid_external", FLOAT, &[4], &[("location", "ext.bin")]);
    let file = model_with_initializer(&t);
    assert_eq!(read_initializer(&file, &files).unwrap().data.len(), 16);
}

// ConvertRawDataInTensorProtoTest: each typed field decodes to the little-endian bytes of its elements.

#[test]
fn typed_fields_decode_to_little_endian_bytes() {
    let file = tensor_with("f", FLOAT, &[4], |t| {
        t.packed_floats(4, &[1.0, 2.0, 3.0, 4.0]);
    });
    assert_eq!(
        &*read_initializer(&file, &NoExternalFiles).unwrap().data,
        f32_bytes(&[1.0, 2.0, 3.0, 4.0])
    );
    let file = tensor_with("i", INT32, &[4], |t| {
        t.packed_ints(5, &[1, 2, 3, -4]);
    });
    let expected: Vec<u8> = [1i32, 2, 3, -4].iter().flat_map(|v| v.to_le_bytes()).collect();
    assert_eq!(&*read_initializer(&file, &NoExternalFiles).unwrap().data, expected);
    let file = tensor_with("s", 5, &[4], |t| {
        t.packed_ints(5, &[1, 2, 3, -4]);
    });
    let expected: Vec<u8> = [1i16, 2, 3, -4].iter().flat_map(|v| v.to_le_bytes()).collect();
    assert_eq!(&*read_initializer(&file, &NoExternalFiles).unwrap().data, expected);
    let file = tensor_with("raw", FLOAT, &[4], |t| {
        t.bytes(9, &f32_bytes(&[1.0, 2.0, 3.0, 4.0]));
    });
    assert_eq!(
        &*read_initializer(&file, &NoExternalFiles).unwrap().data,
        f32_bytes(&[1.0, 2.0, 3.0, 4.0])
    );
    let file = tensor_with("u8", UINT8, &[4], |t| {
        t.packed_ints(5, &[1, 2, 3, 4]);
    });
    assert_eq!(&*read_initializer(&file, &NoExternalFiles).unwrap().data, [1, 2, 3, 4]);
    let file = tensor_with("d", DOUBLE, &[4], |t| {
        t.packed_doubles(10, &[1.1, 2.2, 3.3, 4.4]);
    });
    let expected: Vec<u8> = [1.1f64, 2.2, 3.3, 4.4].iter().flat_map(|v| v.to_le_bytes()).collect();
    assert_eq!(&*read_initializer(&file, &NoExternalFiles).unwrap().data, expected);
    let file = tensor_with("i64", INT64, &[2], |t| {
        t.packed_ints(7, &[-1, i64::MAX]);
    });
    let expected: Vec<u8> = [-1i64, i64::MAX].iter().flat_map(|v| v.to_le_bytes()).collect();
    assert_eq!(&*read_initializer(&file, &NoExternalFiles).unwrap().data, expected);
    let file = tensor_with("u64", UINT64, &[1], |t| {
        t.varint(11, u64::MAX);
    });
    assert_eq!(&*read_initializer(&file, &NoExternalFiles).unwrap().data, u64::MAX.to_le_bytes());
    // Floats written one field each, not packed.
    let file = tensor_with("unpacked", FLOAT, &[2], |t| {
        t.float(4, 1.5).float(4, -2.5);
    });
    assert_eq!(&*read_initializer(&file, &NoExternalFiles).unwrap().data, f32_bytes(&[1.5, -2.5]));
    // Data in the field of another type, or in two fields.
    let file = tensor_with("wrong", INT64, &[1], |t| {
        t.packed_floats(4, &[1.0]);
    });
    assert_eq!(
        read_initializer(&file, &NoExternalFiles),
        Err(OnnxError::TensorDataField { tensor: "wrong".into() })
    );
    let file = tensor_with("both", FLOAT, &[1], |t| {
        t.packed_floats(4, &[1.0]).bytes(9, &f32_bytes(&[1.0]));
    });
    assert_eq!(
        read_initializer(&file, &NoExternalFiles),
        Err(OnnxError::TensorDataField { tensor: "both".into() })
    );
}

// GraphTest.SimpleAdd* and WrongDomain, ONNXModelsTest.future_opset: the domains and opsets of a model.

fn load(ir: i64, opsets: &[Writer], g: &Writer) -> Result<(), OnnxError> {
    let file = model(ir, opsets, g).finish();
    read(&file, &NoExternalFiles).map(|_| ())
}

#[test]
fn simple_add_without_domain_default_domain_and_standard_domain() {
    assert_eq!(load(3, &[opset("", 10)], &simple_add_graph(None)), Ok(()));
    assert_eq!(load(3, &[opset("", 10)], &simple_add_graph(Some(""))), Ok(()));
    assert_eq!(load(3, &[opset("", 10)], &simple_add_graph(Some(ONNX_DOMAIN_STANDARD))), Ok(()));
    assert_eq!(
        load(3, &[opset(ONNX_DOMAIN_STANDARD, 10)], &simple_add_graph(Some(ONNX_DOMAIN_STANDARD))),
        Ok(())
    );
}

#[test]
fn simple_add_future_opset() {
    assert_eq!(
        load(3, &[opset("", 9999)], &simple_add_graph(Some(ONNX_DOMAIN_STANDARD))),
        Err(OnnxError::OpsetOutOfRange { domain: String::new(), version: 9999 })
    );
    // Below the executor's opsets too (`contracts/graph-runtime.md`).
    assert!(load(3, &[opset("", 6)], &simple_add_graph(None)).is_err());
    assert_eq!(load(3, &[opset("", 26)], &simple_add_graph(None)), Ok(()));
    assert_eq!(load(3, &[opset("", 7)], &simple_add_graph(None)), Ok(()));
}

#[test]
fn simple_add_wrong_domain() {
    assert_eq!(
        load(3, &[opset("", 10)], &simple_add_graph(Some("AAAA"))),
        Err(OnnxError::DomainNotImported { node: "Add".into(), domain: "AAAA".into() })
    );
    assert_eq!(
        load(3, &[opset("AAAA", 10)], &simple_add_graph(Some("AAAA"))),
        Err(OnnxError::UnknownDomain { domain: "AAAA".into() })
    );
}

#[test]
fn model_header_checks() {
    // No opsets, no IR version, an IR version newer than the reader knows, no graph, a domain twice.
    assert_eq!(load(3, &[], &simple_add_graph(None)), Err(OnnxError::MissingOpset));
    let mut no_ir = Writer::new();
    no_ir.message(8, &opset13()).message(7, &simple_add_graph(None));
    assert_eq!(read(&no_ir.finish(), &NoExternalFiles).err(), Some(OnnxError::MissingIrVersion));
    assert_eq!(
        load(14, &[opset13()], &simple_add_graph(None)),
        Err(OnnxError::IrVersionTooNew { version: 14 })
    );
    let mut no_graph = Writer::new();
    no_graph.int(1, 8).message(8, &opset13());
    assert_eq!(read(&no_graph.finish(), &NoExternalFiles).err(), Some(OnnxError::MissingGraph));
    assert_eq!(
        load(8, &[opset13(), opset(ONNX_DOMAIN_STANDARD, 13)], &simple_add_graph(None)),
        Err(OnnxError::DuplicateOpset { domain: ONNX_DOMAIN_STANDARD.into() })
    );
    // The original's own domain at its only version, and the classic learning domain imported but unused.
    assert_eq!(
        load(8, &[opset13(), opset(ONNX_DOMAIN_CONTRIB, 1)], &simple_add_graph(None)),
        Ok(())
    );
    assert!(load(8, &[opset13(), opset(ONNX_DOMAIN_CONTRIB, 2)], &simple_add_graph(None)).is_err());
    assert_eq!(load(8, &[opset13(), opset(ONNX_DOMAIN_ML, 3)], &simple_add_graph(None)), Ok(()));
}

// FunctionVerification: the model's local functions.

fn local_function_model(functions: &[Writer], main_op: &str) -> Vec<u8> {
    let mut call = node(main_op, &["x"], &["y"]);
    call.string(7, "local");
    let g =
        graph("g", &[call], &[], &[value_info("x", FLOAT, &[2])], &[value_info("y", FLOAT, &[2])]);
    let mut m = model(8, &[opset13(), opset("local", 1)], &g);
    for f in functions {
        m.message(25, f);
    }
    m.finish()
}

#[test]
fn model_local_functions_nested_and_with_multiple_references() {
    let mut inner_call = node("Inner", &["a"], &["b"]);
    inner_call.string(7, "local");
    let outer = function(
        "local",
        "Outer",
        &["a"],
        &["b"],
        &[inner_call.clone()],
        &[opset13(), opset("local", 1)],
    );
    let inner =
        function("local", "Inner", &["a"], &["b"], &[node("Relu", &["a"], &["b"])], &[opset13()]);
    let file = local_function_model(&[outer.clone(), inner.clone()], "Outer");
    let m = read(&file, &NoExternalFiles).unwrap();
    assert_eq!(m.functions.len(), 2);
    assert_eq!(m.functions[0].name, "Outer");
    assert_eq!(m.functions[0].nodes[0].op_type, "Inner");
    // The same function called twice from another.
    let mut c2 = inner_call.clone();
    c2.string(1, "b").string(2, "c");
    let twice = function(
        "local",
        "Outer",
        &["a"],
        &["c"],
        &[inner_call, c2],
        &[opset13(), opset("local", 1)],
    );
    assert!(read(&local_function_model(&[twice, inner], "Outer"), &NoExternalFiles).is_ok());
}

#[test]
fn model_local_functions_that_call_each_other_in_a_cycle() {
    let mut call_b = node("B", &["a"], &["b"]);
    call_b.string(7, "local");
    let mut call_a = node("A", &["a"], &["b"]);
    call_a.string(7, "local");
    let fa = function("local", "A", &["a"], &["b"], &[call_b], &[opset("local", 1)]);
    let fb = function("local", "B", &["a"], &["b"], &[call_a], &[opset("local", 1)]);
    let file = local_function_model(&[fa, fb], "A");
    assert!(matches!(read(&file, &NoExternalFiles), Err(OnnxError::FunctionCycle { .. })));
}

// FunctionTest.RejectDuplicateFunctionIdentifiersFromModelProto (fix between 1.29.0 and 1.31.1, 026 T338): two
// functions with the same domain, name and overload are refused instead of one replacing the other.
#[test]
fn reject_duplicate_function_identifiers_from_model_proto() {
    let identity = |overload: &str| {
        let mut f = function(
            "local",
            "myfun",
            &["x"],
            &["y"],
            &[node("Identity", &["x"], &["y"])],
            &[opset13()],
        );
        f.string(13, overload);
        f
    };
    let file = local_function_model(&[identity(""), identity("")], "myfun");
    let err = read(&file, &NoExternalFiles).unwrap_err();
    assert!(err.to_string().contains("Duplicate model-local function identifier"), "{err}");
    let file =
        local_function_model(&[identity("same_overload"), identity("same_overload")], "myfun");
    assert!(read(&file, &NoExternalFiles).is_err());
}

// The executor's own cases (026 T209).

/// A model with a function, a subgraph and an attribute of every type the reader takes.
fn full_model() -> Vec<u8> {
    let then_g = graph(
        "then",
        &[node("Identity", &["x"], &["t_out"])],
        &[],
        &[],
        &[value_info("t_out", FLOAT, &[2])],
    );
    let else_g = graph(
        "else",
        &[node("Neg", &["x"], &["e_out"])],
        &[],
        &[],
        &[value_info("e_out", FLOAT, &[2])],
    );
    let mut if_node = node("If", &["cond"], &["y"]);
    if_node
        .string(3, "if")
        .message(5, &attr_graph("then_branch", &then_g))
        .message(5, &attr_graph("else_branch", &else_g));
    let mut every = node("Custom", &["x"], &["z"]);
    every
        .string(3, "every")
        .string(7, "local")
        .message(5, &attr_float("f", 1.5))
        .message(5, &attr_int("i", -7))
        .message(5, &attr_string("s", "text"))
        .message(5, &attr_tensor("t", &tensor_floats("", &[2], &[1.0, 2.0])))
        .message(5, &attr_floats("floats", &[0.5, 0.25]))
        .message(5, &attr_ints("ints", &[1, -2, 3]))
        .message(5, &attr_strings("strings", &["a", "bc"]))
        .message(
            5,
            &attr_tensors(
                "tensors",
                &[
                    tensor_floats("", &[1], &[3.0]),
                    tensor_raw("", INT64, &[1], &7i64.to_le_bytes()),
                ],
            ),
        )
        .message(
            5,
            &attr_graphs(
                "graphs",
                &[graph("g1", &[], &[], &[], &[]), graph("g2", &[], &[], &[], &[])],
            ),
        )
        .message(5, &attr_type("type", &tensor_type(INT64, &[3])))
        .message(
            5,
            &attr_types(
                "types",
                &[
                    tensor_type(FLOAT, &[]),
                    tensor_type_symbolic(INT32, &[(Some("batch"), 0), (None, 4)]),
                ],
            ),
        );
    let mut ref_attr = Writer::new();
    ref_attr.string(1, "alpha").int(20, 1).string(21, "scale");
    let mut body_node = node("LeakyRelu", &["a"], &["b"]);
    body_node.message(5, &ref_attr);
    let mut func = function("local", "Custom", &["a"], &["b"], &[body_node], &[opset13()]);
    func.string(6, "scale");
    let g = graph(
        "main",
        &[if_node, every],
        &[tensor_floats("w", &[2], &[0.5, 0.5])],
        &[value_info("cond", BOOL, &[]), value_info("x", FLOAT, &[2])],
        &[value_info("y", FLOAT, &[2]), value_info("z", FLOAT, &[2])],
    );
    let mut m = model(8, &[opset13(), opset("local", 1)], &g);
    let mut meta = Writer::new();
    meta.string(1, "key").string(2, "value");
    // The function goes last: any shorter prefix lacks it, and its domain is then unknown.
    m.message(14, &meta).message(25, &func);
    m.finish()
}

#[test]
fn a_model_with_functions_subgraphs_and_every_attribute_type_is_read_whole() {
    let file = full_model();
    let m = read(&file, &NoExternalFiles).unwrap();
    assert_eq!(m.ir_version, 8);
    assert_eq!(m.producer_name, "teseladb-tests");
    assert_eq!(m.metadata, [("key", "value")]);
    assert_eq!(m.opset_import.len(), 2);
    let g = &m.graph;
    assert_eq!(g.name, "main");
    assert_eq!(g.inputs.iter().map(|v| v.name).collect::<Vec<_>>(), ["cond", "x"]);
    assert_eq!(g.initializers[0].name, "w");
    let if_node = &g.nodes[0];
    let subgraphs: Vec<&str> = if_node.subgraphs().map(|s| s.name).collect();
    assert_eq!(subgraphs, ["then", "else"]);
    let every = &g.nodes[1];
    let kinds: Vec<AttributeKind> = every.attributes.iter().map(|a| a.kind).collect();
    assert_eq!(
        kinds,
        [
            AttributeKind::Float,
            AttributeKind::Int,
            AttributeKind::String,
            AttributeKind::Tensor,
            AttributeKind::Floats,
            AttributeKind::Ints,
            AttributeKind::Strings,
            AttributeKind::Tensors,
            AttributeKind::Graphs,
            AttributeKind::TypeProto,
            AttributeKind::TypeProtos,
        ]
    );
    let value = |name: &str| every.attribute(name).unwrap().value.clone().unwrap();
    assert_eq!(value("f"), AttributeValue::Float(1.5));
    assert_eq!(value("i"), AttributeValue::Int(-7));
    assert_eq!(value("s"), AttributeValue::String(b"text"));
    assert_eq!(value("floats"), AttributeValue::Floats(vec![0.5, 0.25]));
    assert_eq!(value("ints"), AttributeValue::Ints(vec![1, -2, 3]));
    assert_eq!(value("strings"), AttributeValue::Strings(vec![b"a", b"bc"]));
    let AttributeValue::Tensor(t) = value("t") else { panic!("not a tensor") };
    assert_eq!(&*t.data, f32_bytes(&[1.0, 2.0]));
    let AttributeValue::Tensors(ts) = value("tensors") else { panic!("not tensors") };
    assert_eq!(ts.len(), 2);
    assert_eq!(ts[1].elem, ElemType::Tensor(DataType::I64));
    let AttributeValue::Graphs(gs) = value("graphs") else { panic!("not graphs") };
    assert_eq!(gs.iter().map(|g| g.name).collect::<Vec<_>>(), ["g1", "g2"]);
    let AttributeValue::TypeProto(tp) = value("type") else { panic!("not a type") };
    assert_eq!(tp.elem, ElemType::Tensor(DataType::I64));
    assert_eq!(tp.shape, Some(vec![DimProto::Value(3)]));
    let AttributeValue::TypeProtos(tps) = value("types") else { panic!("not types") };
    assert_eq!(tps[1].shape, Some(vec![DimProto::Param("batch"), DimProto::Value(4)]));
    let f = &m.functions[0];
    assert_eq!((f.domain, f.name, f.attributes.as_slice()), ("local", "Custom", &["scale"][..]));
    let r = &f.nodes[0].attributes[0];
    assert_eq!(
        (r.ref_attr_name, r.kind, r.value.clone()),
        (Some("scale"), AttributeKind::Float, None)
    );
}

#[test]
fn a_file_cut_at_any_byte_is_refused() {
    let file = full_model();
    let cases: Vec<usize> =
        if cfg!(miri) { (0..file.len()).step_by(37).collect() } else { (0..file.len()).collect() };
    for len in cases {
        assert!(read(&file[..len], &NoExternalFiles).is_err(), "cut at {len}");
    }
}

#[test]
fn a_varint_without_end_and_a_length_past_the_file() {
    let mut endless = vec![0x08u8];
    endless.extend([0xff; 11]);
    assert_eq!(read(&endless, &NoExternalFiles).err(), Some(OnnxError::VarintTooLong));
    let mut over = vec![0x08u8];
    over.extend([0xff; 9]);
    over.push(0x7f);
    assert_eq!(read(&over, &NoExternalFiles).err(), Some(OnnxError::VarintOverflow));
    assert_eq!(read(&[0x08, 0x80], &NoExternalFiles).err(), Some(OnnxError::Truncated));
    assert_eq!(
        read(&[0x3a, 0x05, 1, 2], &NoExternalFiles).err(),
        Some(OnnxError::LengthPastEnd { len: 5, left: 2 })
    );
    // A length of 2^63 that the reader must not reserve.
    let mut huge = vec![0x3a];
    let mut w = Writer::new();
    w.raw_varint(1 << 63);
    huge.extend(w.finish());
    assert!(matches!(read(&huge, &NoExternalFiles), Err(OnnxError::LengthPastEnd { .. })));
    // Groups, field number 0.
    assert!(matches!(
        read(&[0x0b], &NoExternalFiles),
        Err(OnnxError::BadWireType { field: 1, wire_type: 3 })
    ));
    assert_eq!(read(&[0x00, 0x00], &NoExternalFiles).err(), Some(OnnxError::BadFieldNumber));
    // A field with the wire type of another.
    assert!(matches!(
        read(&[0x0d, 0, 0, 0, 0], &NoExternalFiles),
        Err(OnnxError::BadWireType { field: 1, .. })
    ));
}

#[test]
fn nested_messages_over_the_depth_limit() {
    let file = full_model();
    let limits = Limits { max_message_depth: 4, ..Limits::default() };
    assert_eq!(
        read_model(&file, &limits, &NoExternalFiles).err(),
        Some(OnnxError::TooDeep { limit: 4 })
    );
    // Subgraphs nested nine deep under the main graph.
    let mut inner = graph("leaf", &[], &[], &[], &[]);
    for depth in 0..9 {
        let mut n = node("If", &["c"], &[]);
        n.message(5, &attr_graph("then_branch", &inner));
        inner = graph(&format!("level{depth}"), &[n], &[], &[], &[]);
    }
    let file = model(8, &[opset13()], &inner).finish();
    assert_eq!(read(&file, &NoExternalFiles).err(), Some(OnnxError::SubgraphTooDeep { limit: 8 }));
}

/// A value whose type is set to no kind at all (an empty `TypeProto`, as a function body's value may carry) has no
/// type, as the original's `NodeArg` keeps it, and the model reads.
#[test]
fn a_value_of_an_empty_type_has_no_type() {
    let mut vi = Writer::new();
    vi.string(1, "self_0").message(2, &Writer::new());
    let g = graph("g", &[], &[], &[vi], &[]);
    let file = model(8, &[opset13()], &g).finish();
    assert_eq!(read(&file, &NoExternalFiles).err(), None);
}

#[test]
fn unsupported_types_are_refused_with_the_name_of_their_value() {
    for code in [14, 15, 17, 21, 22, 23, 24, 25, 26, 0, 99] {
        let file = model_with_initializer(&tensor_raw("odd", code, &[1], &[0; 16]));
        assert_eq!(
            read_initializer(&file, &NoExternalFiles),
            Err(OnnxError::UnsupportedElementType { value: "odd".into(), code })
        );
    }
    // A sequence, a map, an optional value and a sparse tensor as the type of an input.
    for (field, kind) in [(4, "sequence"), (5, "map"), (9, "optional value"), (8, "sparse tensor")]
    {
        let mut ty = Writer::new();
        ty.message(field, &Writer::new());
        let mut vi = Writer::new();
        vi.string(1, "seq").message(2, &ty);
        let g = graph("g", &[], &[], &[vi], &[]);
        let file = model(8, &[opset13()], &g).finish();
        assert_eq!(
            read(&file, &NoExternalFiles).err(),
            Some(OnnxError::UnsupportedValueType { value: "seq".into(), kind })
        );
    }
    // A sparse weight and a sparse attribute.
    let mut values = Writer::new();
    values.string(8, "sparse_w");
    let mut sparse = Writer::new();
    sparse.message(1, &values);
    let mut g = graph("g", &[], &[], &[], &[]);
    g.message(15, &sparse);
    let file = model(8, &[opset13()], &g).finish();
    assert_eq!(
        read(&file, &NoExternalFiles).err(),
        Some(OnnxError::UnsupportedValueType { value: "sparse_w".into(), kind: "sparse tensor" })
    );
    let mut attr = Writer::new();
    attr.string(1, "sparse_value").int(20, 11).message(22, &sparse);
    let mut n = node("Constant", &[], &["c"]);
    n.message(5, &attr);
    let file = model(8, &[opset13()], &graph("g", &[n], &[], &[], &[])).finish();
    assert_eq!(
        read(&file, &NoExternalFiles).err(),
        Some(OnnxError::UnsupportedAttribute {
            attribute: "sparse_value".into(),
            kind: "sparse tensor"
        })
    );
    // More than eight dimensions.
    let file =
        model(8, &[opset13()], &graph("g", &[], &[], &[value_info("x", FLOAT, &[1; 9])], &[]))
            .finish();
    assert_eq!(
        read(&file, &NoExternalFiles).err(),
        Some(OnnxError::RankTooLarge { value: "x".into(), rank: 9 })
    );
}

#[test]
fn an_attribute_whose_fields_do_not_match_its_type() {
    let mut a = Writer::new();
    a.string(1, "alpha").int(20, 1).int(3, 4);
    let mut n = node("LeakyRelu", &["x"], &["y"]);
    n.message(5, &a);
    let file = model(8, &[opset13()], &graph("g", &[n], &[], &[], &[])).finish();
    assert_eq!(
        read(&file, &NoExternalFiles).err(),
        Some(OnnxError::AttributeType { attribute: "alpha".into() })
    );
    // No type and two value fields; a type with no value.
    let mut a = Writer::new();
    a.string(1, "two").float(2, 1.0).int(3, 4);
    let mut n = node("X", &[], &[]);
    n.message(5, &a);
    let file = model(8, &[opset13()], &graph("g", &[n], &[], &[], &[])).finish();
    assert!(matches!(read(&file, &NoExternalFiles), Err(OnnxError::AttributeType { .. })));
    let mut a = Writer::new();
    a.string(1, "none").int(20, 4);
    let mut n = node("X", &[], &[]);
    n.message(5, &a);
    let file = model(8, &[opset13()], &graph("g", &[n], &[], &[], &[])).finish();
    assert!(matches!(read(&file, &NoExternalFiles), Err(OnnxError::AttributeType { .. })));
    // No type and one value field: the type is that field's.
    let mut a = Writer::new();
    a.string(1, "old").int(3, 4);
    let mut n = node("X", &[], &[]);
    n.message(5, &a);
    let file = model(8, &[opset13()], &graph("g", &[n], &[], &[], &[])).finish();
    let m = read(&file, &NoExternalFiles).unwrap();
    assert_eq!(m.graph.nodes[0].attributes[0].value, Some(AttributeValue::Int(4)));
}

/// A writer leaves out a scalar field that holds its type's default (0, 0.0, no bytes): an attribute of type INT,
/// FLOAT or STRING with no value field is read as that default, as the original's checker and reader take it
/// (`test_protobuf_default` of the original's inference tests).
#[test]
fn a_scalar_attribute_with_no_value_field_is_its_default() {
    let cases: [(&str, i64, AttributeValue<'static>); 3] = [
        ("axis", 2, AttributeValue::Int(0)),
        ("alpha", 1, AttributeValue::Float(0.0)),
        ("mode", 3, AttributeValue::String(b"")),
    ];
    for (name, code, expected) in cases {
        let mut a = Writer::new();
        a.string(1, name).int(20, code);
        let mut n = node("X", &[], &[]);
        n.message(5, &a);
        let file = model(8, &[opset13()], &graph("g", &[n], &[], &[], &[])).finish();
        let m = read(&file, &NoExternalFiles).unwrap();
        assert_eq!(m.graph.nodes[0].attributes[0].value, Some(expected), "{name}");
    }
}

#[test]
fn a_graph_with_a_cycle_is_refused() {
    let g = graph(
        "g",
        &[node("Relu", &["b"], &["a"]), node("Relu", &["a"], &["b"])],
        &[],
        &[],
        &[value_info("a", FLOAT, &[1])],
    );
    let file = model(8, &[opset13()], &g).finish();
    assert!(matches!(read(&file, &NoExternalFiles), Err(OnnxError::Cycle { .. })));
    // Through a subgraph that reads a value of the graph that holds it.
    let sub = graph(
        "sub",
        &[node("Identity", &["b"], &["s"])],
        &[],
        &[],
        &[value_info("s", FLOAT, &[1])],
    );
    let mut if_node = node("If", &["c"], &["a"]);
    if_node.message(5, &attr_graph("then_branch", &sub));
    let g = graph(
        "g",
        &[if_node, node("Relu", &["a"], &["b"])],
        &[],
        &[value_info("c", BOOL, &[])],
        &[],
    );
    let file = model(8, &[opset13()], &g).finish();
    assert!(matches!(read(&file, &NoExternalFiles), Err(OnnxError::Cycle { .. })));
    // Nodes out of order without a cycle are read.
    let g = graph(
        "g",
        &[node("Relu", &["a"], &["b"]), node("Relu", &["x"], &["a"])],
        &[],
        &[value_info("x", FLOAT, &[1])],
        &[value_info("b", FLOAT, &[1])],
    );
    let file = model(8, &[opset13()], &g).finish();
    let m = read(&file, &NoExternalFiles).unwrap();
    assert_eq!(super::topological_order(&m.graph).unwrap(), [1, 0]);
}

#[test]
fn node_tensor_and_byte_limits() {
    let nodes: Vec<Writer> = (0..5).map(|i| node("Relu", &["x"], &[&format!("y{i}")])).collect();
    let file = model(8, &[opset13()], &graph("g", &nodes, &[], &[], &[])).finish();
    let limits = Limits { max_nodes: 4, ..Limits::default() };
    assert_eq!(
        read_model(&file, &limits, &NoExternalFiles).err(),
        Some(OnnxError::TooManyNodes { limit: 4 })
    );
    let limits = Limits { max_nodes: 5, ..Limits::default() };
    assert!(read_model(&file, &limits, &NoExternalFiles).is_ok());
    let limits = Limits { max_bytes: file.len() - 1, ..Limits::default() };
    assert_eq!(
        read_model(&file, &limits, &NoExternalFiles).err(),
        Some(OnnxError::TooLarge { len: file.len(), limit: file.len() - 1 })
    );
    let weights: Vec<Writer> =
        (0..3).map(|i| tensor_floats(&format!("w{i}"), &[1], &[1.0])).collect();
    let file = model(8, &[opset13()], &graph("g", &[], &weights, &[], &[])).finish();
    let limits = Limits { max_tensors: 2, ..Limits::default() };
    assert_eq!(
        read_model(&file, &limits, &NoExternalFiles).err(),
        Some(OnnxError::TooManyTensors { limit: 2 })
    );
}

#[test]
fn a_singular_message_written_twice_is_refused() {
    let g = simple_add_graph(None);
    let mut m = model(8, &[opset13()], &g);
    m.message(7, &g);
    assert_eq!(
        read(&m.finish(), &NoExternalFiles).err(),
        Some(OnnxError::DuplicateField { message: "model", field: "graph" })
    );
}

// Mutations of valid files: the reader refuses or reads them, and never panics.

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % (n.max(1) as u64)).unwrap()
    }
}

const FUZZ_CASES: u64 = if cfg!(miri) { 30 } else { 20_000 };

fn mutate(rng: &mut Rng, base: &[u8]) -> Vec<u8> {
    let mut file = base.to_vec();
    for _ in 0..=rng.below(4) {
        match rng.below(6) {
            0 => {
                let at = rng.below(file.len());
                if let Some(b) = file.get_mut(at) {
                    *b ^= 1 << rng.below(8);
                }
            }
            1 => {
                let at = rng.below(file.len());
                if let Some(b) = file.get_mut(at) {
                    *b = rng.next() as u8;
                }
            }
            2 => {
                let to = rng.below(file.len() + 1);
                file.truncate(to);
            }
            3 => {
                let at = rng.below(file.len() + 1);
                let n = rng.below(40);
                file.splice(at..at, std::iter::repeat_n(rng.next() as u8, n));
            }
            4 => {
                // A length or an integer set to a boundary value.
                let at = rng.below(file.len());
                let mut w = Writer::new();
                w.raw_varint(
                    [0u64, 1, 127, 128, u64::from(u32::MAX), u64::MAX, 1 << 32][rng.below(7)],
                );
                for (i, b) in w.finish().iter().enumerate() {
                    if let Some(x) = file.get_mut(at + i) {
                        *x = *b;
                    }
                }
            }
            _ => {
                let from = rng.below(file.len());
                let to = (from + rng.below(32)).min(file.len());
                file.drain(from..to);
            }
        }
    }
    file
}

#[test]
fn the_reader_never_panics_on_a_mutated_file() {
    let data = f32_bytes(&[1.0, 2.0]);
    let files = Files(vec![("w.bin", Ok(&data[..]))]);
    let external =
        model_with_initializer(&tensor_external("w", FLOAT, &[2], &[("location", "w.bin")]));
    let bases = [full_model(), external, model(8, &[opset13()], &simple_add_graph(None)).finish()];
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut accepted = 0u64;
    for case in 0..FUZZ_CASES {
        let base = &bases[usize::try_from(case % 3).unwrap()];
        let file = mutate(&mut rng, base);
        if read(&file, &files).is_ok() {
            accepted += 1;
        }
    }
    assert!(accepted < FUZZ_CASES);
}

#[test]
fn a_tensor_written_alone_is_read_with_the_checks_of_a_weight() {
    let floats = tensor_floats("x", &[2], &[1.5, -2.0]).finish();
    let t = super::read_tensor(&floats, &Limits::default()).expect("floats");
    assert_eq!(
        (t.name, t.elem, t.dims.as_slice()),
        ("x", ElemType::Tensor(DataType::F32), &[2i64][..])
    );
    assert_eq!(t.data.as_ref(), f32_bytes(&[1.5, -2.0]).as_slice());

    let bools = tensor_raw("b", BOOL, &[3], &[0, 2, 1]).finish();
    let t = super::read_tensor(&bools, &Limits::default()).expect("bools");
    assert_eq!(t.data.as_ref(), &[0, 1, 1]);

    let short = tensor_raw("s", INT64, &[2], &[0; 8]).finish();
    assert!(super::read_tensor(&short, &Limits::default()).is_err());
    let outside = tensor_external("e", FLOAT, &[1], &[("location", "data.bin")]).finish();
    assert!(super::read_tensor(&outside, &Limits::default()).is_err());
    let small = Limits { max_bytes: floats.len() - 1, ..Limits::default() };
    assert!(matches!(super::read_tensor(&floats, &small), Err(OnnxError::TooLarge { .. })));
}
