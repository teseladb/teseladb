//! The cluster parameter `topologyPresentation` (018 FR-007, contract `topology-modes.md`): how
//! the cluster shows itself to the drivers, kept in Group 0 as a BSON document
//! `{mode, setName, primary, setVersion, term, members}`. The members of the replica set are the
//! cluster's nodes (`config.shards`), in their order, with the attributes `replSetReconfig`
//! stored in `members` (`{host, priority, votes, hidden, tags}`).

use teseladb_bson::{Document, RawDoc, Value};
use teseladb_topology::replset::{ConfigError, Member, PresentationMode, ReplicaSet, whole_number};

use super::Backend;
use crate::error::{BAD_VALUE, CommandError};

/// The parameter's name.
pub const TOPOLOGY_PRESENTATION: &str = "topologyPresentation";
/// The term before any designation: the `t` of the oplog's entries and the term of the first
/// `electionId`.
pub const FIRST_TERM: i64 = 1;
/// `setVersion` of a new replica set.
pub const FIRST_SET_VERSION: i64 = 1;
/// The field with the mode.
pub const MODE: &str = "mode";
/// The field with the set's name.
pub const SET_NAME: &str = "setName";
/// The field with the designated primary's host.
pub const PRIMARY: &str = "primary";
/// The field with `setVersion`.
pub const SET_VERSION: &str = "setVersion";
/// The field with the term.
pub const TERM: &str = "term";
/// The field with the members' attributes.
pub const MEMBERS: &str = "members";
/// The field with the replica set's own port (018 FR-016): every node serves the replica set
/// presentation there, whatever the main port shows.
pub const REPLICA_SET_PORT: &str = "replicaSetPort";
/// The field with the mark of the latest designation.
pub const ELECTED_AT: &str = "electedAt";
/// The field with the reason of the latest designation.
pub const ELECTION_REASON: &str = "electionReason";
/// The reason of a designation by `setClusterParameter` or by Group 0 when the primary fell
/// (`lastElectionReason` of the reference server 9.0.4's `electionCandidateMetrics`).
pub const REASON_TIMEOUT: &str = "electionTimeout";
/// The reason of a designation by Group 0 of a live member with a higher priority than the
/// primary's.
pub const REASON_TAKEOVER: &str = "priorityTakeover";
/// The reason of a designation by `replSetStepDown`, which hands over to a caught-up member.
pub const REASON_STEP_UP: &str = "stepUpRequestSkipDryRun";

/// The latest designation of a primary: when and why (`electionCandidateMetrics`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Election {
    /// The cluster mark of the designation.
    pub at: teseladb_hlc::Hlc,
    /// `lastElectionReason`.
    pub reason: String,
}

/// The designation before the latest one, of another member: the vote the latest primary gave
/// as a secondary, which a reference primary shows in `electionParticipantMetrics` (measured on
/// 14-11-2026, 002 T050).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviousElection {
    /// The cluster mark of that designation.
    pub at: teseladb_hlc::Hlc,
    /// The member it designated.
    pub primary: String,
    /// Its term.
    pub term: i64,
}

/// The field with the mark of the designation before the latest one.
pub const PREVIOUS_ELECTED_AT: &str = "previousElectedAt";
/// The field with the member the designation before the latest one designated.
pub const PREVIOUS_PRIMARY: &str = "previousPrimary";
/// The field with the term of the designation before the latest one.
pub const PREVIOUS_TERM: &str = "previousTerm";

/// The stored presentation.
#[derive(Clone, Debug, PartialEq)]
pub struct Presentation {
    /// The router presentation ([`teseladb_names::ROUTER`]) or `replicaset`.
    pub mode: PresentationMode,
    /// `setName`.
    pub set_name: String,
    /// The designated primary's host.
    pub primary: Option<String>,
    /// `setVersion`.
    pub set_version: i64,
    /// The term.
    pub term: i64,
    /// The members' attributes, by host.
    pub members: Vec<Member>,
    /// The latest designation of a primary.
    pub election: Option<Election>,
    /// The designation before it, when it designated another member.
    pub previous: Option<PreviousElection>,
    /// The replica set's own port (`replicaSetPort`), if it is open.
    pub replica_set_port: Option<u16>,
}

