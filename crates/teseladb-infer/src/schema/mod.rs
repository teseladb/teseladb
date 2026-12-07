// Origin: 9abc8b5f2ef7ded00be2cf7525964e7ebc77f68ab3fe077a4a51ceff7fb2ca7c
// Origin: 0001ca8a6eb9d6f01a1885656939bee7f60d7484445f4dfe385c5d264bf8f61e
// Origin: 22355f0082bb41db259240d940bed71d302e4836917d5720e6952b2176058dad
// Origin: 0421f3c8c132c2d29874ef65abae93f5acbf22e90112857ef5d3e70a0744e75d
//! Operator schemas, opsets and the versioned set of operators (026 FR-117, FR-118), from the format's operator
//! schema and the original's schema registry.
//!
//! An [`OpSchema`] is one version of one operator: its domain, its name, the opset version it appeared in, its formal
//! inputs and outputs, its attributes with their types and defaults, and its type constraints. The schemas are static
//! tables written from the pinned version's declarations, one module per family of the format ([`standard`]) and of
//! the original's own domain ([`contrib`]); next to each family's table are the inference functions of its operators.
//!
//! - [`registry`], the registry of schemas by domain and version, and their resolution by opset.
//! - [`opset`], the opsets the executor runs by domain, and the schemas an opset resolves.
//! - [`operator_set`], the version of the binary's set of operators.
//!
//! [`OpSchema::verify`] checks a node against its schema as the format's checker does: its number of inputs and of
//! outputs, the missing values it may leave out, and its attributes with their types.

pub mod contrib;
pub mod operator_set;
pub mod opset;
pub mod registry;
pub mod standard;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

use std::collections::BTreeSet;
use std::fmt;

pub use operator_set::{OPERATOR_SET_VERSION, min_operator_set};
pub use opset::{DomainRange, domain_range, opset_schemas};
pub use registry::{
    CustomRegistry, RegistryError, RegistryId, SchemaRegistryManager, resolve, schema,
};

use teseladb_names::ONNX_DOMAIN_STANDARD;

use crate::model::{AttrValue, Node};
use crate::shape::{DataPropagationFn, InferenceFn};

/// Whether a formal input or output is one value, an optional one or the last and repeated one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormalOption {
    /// Exactly one value.
    Single,
    /// One value that may be missing.
    Optional,
    /// The last formal one, repeated one or more times.
    Variadic,
}

/// A formal input or output of a schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FormalParameter {
    /// Name.
    pub name: &'static str,
    /// A type (`tensor(int32)`) or the name of a type constraint (`T`).
    pub type_str: &'static str,
    /// Single, optional or variadic.
    pub option: FormalOption,
    /// For a variadic one, whether every value has the same type.
    pub homogeneous: bool,
}

/// A formal parameter that is one value.
#[must_use]
pub const fn single(name: &'static str, type_str: &'static str) -> FormalParameter {
    FormalParameter { name, type_str, option: FormalOption::Single, homogeneous: true }
}

/// A formal parameter that may be missing.
#[must_use]
pub const fn optional(name: &'static str, type_str: &'static str) -> FormalParameter {
    FormalParameter { name, type_str, option: FormalOption::Optional, homogeneous: true }
}

/// The last formal parameter, repeated.
#[must_use]
pub const fn variadic(
    name: &'static str,
    type_str: &'static str,
    homogeneous: bool,
) -> FormalParameter {
    FormalParameter { name, type_str, option: FormalOption::Variadic, homogeneous }
}

/// Type of an attribute, as the format numbers them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttrType {
    /// One float.
    Float,
    /// One integer.
    Int,
    /// One string.
    String,
    /// One tensor.
    Tensor,
    /// One graph.
    Graph,
    /// One type.
    TypeProto,
    /// Floats.
    Floats,
    /// Integers.
    Ints,
    /// Strings.
    Strings,
    /// Tensors.
    Tensors,
    /// Graphs.
    Graphs,
    /// Types.
    TypeProtos,
    /// One sparse tensor; the executor refuses its values.
    SparseTensor,
    /// Sparse tensors; the executor refuses their values.
    SparseTensors,
}

