//! What the rules of the grammar use.

pub(crate) use teseladb_rel_core::ids::pg_am::*;
pub(crate) use teseladb_rel_core::ids::pg_attribute::*;
pub(crate) use teseladb_rel_core::ids::pg_class::*;
pub(crate) use teseladb_rel_core::ids::pg_trigger::*;
pub(crate) use teseladb_rel_core::ids::pg_type::TEXTOID;
pub(crate) use teseladb_rel_core::{Oid, Severity, SqlResult, states};
pub(crate) use teseladb_rel_nodes::*;

pub(crate) use super::build::*;
pub(crate) use super::checks::CasFlags;
pub(crate) use super::generated::values::Value;
pub(crate) use super::{Action, Parser, mismatch};

/// The privileges and what they are on.
#[derive(Clone, Debug, Default)]
pub struct PrivTarget {
    /// Whether they are on objects, on all those of a schema or on those to come.
    pub targtype: GrantTargetType,
    /// The kind of the objects.
    pub objtype: ObjectType,
    /// The objects.
    pub objs: Vec<Node>,
}

/// The tables an import takes or leaves.
#[derive(Clone, Debug, Default)]
pub struct ImportQual {
    /// Whether it takes them or leaves them.
    pub type_: ImportForeignSchemaType,
    /// The tables.
    pub table_names: Vec<Node>,
}

/// LIMIT, OFFSET and FETCH.
#[derive(Clone, Debug, Default)]
pub struct SelectLimit {
    /// The rows to leave.
    pub limit_offset: Option<Node>,
    /// The rows to give.
    pub limit_count: Option<Node>,
    /// Whether to give those equal to the last one.
    pub limit_option: LimitOption,
    /// Where the rows to leave are.
    pub offset_loc: i32,
    /// Where the rows to give are.
    pub count_loc: i32,
    /// Where the option is.
    pub option_loc: i32,
}

/// GROUP BY.
#[derive(Clone, Debug, Default)]
pub struct GroupClause {
    /// Whether the sets that are the same count once.
    pub distinct: bool,
    /// What it groups by.
    pub list: Vec<Node>,
}

/// What a foreign key does.
#[derive(Clone, Debug, Default)]
pub struct KeyAction {
    /// The action.
    pub action: u8,
    /// The columns it sets.
    pub cols: Vec<Node>,
}

/// What a foreign key does with each change.
#[derive(Clone, Debug, Default)]
pub struct KeyActions {
    /// When the row it points to changes.
    pub update_action: Option<Box<KeyAction>>,
    /// When it is deleted.
    pub delete_action: Option<Box<KeyAction>>,
}

/// NOT DEFERRABLE.
pub const CAS_NOT_DEFERRABLE: i32 = 0x01;
/// DEFERRABLE.
pub const CAS_DEFERRABLE: i32 = 0x02;
/// INITIALLY IMMEDIATE.
pub const CAS_INITIALLY_IMMEDIATE: i32 = 0x04;
/// INITIALLY DEFERRED.
pub const CAS_INITIALLY_DEFERRED: i32 = 0x08;
/// NOT VALID.
pub const CAS_NOT_VALID: i32 = 0x10;
/// NO INHERIT.
pub const CAS_NO_INHERIT: i32 = 0x20;
/// NOT ENFORCED.
pub const CAS_NOT_ENFORCED: i32 = 0x40;
/// ENFORCED.
pub const CAS_ENFORCED: i32 = 0x80;

/// The frame of a window that does not say it.
pub const FRAMEOPTION_DEFAULTS: i32 =
    FRAMEOPTION_RANGE | FRAMEOPTION_START_UNBOUNDED_PRECEDING | FRAMEOPTION_END_CURRENT_ROW;

/// The access method of an index that does not say it.
pub const DEFAULT_INDEX_TYPE: &str = "btree";

/// Months, as the modifier of an interval has them; so the other parts.
pub const MONTH: i32 = 1;
/// Years.
pub const YEAR: i32 = 2;
/// Days.
pub const DAY: i32 = 3;
/// Hours.
pub const HOUR: i32 = 10;
/// Minutes.
pub const MINUTE: i32 = 11;
/// Seconds.
pub const SECOND: i32 = 12;
/// Every part of an interval.
pub const INTERVAL_FULL_RANGE: i32 = 0x7fff;

/// Every row there is.
pub const FETCH_ALL: i64 = i64::MAX;
/// `STANDALONE YES`.
pub const XML_STANDALONE_YES: i32 = 0;
/// `STANDALONE NO`.
pub const XML_STANDALONE_NO: i32 = 1;
/// `STANDALONE NO VALUE`.
pub const XML_STANDALONE_NO_VALUE: i32 = 2;
/// Without `STANDALONE`.
pub const XML_STANDALONE_OMITTED: i32 = 3;
/// A trigger that fires except in a replica.
pub const TRIGGER_FIRES_ON_ORIGIN: u8 = b'O';
/// One that always fires.
pub const TRIGGER_FIRES_ALWAYS: u8 = b'A';
/// One that fires in a replica.
pub const TRIGGER_FIRES_ON_REPLICA: u8 = b'R';
/// One that does not fire.
pub const TRIGGER_DISABLED: u8 = b'D';
/// `LOCK TABLE … IN ACCESS SHARE MODE`.
pub const ACCESS_SHARE_LOCK: i32 = 1;
/// `LOCK TABLE … IN ROW SHARE MODE`.
pub const ROW_SHARE_LOCK: i32 = 2;
/// `LOCK TABLE … IN ROW EXCLUSIVE MODE`.
pub const ROW_EXCLUSIVE_LOCK: i32 = 3;
/// `LOCK TABLE … IN SHARE UPDATE EXCLUSIVE MODE`.
pub const SHARE_UPDATE_EXCLUSIVE_LOCK: i32 = 4;
/// `LOCK TABLE … IN SHARE MODE`.
pub const SHARE_LOCK: i32 = 5;
/// `LOCK TABLE … IN SHARE ROW EXCLUSIVE MODE`.
pub const SHARE_ROW_EXCLUSIVE_LOCK: i32 = 6;
/// `LOCK TABLE … IN EXCLUSIVE MODE`.
pub const EXCLUSIVE_LOCK: i32 = 7;
/// `LOCK TABLE … IN ACCESS EXCLUSIVE MODE`.
pub const ACCESS_EXCLUSIVE_LOCK: i32 = 8;
