//! What a session has for itself (FR-015): its temporary tables, in its memory and with what does not fit in the disk of
//! its node, and the files of its statements.
//!
//! A temporary table has the same keys as any other. [`Routed`] sends those of the tables that [`crate::table::space_of`]
//! found to be temporary to [`local::Local`], and the rest to the ranges, so nothing else tells them apart.

pub mod disk;
mod file;
mod local;
mod pages;
mod route;

pub use disk::{DiskFile, MemoryDisk, TempDisk};
pub(crate) use file::open;
pub(crate) use route::{Sources, discard, own};

#[cfg(test)]
mod tests;
