//! The version gate of a fragment's node (025 FR-019, FR-023, contracts/schema-catalog.md): a statement planned with
//! version `n` of a collection's schema record runs its fragments only where the catalogue keeps that version.

/// The words of the error of a fragment whose collection's schema is at another version than the one its statement was
/// planned with; the coordinator plans such a statement again once.
pub const PLANNED_WITH: &str = "the statement was planned with";

/// What a node's copy of the catalogue keeps of the schema a statement was planned with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaAt {
    /// The planned version.
    Planned,
    /// An older version, or no record yet: the node has not applied the record the coordinator applied.
    Behind,
    /// A newer version: the schema changed after the statement was planned.
    Changed,
}

/// Where `kept`, the version this node keeps, stands against `planned`.
pub fn schema_at(planned: u64, kept: Option<u64>) -> SchemaAt {
    match kept.unwrap_or(0) {
        k if k == planned => SchemaAt::Planned,
        k if k < planned => SchemaAt::Behind,
        _ => SchemaAt::Changed,
    }
}

/// Where this node's schema stands against `planned`, read with `kept`: while it is behind, `pause` waits and says
/// whether to read again (false once the statement's time for it is out).
pub fn wait_for_planned(
    planned: u64,
    mut kept: impl FnMut() -> Option<u64>,
    mut pause: impl FnMut() -> bool,
) -> SchemaAt {
    loop {
        match schema_at(planned, kept()) {
            SchemaAt::Behind if pause() => {}
            at => return at,
        }
    }
}