impl Default for Presentation {
    fn default() -> Presentation {
        Presentation {
            mode: PresentationMode::default(),
            set_name: String::new(),
            primary: None,
            set_version: FIRST_SET_VERSION,
            term: FIRST_TERM,
            members: Vec::new(),
            election: None,
            previous: None,
            replica_set_port: None,
        }
    }
}

fn bad(msg: impl Into<String>) -> CommandError {
    CommandError::new(BAD_VALUE, msg)
}

fn number(v: &Value) -> Option<f64> {
    match v {
        Value::Int32(n) => Some(f64::from(*n)),
        Value::Int64(n) => Some(*n as f64),
        Value::Double(d) => Some(*d),
        _ => None,
    }
}

/// A member's attributes from `{host, priority, votes, hidden, tags}`.
pub fn member_of(d: &Document) -> Result<Member, CommandError> {
    let Some(Value::String(host)) = d.get("host") else {
        return Err(bad("a member needs its host"));
    };
    let mut m = Member::new(host.as_str());
    if let Some(p) = d.get("priority") {
        m = m.with_priority(number(p).ok_or_else(|| bad("priority must be a number"))?);
    }
    if let Some(v) = d.get("votes") {
        let votes = number(v).ok_or_else(|| bad("votes must be a number"))?;
        m = m.with_votes(votes as i32);
    }
    if let Some(Value::Boolean(true)) = d.get("hidden") {
        m = m.hidden();
    }
    if let Some(Value::Document(t)) = d.get("tags") {
        let mut tags = Vec::new();
        for (k, v) in t.iter() {
            let Value::String(s) = v else { return Err(bad("tags must be strings")) };
            tags.push((k.to_owned(), s.clone()));
        }
        m = m.with_tags(tags);
    }
    Ok(m)
}

/// A member as the parameter stores it.
pub fn member_document(m: &Member) -> Document {
    let tags = m.tags().iter().fold(Document::new(), |t, (k, v)| t.with(k, v.as_str()));
    Document::new()
        .with("host", m.host())
        .with("priority", m.priority())
        .with("votes", m.votes())
        .with("hidden", m.is_hidden())
        .with("tags", tags)
}

impl Presentation {
    /// The presentation stored as `doc`.
    pub fn from_document(doc: &Document) -> Result<Presentation, CommandError> {
        let mut p = Presentation::default();
        if let Some(Value::String(m)) = doc.get(MODE) {
            p.mode = PresentationMode::from_name(m)
                .ok_or_else(|| bad(format!("unknown topologyPresentation mode {m}")))?;
        }
        if let Some(Value::String(s)) = doc.get(SET_NAME) {
            p.set_name = s.clone();
        }
        if let Some(Value::String(s)) = doc.get(PRIMARY) {
            p.primary = Some(s.clone());
        }
        match doc.get(SET_VERSION) {
            Some(Value::Int32(v)) => p.set_version = i64::from(*v),
            Some(Value::Int64(v)) => p.set_version = *v,
            _ => {}
        }
        if let Some(Value::Int64(t)) = doc.get(TERM) {
            p.term = *t;
        }
        if let Some(Value::Array(ms)) = doc.get(MEMBERS) {
            for m in ms {
                let Value::Document(d) = m else { return Err(bad("a member must be a document")) };
                p.members.push(member_of(d)?);
            }
        }
        if let (Some(Value::Timestamp { time, increment }), Some(Value::String(reason))) =
            (doc.get(ELECTED_AT), doc.get(ELECTION_REASON))
        {
            let at = teseladb_hlc::from_timestamp((*time, *increment));
            p.election = Some(Election { at, reason: reason.clone() });
        }
        if let (
            Some(Value::Timestamp { time, increment }),
            Some(Value::String(primary)),
            Some(Value::Int64(term)),
        ) = (doc.get(PREVIOUS_ELECTED_AT), doc.get(PREVIOUS_PRIMARY), doc.get(PREVIOUS_TERM))
        {
            let at = teseladb_hlc::from_timestamp((*time, *increment));
            p.previous = Some(PreviousElection { at, primary: primary.clone(), term: *term });
        }
        p.replica_set_port = port_of(doc.get(REPLICA_SET_PORT));
        Ok(p)
    }

