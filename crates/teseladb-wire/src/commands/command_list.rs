//! The commands of `listCommands` with the fields each one has (006 FR-033). Measured on
//! 04-11-2026: the commands the reference router 9.0.4 lists as it lists them; `applyOps`,
//! `autoCompact`, `shardingState` and the `replSet*` commands, which the reference router does not
//! have, as a reference replica set member 9.0.4 lists them, and `logApplicationMessage` as the
//! enterprise reference server 9.0.4 does; `configureFailPoint` as the reference router 9.0.4 with
//! `enableTestCommands` lists it. The API key commands are TeselaDB's own (019 FR-016). In byte
//! order of their names, as the reference router lists them; the dispatch answers each of them and
//! no other (test `list_commands_names_what_the_dispatch_takes`).

/// One command of `listCommands`.
pub(super) struct CommandInfo {
    pub name: &'static str,
    pub help: &'static str,
    pub requires_auth: bool,
    pub requires_authz_checks: bool,
    pub secondary_ok: bool,
    pub admin_only: bool,
    /// `secondaryOverrideOk: true`, which only some commands have.
    pub secondary_override_ok: bool,
    /// `apiVersions: ["1"]`; every `deprecatedApiVersions` is empty.
    pub api_v1: bool,
}

/// `[requiresAuth, requiresAuthzChecks, secondaryOk, adminOnly, secondaryOverrideOk, apiVersions 1]`.
const fn c(name: &'static str, help: &'static str, f: [bool; 6]) -> CommandInfo {
    let [
        requires_auth,
        requires_authz_checks,
        secondary_ok,
        admin_only,
        secondary_override_ok,
        api_v1,
    ] = f;
    CommandInfo {
        name,
        help,
        requires_auth,
        requires_authz_checks,
        secondary_ok,
        admin_only,
        secondary_override_ok,
        api_v1,
    }
}

/// Whether command `name` is in API Version 1 (`apiVersions: ["1"]` in `listCommands`).
pub(crate) fn in_api_v1(name: &str) -> bool {
    COMMANDS.iter().any(|c| c.name == name && c.api_v1)
}

const T: bool = true;
const F: bool = false;

