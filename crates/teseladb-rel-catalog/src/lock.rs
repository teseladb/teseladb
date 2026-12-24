//! The modes of the locks of a table, from the weakest to the strongest.

/// Of `SELECT`.
pub const ACCESS_SHARE: i32 = 1;
/// Of `SELECT FOR UPDATE`.
pub const ROW_SHARE: i32 = 2;
/// Of the commands that write rows.
pub const ROW_EXCLUSIVE: i32 = 3;
/// Of `ANALYZE` and `CREATE INDEX CONCURRENTLY`.
pub const SHARE_UPDATE_EXCLUSIVE: i32 = 4;
/// Of `CREATE INDEX`.
pub const SHARE: i32 = 5;
/// Of `CREATE TRIGGER`.
pub const SHARE_ROW_EXCLUSIVE: i32 = 6;
/// Of `REFRESH MATERIALIZED VIEW CONCURRENTLY`.
pub const EXCLUSIVE: i32 = 7;
/// Of the commands that change or end a table.
pub const ACCESS_EXCLUSIVE: i32 = 8;
