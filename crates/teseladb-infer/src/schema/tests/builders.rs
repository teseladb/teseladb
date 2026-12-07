//! The builders the schema tables are written with, run as functions, and the text a registered schema debugs to
//! (026 T374).

use crate::schema::{
    AttrDefault, AttrType, FormalOption, optional, optional_attr, registry, required, variadic,
    with_default,
};

#[test]
fn formal_parameters_keep_their_option() {
    assert_eq!(optional("X", "T").option, FormalOption::Optional);
    let v = variadic("inputs", "T", false);
    assert_eq!((v.option, v.homogeneous), (FormalOption::Variadic, false));
}

#[test]
fn attribute_schemas_take_the_type_of_their_default() {
    assert!(required("axis", AttrType::Int).required);
    let a = optional_attr("axes", AttrType::Ints);
    assert_eq!((a.required, a.default.is_none()), (false, true));
    let cases = [
        (AttrDefault::Float(1.0), AttrType::Float),
        (AttrDefault::Int(1), AttrType::Int),
        (AttrDefault::String("s"), AttrType::String),
        (AttrDefault::Floats(&[1.0]), AttrType::Floats),
        (AttrDefault::Ints(&[1]), AttrType::Ints),
        (AttrDefault::Strings(&["s"]), AttrType::Strings),
    ];
    for (default, ty) in cases {
        let a = with_default("a", default);
        assert_eq!((a.ty, a.required), (ty, false));
    }
}

#[test]
fn a_registered_schema_debugs_with_its_name_and_version() {
    let relu = registry::schema("Relu", 14, "").expect("Relu 14");
    let shown = format!("{relu:?}");
    assert!(shown.contains("Relu") && shown.contains("14"), "{shown}");
}
