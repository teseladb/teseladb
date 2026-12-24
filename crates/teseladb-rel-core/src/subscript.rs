//! How a value is read or changed by subscripts. The function in `typsubscript` of the type of the container does both: it
//! is called with the container and, in an assignment, the new value as its arguments, and finds a `SubscriptCall` in
//! `FnState::context`.
//!
//! A fetch from a null container is a null without a call. An assignment is always called: it makes a container from a null
//! one, and its result is the new container.

use crate::datum::{Datum, Oid};

/// A subscript, with the bounds of a slice. A bound that was not written is `None`; one that came out null is `Some(None)`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Subscript {
    /// The lower bound of a slice.
    pub lower: Option<Option<Datum>>,
    /// The subscript, or the upper bound of a slice.
    pub upper: Option<Option<Datum>>,
}

/// What to do with the container.
#[derive(Clone, Debug, PartialEq)]
pub struct SubscriptCall {
    /// Whether it is an assignment.
    pub assign: bool,
    /// Whether the subscripts are of a slice, and then those written without a colon have a lower bound of 1.
    pub slice: bool,
    /// The subscripts, the outermost first.
    pub subscripts: Vec<Subscript>,
    /// The type of the container.
    pub container: Oid,
    /// The type of its elements.
    pub element: Oid,
    /// The types of the subscripts: `integer`, or `text` for those of a document.
    pub types: Vec<Oid>,
}
