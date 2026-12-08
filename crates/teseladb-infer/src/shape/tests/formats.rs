//! The texts of the errors and shapes the crate shows (026 T374): each names what it refuses with its values.

use crate::exec::registry::KernelRegistryError;
use crate::onnx::external::ExternalRefusal;
use crate::plan::memory_plan::PlanError;
use crate::schema::registry::RegistryError;
use crate::shape::parser::ParseError;
use crate::tensor::TensorError;
use crate::tensor::broadcast::BroadcastError;
use crate::tensor::shape::TensorShape;

fn has_all(text: &str, parts: &[&str]) {
    for part in parts {
        assert!(text.contains(part), "{text:?} without {part:?}");
    }
}

#[test]
fn errors_name_what_they_refuse() {
    let conflict =
        KernelRegistryError::Conflict { domain: "d".into(), op_type: "Relu".into(), since: 14 };
    has_all(&conflict.to_string(), &["Relu", "14"]);
    assert_eq!(ExternalRefusal::Missing.to_string(), "no such file beside the model");
    assert_eq!(ExternalRefusal::NotARegularFile.to_string(), "not a regular file");
    has_all(&PlanError::Inputs { expected: 2, given: 1 }.to_string(), &["2", "1"]);
    let domain = RegistryError::DomainAlreadySet { domain: "dom".into() };
    has_all(&domain.to_string(), &["dom"]);
    assert_eq!(ParseError("bad token".into()).to_string(), "bad token");
    let broadcast =
        BroadcastError::Incompatible { axis_from_end: 1, left: "3".into(), right: "4".into() };
    has_all(&broadcast.to_string(), &["3", "4"]);
    assert!(!TensorError::Overflow.to_string().is_empty());
}

#[test]
fn a_shape_debugs_as_it_displays() {
    let shape = TensorShape::new(&[2, 3]).expect("a shape");
    assert_eq!(format!("{shape:?}"), shape.to_string());
}

#[test]
fn a_shape_splits_its_size_at_an_axis() {
    let shape = TensorShape::new(&[2, 3, 4]).expect("a shape");
    assert_eq!(shape.size_to_dimension(1), Ok(2));
    assert_eq!(shape.size_from_dimension(1), Ok(12));
}
