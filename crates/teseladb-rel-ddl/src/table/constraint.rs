//! Translated from catalog/pg_constraint.c of the reference (see NOTICE): a new constraint, and the names of those there
//! are.

use teseladb_rel_catalog::dependency::{DependencyType, record_on_single_relation, record_unique};
use teseladb_rel_catalog::forms::{Form, PgConstraint, PgOperator, PgType};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::{pg_class, pg_constraint as c};
use teseladb_rel_core::{Datum, Oid, Session, SqlResult};
use teseladb_rel_nodes::{Node, to_text};

use crate::make_object_name;
use crate::rows::{add, forms, new_oid};

const RELATIONS: Oid = pg_class::RELATION_RELATION_ID;
/// What the letters of a foreign key are in other constraints.
const NO_LETTER: u8 = b' ';

/// Whose a constraint is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConstraintOwner {
    /// Of a relation.
    Relation(Oid),
    /// Of a domain.
    Domain(Oid),
}

impl ConstraintOwner {
    fn filter(self) -> [(i16, Datum); 2] {
        let (relation, domain) = match self {
            ConstraintOwner::Relation(oid) => (oid, Oid::INVALID),
            ConstraintOwner::Domain(oid) => (Oid::INVALID, oid),
        };
        [(c::CONRELID, relation.into()), (c::CONTYPID, domain.into())]
    }
}

/// A constraint to make.
#[derive(Clone, Debug)]
pub struct NewConstraint {
    /// Its row; the identifier and the text of the expression are set when it is made.
    pub form: PgConstraint,
    /// The columns of an index of its own that are not of the key.
    pub included: Vec<i16>,
    /// Its expression.
    pub expr: Option<Node>,
}

impl NewConstraint {
    /// One of a kind that is enforced, valid and of the relation or the domain itself.
    pub fn new(name: &str, schema: Oid, kind: u8, owner: ConstraintOwner) -> NewConstraint {
        let (relation, domain) = match owner {
            ConstraintOwner::Relation(oid) => (oid, Oid::INVALID),
            ConstraintOwner::Domain(oid) => (Oid::INVALID, oid),
        };
        let form = PgConstraint {
            conname: name.to_owned(),
            connamespace: schema,
            contype: kind,
            conenforced: true,
            convalidated: true,
            conrelid: relation,
            contypid: domain,
            confupdtype: NO_LETTER,
            confdeltype: NO_LETTER,
            confmatchtype: NO_LETTER,
            conislocal: true,
            ..PgConstraint::default()
        };
        NewConstraint { form, included: Vec::new(), expr: None }
    }
}

/// The parts of a relation some columns are, or the whole when there are none.
fn parts(relation: Oid, columns: &[i16]) -> Vec<ObjectAddress> {
    if columns.is_empty() {
        return vec![ObjectAddress::new(RELATIONS, relation)];
    }
    columns.iter().map(|n| ObjectAddress::column(relation, *n)).collect()
}

/// Makes a constraint and gives its identifier.
pub fn create_constraint(s: &mut Session, mut new: NewConstraint) -> SqlResult<Oid> {
    let form = &mut new.form;
    form.oid = new_oid::<PgConstraint>(s)?;
    form.conbin = new.expr.as_ref().map(to_text);
    form.conkey = form.conkey.take().filter(|k| !k.is_empty());
    form.confdelsetcols = form.confdelsetcols.take().filter(|k| !k.is_empty());
    add(s, form)?;
    let own = ObjectAddress::new(PgConstraint::CATALOG, form.oid);
    let mut auto = Vec::new();
    if form.conrelid.is_valid() {
        let mut columns = form.conkey.clone().unwrap_or_default();
        columns.extend(&new.included);
        auto = parts(form.conrelid, &columns);
    }
    if form.contypid.is_valid() {
        auto.push(ObjectAddress::new(PgType::CATALOG, form.contypid));
    }
    record_unique(s, own, auto, DependencyType::Auto)?;
    let mut normal = Vec::new();
    if form.confrelid.is_valid() {
        normal = parts(form.confrelid, form.confkey.as_deref().unwrap_or_default());
    }
    // Only a foreign key needs the index: that of another constraint is a part of it.
    if form.conindid.is_valid() && form.contype == c::CONSTRAINT_FOREIGN {
        normal.push(ObjectAddress::new(RELATIONS, form.conindid));
    }
    let operators = [&form.conpfeqop, &form.conppeqop, &form.conffeqop];
    for operator in operators.into_iter().flatten().flatten() {
        normal.push(ObjectAddress::new(PgOperator::CATALOG, *operator));
    }
    record_unique(s, own, normal, DependencyType::Normal)?;
    if let Some(expr) = &new.expr {
        // For the condition of a domain there is no relation, and no variable either.
        let normal = DependencyType::Normal;
        record_on_single_relation(s, own, expr, form.conrelid, normal, normal, false)?;
    }
    Ok(form.oid)
}

/// The constraints of a relation, in the order of their identifiers.
pub fn relation_constraints(s: &mut Session, relation: Oid) -> SqlResult<Vec<PgConstraint>> {
    forms(s, &[(c::CONRELID, relation.into())])
}

/// Whether a relation or a domain has a constraint with a name.
pub fn constraint_name_is_used(
    s: &mut Session,
    owner: ConstraintOwner,
    name: &str,
) -> SqlResult<bool> {
    let [relation, domain] = owner.filter();
    let found = forms::<PgConstraint>(s, &[relation, domain, (c::CONNAME, name.into())])?;
    Ok(!found.is_empty())
}

/// Whether a schema has a constraint with a name.
pub fn constraint_name_exists(s: &mut Session, name: &str, schema: Oid) -> SqlResult<bool> {
    let filter = [(c::CONNAME, name.into()), (c::CONNAMESPACE, schema.into())];
    Ok(!forms::<PgConstraint>(s, &filter)?.is_empty())
}

/// A free name for a constraint of a schema. `others` are those the command is about to give.
pub fn choose_constraint_name(
    s: &mut Session,
    first: &str,
    second: Option<&str>,
    label: &str,
    schema: Oid,
    others: &[String],
) -> SqlResult<String> {
    let mut pass = u32::from(label.is_empty());
    loop {
        let numbered = if pass == 0 { label.to_owned() } else { format!("{label}{pass}") };
        let name = make_object_name(first, second, Some(&numbered));
        if !others.contains(&name) && !constraint_name_exists(s, &name, schema)? {
            return Ok(name);
        }
        pass += 1;
    }
}
