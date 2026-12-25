//! The constraints of a domain. Translated from utils/cache/typcache.c and from the parts of executor/execExpr.c and
//! executor/execExprInterp.c of the reference that test them (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::ids::{pg_constraint, pg_namespace, pg_type};
use teseladb_rel_core::{CacheId, HashMap, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{Node, from_text};

use super::compile::Compiler;
use super::{Reg, Step};
use crate::typing::type_name;

/// What a domain asks of its values, with what the domains under it ask.
#[derive(Debug, Default)]
pub(crate) struct Constraints {
    pub not_null: bool,
    /// The name and the condition of each check, those of the domains under it first.
    pub checks: Vec<(String, Node)>,
}

#[derive(Default)]
struct DomainCache {
    version: u64,
    domains: HashMap<Oid, Rc<Constraints>>,
}

/// The type under a domain, or the type itself.
pub(crate) fn base_type(s: &mut Session, mut oid: Oid) -> SqlResult<Oid> {
    loop {
        let info = s.type_info(oid)?;
        if info.kind != pg_type::TYPTYPE_DOMAIN {
            return Ok(oid);
        }
        oid = info.base;
    }
}

/// The constraints of a domain.
pub(crate) fn constraints(s: &mut Session, domain: Oid) -> SqlResult<Rc<Constraints>> {
    let version = s.catalog().version(s);
    let cache = s.slot::<DomainCache>();
    if cache.version != version {
        *cache = DomainCache { version, domains: HashMap::default() };
    }
    if let Some(found) = cache.domains.get(&domain) {
        return Ok(found.clone());
    }
    let mut all = Constraints::default();
    let mut levels = Vec::new();
    let mut oid = domain;
    loop {
        let info = s.type_info(oid)?;
        if info.kind != pg_type::TYPTYPE_DOMAIN {
            break;
        }
        all.not_null |= info.row.bool(pg_type::TYPNOTNULL)?;
        let filter = [(pg_constraint::CONTYPID, oid.into())];
        let mut level = Vec::new();
        for row in s.catalog().known(s, pg_constraint::CONSTRAINT_RELATION_ID, &filter)?.iter() {
            if row.char(pg_constraint::CONTYPE)? != pg_constraint::CONSTRAINT_CHECK {
                continue;
            }
            let name = row.str(pg_constraint::CONNAME)?.to_owned();
            let Some(condition) = row.get(pg_constraint::CONBIN) else {
                return Err(SqlError::internal(format!(
                    "domain \"{}\" constraint \"{name}\" has NULL conbin",
                    type_name(s, oid)
                )));
            };
            let condition = from_text::<Node>(condition.as_str()?)
                .map_err(|e| SqlError::internal(format!("constraint \"{name}\": {e:?}")))?;
            let prepare = s.slot::<Pipeline>().prepare;
            level.push((name, prepare(s, condition)?));
        }
        // They are tested in the order of their names.
        level.sort_by(|a, b| a.0.cmp(&b.0));
        levels.push(level);
        oid = info.base;
    }
    all.checks = levels.into_iter().rev().flatten().collect();
    let all = Rc::new(all);
    s.slot::<DomainCache>().domains.insert(domain, all.clone());
    Ok(all)
}

impl Compiler<'_> {
    /// The steps that test the value in a register.
    pub fn domain(&mut self, s: &mut Session, domain: Oid, value: Reg) -> SqlResult<()> {
        let constraints = constraints(s, domain)?;
        let soft = self.soft;
        if constraints.not_null {
            self.push(Step::DomainNotNull { domain, soft, value });
        }
        for (name, condition) in &constraints.checks {
            let check = self.reg();
            let outer = self.domain.replace(value);
            // An error inside the condition fails as it does anywhere else.
            let kept = self.soft.take();
            let done = self.expr(s, condition, check);
            (self.domain, self.soft) = (outer, kept);
            done?;
            self.push(Step::DomainCheck { domain, constraint: name.clone(), soft, check });
        }
        Ok(())
    }
}

/// The error of a null in a domain that takes none.
pub(super) fn null_error(s: &mut Session, domain: Oid) -> SqlError {
    let name = type_name(s, domain);
    let message = format!("domain {name} does not allow null values");
    of_type(s, domain, SqlError::new(states::NOT_NULL_VIOLATION, message))
}

/// The error of a value that does not meet a constraint.
pub(super) fn check_error(s: &mut Session, domain: Oid, constraint: &str) -> SqlError {
    let name = type_name(s, domain);
    let message = format!("value for domain {name} violates check constraint \"{constraint}\"");
    of_type(s, domain, SqlError::new(states::CHECK_VIOLATION, message)).constraint(constraint)
}

/// The error with the schema and the name of a type.
fn of_type(s: &mut Session, oid: Oid, error: SqlError) -> SqlError {
    let Ok(info) = s.type_info(oid) else { return error };
    let (Ok(name), Ok(schema)) =
        (info.row.str(pg_type::TYPNAME), info.row.oid(pg_type::TYPNAMESPACE))
    else {
        return error;
    };
    let error = error.data_type(name);
    match s.lookup(CacheId::Namespaceoid, &[schema.into()]) {
        Ok(Some(row)) => match row.str(pg_namespace::NSPNAME) {
            Ok(schema) => error.schema(schema),
            Err(_) => error,
        },
        _ => error,
    }
}
