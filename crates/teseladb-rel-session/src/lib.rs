//! The session of a connection: statements, portals and configuration (036).
#![forbid(unsafe_code)]

pub mod ask;
pub mod background;
pub mod channel;
pub mod copy;
pub mod crew;
pub mod dispatch;
pub mod encoding;
pub mod guc;
pub mod limits;
pub mod links;
pub mod logical;
pub mod node;
pub mod notify;
pub mod places;
pub mod portal;
pub mod prepare;
pub mod remote;
pub mod start;
pub mod stat;
pub mod temporary;
pub mod txn;
pub mod views;
pub mod wiring;

#[cfg(test)]
mod input_fuzz;
#[cfg(test)]
mod testing;
