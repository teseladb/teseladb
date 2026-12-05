//! Type and shape inference, and the expansion of functions.

use std::fmt;

/// Why an inference function refuses a node: the original's message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InferenceFailure(pub String);

impl fmt::Display for InferenceFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The context an inference function reads its node from and writes its outputs to.
#[derive(Debug, Default)]
pub struct InferenceContext {}

/// The context a data propagation function reads and writes the data of shapes in.
#[derive(Debug, Default)]
pub struct DataPropagationContext {}

/// The inference function of a schema.
pub type InferenceFn = fn(&mut InferenceContext) -> Result<(), InferenceFailure>;

/// The data propagation function of a schema.
pub type DataPropagationFn = fn(&mut DataPropagationContext) -> Result<(), InferenceFailure>;
