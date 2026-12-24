//! Translated from WaitForLockers of src/backend/storage/lmgr/lmgr.c of the reference (see NOTICE): waits for those that
//! have a table without asking for it, so that nobody else has to wait meanwhile.

use teseladb_rel_core::SqlResult;

use super::node::PREPARED;
use super::{Object, conflict};
use crate::client::{Client, Waits};

/// Waits until every transaction that has now a lock of an object that conflicts with a mode ends, the prepared ones too.
///
/// # Errors
///
/// It waited longer than it may, or one of them waits for it.
pub fn wait(client: &mut Client, object: Object, mode: u8, waits: Waits) -> SqlResult<()> {
    let me = client.cluster().session();
    // First the sessions: one that took its lock in a later transaction is not waited for.
    let sessions = client.cluster().sessions()?;
    let mut holders: Vec<u64> = client
        .cluster()
        .locks()?
        .into_iter()
        .filter(|(o, owner, held)| *o == object && owner.session != me && conflict(*held, mode))
        .map(|(_, owner, _)| owner.session)
        .collect();
    holders.sort_unstable();
    holders.dedup();
    for holder in holders {
        if holder >= PREPARED {
            client.wait_for(holder & !PREPARED, waits)?;
        } else if let Some(view) = sessions.iter().find(|v| v.session == holder) {
            client.wait_for_virtual(holder, view.virtual_xid, waits)?;
        }
    }
    Ok(())
}
