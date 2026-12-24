//! What a command did, for the event triggers (037).

use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_nodes::Node;

use crate::object::ObjectAddress;

/// Hears of an object a command made or changed, with another it tells of and the command.
pub type Collect = fn(&mut Session, ObjectAddress, ObjectAddress, &Node) -> SqlResult<()>;

/// Who hears of what the commands do, in a slot of the session.
#[derive(Clone, Copy, Debug, Default)]
pub struct CommandWatch {
    /// `EventTriggerCollectSimpleCommand`.
    pub collect: Option<Collect>,
}
