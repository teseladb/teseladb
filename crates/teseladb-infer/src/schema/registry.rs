// Origin: 47288625c19a95225f9a5083068b7d2daf2ed7034c6a70cbadbaac006e09345a
// Origin: ca45d2fe4f2cfc4f5244f2b7d46c9a669f8ac9d9b84b7f3f5f65d85829975fca
// Origin: e3dd9421207626ce066fcdd23ec91f5fb1513c17baad4f6c2b104fc0067cacd5
// Origin: 53f8da688c8dedc6443e9ed58657d4b6c18e6d4e4210d6e84acdbeaa38d23b62
//! The registry of schemas (026 FR-117, FR-118), from the original's schema registry and its manager.
//!
//! The built-in registry holds every schema of [`super::standard`] and [`super::contrib`]. [`schema`] resolves an
//! operator by domain, name and opset as the format does: the schema with the largest version that is not greater
//! than the opset. An opset outside the domain's range of [`super::opset`] resolves nothing.
//!
//! A [`CustomRegistry`] holds the schemas of one opset of a domain registered over a baseline, and a
//! [`SchemaRegistryManager`] searches its registries, newest first, before the built-in one, with the original's
//! greedy search: a registry that does not have the operator but knows its domain was unchanged since its baseline
//! lowers the opset the search goes on with.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::OnceLock;

use super::opset::domain_range;
use super::{OpSchema, Registered, SchemaError, contrib, standard};
use crate::model::Node;

type Versions = BTreeMap<i64, Registered>;
type Builtin = BTreeMap<&'static str, BTreeMap<&'static str, Versions>>;

/// The built-in schemas by domain, then name, then version.
fn builtin() -> &'static Builtin {
    static BUILTIN: OnceLock<Builtin> = OnceLock::new();
    BUILTIN.get_or_init(|| {
        let mut map = Builtin::new();
        for r in standard::all().into_iter().chain(contrib::all()) {
            map.entry(r.schema.domain)
                .or_default()
                .entry(r.schema.name)
                .or_default()
                .insert(r.schema.since_version, r);
        }
        map
    })
}

/// Every built-in schema, by domain, name and version.
pub fn all() -> impl Iterator<Item = &'static Registered> {
    builtin().values().flat_map(BTreeMap::values).flat_map(BTreeMap::values)
}

/// The largest version of a map that is not greater than `version`.
fn at_most<T>(versions: &BTreeMap<i64, T>, version: i64) -> Option<&T> {
    versions.range(..=version).next_back().map(|(_, v)| v)
}

/// The built-in schema of an operator for an opset of its domain, or `None` when the opset is outside the domain's
/// range or the operator has no version up to it.
#[must_use]
pub fn schema(name: &str, version: i64, domain: &str) -> Option<&'static Registered> {
    let range = domain_range(domain)?;
    if version < range.min || version > range.max {
        return None;
    }
    builtin().get(range.domain)?.get(name).and_then(|v| at_most(v, version))
}

/// The built-in schema of a node, by its domain, operator and opset version.
///
/// # Errors
///
/// [`SchemaError::NotFound`] with the domain, the name and the version, for an operator out of scope.
pub fn resolve(node: &Node) -> Result<&'static Registered, SchemaError> {
    schema(&node.op_type, node.version, &node.domain).ok_or_else(|| SchemaError::NotFound {
        domain: node.domain.clone(),
        name: node.op_type.clone(),
        version: node.version,
    })
}

/// A registration the registry refuses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistryError {
    /// The domain already has its versions in the registry.
    DomainAlreadySet {
        /// The domain.
        domain: String,
    },
    /// A schema of a domain the registry does not know.
    UnknownDomain {
        /// The operator.
        name: String,
        /// Its domain.
        domain: String,
    },
    /// A schema newer than the opset of its domain.
    VersionAboveOpset {
        /// The operator.
        name: String,
        /// Its version.
        version: i64,
        /// The opset.
        opset: i64,
    },
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RegistryError::DomainAlreadySet { domain } => {
                write!(f, "Domain already set in registry ({domain})")
            }
            RegistryError::UnknownDomain { name, domain } => write!(
                f,
                "Trying to register schema with name {name} (domain: {domain}), but its domain is not known by the \
                 checker."
            ),
            RegistryError::VersionAboveOpset { name, version, opset } => write!(
                f,
                "Trying to register schema with name {name} (version: {version}), but its version is higher than \
                 the operator set version {opset}"
            ),
        }
    }
}

impl std::error::Error for RegistryError {}

#[derive(Clone, Copy, Debug)]
struct DomainVersions {
    baseline: i64,
    opset: i64,
}

/// The schemas of opsets of domains registered over a baseline.
#[derive(Debug, Default)]
pub struct CustomRegistry {
    ranges: BTreeMap<String, DomainVersions>,
    map: BTreeMap<(String, String), BTreeMap<i64, OpSchema>>,
}

