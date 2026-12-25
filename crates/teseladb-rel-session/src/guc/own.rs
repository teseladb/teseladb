//! The variables that the reference does not have: those of the plans that several nodes run (034 FR-005, FR-006) and
//! those that limit a database (036 FR-016).

use std::borrow::Cow;

use super::table::{Context, Kind, Unit, Variable, flag};
use crate::limits;

/// What their names begin with, which no variable of a client can.
pub(super) const PREFIXES: [&str; 2] = ["tesela", "teseladb"];

const fn of_plans(name: &'static str, short: &'static str, kind: Kind) -> Variable {
    Variable {
        name: Cow::Borrowed(name),
        context: Context::Userset,
        group: "Query Tuning / Distributed Plans",
        short,
        long: None,
        flags: flag::EXPLAIN,
        unit: None,
        kind,
    }
}

/// A limit of a database: its owner reads it and cannot change it.
const fn of_a_database(
    name: &'static str,
    short: &'static str,
    long: &'static str,
    unit: Option<Unit>,
    kind: Kind,
) -> Variable {
    Variable {
        name: Cow::Borrowed(name),
        context: Context::Suset,
        group: "Resource Usage / Databases",
        short,
        long: Some(long),
        flags: 0,
        unit,
        kind,
    }
}

/// The variables, by their names.
pub(super) static VARIABLES: [Variable; 9] = [
    of_plans(
        "tesela.distributed_plans",
        "Enables the planner's use of plans that run where the rows are.",
        Kind::Bool(true),
    ),
    of_plans(
        "tesela.network_cost",
        "Sets the planner's estimate of the cost of a page of rows sent by another node.",
        Kind::Real(1.0, 0.0, f64::MAX),
    ),
    of_plans(
        "tesela.range_lookup_cost",
        "Sets the planner's estimate of the cost of asking a range of another node.",
        Kind::Real(25.0, 0.0, f64::MAX),
    ),
    of_a_database(
        limits::NETWORKS,
        "Lists the networks that the database accepts connections from.",
        "The networks are in CIDR notation, with commas between them. An empty list accepts any address.",
        None,
        Kind::Text(Some("")),
    ),
    of_a_database(
        limits::CONNECTIONS,
        "Sets the maximum number of connections to the database in the whole cluster.",
        "-1 means no limit.",
        None,
        Kind::Int(-1, -1, i32::MAX),
    ),
    of_a_database(
        limits::SIZE,
        "Sets the size of the database from which no statement adds data to it.",
        "0 means no limit.",
        Some(Unit::Kb),
        Kind::Int(0, 0, i32::MAX),
    ),
    of_a_database(
        limits::TOKENS,
        "Sets how many tokens a second the embeddings of the database take in each node.",
        "0 means no limit.",
        None,
        Kind::Int(0, 0, i32::MAX),
    ),
    of_a_database(
        limits::REST,
        "Allows statements in the database by the REST API.",
        "The port of SQL is not affected.",
        None,
        Kind::Bool(true),
    ),
    of_a_database(
        limits::MCP,
        "Allows statements in the database by the MCP server.",
        "The port of SQL is not affected.",
        None,
        Kind::Bool(true),
    ),
];
