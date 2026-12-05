// Origin: 192e8ae496625628e6ebfe329eeeaf70cb5827438096e081690daf6554b58f0d
// Origin: 0001ca8a6eb9d6f01a1885656939bee7f60d7484445f4dfe385c5d264bf8f61e
// Origin: 416797c318ff768312171308af1b8b86888be2cd5f5826abd4e264e13e2f98cd
// Origin: 9eae0f2316fa0b82d39d889f77a32d7111e01e658d2d0d65ec8d31f09e9e3306
//! The function bodies the format builds in code for each call (026 FR-090, FR-117): its context-dependent builders
//! (`SetContextDependentFunctionBodyBuilder`) and `OpSchema::BuildContextDependentFunction`.
//!
//! A builder reads the call through a [`BuildContext`] (`FunctionBodyBuildContextImpl`): the node's attributes as the
//! node gives them, which inputs and outputs it has, and the type of each input, and writes the body's nodes, or
//! none when it cannot build one (a type it needs is not known). The body is a function with the schema's inputs,
//! outputs and attribute names; it imports the schema's domain at the opset requested, or at the schema's version
//! when none is, whatever builder of the schema made it, as the format does.

use teseladb_names::ONNX_DOMAIN_DEFAULT;

use super::parser::Parser;
use super::parser::proto::{FunctionText, NodeText, OpsetText};
use crate::model::{AttrValue, Node, ValueType};
use crate::schema::OpSchema;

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
    p.parse_node_list().unwrap_or_else(|e| panic!("a builder's text does not parse: {e}\n{text}"))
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

const fn builder(name: &'static str, since: i64, opset: i64, build: BuildFn) -> Builder {
    Builder { name, since, opset, build }
}

/// Every builder, by schema and opset.
const BUILDERS: &[Builder] = &[
    builder("CastLike", 15, 15, cast_like_15),
    builder("CastLike", 19, 19, cast_like_19),
    builder("CastLike", 21, 21, cast_like_19),
    builder("CastLike", 23, 23, cast_like_19),
    builder("CastLike", 24, 24, cast_like_19),
    builder("CastLike", 25, 25, cast_like_19),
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