impl CustomRegistry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> CustomRegistry {
        CustomRegistry::default()
    }

    /// Registers the schemas of opset `opset` of a domain, unchanged since `baseline`.
    ///
    /// # Errors
    ///
    /// [`RegistryError`] when the domain is already registered, or a schema is of another domain or newer than the
    /// opset.
    pub fn register_op_set(
        &mut self,
        schemas: &[OpSchema],
        domain: &str,
        baseline: i64,
        opset: i64,
    ) -> Result<(), RegistryError> {
        if self.ranges.contains_key(domain) {
            return Err(RegistryError::DomainAlreadySet { domain: domain.to_string() });
        }
        self.ranges.insert(domain.to_string(), DomainVersions { baseline, opset });
        schemas.iter().try_for_each(|s| self.register(*s))
    }

    fn register(&mut self, schema: OpSchema) -> Result<(), RegistryError> {
        let key = (schema.name.to_string(), schema.domain.to_string());
        if self.map.get(&key).is_some_and(|v| v.contains_key(&schema.since_version)) {
            // The original warns and keeps the first: the same operator may be registered for several providers.
            return Ok(());
        }
        let Some(range) = self.ranges.get(schema.domain) else {
            return Err(RegistryError::UnknownDomain {
                name: schema.name.to_string(),
                domain: schema.domain.to_string(),
            });
        };
        if schema.since_version > range.opset {
            return Err(RegistryError::VersionAboveOpset {
                name: schema.name.to_string(),
                version: schema.since_version,
                opset: range.opset,
            });
        }
        self.map.entry(key).or_default().insert(schema.since_version, schema);
        Ok(())
    }

    /// The schema with the largest version not greater than `version`, and the earliest opset before `version` where
    /// the operator is known to be unchanged (`i64::MAX` when the registry does not know).
    #[must_use]
    pub fn schema_and_history(
        &self,
        name: &str,
        version: i64,
        domain: &str,
    ) -> (Option<OpSchema>, i64) {
        let mut earliest = i64::MAX;
        let Some(range) = self.ranges.get(domain).filter(|r| r.opset >= version) else {
            return (None, earliest);
        };
        if range.baseline <= version {
            earliest = range.baseline.max(1);
        }
        let found = self
            .map
            .get(&(name.to_string(), domain.to_string()))
            .and_then(|v| at_most(v, version))
            .copied();
        match found {
            Some(s) => (Some(s), s.since_version),
            None => (None, earliest),
        }
    }

    /// The schema of an operator for an opset of its domain.
    #[must_use]
    pub fn schema(&self, name: &str, version: i64, domain: &str) -> Option<OpSchema> {
        self.schema_and_history(name, version, domain).0
    }
}

/// The index of a registry in its manager.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegistryId(usize);

/// Registries searched newest first, then the built-in one. The manager owns its registries; their owner reaches them
/// by the index [`SchemaRegistryManager::register_registry`] gives, where the original shares them.
#[derive(Debug, Default)]
pub struct SchemaRegistryManager {
    /// Oldest first.
    registries: Vec<CustomRegistry>,
}

impl SchemaRegistryManager {
    /// A manager with no registry of its own.
    #[must_use]
    pub fn new() -> SchemaRegistryManager {
        SchemaRegistryManager::default()
    }

    /// Adds a registry, searched before those added earlier.
    pub fn register_registry(&mut self, registry: CustomRegistry) -> RegistryId {
        self.registries.push(registry);
        RegistryId(self.registries.len() - 1)
    }

    /// A registry of the manager.
    #[must_use]
    pub fn registry(&self, id: RegistryId) -> &CustomRegistry {
        &self.registries[id.0]
    }

    /// A registry of the manager, to register more opsets on it.
    pub fn registry_mut(&mut self, id: RegistryId) -> &mut CustomRegistry {
        &mut self.registries[id.0]
    }

    /// The schema of an operator for an opset of its domain.
    #[must_use]
    pub fn schema(&self, name: &str, version: i64, domain: &str) -> Option<OpSchema> {
        // Positions as the original's list counts them, newest first.
        let count = self.registries.len();
        let mut unchecked: Vec<usize> = (0..count).collect();
        let mut checked: Vec<usize> = Vec::new();
        let mut current = version;
        while let Some(position) = unchecked.pop() {
            let registry = &self.registries[count - 1 - position];
            let (found, earliest) = registry.schema_and_history(name, current, domain);
            if found.is_some() {
                return found;
            }
            if earliest < current {
                unchecked.append(&mut checked);
                current = earliest;
            }
            checked.push(position);
        }
        schema(name, version, domain).map(|r| *r.schema)
    }
}