impl AttrType {
    /// The name the format gives the type.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            AttrType::Float => "FLOAT",
            AttrType::Int => "INT",
            AttrType::String => "STRING",
            AttrType::Tensor => "TENSOR",
            AttrType::Graph => "GRAPH",
            AttrType::TypeProto => "TYPE_PROTO",
            AttrType::Floats => "FLOATS",
            AttrType::Ints => "INTS",
            AttrType::Strings => "STRINGS",
            AttrType::Tensors => "TENSORS",
            AttrType::Graphs => "GRAPHS",
            AttrType::TypeProtos => "TYPE_PROTOS",
            AttrType::SparseTensor => "SPARSE_TENSOR",
            AttrType::SparseTensors => "SPARSE_TENSORS",
        }
    }

    /// The type of an attribute's value.
    #[must_use]
    pub const fn of(value: &AttrValue) -> AttrType {
        match value {
            AttrValue::Float(_) => AttrType::Float,
            AttrValue::Int(_) => AttrType::Int,
            AttrValue::String(_) => AttrType::String,
            AttrValue::Tensor(_) => AttrType::Tensor,
            AttrValue::Graph(_) => AttrType::Graph,
            AttrValue::Type(_) => AttrType::TypeProto,
            AttrValue::Floats(_) => AttrType::Floats,
            AttrValue::Ints(_) => AttrType::Ints,
            AttrValue::Strings(_) => AttrType::Strings,
            AttrValue::Tensors(_) => AttrType::Tensors,
            AttrValue::Graphs(_) => AttrType::Graphs,
            AttrValue::Types(_) => AttrType::TypeProtos,
        }
    }
}

/// The default value of an attribute.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AttrDefault {
    /// One float.
    Float(f32),
    /// One integer.
    Int(i64),
    /// One string.
    String(&'static str),
    /// Floats.
    Floats(&'static [f32]),
    /// Integers.
    Ints(&'static [i64]),
    /// Strings.
    Strings(&'static [&'static str]),
}

impl AttrDefault {
    /// The attribute value of the default.
    #[must_use]
    pub fn value(self) -> AttrValue {
        match self {
            AttrDefault::Float(v) => AttrValue::Float(v),
            AttrDefault::Int(v) => AttrValue::Int(v),
            AttrDefault::String(v) => AttrValue::String(v.as_bytes().to_vec()),
            AttrDefault::Floats(v) => AttrValue::Floats(v.to_vec()),
            AttrDefault::Ints(v) => AttrValue::Ints(v.to_vec()),
            AttrDefault::Strings(v) => {
                AttrValue::Strings(v.iter().map(|s| s.as_bytes().to_vec()).collect())
            }
        }
    }
}

/// An attribute of a schema.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AttrSchema {
    /// Name.
    pub name: &'static str,
    /// Type.
    pub ty: AttrType,
    /// Whether a node must give it.
    pub required: bool,
    /// The value a node that leaves it out gets.
    pub default: Option<AttrDefault>,
}

/// An attribute a node must give.
#[must_use]
pub const fn required(name: &'static str, ty: AttrType) -> AttrSchema {
    AttrSchema { name, ty, required: true, default: None }
}

/// An attribute a node may leave out, with no default value.
#[must_use]
pub const fn optional_attr(name: &'static str, ty: AttrType) -> AttrSchema {
    AttrSchema { name, ty, required: false, default: None }
}

/// An attribute with its default value.
#[must_use]
pub const fn with_default(name: &'static str, default: AttrDefault) -> AttrSchema {
    let ty = match default {
        AttrDefault::Float(_) => AttrType::Float,
        AttrDefault::Int(_) => AttrType::Int,
        AttrDefault::String(_) => AttrType::String,
        AttrDefault::Floats(_) => AttrType::Floats,
        AttrDefault::Ints(_) => AttrType::Ints,
        AttrDefault::Strings(_) => AttrType::Strings,
    };
    AttrSchema { name, ty, required: false, default: Some(default) }
}

/// The types a type parameter may take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TypeConstraint {
    /// The parameter (`T`).
    pub param: &'static str,
    /// The types (`tensor(float)`...).
    pub allowed: &'static [&'static str],
}

/// One version of one operator.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OpSchema {
    /// Domain; empty for the standard one.
    pub domain: &'static str,
    /// Name.
    pub name: &'static str,
    /// The opset version of its domain it appeared in.
    pub since_version: i64,
    /// Whether the version is deprecated: a node of it is refused.
    pub deprecated: bool,
    /// Formal inputs.
    pub inputs: &'static [FormalParameter],
    /// Formal outputs.
    pub outputs: &'static [FormalParameter],
    /// Fewest inputs of a node.
    pub min_input: usize,
    /// Most inputs of a node.
    pub max_input: usize,
    /// Fewest outputs of a node.
    pub min_output: usize,
    /// Most outputs of a node.
    pub max_output: usize,
    /// Attributes, by name.
    pub attributes: &'static [AttrSchema],
    /// Type constraints.
    pub type_constraints: &'static [TypeConstraint],
    /// Whether the original infers the types and shapes of its outputs.
    pub inference: bool,
    /// Whether the original propagates the data of shapes through it.
    pub data_propagation: bool,
    /// Whether the original defines it as a function of other operators.
    pub function: bool,
}

