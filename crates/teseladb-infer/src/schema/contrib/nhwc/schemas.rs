// Origin: 181cce8b4f157c6e66017d57fe9bba8eb0b81fc7c0d5815fc0048bdf5f5b16df
//! The schemas of the family `nhwc`, as the pinned version declares them: every version of each operator
//! in scope that an opset of the executor reaches (026 FR-117). Written from the declarations; the inference
//! functions are in the family's module.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::schema::{
    AttrDefault, AttrType, OpSchema, TypeConstraint, optional, optional_attr, required, single,
    with_default,
};

/// The schemas, by name and version.
pub(super) static SCHEMAS: &[OpSchema] = &[
    OpSchema {
        domain: ONNX_DOMAIN_CONTRIB,
        name: "QLinearAveragePool",
        since_version: 1,
        deprecated: false,
        inputs: &[
            single("X", "T"),
            single("x_scale", "tensor(float)"),
            optional("x_zero_point", "T"),
            single("y_scale", "tensor(float)"),
            optional("y_zero_point", "T"),
        ],
        outputs: &[single("Y", "T")],
        min_input: 4,
        max_input: 5,
        min_output: 1,
        max_output: 1,
        attributes: &[
            with_default("auto_pad", AttrDefault::String("NOTSET")),
            with_default("ceil_mode", AttrDefault::Int(0)),
            with_default("channels_last", AttrDefault::Int(0)),
            with_default("count_include_pad", AttrDefault::Int(0)),
            required("kernel_shape", AttrType::Ints),
            optional_attr("pads", AttrType::Ints),
            optional_attr("strides", AttrType::Ints),
        ],
        type_constraints: &[TypeConstraint {
            param: "T",
            allowed: &["tensor(uint8)", "tensor(int8)"],
        }],
        inference: true,
        data_propagation: false,
        function: false,
    },
    OpSchema {
        domain: ONNX_DOMAIN_CONTRIB,
        name: "QLinearConv",
        since_version: 1,
        deprecated: false,
        inputs: &[
            single("x", "T1"),
            single("x_scale", "tensor(float)"),
            single("x_zero_point", "T1"),
            single("w", "T2"),
            single("w_scale", "tensor(float)"),
            single("w_zero_point", "T2"),
            single("y_scale", "tensor(float)"),
            single("y_zero_point", "T3"),
            optional("B", "T4"),
        ],
        outputs: &[single("y", "T3")],
        min_input: 8,
        max_input: 9,
        min_output: 1,
        max_output: 1,
        attributes: &[
            with_default("auto_pad", AttrDefault::String("NOTSET")),
            with_default("channels_last", AttrDefault::Int(0)),
            optional_attr("dilations", AttrType::Ints),
            with_default("group", AttrDefault::Int(1)),
            optional_attr("kernel_shape", AttrType::Ints),
            optional_attr("pads", AttrType::Ints),
            optional_attr("strides", AttrType::Ints),
        ],
        type_constraints: &[
            TypeConstraint { param: "T1", allowed: &["tensor(int8)", "tensor(uint8)"] },
            TypeConstraint { param: "T2", allowed: &["tensor(int8)", "tensor(uint8)"] },
            TypeConstraint { param: "T3", allowed: &["tensor(int8)", "tensor(uint8)"] },
            TypeConstraint { param: "T4", allowed: &["tensor(int32)"] },
        ],
        inference: true,
        data_propagation: false,
        function: false,
    },
    OpSchema {
        domain: ONNX_DOMAIN_CONTRIB,
        name: "QLinearGlobalAveragePool",
        since_version: 1,
        deprecated: false,
        inputs: &[
            single("X", "T"),
            single("x_scale", "tensor(float)"),
            single("x_zero_point", "T"),
            single("y_scale", "tensor(float)"),
            single("y_zero_point", "T"),
        ],
        outputs: &[single("Y", "T")],
        min_input: 5,
        max_input: 5,
        min_output: 1,
        max_output: 1,
        attributes: &[with_default("channels_last", AttrDefault::Int(0))],
        type_constraints: &[TypeConstraint {
            param: "T",
            allowed: &["tensor(uint8)", "tensor(int8)"],
        }],
        inference: true,
        data_propagation: false,
        function: false,
    },
];
