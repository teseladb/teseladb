//! `auditConfig` (013 FR-031): the `filter` of the audit, which a cluster changes without a restart when its nodes started
//! with `--auditRuntimeConfiguration`.

use crate::error::RUNTIME_AUDIT_CONFIGURATION_NOT_ENABLED;
use crate::error::{AUDITING_NOT_ENABLED, CommandError};
use teseladb_auth::audit::check_filter;
use teseladb_bson::{Document, Value};

use super::{Settings, changed_at, missing, only, stored};
use crate::admin_fields::{bad, wrong};
use crate::audit_log::AuditLog;

/// The filter of the audit.
pub const AUDIT_CONFIG: &str = "auditConfig";
const FILTER: &str = "filter";

/// A filter, and when it was set: a second, and which of its changes.
#[derive(Clone, Debug, PartialEq)]
pub struct Filter {
    /// What an event has to meet to be in the audit.
    pub filter: Document,
    /// When it was set.
    pub changed_at: (u32, u32),
}

pub(super) fn read(given: &Document) -> Result<Document, CommandError> {
    only(given, AUDIT_CONFIG, &[FILTER])?;
    let filter = match given.get(FILTER) {
        Some(Value::Document(filter)) => filter.clone(),
        Some(_) => return Err(wrong(&format!("{AUDIT_CONFIG}.{FILTER}"), "a document")),
        None if given.is_empty() => Document::new(),
        None => return Err(missing(AUDIT_CONFIG, FILTER)),
    };
    check_filter(&filter).map_err(|e| bad(e.0))?;
    Ok(Document::new().with(FILTER, filter))
}

/// The filter that the cluster has set, if it has one.
#[must_use]
pub fn filter(settings: &Settings) -> Option<Filter> {
    let stored = stored(settings, AUDIT_CONFIG);
    let Some(Value::Document(filter)) = stored.get(FILTER) else { return None };
    Some(Filter { filter: filter.clone(), changed_at: changed_at(&stored) })
}

/// Whether this node lets the filter change.
pub(super) fn can_change(log: Option<&AuditLog>) -> Result<(), CommandError> {
    let Some(log) = log else {
        return Err(CommandError::new(AUDITING_NOT_ENABLED, "this node has no audit"));
    };
    if log.changes_while_it_runs() {
        return Ok(());
    }
    let text = "the filter of the audit changes only on a node with --auditRuntimeConfiguration";
    Err(CommandError::new(RUNTIME_AUDIT_CONFIGURATION_NOT_ENABLED, text))
}
