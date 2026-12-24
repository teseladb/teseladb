//! Translated from `RelationBuildPublicationDesc` of utils/cache/relcache.c, and from what it asks of
//! commands/publicationcmds.c and catalog/pg_publication.c, of the reference (see NOTICE): what is published of a relation,
//! and whether the columns that tell its rows apart are enough for that.

use teseladb_rel_core::ids::pg_attribute::{
    ATTRIBUTE_GENERATED_STORED, ATTRIBUTE_GENERATED_VIRTUAL,
};
use teseladb_rel_core::ids::pg_class::{RELISPARTITION, RELREPLIDENT, REPLICA_IDENTITY_FULL};
use teseladb_rel_core::{CacheId, HashMap, Oid, Relation, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{Flow, Node, Visit, Visitor, from_text};

use super::{
    GENERATED_STORED, all_tables_publications, excluded_publications, included_publications,
    is_publishable, publication, relation_row, schema_publications, topmost_ancestor,
};
use crate::forms::{Form, PgClass, PgIndex, PgPublication};
use crate::inherit::partition_ancestors;
use crate::lsyscache::{get_attname, get_attnum, get_rel_namespace};
use crate::relcache::key_indexes;

/// The changes that are published.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Actions {
    /// `INSERT`.
    pub insert: bool,
    /// `UPDATE`.
    pub update: bool,
    /// `DELETE`.
    pub delete: bool,
    /// `TRUNCATE`.
    pub truncate: bool,
}

/// What all the publications of a relation say of it. The names of the fields are those of the reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PublicationDesc {
    /// The changes that some of them publishes.
    pub actions: Actions,
    /// Whether the columns of the filters are among those that tell the rows apart, for `UPDATE`.
    pub rf_valid_for_update: bool,
    /// The same for `DELETE`.
    pub rf_valid_for_delete: bool,
    /// Whether the columns that tell the rows apart are all published, for `UPDATE`.
    pub cols_valid_for_update: bool,
    /// The same for `DELETE`.
    pub cols_valid_for_delete: bool,
    /// Whether those of them that are generated are published, for `UPDATE`.
    pub gencols_valid_for_update: bool,
    /// The same for `DELETE`.
    pub gencols_valid_for_delete: bool,
}

impl Default for PublicationDesc {
    fn default() -> PublicationDesc {
        PublicationDesc {
            actions: Actions::default(),
            rf_valid_for_update: true,
            rf_valid_for_delete: true,
            cols_valid_for_update: true,
            cols_valid_for_delete: true,
            gencols_valid_for_update: true,
            gencols_valid_for_delete: true,
        }
    }
}

impl PublicationDesc {
    /// Whether no other publication can change it: all is published and something is missing for both.
    fn is_settled(&self) -> bool {
        let all = Actions { insert: true, update: true, delete: true, truncate: true };
        self.actions == all
            && (!self.rf_valid_for_update && !self.rf_valid_for_delete
                || !self.cols_valid_for_update && !self.cols_valid_for_delete
                || !self.gencols_valid_for_update && !self.gencols_valid_for_delete)
    }
}

/// The columns of a table that a publication names, or none if they are all.
pub fn column_list(
    s: &mut Session,
    of: &PgPublication,
    relation: Oid,
) -> SqlResult<Option<Vec<i16>>> {
    if of.puballtables {
        return Ok(None);
    }
    Ok(relation_row(s, relation, of.oid)?.and_then(|r| r.prattrs).map(|columns| columns.0))
}

/// `INDEX_ATTR_BITMAP_IDENTITY_KEY`: the columns of the index that tells the rows apart for a replica.
fn identity_columns(s: &mut Session, relation: &Relation) -> SqlResult<Vec<i16>> {
    let (_, index) = key_indexes(s, relation)?;
    if !index.is_valid() {
        return Ok(Vec::new());
    }
    let row = s.need(CacheId::Indexrelid, &[index.into()])?;
    let index = PgIndex::of(&row)?;
    let mut columns = index.indkey.0;
    columns.truncate(index.indnkeyatts as usize);
    columns.sort_unstable();
    Ok(columns)
}

/// The numbers of the columns a filter names.
#[derive(Default)]
struct Columns(Vec<i16>);

impl Visitor for Columns {
    fn node(&mut self, node: &Node) -> Flow {
        if let Node::Var(var) = node {
            self.0.push(var.varattno);
        }
        node.visit_children(self)
    }
}

/// A relation whose changes a publication publishes, maybe as those of the partitioned table it is of.
struct Published<'a> {
    relation: &'a Relation,
    /// The columns that tell its rows apart.
    identity: Vec<i16>,
    /// Whether they are all of them.
    full: bool,
}

/// The number in `to` of a column of `from`. A partition can have them in another order.
fn translate(s: &mut Session, from: Oid, to: Oid, number: i16) -> SqlResult<i16> {
    match get_attname(s, from, number, false)? {
        Some(name) => get_attnum(s, to, &name),
        None => Ok(0),
    }
}

