// Origin: 1b79f241cda5e6994902d3bbb699b7b1a3aeb71f446e192d8cc2e960d5866f21
//! The opsets the executor runs (026 FR-117, `contracts/graph-runtime.md`, «Operadores»), from the format's table of
//! operator sets.
//!
//! The format lists, for each opset of a domain, the version of each operator it holds: the newest version not newer
//! than the opset. The executor runs the standard domain from opset 7 to 26 and the original's own domain at opset 1;
//! [`opset_schemas`] gives the set of operators of one of those opsets, with only the operators in scope.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use super::Registered;
use super::registry;
use crate::onnx::{CONTRIB_OPSET, MAX_STANDARD_OPSET, MIN_STANDARD_OPSET, normalize_domain};

/// The opsets of a domain the executor runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DomainRange {
    /// The domain; empty for the standard one.
    pub domain: &'static str,
    /// Lowest opset.
    pub min: i64,
    /// Highest opset.
    pub max: i64,
}

/// The domains the executor runs, with their opsets.
pub const DOMAINS: [DomainRange; 2] = [
    DomainRange { domain: "", min: MIN_STANDARD_OPSET, max: MAX_STANDARD_OPSET },
    DomainRange { domain: ONNX_DOMAIN_CONTRIB, min: CONTRIB_OPSET, max: CONTRIB_OPSET },
];

/// The opsets of a domain, the standard one named empty or by its name; `None` for a domain the executor does not run.
#[must_use]
pub fn domain_range(domain: &str) -> Option<DomainRange> {
    let domain = normalize_domain(domain);
    DOMAINS.into_iter().find(|d| d.domain == domain)
}

/// The schemas one opset of a domain holds, one per operator in scope, by name; empty outside the domain's range.
#[must_use]
pub fn opset_schemas(domain: &str, version: i64) -> Vec<&'static Registered> {
    let Some(range) = domain_range(domain) else {
        return Vec::new();
    };
    let mut names: Vec<&'static str> = registry::all()
        .filter(|r| r.schema.domain == range.domain)
        .map(|r| r.schema.name)
        .collect();
    names.dedup();
    names.into_iter().filter_map(|name| registry::schema(name, version, range.domain)).collect()
}
