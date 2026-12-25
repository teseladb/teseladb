//! Translated from RelationBuildRuleLock of utils/cache/relcache.c, setRuleCheckAsUser of rewrite/rewriteDefine.c and
//! matchLocks and get_view_query of rewrite/rewriteHandler.c of the reference (see NOTICE): the rules of a table.

use std::ops::ControlFlow;
use std::rc::Rc;

use teseladb_rel_catalog::forms::{Form, PgClass, PgRewrite, PgTrigger};
use teseladb_rel_core::ids::pg_class::{
    RELHASRULES, RELHASTRIGGERS, RELKIND_VIEW, RELOPTIONS, RELOWNER,
};
use teseladb_rel_core::ids::{pg_rewrite, pg_trigger};
use teseladb_rel_core::{HashMap, Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    CmdType, Flow, MergeAction, Node, Query, TextEnum, Visit, VisitorMut, from_text,
};
use teseladb_rel_types::ids::parse_bool;

use super::manip::entry_used_in_query;

/// A rule that never fires.
pub const RULE_DISABLED: u8 = b'D';
/// One that fires in a session that is not a replica.
pub const RULE_FIRES_ON_ORIGIN: u8 = b'O';
/// One that fires only in a replica.
pub const RULE_FIRES_ON_REPLICA: u8 = b'R';

/// A rule.
#[derive(Clone, Debug)]
pub struct Rule {
    /// The command it is for.
    pub event: CmdType,
    /// When it fires: one of the letters of `ev_enabled`.
    pub enabled: u8,
    /// Whether it goes in the place of the command.
    pub is_instead: bool,
    /// Its condition.
    pub qual: Option<Node>,
    /// What it does.
    pub actions: Vec<Query>,
}

/// The rules read in a version of the catalogs.
#[derive(Default)]
struct Cache {
    version: u64,
    rules: HashMap<Oid, Rc<[Rule]>>,
}

/// Leaves in the privileges of the queries of a tree the user they are asked of.
struct CheckAs(Oid);

impl VisitorMut for CheckAs {
    fn node(&mut self, node: &mut Node) -> Flow {
        node.visit_children_mut(self)
    }

    fn enter_query(&mut self, query: &mut Query) -> ControlFlow<(), bool> {
        for info in &mut query.rteperminfos {
            if let Node::RTEPermissionInfo(info) = info {
                info.check_as_user = self.0;
            }
        }
        ControlFlow::Continue(true)
    }
}

fn tree(text: &str) -> SqlResult<Node> {
    from_text(text).map_err(|e| SqlError::internal(e.to_string()))
}

fn read(s: &mut Session, relation: &Relation) -> SqlResult<Rc<[Rule]>> {
    let owner = relation.row.oid(RELOWNER)?;
    let has_invoker = relation.kind == RELKIND_VIEW && has_security_invoker(relation)?;
    let filter = [(pg_rewrite::EV_CLASS, relation.oid.into())];
    let rows = s.catalog().scan(s, pg_rewrite::REWRITE_RELATION_ID, &filter)?;
    let forms = rows.iter().map(|row| PgRewrite::of(row));
    let mut forms = forms.collect::<SqlResult<Vec<_>>>()?;
    forms.sort_by(|a, b| a.rulename.as_bytes().cmp(b.rulename.as_bytes()));
    let rule = |form: PgRewrite| {
        let event = CmdType::from_number(i32::from(form.ev_type) - i32::from(b'0'));
        let event = event.ok_or_else(|| SqlError::internal("a rule has an unknown event"))?;
        let mut actions = tree(&form.ev_action)?;
        let mut qual = Some(tree(&form.ev_qual)?).filter(|q| !matches!(q, Node::Null));
        let of_view = event == CmdType::CmdSelect && has_invoker;
        let mut check = CheckAs(if of_view { Oid::INVALID } else { owner });
        let _ = actions.visit_mut(&mut check);
        let _ = qual.visit_mut(&mut check);
        let actions = match actions {
            Node::List(list) => list,
            _ => return Err(SqlError::internal("the actions of a rule are not a list")),
        };
        let action = |node| match node {
            Node::Query(query) => Ok(*query),
            _ => Err(SqlError::internal("the action of a rule is not a query")),
        };
        let actions = actions.into_iter().map(action).collect::<SqlResult<Vec<_>>>()?;
        let (enabled, is_instead) = (form.ev_enabled, form.is_instead);
        Ok(Rule { event, enabled, is_instead, qual, actions })
    };
    forms.into_iter().map(rule).collect()
}

/// The rules of a relation, in the order of their names.
pub fn rules_of(s: &mut Session, relation: &Relation) -> SqlResult<Rc<[Rule]>> {
    if !relation.row.bool(RELHASRULES)? {
        return Ok(Rc::new([]));
    }
    let version = s.catalog().version(s);
    let cache = s.slot::<Cache>();
    if cache.version != version {
        *cache = Cache { version, rules: HashMap::default() };
    }
    if let Some(found) = cache.rules.get(&relation.oid) {
        return Ok(found.clone());
    }
    let rules = read(s, relation)?;
    s.slot::<Cache>().rules.insert(relation.oid, rules.clone());
    Ok(rules)
}