/// Most inputs or outputs of a variadic schema, as the format writes it.
pub const UNBOUNDED: usize = i32::MAX as usize;

/// An empty schema to build tests from: no inputs, outputs or attributes.
pub const EMPTY: OpSchema = OpSchema {
    domain: "",
    name: "",
    since_version: 1,
    deprecated: false,
    inputs: &[],
    outputs: &[],
    min_input: 0,
    max_input: 0,
    min_output: 0,
    max_output: 0,
    attributes: &[],
    type_constraints: &[],
    inference: false,
    data_propagation: false,
    function: false,
};

/// A node that does not match its schema.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchemaError {
    /// No schema of the operator for the node's opset: the operator, or that version of it, is out of scope.
    NotFound {
        /// Domain.
        domain: String,
        /// Operator.
        name: String,
        /// Opset version of the domain.
        version: i64,
    },
    /// The version of the operator is deprecated.
    Deprecated {
        /// Operator.
        name: String,
        /// The version.
        since: i64,
    },
    /// A number of inputs or outputs outside the schema's range.
    Count {
        /// The node and its schema.
        node: String,
        /// `input` or `output`.
        what: &'static str,
        /// Its number.
        count: usize,
        /// Fewest.
        min: usize,
        /// Most.
        max: usize,
    },
    /// More inputs or outputs than declared, and the last is not variadic.
    MoreThanDeclared {
        /// The node.
        node: String,
        /// `inputs` or `outputs`.
        what: &'static str,
        /// Its number.
        count: usize,
        /// Declared.
        declared: usize,
    },
    /// A single input or output left out.
    MissingSingle {
        /// The node.
        node: String,
        /// `input` or `output`.
        what: &'static str,
        /// Its index.
        index: usize,
    },
    /// An attribute given twice.
    DuplicateAttribute {
        /// Its name.
        name: String,
    },
    /// An attribute the schema does not have.
    UnknownAttribute {
        /// Its name.
        name: String,
        /// The operator.
        op: String,
    },
    /// An attribute of another type than the schema's.
    AttributeType {
        /// The node and the attribute.
        node: String,
        /// The schema's type.
        expected: AttrType,
        /// The node's.
        actual: AttrType,
    },
    /// A required attribute missing.
    MissingAttribute {
        /// Its name.
        name: String,
    },
    /// A value whose type the schema does not allow there.
    UnsupportedType {
        /// The formal parameter.
        param: String,
        /// Its type string.
        type_str: String,
        /// The value's type.
        actual: String,
    },
    /// Two values of one type parameter with different types.
    InconsistentType {
        /// The formal parameter.
        param: String,
        /// The value's type.
        actual: String,
    },
}

impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SchemaError::NotFound { domain, name, version } => {
                let domain = if domain.is_empty() { ONNX_DOMAIN_STANDARD } else { domain };
                write!(f, "operator {domain}:{name} of opset {version} is not supported")
            }
            SchemaError::Deprecated { name, since } => {
                write!(f, "Operator '{name}' has been deprecated since version {since}")
            }
            SchemaError::Count { node, what, count, min, max } => {
                write!(f, "{node} has {what} size {count} not in range [min={min}, max={max}].")
            }
            SchemaError::MoreThanDeclared { node, what, count, declared } => write!(
                f,
                "Node ({node}) has more {what} ({count}) than declared ({declared}) in op definition."
            ),
            SchemaError::MissingSingle { node, what, index } => write!(
                f,
                "Node ({node})'s {what} {index} is marked single but has an empty string in the graph"
            ),
            SchemaError::DuplicateAttribute { name } => {
                write!(f, "Attribute '{name}' appeared multiple times.")
            }
            SchemaError::UnknownAttribute { name, op } => {
                write!(f, "Unrecognized attribute: {name} for operator {op}")
            }
            SchemaError::AttributeType { node, expected, actual } => write!(
                f,
                "Mismatched attribute type in '{node}'. Expected: '{}', actual: '{}'",
                expected.name(),
                actual.name()
            ),
            SchemaError::MissingAttribute { name } => {
                write!(f, "Required attribute '{name}' is missing.")
            }
            SchemaError::UnsupportedType { param, type_str, actual } => {
                write!(f, "{param} typestr: {type_str}, has unsupported type: {actual}")
            }
            SchemaError::InconsistentType { param, actual } => {
                write!(f, "{param} has inconsistent type {actual}")
            }
        }
    }
}

impl std::error::Error for SchemaError {}

impl OpSchema {
    /// The attribute of a name.
    #[must_use]
    pub fn attribute(&self, name: &str) -> Option<&AttrSchema> {
        self.attributes.iter().find(|a| a.name == name)
    }