impl Published<'_> {
    /// The table by which it is published.
    fn published_as(
        &self,
        s: &mut Session,
        of: &PgPublication,
        ancestors: &[Oid],
    ) -> SqlResult<Oid> {
        if !of.pubviaroot || !self.relation.row.bool(RELISPARTITION)? {
            return Ok(self.relation.oid);
        }
        let top = topmost_ancestor(s, of.oid, ancestors)?;
        Ok(top.map_or(self.relation.oid, |(ancestor, _)| ancestor))
    }

    /// `pub_rf_contains_invalid_column`: whether the filter names a column that does not tell the rows apart.
    fn filter_is_invalid(
        &self,
        s: &mut Session,
        of: &PgPublication,
        ancestors: &[Oid],
    ) -> SqlResult<bool> {
        if self.full {
            return Ok(false);
        }
        let table = self.published_as(s, of, ancestors)?;
        let filter = relation_row(s, table, of.oid)?.and_then(|r| r.prqual);
        let Some(filter) = filter else { return Ok(false) };
        let filter: Node = from_text(&filter)
            .map_err(|e| SqlError::internal(format!("the filter of a publication: {e}")))?;
        let mut columns = Columns::default();
        let _ = filter.visit(&mut columns);
        for mut number in columns.0 {
            if of.pubviaroot {
                number = translate(s, table, self.relation.oid, number)?;
            }
            if !self.identity.contains(&number) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// `pub_contains_invalid_column`: whether the list leaves out a column that tells the rows apart, and whether one of
    /// these is generated and is not published.
    fn columns_are_invalid(
        &self,
        s: &mut Session,
        of: &PgPublication,
        ancestors: &[Oid],
    ) -> SqlResult<(bool, bool)> {
        let table = self.published_as(s, of, ancestors)?;
        let list = column_list(s, of, table)?;
        let (mut bad_list, mut bad_generated) = (false, false);
        let desc = &self.relation.desc;
        let is_missing = |generated: u8| match generated {
            ATTRIBUTE_GENERATED_STORED => of.pubgencols != GENERATED_STORED,
            ATTRIBUTE_GENERATED_VIRTUAL => true,
            _ => false,
        };
        if self.full {
            bad_list = list.is_some();
            bad_generated = desc.attributes.iter().any(|a| !a.dropped && is_missing(a.generated));
            if bad_list && bad_generated {
                return Ok((true, true));
            }
        }
        for &number in &self.identity {
            let Some(list) = &list else {
                if desc.attribute(number).is_some_and(|a| is_missing(a.generated)) {
                    bad_generated = true;
                    break;
                }
                continue;
            };
            let mut number = number;
            if of.pubviaroot {
                number = translate(s, self.relation.oid, table, number)?;
            }
            bad_list |= !list.contains(&number);
            if bad_list && bad_generated {
                break;
            }
        }
        Ok((bad_list, bad_generated))
    }
}

/// The publications that publish a relation: those that name it, its schema or a table above it, and those of all the
/// tables that do not leave it out.
fn publications_of(s: &mut Session, relation: &Relation, ancestors: &[Oid]) -> SqlResult<Vec<Oid>> {
    let mut found: Vec<Oid> = Vec::new();
    let mut add = |more: Vec<Oid>| {
        for oid in more {
            if !found.contains(&oid) {
                found.push(oid);
            }
        }
    };
    add(included_publications(s, relation.oid)?);
    add(schema_publications(s, relation.namespace)?);
    for ancestor in ancestors {
        add(included_publications(s, *ancestor)?);
        let schema = get_rel_namespace(s, *ancestor)?;
        add(schema_publications(s, schema)?);
    }
    // Only the table at the top can be left out.
    let except = excluded_publications(s, *ancestors.last().unwrap_or(&relation.oid))?;
    let mut all = all_tables_publications(s)?;
    all.retain(|p| !except.contains(p));
    add(all);
    Ok(found)
}

fn build(s: &mut Session, relation: &Relation) -> SqlResult<PublicationDesc> {
    let mut desc = PublicationDesc::default();
    // A partition whose detachment is halfway has nothing above it, as when it ends.
    let ancestors = partition_ancestors(s, relation.oid)?;
    let publications = publications_of(s, relation, &ancestors)?;
    if publications.is_empty() {
        return Ok(desc);
    }
    let of = Published {
        relation,
        identity: identity_columns(s, relation)?,
        full: relation.row.char(RELREPLIDENT)? == REPLICA_IDENTITY_FULL,
    };
    for oid in publications {
        let p = publication(s, oid)?;
        desc.actions.insert |= p.pubinsert;
        desc.actions.update |= p.pubupdate;
        desc.actions.delete |= p.pubdelete;
        desc.actions.truncate |= p.pubtruncate;
        if p.pubupdate || p.pubdelete {
            if !p.puballtables && of.filter_is_invalid(s, &p, &ancestors)? {
                desc.rf_valid_for_update &= !p.pubupdate;
                desc.rf_valid_for_delete &= !p.pubdelete;
            }
            let (bad_list, bad_generated) = of.columns_are_invalid(s, &p, &ancestors)?;
            // The last publication with something missing says it, as in the reference.
            if (bad_list || bad_generated) && p.pubupdate {
                desc.cols_valid_for_update = !bad_list;
                desc.gencols_valid_for_update = !bad_generated;
            }
            if (bad_list || bad_generated) && p.pubdelete {
                desc.cols_valid_for_delete = !bad_list;
                desc.gencols_valid_for_delete = !bad_generated;
            }
        }
        if desc.is_settled() {
            break;
        }
    }
    Ok(desc)
}

/// What was worked out for one version of the catalogs.
#[derive(Default)]
struct Known {
    version: u64,
    relations: HashMap<Oid, PublicationDesc>,
}

/// What is published of a relation: `RelationBuildPublicationDesc`. It is worked out once for each version of the catalogs.
pub fn relation_desc(s: &mut Session, relation: &Relation) -> SqlResult<PublicationDesc> {
    if !is_publishable(&PgClass::of(&relation.row)?) {
        return Ok(PublicationDesc::default());
    }
    let version = s.catalog().version(s);
    let known = s.slot::<Known>();
    if known.version != version {
        *known = Known { version, ..Known::default() };
    }
    if let Some(desc) = known.relations.get(&relation.oid) {
        return Ok(*desc);
    }
    let desc = build(s, relation)?;
    let known = s.slot::<Known>();
    if known.version == version {
        known.relations.insert(relation.oid, desc);
    }
    Ok(desc)
}
