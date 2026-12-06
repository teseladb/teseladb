//! The check of the operators against the executor's scope (`contracts/onnx-import.md`, step 2;
//! `contracts/graph-runtime.md`, «Operadores»).
//!
//! The reader already refused an opset out of range, a domain the model does not import, and a value of a type the
//! executor does not take (strings, sequences, maps, optional values and sparse tensors, by the name of the value).
//! Here every node of the main graph, of its subgraphs and of the bodies of the model's functions has its operator,
//! in the version the opset of its domain gives, among the schemas of the binary; a call of a function of the model is
//! checked through its body. A node of a domain other than the standard one and the original's own is refused with
//! its domain, the classic learning domain included; an operator of the scope's tables of what stays out (the text
//! operators among them) has no schema and is refused with its domain, its name, its version and its node.

use std::collections::{BTreeMap, BTreeSet};

use teseladb_infer::onnx::{self, Graph, Model, Node};
use teseladb_infer::schema;
use teseladb_names::{ONNX_DOMAIN_CONTRIB, ONNX_DOMAIN_DEFAULT};

use super::ImportError;

/// Checks every node of a model as it was read.
///
/// # Errors
///
/// [`ImportError::UnsupportedDomain`] or [`ImportError::OutOfScope`] for the first node out of scope.
pub fn check_scope(model: &Model<'_>) -> Result<(), ImportError> {
    let opsets: BTreeMap<&str, i64> =
        model.opset_import.iter().map(|o| (onnx::normalize_domain(o.domain), o.version)).collect();
    let functions: BTreeSet<(&str, &str)> =
        model.functions.iter().map(|f| (onnx::normalize_domain(f.domain), f.name)).collect();
    let scope = Scope { functions: &functions };
    scope.graph(&model.graph, &opsets)?;
    for f in &model.functions {
        let mut own = opsets.clone();
        own.extend(f.opset_import.iter().map(|o| (onnx::normalize_domain(o.domain), o.version)));
        for node in &f.nodes {
            scope.node(node, &own)?;
        }
    }
    Ok(())
}

struct Scope<'s, 'a> {
    functions: &'s BTreeSet<(&'a str, &'a str)>,
}

impl Scope<'_, '_> {
    fn graph(&self, graph: &Graph<'_>, opsets: &BTreeMap<&str, i64>) -> Result<(), ImportError> {
        graph.nodes.iter().try_for_each(|n| self.node(n, opsets))
    }

    fn node(&self, node: &Node<'_>, opsets: &BTreeMap<&str, i64>) -> Result<(), ImportError> {
        let domain = onnx::normalize_domain(node.domain);
        let label = || if node.name.is_empty() { node.op_type } else { node.name }.to_string();
        if !self.functions.contains(&(domain, node.op_type)) {
            if domain != ONNX_DOMAIN_DEFAULT && domain != ONNX_DOMAIN_CONTRIB {
                return Err(ImportError::UnsupportedDomain {
                    domain: node.domain.to_string(),
                    node: label(),
                });
            }
            let version = opsets.get(domain).copied().unwrap_or(0);
            if schema::schema(node.op_type, version, domain).is_none() {
                return Err(ImportError::OutOfScope {
                    domain: if domain.is_empty() {
                        teseladb_names::ONNX_DOMAIN_STANDARD.to_string()
                    } else {
                        domain.to_string()
                    },
                    op: node.op_type.to_string(),
                    version,
                    node: label(),
                });
            }
        }
        node.subgraphs().try_for_each(|g| self.graph(g, opsets))
    }
}
