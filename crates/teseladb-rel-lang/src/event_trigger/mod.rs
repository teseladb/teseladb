//! Translated from commands/event_trigger.c and utils/cache/evtcache.c of the reference (see NOTICE): the triggers of the
//! commands that define objects and of the start of a session.
//!
//! [`around`] runs a command with its triggers. While it runs, the crates of the commands tell what they do with [`collect`]
//! and its companions, which do nothing when no trigger will ask.

mod define;
mod fire;
mod functions;
mod state;
pub mod tags;
#[cfg(test)]
mod tests;

use std::rc::Rc;

use teseladb_rel_catalog::forms::{Form, PgEventTrigger};
use teseladb_rel_core::{Oid, Session, SqlResult};

pub use define::{alter, change_owner, create, owner_by_name, trigger_oid};
pub use fire::{around, login, rewrite};
pub use functions::FUNCTIONS;
pub use state::{
    alter_table_change, alter_table_end, alter_table_relation, alter_table_start, collect,
    collect_default_privileges, collect_grant, dropped, inhibited, supports_kind, supports_object,
};

use crate::trigger_ddl::FIRES_ON_ORIGIN;

const DISABLED: u8 = b'D';
const FIRES_ON_REPLICA: u8 = b'R';

/// What an event trigger waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    CommandStart,
    CommandEnd,
    Drop,
    Rewrite,
    Login,
}

impl Event {
    const ALL: [Event; 5] =
        [Event::CommandStart, Event::CommandEnd, Event::Drop, Event::Rewrite, Event::Login];

    fn name(self) -> &'static str {
        match self {
            Event::CommandStart => "ddl_command_start",
            Event::CommandEnd => "ddl_command_end",
            Event::Drop => "sql_drop",
            Event::Rewrite => "table_rewrite",
            Event::Login => "login",
        }
    }

    fn named(name: &str) -> Option<Event> {
        Event::ALL.into_iter().find(|e| e.name() == name)
    }
}

/// A trigger that is not disabled.
#[derive(Clone, Debug)]
struct Item {
    event: Event,
    function: Oid,
    enabled: u8,
    /// The tags it waits for; none for all.
    tags: Vec<String>,
}

/// The triggers of the database, in the order of their names, as the version of the catalogs that is kept has them.
#[derive(Clone, Debug, Default)]
struct Cache {
    version: u64,
    items: Option<Rc<Vec<Item>>>,
}

fn items(s: &mut Session) -> SqlResult<Rc<Vec<Item>>> {
    let catalog = s.catalog();
    let version = catalog.version(s);
    if let Cache { version: of, items: Some(items) } = s.slot::<Cache>()
        && *of == version
    {
        return Ok(items.clone());
    }
    let mut rows = Vec::new();
    for row in catalog.scan(s, PgEventTrigger::CATALOG, &[])? {
        rows.push(PgEventTrigger::of(&row)?);
    }
    rows.sort_by(|a, b| a.evtname.cmp(&b.evtname));
    let item = |row: PgEventTrigger| {
        let event = Event::named(&row.evtevent)?;
        let (function, enabled) = (row.evtfoid, row.evtenabled);
        let tags = row.evttags.unwrap_or_default();
        (enabled != DISABLED).then_some(Item { event, function, enabled, tags })
    };
    let items = Rc::new(rows.into_iter().filter_map(item).collect::<Vec<_>>());
    *s.slot::<Cache>() = Cache { version, items: Some(items.clone()) };
    Ok(items)
}

/// The functions of the triggers that wait for an event of a command.
fn waiting(s: &mut Session, event: Event, tag: &str) -> SqlResult<Vec<Oid>> {
    let replica = s
        .guc
        .get("session_replication_role")
        .is_some_and(|role| role.eq_ignore_ascii_case("replica"));
    let quiet = if replica { FIRES_ON_ORIGIN } else { FIRES_ON_REPLICA };
    let fires = |i: &&Item| {
        let wanted = i.tags.is_empty() || i.tags.iter().any(|t| t.eq_ignore_ascii_case(tag));
        i.event == event && i.enabled != quiet && wanted
    };
    Ok(items(s)?.iter().filter(fires).map(|i| i.function).collect())
}

fn has(s: &mut Session, event: Event) -> SqlResult<bool> {
    Ok(items(s)?.iter().any(|i| i.event == event))
}