pub(super) const COMMANDS: [CommandInfo; 174] = [
    c("_mergeAuthzCollections", "no help defined", [T, T, F, T, F, F]),
    c(
        "abortMoveCollection",
        "Abort an in-progress move collection operation for this collection.",
        [T, T, F, T, F, F],
    ),
    c(
        "abortReshardCollection",
        "Abort any in-progress resharding operations for this collection.",
        [T, T, F, T, F, F],
    ),
    c(
        "abortRewriteCollection",
        "Abort an in-progress rewrite collection operation for this collection.",
        [T, T, F, T, F, F],
    ),
    c("abortTransaction", "Aborts a transaction", [T, T, T, T, F, T]),
    c(
        "abortUnshardCollection",
        "Abort an in-progress unshard collection operation for this collection.",
        [T, T, F, T, F, F],
    ),
    c("addShard", "add a new shard to the system", [T, T, T, T, F, F]),
    c("addShardToZone", "Adds a shard to zone.", [T, T, T, T, F, F]),
    c("aggregate", teseladb_names::HELP_AGGREGATE, [T, T, T, F, F, T]),
    c(
        "analyzeShardKey",
        "Returns metrics for evaluating a shard key for a collection.",
        [T, T, F, T, F, F],
    ),
    c("appendOplogNote", "Performs a no-op entry on the oplog on each shard", [T, T, F, T, F, F]),
    c(
        "applyOps",
        "internal command to apply oplog entries\n{ applyOps : [ ] }",
        [T, T, F, F, F, F],
    ),
    // TeselaDB's own (025 FR-066): a new archive key of the cluster for the objects from now on.
    c(
        super::maintenance::ARCHIVE_ROTATE_KEY,
        "rotate the cluster's archive key: new archived objects are sealed with a new key",
        [T, T, F, T, F, F],
    ),
    c("authenticate", "no help defined", [F, F, T, F, F, T]),
    c(
        "autoCompact",
        "enable auto compaction for a database\nwarning: compact operation has blocking behaviour and is slow, enabling auto compact will allow compact to run on any collection at any time. You can cancel by disabling auto compact.\n{ autoCompact : <bool>, [freeSpaceTargetMB:<int64_t>], [runOnce:<bool>] }\n  freeSpaceTargetMB - minimum amount of space recoverable for compaction to proceed\n  runOnce - executes compaction on the database only once\n",
        [T, T, T, T, F, F],
    ),
    c(
        "balancerCollectionStatus",
        "command to check whether the chunks of a given collection are in a quiesced state or there are any which need to be moved because of (1) draining shards, (2) zone violation or (3) imbalance between shards",
        [T, T, F, T, F, F],
    ),
    c("balancerStart", "Starts or stops the sharding balancer.", [T, T, F, T, F, F]),
    c("balancerStatus", "Starts or stops the sharding balancer.", [T, T, F, T, F, F]),
    c("balancerStop", "Starts or stops the sharding balancer.", [T, T, F, T, F, F]),
    c("buildInfo", "no help defined", [T, F, T, F, F, F]),
    c("bulkWrite", "command to apply inserts, updates and deletes in bulk", [T, T, F, T, F, T]),
    c("checkMetadataConsistency", "no help defined", [T, T, F, F, F, F]),
    c("cleanupStructuredEncryptionData", "no help defined", [T, T, F, F, F, F]),
    c(
        "clearJumboFlag",
        "clears the jumbo flag of the chunk that contains the key\n   { clearJumboFlag : 'alleyinsider.blog.posts' , find : { ts : 1 } }\n",
        [T, T, T, T, F, F],
    ),
    c("collMod", "no help defined", [T, T, F, F, F, T]),
    c("collStats", "no help defined", [T, T, T, F, F, F]),
    c(
        "commitReshardCollection",
        "Allow a resharding operation in progress to commit as soon as possible. This may mean a longer critical interval during which writes are blocked.",
        [T, T, F, T, F, F],
    ),
    c("commitShardRemoval", "remove a shard from the system.", [T, T, F, T, F, F]),
    c("commitTransaction", "Commits a transaction", [T, T, T, T, F, T]),
    c("compact", "no help defined", [T, T, T, F, F, F]),
    c("compactStructuredEncryptionData", "no help defined", [T, T, F, F, F, F]),
    c(
        "configureCollectionBalancing",
        "command to check whether the chunks of a given collection are in a quiesced state or there are any which need to be moved because of (1) draining shards, (2) zone violation or (3) imbalance between shards",
        [T, T, F, T, F, F],
    ),
    c("configureFailPoint", "modifies the settings of a fail point", [F, F, T, T, F, F]),
    c(
        "configureQueryAnalyzer",
        "Starts or stops collecting metrics about read and write queries against collection.",
        [T, T, F, T, F, F],
    ),
    c(
        "connPoolStats",
        "stats about connections between servers in a replica set or sharded cluster.",
        [T, T, T, F, F, F],
    ),
    c("connectionStatus", "no help defined", [F, F, T, F, F, F]),
    c("convertToCapped", "no help defined", [T, T, F, F, F, F]),
    c("count", "no help defined", [T, T, T, F, F, T]),
    c("create", "no help defined", [T, T, F, F, F, T]),
    c(
        "createApiKey",
        "create a key of the HTTP API for a user; the answer shows the key once",
        [T, T, F, T, F, F],
    ),
    c("createIndexes", "no help defined", [T, T, F, F, F, T]),
    c("createRole", "no help defined", [T, T, F, F, F, F]),
    c("createSearchIndexes", teseladb_names::HELP_CREATE_SEARCH_INDEXES, [T, T, F, F, F, F]),
    c("createUser", "no help defined", [T, T, F, F, F, F]),
    c("currentOp", "no help defined", [T, T, T, T, F, F]),
    c("dataSize", "no help defined", [T, T, T, F, F, F]),
    c("dbStats", "no help defined", [T, T, T, F, F, F]),
    c("delete", "delete documents", [T, T, F, F, F, T]),
    c(
        "distinct",
        "{ distinct : 'collection name' , key : 'a.b' , query : {} }",
        [T, T, T, F, F, F],
    ),
    c("drop", "no help defined", [T, T, T, F, F, T]),
    c("dropAllRolesFromDatabase", "no help defined", [T, T, F, F, F, F]),
    c("dropAllUsersFromDatabase", "no help defined", [T, T, F, F, F, F]),
    c("dropConnections", "Drop egress connections to specified host and port", [T, T, T, T, F, F]),
    c("dropDatabase", "no help defined", [T, T, T, F, F, T]),
    c(
        "dropEmbeddingModel",
        "retire a loaded embedding model that no search index pins, with its weights",
        [T, T, F, T, F, F],
    ),
    c("dropIndexes", "no help defined", [T, T, F, F, F, T]),
    c("dropRole", "no help defined", [T, T, F, F, F, F]),
    c("dropSearchIndex", teseladb_names::HELP_DROP_SEARCH_INDEX, [T, T, F, F, F, F]),
    c("dropUser", "no help defined", [T, T, F, F, F, F]),
    c("enableSharding", "Create a database with the provided options.", [T, T, F, T, F, F]),
    c("endSessions", "end a set of logical sessions", [T, F, T, F, F, T]),
    c("explain", "explain database reads and writes", [T, T, F, F, T, T]),
    c("find", "query for documents", [T, T, F, F, T, T]),
    c("findAndModify", "no help defined", [T, T, T, F, F, T]),
    c(
        "flushRouterConfig",
        "Flushes the cached routing information for a single collection, entire database (and its collections) or all databases, which would cause full reload from the config server on the next access.\nUsage:\n{flushRouterConfig: 1} flushes all databases\n{flushRouterConfig: 'db'} flushes only the given database (and its collections)\n{flushRouterconfig: 'db.coll'} flushes only the given collection",
        [T, T, T, T, F, F],
    ),
    c("fsync", "invoke fsync on all shards belonging to the cluster", [T, T, T, T, F, F]),
    c(
        "fsyncUnlock",
        "invoke fsync unlock on all shards belonging to the cluster",
        [T, T, T, T, F, F],
    ),
    c("getClusterParameter", teseladb_names::HELP_GET_CLUSTER_PARAMETER, [T, T, T, T, F, F]),
    c("getCmdLineOpts", "no help defined", [T, T, T, T, F, F]),
    c(
        "getDefaultRWConcern",
        "Gets the default read or write concern for a cluster",
        [T, T, F, T, F, F],
    ),
    c("getDiagnosticData", "get latest diagnostic data collection snapshot", [T, T, T, T, F, F]),
    c(
        "getEmbeddingProvider",
        "show the embedding providers of the tenant, without their keys",
        [T, T, T, T, F, F],
    ),
    c("getLog", "{ getLog : '*' }  OR { getLog : 'global' }", [T, T, T, T, F, F]),
    c("getMore", "retrieve more documents for a cursor id", [T, T, T, F, F, T]),
    c("getParameter", teseladb_names::HELP_GET_PARAMETER, [T, T, T, T, F, F]),
    c("getShardMap", "lists the set of shards known to this instance", [T, T, T, T, F, F]),
    c(
        "getShardVersion",
        " example: { getShardVersion : 'alleyinsider.foo'  } ",
        [T, T, T, T, F, F],
    ),
    c("grantPrivilegesToRole", "no help defined", [T, T, F, F, F, F]),
    c("grantRolesToRole", "no help defined", [T, T, F, F, F, F]),
    c("grantRolesToUser", "no help defined", [T, T, F, F, F, F]),
    c(
        "hello",
        "Status information for clients negotiating a connection with this server",
        [F, T, T, F, F, T],
    ),
    c("hostInfo", "no help defined", [T, T, T, F, F, F]),
    c("insert", "insert documents", [T, T, F, F, F, T]),
    c("invalidateUserCache", "no help defined", [T, T, T, T, F, F]),
    c(
        "isMaster",
        "Status information for clients negotiating a connection with this server",
        [F, T, T, F, F, F],
    ),
    c("isdbgrid", "no help defined", [T, T, T, F, F, F]),
    c(
        "killAllSessions",
        "kill all logical sessions, for a user, and their operations",
        [T, T, T, F, F, F],
    ),
    c("killAllSessionsByPattern", "kill logical sessions by pattern", [T, T, T, F, F, F]),
    c("killCursors", "Kill a list of cursor ids", [T, F, T, F, F, T]),
    c("killOp", "no help defined", [T, T, T, T, F, F]),
    c("killSessions", "kill a logical session and its operations", [T, F, T, F, F, F]),
    c(
        "listApiKeys",
        "list the keys of the HTTP API of a user, without the keys",
        [T, T, T, T, F, F],
    ),
    c("listCollections", "no help defined", [T, T, T, F, F, T]),
    c("listCommands", "get a list of all db commands", [F, F, T, F, F, F]),
    c("listDatabases", "no help defined", [T, T, T, T, F, T]),
    c(
        "listEmbeddingModels",
        "list the embedding models with their state, the nodes without a copy and the loads in progress",
        [T, T, T, T, F, F],
    ),
    c("listIndexes", "no help defined", [T, T, T, F, F, T]),
    c("listSearchIndexes", teseladb_names::HELP_LIST_SEARCH_INDEXES, [T, T, F, F, F, F]),
    c("listShards", "list all shards of the system", [T, T, T, T, F, F]),
    c(
        "loadEmbeddingModel",
        "load a portion of a model file of an embedding model; the answer says where the next one starts",
        [T, T, F, T, F, F],
    ),
    c("lockInfo", "no help defined", [T, T, T, T, F, F]),
    c("logApplicationMessage", "no help defined", [T, T, T, F, F, F]),
    c("logRotate", "no help defined", [T, T, T, T, F, F]),
    c("mapReduce", teseladb_names::HELP_MAP_REDUCE, [T, T, T, F, F, F]),
    c(
        "mergeAllChunksOnShard",
        "Merge all contiguous chunks on a specific shard\nusage: {mergeAllChunksOnShard: <ns>, shard: <shard>}",
        [T, T, F, T, F, F],
    ),
    c(
        "mergeChunks",
        "Merge Chunks command\nusage: { mergeChunks : <ns>, bounds : [ <min key>, <max key> ] }",
        [T, T, F, T, F, F],
    ),
    c(
        "moveChunk",
        "Example: move chunk that contains the doc {num : 7} to shard001\n  { movechunk : 'test.foo' , find : { num : 7 } , to : 'shard0001' }\nExample: move chunk with lower bound 0 and upper bound 10 to shard001\n  { movechunk : 'test.foo' , bounds : [ { num : 0 } , { num : 10 } ]  , to : 'shard001' }\n",
        [T, T, T, T, F, F],
    ),
    c(
        "moveCollection",
        "Move an unsharded collection from source shard to destination shard.",
        [T, T, F, T, F, F],
    ),
    c(
        "movePrimary",
        "Reassigns the primary shard holding all un-sharded collections in the database",
        [T, T, F, T, F, F],
    ),
    c(
        "moveRange",
        "Example: move range starting from {num : 7} to shard001 (max bound automatically chosen)\n  { moveRange : 'test.foo' , min : { num : 7 } , to : 'shard0001' }\nExample: move range with lower bound 0 and upper bound 10 to shard001\n  { moveRange : 'test.foo' , min : { num : 0 } , max: { num : 10 }  , to : 'shard001' }\n",
        [T, T, F, T, F, F],
    ),
    c(
        "ping",
        "a way to check that the server is alive. responds immediately even if server is in a db lock.",
        [F, F, T, F, F, T],
    ),
    c(
        "planCacheClear",
        "Drops one or all plan cache entries for a collection.",
        [T, T, F, F, T, F],
    ),
    c("profile", teseladb_names::HELP_PROFILE, [T, T, T, F, F, F]),
    c(
        "refineCollectionShardKey",
        "Adds a suffix to the shard key of an existing collection ('refines the shard key').",
        [T, T, F, T, F, F],
    ),
    c("refreshSessions", "renew a set of logical sessions", [T, F, T, F, F, T]),
    c(
        "removeQuerySettings",
        "Removes the query settings for the query shape of a given query.",
        [T, T, F, T, F, F],
    ),
    c("removeShard", "[deprecated] remove a shard from the system.", [T, T, F, T, F, F]),
    c("removeShardFromZone", "removes a shard from the zone", [T, T, T, T, F, F]),
    c("renameCollection", "no help defined", [T, T, F, T, F, T]),
    c(
        "replSetAbortPrimaryCatchUp",
        "{ CmdReplSetAbortPrimaryCatchUp : 1 }\nAbort primary catch-up mode; immediately finish the transition to primary without fetching any further unreplicated writes from any other online nodes",
        [T, T, T, T, F, F],
    ),
    c("replSetFreeze", teseladb_names::HELP_REPL_SET_FREEZE, [T, T, T, T, F, F]),
    c("replSetGetConfig", teseladb_names::HELP_REPL_SET_GET_CONFIG, [T, T, T, T, F, F]),
    c("replSetGetStatus", teseladb_names::HELP_REPL_SET_GET_STATUS, [T, T, T, T, F, F]),
    c("replSetInitiate", teseladb_names::HELP_REPL_SET_INITIATE, [T, T, T, T, F, F]),
    c(
        "replSetMaintenance",
        "{ replSetMaintenance : bool }\nEnable or disable maintenance mode.",
        [T, T, T, T, F, F],
    ),
    c("replSetReconfig", teseladb_names::HELP_REPL_SET_RECONFIG, [T, T, T, T, F, F]),
    c(
        "replSetResizeOplog",
        "Resize oplog using size (in MBs) and optionally, retention (in terms of hours)",
        [T, T, T, T, F, F],
    ),
    c("replSetStepDown", teseladb_names::HELP_REPL_SET_STEP_DOWN, [T, T, T, T, F, F]),
    c(
        "replSetSyncFrom",
        "{ replSetSyncFrom : \"host:port\" }\nChange who this member is syncing from. Note: This will interrupt and restart an in-progress initial sync.",
        [T, T, T, T, F, F],
    ),
    c(
        "resetPlacementHistory",
        "Invoke adminCommand({resetPlacementHistory: 1}) to reset the log of namespace placement changes. Meant to be used only under the guidance of tech support.",
        [T, T, F, T, F, F],
    ),
    c(
        "reshardCollection",
        "Reshard an already sharded collection on a new shard key.",
        [T, T, F, T, F, F],
    ),
    c("revokeApiKey", "revoke a key of the HTTP API", [T, T, F, T, F, F]),
    c("revokePrivilegesFromRole", "no help defined", [T, T, F, F, F, F]),
    c("revokeRolesFromRole", "no help defined", [T, T, F, F, F, F]),
    c("revokeRolesFromUser", "no help defined", [T, T, F, F, F, F]),
    c(
        "rewriteCollection",
        "Rewrite a sharded collection on its existing shard key.",
        [T, T, F, T, F, F],
    ),
    c("rolesInfo", "no help defined", [T, T, F, F, T, F]),
    c("rotateCertificates", "Rotate certificates for new SSL connections", [T, T, T, T, F, F]),
    c(
        "saslContinue",
        "Subsequent steps in a SASL authentication conversation.",
        [F, F, T, F, F, T],
    ),
    c("saslStart", "First step in a SASL authentication conversation.", [F, F, T, F, F, T]),
    c(
        teseladb_names::SEARCH_INDEX_RECALL,
        teseladb_names::HELP_SEARCH_INDEX_RECALL,
        [T, T, T, F, F, F],
    ),
    c(
        "serverStatus",
        "returns lots of administrative server statistics. Optionally set {..., all: 1} to retrieve all server status sections.",
        [T, T, T, F, F, F],
    ),
    c("setAllowMigrations", "no help defined", [T, T, F, T, F, F]),
    c("setClusterParameter", "Set a cluster wide parameter on every node", [T, T, F, T, F, F]),
    c(
        "setDefaultRWConcern",
        "Sets the default read or write concern for a cluster",
        [T, T, F, T, F, F],
    ),
    c(
        "setEmbeddingProvider",
        "set, change or clear an embedding provider of the tenant",
        [T, T, F, T, F, F],
    ),
    c(
        "setFeatureCompatibilityVersion",
        teseladb_names::HELP_SET_FEATURE_COMPATIBILITY_VERSION,
        [T, T, F, T, F, F],
    ),
    c("setParameter", teseladb_names::HELP_SET_PARAMETER, [T, T, T, T, F, F]),
    c(
        "setQuerySettings",
        "Sets the query settings for the query shape of a given query.",
        [T, T, F, T, F, F],
    ),
    c("setUserWriteBlockMode", "Set whether user write blocking is enabled", [T, T, F, F, F, F]),
    c("shardCollection", "Shard a collection. Requires key. Optional unique.", [T, T, T, T, F, F]),
    c(
        "shardDrainingStatus",
        "get the draining status of a shard from the system.",
        [T, T, F, T, F, F],
    ),
    c("shardingState", "no help defined", [T, T, T, T, F, F]),
    c("shutdown", teseladb_names::HELP_SHUTDOWN, [T, T, T, T, F, F]),
    c(
        "split",
        " example: - split the shard that contains give key\n   { split : 'alleyinsider.blog.posts' , find : { ts : 1 } }\n example: - split the shard that contains the key with this as the middle\n   { split : 'alleyinsider.blog.posts' , middle : { ts : 1 } }\n NOTE: this does not move the chunks, it just creates a logical separation.",
        [T, T, T, T, F, F],
    ),
    c("splitVector", "no help defined", [T, T, T, F, F, F]),
    // TeselaDB's own (025 FR-037): a statement of the native SQL, answered as a cursor.
    c(
        super::sql::SQL,
        "run a statement of SQL and answer its rows as a cursor",
        [T, T, T, F, F, F],
    ),
    // TeselaDB's own (025 FR-019): the SQL schema of collections.
    c(
        super::sql_schema::SQL_GENERATE_SCHEMA,
        "sample the SQL schema of namespaces, and keep it with setSchemas",
        [T, T, F, T, F, F],
    ),
    c(super::sql_schema::SQL_GET_SCHEMA, "read the SQL schema of a collection", [T, T, T, F, F, F]),
    c(
        super::sql_schema::SQL_SET_SCHEMA,
        "declare the SQL schema of a collection, or take it away",
        [T, T, F, F, F, F],
    ),
    c("startSession", "start a logical session", [T, F, T, F, F, F]),
    c("startShardDraining", "start draining a shard from the system.", [T, T, F, T, F, F]),
    c("stopShardDraining", "stop draining a shard from the system.", [T, T, F, T, F, F]),
    c(
        "transitionToDedicatedConfigServer",
        "Transition to dedicated config server.",
        [T, T, F, T, F, F],
    ),
    c("unshardCollection", "Unshard a sharded collection.", [T, T, F, T, F, F]),
    c(
        "untrackUnshardedCollection",
        "Internal command, which is exposed for emergency use only. Safely unregisters from the sharding catalog a tracked unsharded collection. Requires the collection to be placed on its primary shard to succeed.",
        [T, T, F, T, F, F],
    ),
    c("update", "update documents", [T, T, F, F, F, T]),
    c("updateRole", "no help defined", [T, T, F, F, F, F]),
    c("updateSearchIndex", teseladb_names::HELP_UPDATE_SEARCH_INDEX, [T, T, F, F, F, F]),
    c("updateUser", "no help defined", [T, T, F, F, F, F]),
    c(
        "updateZoneKeyRange",
        "Assigns/removes a range of a sharded collection to a zone.",
        [T, T, T, T, F, F],
    ),
    c("usersInfo", "no help defined", [T, T, F, F, T, F]),
    c("validate", "no help defined", [T, T, T, F, F, F]),
    c("whatsmyuri", "{whatsmyuri:1}", [T, T, T, F, F, F]),
];