    /// The document the parameter stores.
    pub fn to_document(&self) -> Document {
        let mut d =
            Document::new().with(MODE, self.mode.name()).with(SET_NAME, self.set_name.as_str());
        if let Some(p) = &self.primary {
            d.push(PRIMARY, p.as_str());
        }
        let members: Vec<Value> =
            self.members.iter().map(|m| Value::Document(member_document(m))).collect();
        let mut d = d
            .with(SET_VERSION, whole_number(self.set_version))
            .with(TERM, self.term)
            .with(MEMBERS, members);
        if let Some(e) = &self.election {
            let (time, increment) = teseladb_hlc::to_timestamp(e.at);
            d.push(ELECTED_AT, Value::Timestamp { time, increment });
            d.push(ELECTION_REASON, e.reason.as_str());
        }
        if let Some(v) = &self.previous {
            let (time, increment) = teseladb_hlc::to_timestamp(v.at);
            d.push(PREVIOUS_ELECTED_AT, Value::Timestamp { time, increment });
            d.push(PREVIOUS_PRIMARY, v.primary.as_str());
            d.push(PREVIOUS_TERM, v.term);
        }
        if let Some(port) = self.replica_set_port {
            d.push(REPLICA_SET_PORT, i32::from(port));
        }
        d
    }

    /// The replica set its own port serves (018 FR-016): the same members, primary and
    /// attributes at each node's host with port `replicaSetPort`; without a designated primary
    /// (the router presentation never designated one), the electable member with the highest
    /// priority. `None` without the port or a set name.
    pub fn on_port(&self, hosts: &[String]) -> Option<ReplicaSet> {
        let port = self.replica_set_port?;
        if self.set_name.is_empty() {
            return None;
        }
        let moved: Vec<String> = hosts.iter().map(|h| port_host(h, port)).collect();
        let members = self
            .members
            .iter()
            .map(|m| {
                let mut d = member_document(m);
                d.insert("host", port_host(m.host(), port));
                member_of(&d)
            })
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        let primary = self.primary.as_deref().map(|p| port_host(p, port));
        let shown = Presentation { members, primary, ..self.clone() };
        let rs = shown.replica_set(&moved).ok()?;
        Some(match rs.primary() {
            Some(_) => rs,
            None => rs.reassign(&|_| true).unwrap_or(rs),
        })
    }

    /// The presentation after a designation at mark `at` for `reason`, from `before`: a
    /// designation of another member than `before`'s primary keeps `before`'s as the previous one.
    pub fn elected(
        self,
        before: &Presentation,
        at: teseladb_hlc::Hlc,
        reason: &str,
    ) -> Presentation {
        let election = self.primary.is_some().then(|| Election { at, reason: reason.to_owned() });
        let previous = match (&before.election, &before.primary) {
            (Some(e), Some(p)) if self.primary.as_ref() != Some(p) => {
                Some(PreviousElection { at: e.at, primary: p.clone(), term: before.term })
            }
            _ => before.previous.clone(),
        };
        Presentation { election, previous, ..self }
    }