    /// The types a formal parameter allows: those of its constraint, or its own type. Empty for none.
    #[must_use]
    pub fn allowed_types<'p>(&self, param: &'p FormalParameter) -> &'p [&'static str] {
        match self.type_constraints.iter().find(|c| c.param == param.type_str) {
            Some(c) => c.allowed,
            None => std::slice::from_ref(&param.type_str),
        }
    }

    /// The prefix of a message about a node of this schema.
    #[must_use]
    pub fn fail_prefix(&self, node: &str) -> String {
        let node = if node.is_empty() { String::new() } else { format!("({node})") };
        format!("Node{node} with schema({}::{}:{})", self.domain, self.name, self.since_version)
    }

    /// Checks a number of inputs.
    ///
    /// # Errors
    ///
    /// [`SchemaError::Count`] outside the schema's range.
    pub fn verify_input_num(&self, count: usize, node: &str) -> Result<(), SchemaError> {
        self.verify_num(count, node, "input", self.min_input, self.max_input)
    }

    /// Checks a number of outputs.
    ///
    /// # Errors
    ///
    /// [`SchemaError::Count`] outside the schema's range.
    pub fn verify_output_num(&self, count: usize, node: &str) -> Result<(), SchemaError> {
        self.verify_num(count, node, "output", self.min_output, self.max_output)
    }

    fn verify_num(
        &self,
        count: usize,
        node: &str,
        what: &'static str,
        min: usize,
        max: usize,
    ) -> Result<(), SchemaError> {
        if count < min || count > max {
            return Err(SchemaError::Count { node: self.fail_prefix(node), what, count, min, max });
        }
        Ok(())
    }

    /// Checks a node against the schema as the format's checker does.
    ///
    /// # Errors
    ///
    /// [`SchemaError`] for the first check that fails.
    pub fn verify(&self, node: &Node) -> Result<(), SchemaError> {
        if self.deprecated {
            return Err(SchemaError::Deprecated {
                name: self.name.to_string(),
                since: self.since_version,
            });
        }
        self.verify_input_num(node.inputs.len(), &node.name)?;
        self.verify_output_num(node.outputs.len(), &node.name)?;
        verify_values(&node.name, "inputs", "input", self.inputs, &node.inputs)?;
        verify_values(&node.name, "outputs", "output", self.outputs, &node.outputs)?;
        let mut seen = BTreeSet::new();
        for a in &node.attributes {
            if !seen.insert(a.name.as_str()) {
                return Err(SchemaError::DuplicateAttribute { name: a.name.clone() });
            }
            let Some(expected) = self.attribute(&a.name) else {
                if is_internal_symbol(&a.name) {
                    continue;
                }
                return Err(SchemaError::UnknownAttribute {
                    name: a.name.clone(),
                    op: node.op_type.clone(),
                });
            };
            let actual = AttrType::of(&a.value);
            if actual != expected.ty {
                return Err(SchemaError::AttributeType {
                    node: format!("{} : {}", node.name, a.name),
                    expected: expected.ty,
                    actual,
                });
            }
        }
        if let Some(missing) = self.attributes.iter().find(|a| a.required && !seen.contains(a.name))
        {
            return Err(SchemaError::MissingAttribute { name: missing.name.to_string() });
        }
        Ok(())
    }
}

/// An attribute whose name starts with two underscores is a detail of an implementation and is not checked.
fn is_internal_symbol(name: &str) -> bool {
    name.starts_with("__")
}

fn verify_values(
    node: &str,
    plural: &'static str,
    what: &'static str,
    formal: &[FormalParameter],
    values: &[Option<u32>],
) -> Result<(), SchemaError> {
    for (index, value) in values.iter().enumerate() {
        let Some(param) = formal.get(index) else {
            if formal.last().is_some_and(|p| p.option == FormalOption::Variadic) {
                break;
            }
            return Err(SchemaError::MoreThanDeclared {
                node: node.to_string(),
                what: plural,
                count: values.len(),
                declared: formal.len(),
            });
        };
        if value.is_none() && param.option == FormalOption::Single {
            return Err(SchemaError::MissingSingle { node: node.to_string(), what, index });
        }
    }
    Ok(())
}

/// A schema with the inference and data propagation functions of its family.
#[derive(Clone, Copy)]
pub struct Registered {
    /// The schema.
    pub schema: &'static OpSchema,
    /// Its inference function, when the original has one.
    pub inference: Option<InferenceFn>,
    /// Its data propagation function, when the original has one.
    pub data_propagation: Option<DataPropagationFn>,
}

impl fmt::Debug for Registered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Registered")
            .field("schema", &self.schema.name)
            .field("since", &self.schema.since_version)
            .field("inference", &self.inference.is_some())
            .field("data_propagation", &self.data_propagation.is_some())
            .finish()
    }
}