/// `matchLocks`: the rules of a relation that a query fires. `has_update` is set when there is one for `UPDATE`.
pub(super) fn matching(
    s: &mut Session,
    event: CmdType,
    relation: &Relation,
    varno: i32,
    query: &Query,
    has_update: &mut bool,
) -> SqlResult<Vec<Rule>> {
    let rules = rules_of(s, relation)?;
    let is_select = query.command_type == CmdType::CmdSelect;
    if rules.is_empty() || (!is_select && query.result_relation != varno) {
        return Ok(Vec::new());
    }
    let role = s.guc.get("session_replication_role");
    let is_replica = role.is_some_and(|role| role.eq_ignore_ascii_case("replica"));
    let quiet = if is_replica { RULE_FIRES_ON_ORIGIN } else { RULE_FIRES_ON_REPLICA };
    let mut found = Vec::new();
    for rule in rules.iter() {
        *has_update |= rule.event == CmdType::CmdUpdate;
        if rule.event != CmdType::CmdSelect {
            if rule.enabled == quiet || rule.enabled == RULE_DISABLED {
                continue;
            }
            if query.command_type == CmdType::CmdMerge {
                let message = format!("cannot execute MERGE on relation \"{}\"", relation.name);
                return Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, message)
                    .detail("MERGE is not supported for relations with rules."));
            }
        }
        if rule.event == event && (!is_select || entry_used_in_query(query, varno)) {
            found.push(rule.clone());
        }
    }
    Ok(found)
}

/// `get_view_query`: the query of a view.
pub fn view_query(s: &mut Session, view: &Relation) -> SqlResult<Query> {
    let rules = rules_of(s, view)?;
    let rule = rules.iter().find(|rule| rule.event == CmdType::CmdSelect);
    match rule.map(|rule| rule.actions.as_slice()) {
        Some([query]) => Ok(query.clone()),
        Some(_) => Err(SqlError::internal("invalid _RETURN rule action specification")),
        None => Err(SqlError::internal("failed to find _RETURN rule for view")),
    }
}

/// The commands for which a view has a trigger that goes in the place of each row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InsteadTriggers {
    insert: bool,
    update: bool,
    delete: bool,
}

impl InsteadTriggers {
    /// Those of a relation.
    pub fn of(s: &mut Session, relation: &Relation) -> SqlResult<InsteadTriggers> {
        let mut found = InsteadTriggers::default();
        if !relation.row.bool(RELHASTRIGGERS)? {
            return Ok(found);
        }
        let filter = [(pg_trigger::TGRELID, relation.oid.into())];
        for row in s.catalog().known(s, pg_trigger::TRIGGER_RELATION_ID, &filter)?.iter() {
            let kind = i32::from(PgTrigger::of(row)?.tgtype);
            let has = |bits: i32| kind & bits == bits;
            if has(pg_trigger::TRIGGER_TYPE_ROW | pg_trigger::TRIGGER_TYPE_INSTEAD) {
                found.insert |= has(pg_trigger::TRIGGER_TYPE_INSERT);
                found.update |= has(pg_trigger::TRIGGER_TYPE_UPDATE);
                found.delete |= has(pg_trigger::TRIGGER_TYPE_DELETE);
            }
        }
        Ok(found)
    }

    /// Whether there is one for a command that is not a `MERGE`.
    pub fn has(self, command: CmdType) -> bool {
        match command {
            CmdType::CmdInsert => self.insert,
            CmdType::CmdUpdate => self.update,
            CmdType::CmdDelete => self.delete,
            _ => false,
        }
    }

    /// `view_has_instead_trigger`: whether a command is all theirs; a `MERGE` is when each of its actions is.
    pub fn cover(self, command: CmdType, actions: &[Node]) -> bool {
        if command != CmdType::CmdMerge {
            return self.has(command);
        }
        merge_actions(actions)
            .all(|a| a.command_type == CmdType::CmdNothing || self.has(a.command_type))
    }
}

/// The actions of a `MERGE`.
pub(super) fn merge_actions(actions: &[Node]) -> impl Iterator<Item = &MergeAction> {
    actions.iter().filter_map(|node| match node {
        Node::MergeAction(action) => Some(&**action),
        _ => None,
    })
}

/// The value of an option of a relation.
fn option(relation: &Relation, name: &str) -> SqlResult<Option<String>> {
    if relation.row.get(RELOPTIONS).is_none() {
        return Ok(None);
    }
    let options = PgClass::of(&relation.row)?.reloptions.unwrap_or_default();
    let of = |option: &String| {
        let (own, value) = option.split_once('=')?;
        (own == name).then(|| value.to_owned())
    };
    Ok(options.iter().find_map(of))
}

fn is_on(relation: &Relation, name: &str) -> SqlResult<bool> {
    Ok(option(relation, name)?.and_then(|value| parse_bool(&value)).unwrap_or(false))
}

/// `RelationIsSecurityView`: whether nothing of outside is run on a row before the conditions of a view.
pub(super) fn is_security_view(view: &Relation) -> SqlResult<bool> {
    is_on(view, "security_barrier")
}

/// `RelationHasSecurityInvoker`: whether the privileges are those of who uses the view.
pub(super) fn has_security_invoker(view: &Relation) -> SqlResult<bool> {
    is_on(view, "security_invoker")
}

/// Whether a view has `WITH CHECK OPTION`, and whether it is of the views below it too.
pub(super) fn check_option(view: &Relation) -> SqlResult<(bool, bool)> {
    let value = option(view, "check_option")?;
    let is_cascaded = value.as_deref().is_some_and(|v| v.eq_ignore_ascii_case("cascaded"));
    Ok((value.is_some(), is_cascaded))
}

/// The first object that is not of the system.
const FIRST_NORMAL: Oid = Oid(16_384);

/// Fails for a view of a user when the session leaves them out.
pub(super) fn check_restricted(s: &Session, view: &Relation) -> SqlResult<()> {
    let kinds = s.guc.get("restrict_nonsystem_relation_kind").unwrap_or_default();
    let is_restricted = kinds.split(',').any(|kind| kind.trim().eq_ignore_ascii_case("view"));
    if !is_restricted || view.oid < FIRST_NORMAL {
        return Ok(());
    }
    let message = format!("access to non-system view \"{}\" is restricted", view.name);
    Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message))
}