    /// The presentation with the members' votes as Group 0 holds them (025 FR-080): the node at
    /// each host of `non_voting` is a member with `votes: 0` and `priority: 0`, and any other
    /// member stored without votes votes again (its priority stays). Group 0, not the stored
    /// attributes, says who votes.
    pub fn with_voting(self, non_voting: &[String]) -> Presentation {
        let mut members: Vec<Member> = self
            .members
            .into_iter()
            .map(|m| match non_voting.iter().any(|h| h == m.host()) {
                true => m.with_votes(0).with_priority(0.0),
                false if m.votes() == 0 => m.with_votes(1),
                false => m,
            })
            .collect();
        for h in non_voting {
            if !members.iter().any(|m| m.host() == h) {
                members.push(Member::new(h.as_str()).with_votes(0).with_priority(0.0));
            }
        }
        Presentation { members, ..self }
    }

    /// The replica set over the cluster's nodes `hosts`, each with its stored attributes.
    pub fn replica_set(&self, hosts: &[String]) -> Result<ReplicaSet, ConfigError> {
        let members = hosts
            .iter()
            .map(|h| {
                self.members
                    .iter()
                    .find(|m| m.host() == h)
                    .cloned()
                    .unwrap_or_else(|| Member::new(h))
            })
            .collect();
        let primary = self.primary.as_deref().filter(|p| hosts.iter().any(|h| h == p));
        ReplicaSet::new(self.set_name.as_str(), members, primary, self.set_version, self.term)
    }
}

/// `host` with port `port` in place of its own.
pub fn port_host(host: &str, port: u16) -> String {
    let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
    format!("{name}:{port}")
}

/// A stored `replicaSetPort`: 0 or none is no port.
fn port_of(v: Option<&Value>) -> Option<u16> {
    let n = match v? {
        Value::Int32(n) => i64::from(*n),
        Value::Int64(n) => *n,
        _ => return None,
    };
    u16::try_from(n).ok().filter(|p| *p != 0)
}

/// The prefix of the cluster parameter that keeps what `replSetFreeze`, `replSetMaintenance` and
/// `replSetStepDown` hold a member to, one per host so that two members never overwrite each
/// other's: `{frozenUntil, maintenance}`. `getClusterParameter` does not list them.
pub const HOLD_PREFIX: &str = "topologyHold.";

/// What holds a member back from being designated primary (018 FR-007).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Hold {
    /// Cluster milliseconds until which it is frozen (`replSetFreeze`, and the stepped-down
    /// primary for its `stepDownSecs`); 0 when it is not.
    pub frozen_until_ms: u64,
    /// The depth of its maintenance mode (`replSetMaintenance`): above 0 it is `RECOVERING`.
    pub maintenance: i32,
    /// How many times it was stored: the `topologyVersion` counters grow with it, so the
    /// waiting `hello`s see a member enter or leave maintenance mode.
    pub version: i64,
}

impl Hold {
    /// The stored document.
    pub fn to_document(self) -> Document {
        Document::new()
            .with("frozenUntil", i64::try_from(self.frozen_until_ms).unwrap_or(i64::MAX))
            .with("maintenance", self.maintenance)
            .with("version", self.version)
    }

    /// The hold stored as `bytes`; anything unreadable holds nothing.
    pub fn from_bytes(bytes: &[u8]) -> Hold {
        let Ok(raw) = RawDoc::from_bytes(bytes) else { return Hold::default() };
        let d = Document::from(raw);
        let frozen_until_ms = match d.get("frozenUntil") {
            Some(Value::Int64(n)) => u64::try_from(*n).unwrap_or(0),
            _ => 0,
        };
        let maintenance = match d.get("maintenance") {
            Some(Value::Int32(n)) => *n,
            _ => 0,
        };
        let version = match d.get("version") {
            Some(Value::Int64(n)) => *n,
            _ => 0,
        };
        Hold { frozen_until_ms, maintenance, version }
    }

    /// Whether it keeps the member from being designated at cluster time `now_ms`.
    pub fn holds_back(self, now_ms: u64) -> bool {
        self.frozen_until_ms > now_ms || self.maintenance > 0
    }
}

