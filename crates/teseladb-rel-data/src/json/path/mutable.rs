//! Whether the result of a path may change with the time zone of the session.

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Datum, Oid, Session, SqlResult};

use super::datetime::format_has_zone;
use super::flat::{Node, open};
use super::kind::Kind;

/// What is known of the dates of an item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    NotADate,
    /// A date or an instant of a type that is not known.
    Unknown,
    Zoned,
    WithoutZone,
}

struct Walker<'a> {
    variables: &'a [(&'a str, Oid)],
    current: Status,
    lax: bool,
    mutable: bool,
}

/// Whether a path may give another result in another session, from the names and the types of its variables. The planner
/// asks it to know whether an expression is a constant.
pub fn path_is_mutable(
    s: &mut Session,
    path: &Datum,
    variables: &[(&str, Oid)],
) -> SqlResult<bool> {
    let (lax, first) = open(path.as_bytes()?)?;
    let mut walker = Walker { variables, current: Status::NotADate, lax, mutable: false };
    walker.path(s, first)?;
    Ok(walker.mutable)
}

impl Walker<'_> {
    fn path(&mut self, s: &mut Session, first: Node<'_>) -> SqlResult<Status> {
        s.check_stack()?;
        let mut status = Status::NotADate;
        let mut next = Some(first);
        while let Some(node) = next.filter(|_| !self.mutable) {
            status = self.item(s, &node, status)?;
            next = node.next()?;
        }
        Ok(status)
    }

    fn item(&mut self, s: &mut Session, node: &Node<'_>, status: Status) -> SqlResult<Status> {
        Ok(match node.kind {
            Kind::Root | Kind::Null | Kind::String | Kind::Numeric | Kind::Bool => status,
            Kind::Current => self.current,
            Kind::Filter => {
                let before = std::mem::replace(&mut self.current, status);
                let done = self.path(s, node.arg()?);
                self.current = before;
                done?;
                status
            }
            Kind::Variable => {
                let name = node.text()?;
                let known = self.variables.iter().find(|v| v.0.as_bytes().starts_with(name));
                match known.map(|v| v.1) {
                    Some(t::DATEOID | t::TIMEOID | t::TIMESTAMPOID) => Status::WithoutZone,
                    Some(t::TIMETZOID | t::TIMESTAMPTZOID) => Status::Zoned,
                    _ => Status::NotADate,
                }
            }
            Kind::Equal
            | Kind::NotEqual
            | Kind::Less
            | Kind::Greater
            | Kind::LessOrEqual
            | Kind::GreaterOrEqual => {
                let (left, right) = node.args()?;
                let (left, right) = (self.path(s, left)?, self.path(s, right)?);
                let dates = left != Status::NotADate && right != Status::NotADate;
                if dates && (left == Status::Unknown || left != right) {
                    self.mutable = true;
                }
                status
            }
            Kind::Not | Kind::IsUnknown | Kind::Exists | Kind::Plus | Kind::Minus => {
                self.path(s, node.arg()?)?;
                status
            }
            Kind::And
            | Kind::Or
            | Kind::Add
            | Kind::Sub
            | Kind::Mul
            | Kind::Div
            | Kind::Mod
            | Kind::StartsWith => {
                let (left, right) = node.args()?;
                self.path(s, left)?;
                self.path(s, right)?;
                status
            }
            Kind::IndexArray | Kind::AnyArray => {
                if node.kind == Kind::IndexArray {
                    for subscript in node.subscripts()? {
                        let (from, to) = subscript?;
                        if let Some(to) = to {
                            self.path(s, to)?;
                        }
                        self.path(s, from)?;
                    }
                }
                if self.lax { status } else { Status::NotADate }
            }
            Kind::Any => {
                if node.levels()?.0 > 0 {
                    Status::NotADate
                } else {
                    status
                }
            }
            Kind::Datetime => match node.left()? {
                None => Status::Unknown,
                // It fails when it runs.
                Some(format) if format.kind != Kind::String => Status::NotADate,
                Some(format) if format_has_zone(s, format.text()?)? => Status::Zoned,
                Some(_) => Status::WithoutZone,
            },
            Kind::LikeRegex => {
                self.path(s, node.regex()?.0)?;
                status
            }
            Kind::Time | Kind::Date | Kind::Timestamp | Kind::TimeTz | Kind::TimestampTz => {
                self.mutable = true;
                Status::WithoutZone
            }
            _ => Status::NotADate,
        })
    }
}
