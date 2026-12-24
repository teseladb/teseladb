//! Translated from optimizer/path/tidpath.c of the reference (see NOTICE): the paths that go to the rows by their place.

use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_nodes::Node;

use super::cost::pgs;
use super::ec_join::implied_for_column;
use super::make::{offer, tid_range_scan, tid_scan};
use crate::distributed::partial::offer_tid_range;
use crate::info::clause::{OrClause, RestrictInfo};
use crate::info::{EcId, EmId, Planner, RelId, RinfoId, RootId, Seen};
use crate::util::clauses::contain_volatile_functions;
use crate::util::restrict::{is_movable_to, is_securely_promotable};
use crate::util::var::pull_varnos;

/// The number of the column `ctid`.
const SELF_ITEM_POINTER: i16 = -1;
/// The operators of `tid` in the catalog: `=`, and `<`, `>`, `<=` and `>=`.
const EQUAL: Oid = Oid(387);
const RANGE: [Oid; 4] = [Oid(2799), Oid(2800), Oid(2801), Oid(2802)];

/// `IsCTIDVar`.
fn is_ctid(node: &Node, relid: i32) -> bool {
    matches!(node, Node::Var(v)
        if v.varattno == SELF_ITEM_POINTER && v.varno == relid && v.varlevelsup == 0 && v.varnullingrels.is_empty())
}

/// `IsBinaryTidClause`: the operator that compares the place of a row with something that is not of the relation.
fn compares(p: &mut Planner<'_>, rinfo: RinfoId, rel: RelId) -> SqlResult<Option<Oid>> {
    let relid = p.st[rel].relid;
    let r = &p.st[rinfo];
    let Node::OpExpr(e) = &r.clause else { return Ok(None) };
    let [left, right] = &e.args[..] else { return Ok(None) };
    let (other, relids) = if is_ctid(left, relid) {
        (right, &r.right_relids)
    } else if is_ctid(right, relid) {
        (left, &r.left_relids)
    } else {
        return Ok(None);
    };
    if relids.contains(relid as usize) || contain_volatile_functions(p.s, other)? {
        return Ok(None);
    }
    Ok(Some(e.opno))
}

/// `IsTidEqualAnyClause`.
fn is_equal_any(p: &mut Planner<'_>, root: RootId, rinfo: RinfoId, rel: RelId) -> SqlResult<bool> {
    let relid = p.st[rel].relid;
    let Node::ScalarArrayOpExpr(e) = &p.st[rinfo].clause else { return Ok(false) };
    let [left, right] = &e.args[..] else { return Ok(false) };
    if e.opno != EQUAL || !e.use_or || !is_ctid(left, relid) {
        return Ok(false);
    }
    let of_rel = pull_varnos(Some(&Seen { st: p.st, root }), right)?.contains(relid as usize);
    Ok(!of_rel && !contain_volatile_functions(p.s, right)?)
}

/// `IsCurrentOfClause`.
fn is_current_of(rinfo: &RestrictInfo, relid: i32) -> bool {
    matches!(&rinfo.clause, Node::CurrentOfExpr(e) if i64::from(e.cvarno) == i64::from(relid))
}

/// `RestrictInfoIsTidQual`.
fn is_tid_qual(p: &mut Planner<'_>, root: RootId, rinfo: RinfoId, rel: RelId) -> SqlResult<bool> {
    let r = &p.st[rinfo];
    if r.pseudoconstant || !is_securely_promotable(r, &p.st[rel]) {
        return Ok(false);
    }
    Ok(is_current_of(r, p.st[rel].relid)
        || compares(p, rinfo, rel)? == Some(EQUAL)
        || is_equal_any(p, root, rinfo, rel)?)
}

/// What says which rows: conditions of which one has to hold.
#[derive(Default)]
struct Quals {
    any_of: Vec<RinfoId>,
    current_of: bool,
}