/// The parameter of `host`'s hold.
pub fn hold_name(host: &str) -> String {
    format!("{HOLD_PREFIX}{host}")
}

/// The holds among cluster parameters `params`, by host.
pub fn holds_of<'a>(params: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> Vec<(String, Hold)> {
    params
        .into_iter()
        .filter_map(|(k, v)| Some((k.strip_prefix(HOLD_PREFIX)?.to_owned(), Hold::from_bytes(v))))
        .collect()
}

/// The hosts in maintenance mode among `holds`.
pub fn recovering(holds: &[(String, Hold)]) -> Vec<&str> {
    holds.iter().filter(|(_, h)| h.maintenance > 0).map(|(host, _)| host.as_str()).collect()
}

/// The stored holds.
pub fn holds<B: Backend + ?Sized>(backend: &mut B) -> Result<Vec<(String, Hold)>, CommandError> {
    let params = backend.cluster_parameters()?;
    Ok(holds_of(params.iter().map(|(k, v)| (k.as_str(), v.as_slice()))))
}

/// Stores `host`'s hold.
pub fn set_hold<B: Backend + ?Sized>(
    backend: &mut B,
    host: &str,
    hold: Hold,
) -> Result<(), CommandError> {
    let hold = Hold { version: hold.version.saturating_add(1), ..hold };
    backend.set_cluster_parameter(&hold_name(host), hold.to_document().to_bytes()?)
}

/// The stored presentation (the router presentation by default).
pub fn stored<B: Backend + ?Sized>(backend: &mut B) -> Result<Presentation, CommandError> {
    let params = backend.cluster_parameters()?;
    match params.get(TOPOLOGY_PRESENTATION) {
        Some(bytes) => Presentation::from_document(&Document::from(RawDoc::from_bytes(bytes)?)),
        None => Ok(Presentation::default()),
    }
}

/// The presentation's term: it only grows (contract `oplog-format.md`).
pub fn term<B: Backend + ?Sized>(backend: &mut B) -> Result<i64, CommandError> {
    Ok(stored(backend)?.term)
}