/// `TidQualFromRestrictInfoList`: `CURRENT OF` first, then a condition alone and then the shortest `OR`.
fn quals_of(p: &mut Planner<'_>, root: RootId, rinfos: &[RinfoId], rel: RelId) -> SqlResult<Quals> {
    let mut alone = None;
    let mut shortest: Vec<RinfoId> = Vec::new();
    for rinfo in rinfos.iter().copied() {
        if let Some(OrClause::Or(arms)) = p.st[rinfo].orclause.clone() {
            let found = arms_of(p, root, &arms, rel)?;
            if !found.is_empty() && (shortest.is_empty() || found.len() < shortest.len()) {
                shortest = found;
            }
        } else if is_tid_qual(p, root, rinfo, rel)? {
            if is_current_of(&p.st[rinfo], p.st[rel].relid) {
                return Ok(Quals { any_of: vec![rinfo], current_of: true });
            }
            alone = alone.or(Some(rinfo));
        }
    }
    Ok(Quals { any_of: alone.map_or(shortest, |r| vec![r]), current_of: false })
}

/// The conditions of an `OR`, or none when one of its arms does not say which rows.
fn arms_of(
    p: &mut Planner<'_>,
    root: RootId,
    arms: &[OrClause],
    rel: RelId,
) -> SqlResult<Vec<RinfoId>> {
    p.s.check_stack()?;
    let mut all = Vec::new();
    for arm in arms {
        let found = match arm {
            OrClause::And(parts) => {
                let plain = |part: &OrClause| match part {
                    OrClause::Rinfo(rinfo) => Ok(*rinfo),
                    _ => Err(SqlError::internal("an AND within an AND")),
                };
                let parts = parts.iter().map(plain).collect::<SqlResult<Vec<_>>>()?;
                let found = quals_of(p, root, &parts, rel)?;
                if found.current_of {
                    return Err(SqlError::internal("IS CURRENT OF within OR clause"));
                }
                found.any_of
            }
            OrClause::Rinfo(rinfo) if is_tid_qual(p, root, *rinfo, rel)? => vec![*rinfo],
            _ => Vec::new(),
        };
        if found.is_empty() {
            return Ok(found);
        }
        all.extend(found);
    }
    Ok(all)
}

/// `BuildParameterizedTidPaths`.
fn build_parameterized(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    clauses: &[RinfoId],
) -> SqlResult<()> {
    for rinfo in clauses.iter().copied() {
        let (r, of) = (&p.st[rinfo], &p.st[rel]);
        if r.pseudoconstant
            || !is_securely_promotable(r, of)
            || !is_movable_to(r, of)
            || compares(p, rinfo, rel)? != Some(EQUAL)
        {
            continue;
        }
        let mut outer = p.st[rinfo].required_relids.union(&p.st[rel].lateral_relids);
        outer.remove(p.st[rel].relid as usize);
        let path = tid_scan(p, root, rel, vec![rinfo], &outer)?;
        offer(p.st, path);
    }
    Ok(())
}

/// `create_tidscan_paths`. It says whether nothing else can read the relation, which is so with `CURRENT OF`.
pub fn create_tid_paths(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<bool> {
    let enabled = p.st[rel].pgs_mask & pgs::TIDSCAN != 0;
    let conditions = p.st[rel].baserestrictinfo.clone();
    let lateral = p.st[rel].lateral_relids.clone();
    let quals = quals_of(p, root, &conditions, rel)?;
    if !quals.any_of.is_empty() && (enabled || quals.current_of) {
        let path = tid_scan(p, root, rel, quals.any_of, &lateral)?;
        offer(p.st, path);
        if quals.current_of {
            return Ok(true);
        }
    }
    if !enabled {
        return Ok(false);
    }
    // `TidRangeQualFromRestrictInfoList`.
    let mut range = Vec::new();
    for rinfo in conditions.into_iter().filter(|_| p.st[rel].has_tid_range).collect::<Vec<_>>() {
        if compares(p, rinfo, rel)?.is_some_and(|op| RANGE.contains(&op)) {
            range.push(rinfo);
        }
    }
    if !range.is_empty() {
        let path = tid_range_scan(p, root, rel, range.clone(), &lateral)?;
        offer(p.st, path);
        offer_tid_range(p, root, rel, &range)?;
    }
    if p.st[rel].has_eclass_joins {
        let prohibited = p.st[rel].lateral_referencers.clone();
        // `ec_member_matches_ctid`.
        let mut matches =
            |p: &mut Planner<'_>, _: EcId, em: EmId| Ok(is_ctid(&p.st[em].expr, p.st[rel].relid));
        let implied = implied_for_column(p, root, rel, &prohibited, &mut matches)?;
        build_parameterized(p, root, rel, &implied)?;
    }
    let joins = p.st[rel].joininfo.clone();
    build_parameterized(p, root, rel, &joins)?;
    Ok(false)
}