fn text(d: &Document, f: &str) -> String {
    match d.get(f) {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

/// The hosts of the cluster's nodes, in `config.shards` order.
pub fn hosts<B: Backend + ?Sized>(backend: &mut B) -> Result<Vec<String>, CommandError> {
    let shards = backend.config_documents(super::config_db::SHARDS)?;
    Ok(shards.iter().map(|d| text(d, "host")).filter(|h| !h.is_empty()).collect())
}

/// The cluster's identifier (`config.version`), which is the `replicaSetId`.
fn cluster_id<B: Backend + ?Sized>(backend: &mut B) -> Result<[u8; 12], CommandError> {
    let version = backend.config_documents("version")?;
    Ok(match version.first().and_then(|d| d.get("clusterId")) {
        Some(Value::ObjectId(id)) => *id,
        _ => [0; 12],
    })
}

/// The replica set and its `replicaSetId`, in the replica set presentation only.
pub fn replica_set<B: Backend + ?Sized>(
    backend: &mut B,
) -> Result<Option<(ReplicaSet, [u8; 12])>, CommandError> {
    let p = stored(backend)?;
    if p.mode != PresentationMode::ReplicaSet {
        return Ok(None);
    }
    let p = p.with_voting(&backend.non_voting_hosts()?);
    let hosts = hosts(backend)?;
    let rs = p.replica_set(&hosts).map_err(|e| bad(format!("{e:?}")))?;
    let holds = holds(backend)?;
    let rs = rs.with_recovering(&recovering(&holds));
    Ok(Some((rs, cluster_id(backend)?)))
}

/// The value without `setClusterParameter`: the router presentation.
pub fn default_value() -> Document {
    Presentation::default().to_document()
}

/// The request `{mode, setName, primary}` of `setClusterParameter`, checked field by field.
pub fn parse(v: &Document) -> Result<Document, (crate::error::Code, String)> {
    let mut out = Document::new();
    for (k, x) in v.iter() {
        match (k, x) {
            (MODE, Value::String(m)) if PresentationMode::from_name(m).is_some() => {}
            (MODE, Value::String(m)) => {
                return Err((BAD_VALUE, format!("unknown topologyPresentation mode '{m}'")));
            }
            (SET_NAME | PRIMARY, Value::String(_)) => {}
            (REPLICA_SET_PORT, Value::Int32(_) | Value::Int64(_)) => {
                let n = match x {
                    Value::Int32(n) => i64::from(*n),
                    Value::Int64(n) => *n,
                    _ => 0,
                };
                if u16::try_from(n).is_err() {
                    let why = format!("replicaSetPort must be between 0 and 65535, not {n}");
                    return Err((BAD_VALUE, why));
                }
            }
            (REPLICA_SET_PORT, other) => {
                let e =
                    crate::types::wrong_type(&format!("ClusterServerParameter.{k}"), other, "int");
                return Err((e.code, e.errmsg));
            }
            (MODE | SET_NAME | PRIMARY, other) => {
                let e = crate::types::wrong_type(
                    &format!("ClusterServerParameter.{k}"),
                    other,
                    "string",
                );
                return Err((e.code, e.errmsg));
            }
            _ => {
                let why = format!("BSON field 'ClusterServerParameter.{k}' is an unknown field.");
                return Err((crate::error::IDL_UNKNOWN_FIELD, why));
            }
        }
        out.push(k, x.clone());
    }
    if out.get(MODE).is_none() {
        let why = "BSON field 'ClusterServerParameter.mode' is missing but a required field";
        return Err((crate::error::IDL_FAILED_TO_PARSE, why.to_owned()));
    }
    Ok(out)
}

/// The presentation `request` (already [`parse`]d) leaves after `before`, over the cluster's
/// nodes `hosts`: a change of mode, name or primary is a new designation, with a new term and
/// `setVersion` (contract `topology-modes.md`); without `primary` the replica set designates the
/// live electable member with the highest priority.
pub fn next(
    before: &Presentation,
    request: &Document,
    hosts: &[String],
) -> Result<Presentation, CommandError> {
    let mode = match request.get(MODE) {
        Some(Value::String(m)) => PresentationMode::from_name(m).unwrap_or_default(),
        _ => before.mode,
    };
    let set_name = match request.get(SET_NAME) {
        Some(Value::String(s)) => s.clone(),
        _ => before.set_name.clone(),
    };
    let primary = match request.get(PRIMARY) {
        Some(Value::String(p)) => Some(p.clone()),
        _ => None,
    };
    let mut p = Presentation {
        mode,
        set_name,
        primary: None,
        set_version: before.set_version.saturating_add(1),
        term: before.term.saturating_add(1),
        members: before.members.clone(),
        election: before.election.clone(),
        previous: before.previous.clone(),
        replica_set_port: match request.get(REPLICA_SET_PORT) {
            Some(v) => port_of(Some(v)),
            None => before.replica_set_port,
        },
    };
    if p.replica_set_port.is_some() && p.set_name.is_empty() {
        return Err(bad("replicaSetPort needs a setName"));
    }
    if mode != PresentationMode::ReplicaSet {
        return Ok(p);
    }
    if p.set_name.is_empty() {
        return Err(bad("the replica set presentation needs a setName"));
    }
    let rs = p.replica_set(hosts).map_err(|e| bad(format!("{e:?}")))?;
    let designated = match &primary {
        Some(host) => rs.designate(host).map_err(|e| bad(format!("{e:?}")))?,
        None => rs.reassign(&|_| true).unwrap_or(rs),
    };
    p.primary = designated.primary().map(str::to_owned);
    Ok(p)
}
