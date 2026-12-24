//! The literals that clients send or receive as they are and that cannot change without breaking them: mechanism
//! names, headers, analyzer names, options, fields and the texts of errors and help (D-170). The rest of the workspace
//! names them through these constants, and test data through [`expand`].
#![forbid(unsafe_code)]

pub mod rel;
pub mod sql_wire_types;

/// The name a router presents itself by: process name, presentation mode and `config` collection.
pub const ROUTER: &str = "mongos";

/// A server parameter that `explain` lists in `serverParameters`.
pub const PARAM_PROHIBIT_BLOCKING_MERGE_ON_ROUTER: &str =
    "internalQueryProhibitBlockingMergeOnMongoS";

/// The SASL mechanism of X.509 authentication.
pub const SASL_X509: &str = "MONGODB-X509";

/// The SASL mechanism of AWS IAM authentication.
pub const SASL_AWS: &str = "MONGODB-AWS";

/// The SASL mechanism of OIDC authentication.
pub const SASL_OIDC: &str = "MONGODB-OIDC";

/// The header of the server nonce in the signed STS request of AWS authentication.
pub const AWS_HEADER_SERVER_NONCE: &str = "X-MongoDB-Server-Nonce";

/// The header of the GS2 channel binding flag in the signed STS request.
pub const AWS_HEADER_CHANNEL_BINDING: &str = "X-MongoDB-GS2-CB-Flag";

/// [`AWS_HEADER_SERVER_NONCE`] as it appears in `SignedHeaders`.
pub const AWS_SIGNED_SERVER_NONCE: &str = "x-mongodb-server-nonce";

/// [`AWS_HEADER_CHANNEL_BINDING`] as it appears in `SignedHeaders`.
pub const AWS_SIGNED_CHANNEL_BINDING: &str = "x-mongodb-gs2-cb-flag";

/// The prefix of the built-in search analyzers.
pub const ANALYZER_PREFIX: &str = "lucene.";

/// The default search analyzer.
pub const ANALYZER_STANDARD: &str = "lucene.standard";

/// A built-in search analyzer.
pub const ANALYZER_SIMPLE: &str = "lucene.simple";

/// A built-in search analyzer.
pub const ANALYZER_WHITESPACE: &str = "lucene.whitespace";

/// A built-in search analyzer.
pub const ANALYZER_KEYWORD: &str = "lucene.keyword";

/// A built-in search analyzer.
pub const ANALYZER_MORFOLOGIK: &str = "lucene.morfologik";

/// A built-in search analyzer.
pub const ANALYZER_ENGLISH: &str = "lucene.english";

/// A built-in search analyzer.
pub const ANALYZER_SPANISH: &str = "lucene.spanish";

/// A built-in search analyzer.
pub const ANALYZER_CJK: &str = "lucene.cjk";

/// A prefix that custom analyzer names cannot take.
pub const ANALYZER_RESERVED_PREFIX: &str = "mongodb.";

/// The class `explain` names for the automaton of an autocomplete query.
pub const AUTOMATON_CLASS: &str = "org.apache.lucene.util.automaton.Automaton";

/// The storage engine section of options, configuration and statistics.
pub const STORAGE_ENGINE: &str = "wiredTiger";

/// The command line option of the default block compressor.
pub const OPTION_BLOCK_COMPRESSOR: &str = "wiredTigerCollectionBlockCompressor";

/// The configuration key of the default block compressor.
pub const CONFIG_BLOCK_COMPRESSOR: &str = "storage.wiredTiger.collectionConfig.blockCompressor";

/// The field of the version in a router's document of the `config` database.
pub const FIELD_ROUTER_VERSION: &str = "mongoVersion";

/// The field a router adds to the commands it sends to a shard.
pub const FIELD_FROM_ROUTER: &str = "fromMongos";

/// The `auditSchema` of the native audit format, and the realm of the SCRAM-SHA-1 password digest.
pub const AUDIT_SCHEMA_NATIVE: &str = "mongo";

/// The error of an unknown `auditSchema`.
pub const AUDIT_SCHEMA_ERROR: &str = "auditSchema must be one of 'mongo' or 'OCSF'";

/// The product name of the OCSF audit records.
pub const OCSF_PRODUCT: &str = "MongoDB Server";

/// The name of the MCP tool that reads the server log.
pub const MCP_TOOL_LOGS: &str = "mongodb-logs";

/// The URI of the MCP debug resource.
pub const MCP_RESOURCE_DEBUG: &str = "debug://mongodb";

/// The name of the MCP debug resource.
pub const MCP_RESOURCE_DEBUG_NAME: &str = "debug-mongodb";

/// The stage `explain` shows for `$search`.
pub const STAGE_INTERNAL_SEARCH_REMOTE: &str = "$_internalSearchMongotRemote";

/// The stage that reorders the documents it receives by the score of a rerank model (026 FR-086).
pub const STAGE_RERANK: &str = "$rerank";

/// The field of [`STAGE_RERANK`] with how many of its documents it scores.
pub const RERANK_NUM_DOCS: &str = "numDocsToRerank";

/// What `explain` with `executionStats` adds to [`STAGE_RERANK`]: its model, the documents it scored and the
/// milliseconds it took (026 FR-086).
pub const RERANK_EXPLAIN: &str = "rerank";

/// The error of a search stage without a search index service.
pub const ERR_SEARCH_NOT_CONFIGURED: &str = "Using $search and $vectorSearch aggregation stages requires additional configuration. Please connect to Atlas or an AtlasCLI local deployment to enable.For more information on how to connect, see https://dochub.mongodb.org/core/atlas-cli-deploy-local-reqs.";

/// The error of a near query where sorting is not allowed.
pub const ERR_NEAR_NOT_ALLOWED: &str = "$geoNear, $near, and $nearSphere are not allowed in this context, as these operators require sorting geospatial data. If you do not need sort, consider using $geoWithin instead. Check out https://dochub.mongodb.org/core/near-sort-operation and https://dochub.mongodb.org/core/nearSphere-sort-operationfor more details.";

/// The prefix of the `desc` of an index build in `currentOp`.
pub const INDEX_BUILD_DESC_PREFIX: &str = "IndexBuildsCoordinatorMongod-";

/// The GeoJSON CRS of polygons with strict winding.
pub const GEO_CRS_STRICT_WINDING: &str = "urn:x-mongodb:crs:strictwinding:EPSG:4326";

/// The start of the error of a JavaScript value that has no BSON type; the property name follows.
pub const JS_ELEMENT_ERROR: &str = "unable to convert JavaScript property to mongo element {name}";

/// The error of `replSetGetStatus` on a router.
pub const ERR_REPLSET_STATUS_THROUGH_ROUTER: &str =
    "replSetGetStatus is not supported through mongos";

/// The error of `splitVector` across databases.
pub const ERR_SPLIT_VECTOR_ACROSS_DBS: &str =
    "Performing splitVector across dbs isn't supported via mongos";

/// The error of the `local` database on a router.
pub const ERR_LOCAL_THROUGH_ROUTER: &str = "Can't use 'local' database through mongos";

/// The start of the error of a search on an incompatible view.
pub const ERR_SEARCH_VIEW_INCOMPATIBLE: &str =
    "Cannot perform a search operation as the view definition is incompatible with Atlas Search: ";

/// The error of a snapshot timestamp in a causally consistent session.
pub const ERR_SNAPSHOT_TIMESTAMP_IN_CAUSAL_SESSION: &str = "Specifying a timestamp for readConcern snapshot in a causally consistent session is not allowed. See https://docs.mongodb.com/manual/core/read-isolation-consistency-recency/#causal-consistency";

/// The error of `count` in a transaction.
pub const ERR_COUNT_IN_TRANSACTION: &str = "Cannot run 'count' in a multi-document transaction. Please see http://dochub.mongodb.org/core/transaction-count for a recommended alternative.";

/// The error of `isTimeseriesNamespace` on a router.
pub const ERR_IS_TIMESERIES_NAMESPACE_ON_ROUTER: &str =
    "the 'isTimeseriesNamespace' parameter cannot be used on mongos";

/// The documentation link of the errors of the versioned API.
pub const DOC_VERSIONED_API: &str = "https://dochub.mongodb.org/core/manual-versioned-api";

/// The documentation link of the error of a removed opcode.
pub const DOC_LEGACY_OPCODES: &str = "https://dochub.mongodb.org/core/legacy-opcode-removal";

/// The documentation link of the errors of `fsync`.
pub const DOC_FSYNC: &str = "http://dochub.mongodb.org/core/fsynccommand";

/// The default Kerberos service name of the server principal.
pub const KERBEROS_SERVICE: &str = "mongodb";

/// The `listCommands` help of `aggregate`.
pub const HELP_AGGREGATE: &str = "Runs the sharded aggregation command. See http://dochub.mongodb.org/core/aggregation for more details.";

/// The `listCommands` help of `createSearchIndexes`.
pub const HELP_CREATE_SEARCH_INDEXES: &str =
    "Command to create a search index. Only supported with Atlas.";

/// The `listCommands` help of `dropSearchIndex`.
pub const HELP_DROP_SEARCH_INDEX: &str =
    "Command to drop a search index. Only supported with Atlas.";

/// The `listCommands` help of `getClusterParameter`.
pub const HELP_GET_CLUSTER_PARAMETER: &str =
    "Refresh and get cached cluster server parameter value from mongos.";

/// The `listCommands` help of `getParameter`.
pub const HELP_GET_PARAMETER: &str = "get administrative option(s)\nexample:\n{ getParameter:1, notablescan:1 }\npass a document as the value for getParameter to request options\nexample:\n{ getParameter:{showDetails: true}, notablescan:1}\nsupported:\n  AbortExpiredTransactionsSessionCheckoutTimeout\n  CachePressureAbortCheckoutTimeoutMilliseconds\n  CachePressureAbortSessionKillLimitPerBatch\n  KeysRotationIntervalSec\n  KillSessionsMaxConcurrency\n  KillSessionsPerHostTimeoutMS\n  ShardingTaskExecutorPoolHostTimeoutMS\n  ShardingTaskExecutorPoolMaxConnecting\n  ShardingTaskExecutorPoolMaxQueueDepth\n  ShardingTaskExecutorPoolMaxSize\n  ShardingTaskExecutorPoolMaxSizeForConfigServers\n  ShardingTaskExecutorPoolMinSize\n  ShardingTaskExecutorPoolMinSizeForConfigServers\n  ShardingTaskExecutorPoolRefreshRequirementMS\n  ShardingTaskExecutorPoolRefreshTimeoutMS\n  ShardingTaskExecutorPoolReplicaSetMatching\n  TransactionRecordMinimumLifetimeMinutes\n  abortStreamingHelloWithSmallTimeout\n  acceptApiVersion2\n  activeFaultDurationSecs\n  allowDirectSystemBucketsAccess\n  allowDiskUseByDefault\n  allowDocumentsGreaterThanMaxUserSize\n  allowEmptyOplogBatchesToPropagateCommitPoint\n  allowMigrationsToDropRecipientPITHistory\n  allowMultipleArbiters\n  allowRolesFromX509Certificates\n  allowUnsafeUntimestampedWrites\n  analyzeShardKeyCharacteristicsDefaultSampleSize\n  analyzeShardKeyMonotonicityCorrelationCoefficientThreshold\n  analyzeShardKeyNumMostCommonValues\n  analyzeShardKeyNumRanges\n  analyzeShardKeyNumSamplesPerRange\n  analyzeShardKeySplitPointExpirationSecs\n  authSchemaVersion\n  authenticationMechanisms\n  authorizationManagerCacheSize\n  automationServiceDescriptor\n  awsEC2InstanceMetadataUrl\n  awsECSInstanceMetadataUrl\n  backtraceLogFile\n  batchUserMultiDeletes\n  batchedDeletesTargetBatchDocs\n  batchedDeletesTargetBatchTimeMS\n  batchedDeletesTargetStagedDocBytes\n  bgSyncOplogFetcherBatchSize\n  bsonMaxExpandedMemUsage\n  bsonTestValidationVersion\n  buildInfoAuthMode\n  bulkWriteMaxRepliesSize\n  bypassRankFusionFCVGate\n  cachePressureEvictionStallDetectionWindowSeconds\n  cachePressureEvictionStallThresholdProportion\n  cachePressureExponentiallyDecayingMovingAverageAlphaValue\n  capMemoryConsumptionForPreAuthBuffers\n  catalogCacheCollectionMaxEntries\n  catalogCacheDatabaseMaxEntries\n  changeCollectionExpiredDocumentsRemoverJobSleepSeconds\n  changeStreamPreImagesSamplePointsPerUUID\n  changeStreamsEmitFromMigrate\n  changeSyncSourceThresholdMillis\n  chunkMigrationConcurrency\n  chunkMigrationFetcherMaxBufferedSizeBytesPerThread\n  chunkMigrationWaitForReclaimedPreparedTxnsMaxWaitMS\n  clearCollectionShardingRuntimesOnRecovery\n  clientCursorMonitorFrequencySecs\n  clientMetadataUpdateDocumentMaxByteLength\n  clientMetadataUpdateLogPerConnectionThrottlingSecs\n  clientMetadataUpdateLogRatePerSec\n  clientSourceAuthenticationRestrictionMode\n  clusterAuthMode\n  clusterIpSourceAllowlist\n  clusterServerParameterRefreshIntervalSecs\n  collectionBulkLoaderBatchSizeInBytes\n  collectionClonerBatchSize\n  collectionClonerUsesExhaust\n  collectionSamplingLogIntervalSeconds\n  collectionValidateOptions\n  configReplicasProbedByHealthMonitoring\n  connPoolMaxConnsPerHost\n  connPoolMaxInUseConnsPerHost\n  connectTimeoutMs\n  cursorTimeoutMillis\n  dbCheckMaxConsecutiveIdenticalIndexKeysPerSnapshot\n  dbCheckMaxInternalRetries\n  dbCheckMaxTotalIndexKeysPerSnapshot\n  dbCheckSecondaryBatchMaxTimeMs\n  defaultClientBaseBackoffMillis\n  defaultClientMaxBackoffMillis\n  defaultClientMaxRetryAttempts\n  defaultConfigCommandTimeoutMS\n  defaultFindReplicaSetHostTimeoutMS\n  defaultStartupFCV\n  delinquentAcquisitionIntervalMillis\n  diagnosticDataCollectionDirectoryPath\n  diagnosticDataCollectionDirectorySizeMB\n  diagnosticDataCollectionDiscardLargeSamples\n  diagnosticDataCollectionEnableLatencyHistograms\n  diagnosticDataCollectionEnableLockContentionMetrics\n  diagnosticDataCollectionEnabled\n  diagnosticDataCollectionFileSizeMB\n  diagnosticDataCollectionMaxThreads\n  diagnosticDataCollectionMetadataCaptureFrequency\n  diagnosticDataCollectionMinThreads\n  diagnosticDataCollectionPeriodMillis\n  diagnosticDataCollectionSampleTimeoutMillis\n  diagnosticDataCollectionSamplesPerChunk\n  diagnosticDataCollectionSamplesPerInterimUpdate\n  diagnosticDataCollectionVerboseTCMalloc\n  directConnectionChecksWithSingleShard\n  disableExpiredChangeCollectionRemover\n  disableExpiredPreImagesRemover\n  disableLogicalSessionCacheRefresh\n  disableNonSSLConnectionLogging\n  disableNonTLSConnectionLogging\n  disableReplicationUsageOfPriorityPort\n  disableResumableRangeDeleter\n  disableSplitHorizonIPCheck\n  disableTransitionFromLastLTSToLastContinuousWithUserData\n  disabledSecureAllocatorDomains\n  durableRecoveryForCollectionCatalogEntryChance\n  egressResponseRateLimiterBurstCapacitySecs\n  egressResponseRateLimiterEnabled\n  egressResponseRateLimiterMaxQueueDepth\n  egressResponseRateLimiterRatePerSec\n  enableAccessToUserRoles\n  enableAutoCompaction\n  enableBackgroundCleanupOfShardCatalog\n  enableCompoundWildcardIndexLog\n  enableComputeMode\n  enableDefaultWriteConcernUpdatesForInitiate\n  enableDetailedConnectionHealthMetricLogLines\n  enableDiagnosticLogging\n  enableDirectShardDDLOperations\n  enableExternalScripting\n  enableFinerGrainedCatalogCacheRefresh\n  enableFlowControl\n  enableIncomparableShardVersionRouterBounce\n  enableIndexBuildCommitQuorum\n  enableInternalAuthzFallback\n  enableLocalhostAuthBypass\n  enableMaxKeyDetection\n  enableOverrideClusterChainingSetting\n  enableQueryKilledByRangeDeletionLog\n  enableReconfigRollbackCommittedWritesCheck\n  enableSearchMeta\n  enableTestCommands\n  enableTimeoutOfInactiveSessionCursors\n  enforceUserClusterSeparation\n  executionControlApplicationDeprioritizationExemptions\n  executionControlBackgroundTasksDeprioritization\n  executionControlConcurrencyAdjustmentAlgorithm\n  executionControlConcurrentReadLowPriorityTransactions\n  executionControlConcurrentReadTransactions\n  executionControlConcurrentWriteLowPriorityTransactions\n  executionControlConcurrentWriteTransactions\n  executionControlDeprioritizationGate\n  executionControlHeuristicDeprioritization\n  executionControlHeuristicNumAdmissionsDeprioritizeThreshold\n  executionControlReadLowPriorityMaxQueueDepth\n  executionControlReadMaxQueueDepth\n  executionControlWriteLowPriorityMaxQueueDepth\n  executionControlWriteMaxQueueDepth\n  expiredChangeStreamPreImageRemovalJobSleepSecs\n  externalClientBaseBackoffMS\n  externalPipeDir\n  fassertOnLockTimeoutForStepUpDown\n  featureCompatibilityVersion\n  featureFlag2dsphereIndexVersion4\n  featureFlagAccuratePercentiles\n  featureFlagAddTransactionRuntimeContextAsAGenericArgument\n  featureFlagAggMongosToRouter\n  featureFlagAggOutTimeseries\n  featureFlagAllBinariesSupportRawDataOperations\n  featureFlagAllMongodsAreSharded\n  featureFlagAllowAdditionalParticipants\n  featureFlagAllowMergeOnNullishValues\n  featureFlagAllowUserFacingQuerySettings\n  featureFlagAlwaysCreateConfigTransactionsPartialIndexOnStepUp\n  featureFlagAssignUUIDToShard\n  featureFlagAuthoritativeShardsCRUD\n  featureFlagAuthoritativeShardsDDL\n  featureFlagAutoCompact\n  featureFlagBalancerWindowDOW\n  featureFlagBanEncryptionOptionsInCollectionCreation\n  featureFlagBatchedContainerWrites\n  featureFlagBinDataConvert\n  featureFlagBinDataConvertNumeric\n  featureFlagBlender\n  featureFlagBlockDirectSystemBucketsAccess\n  featureFlagBlockReplicaSetWrites\n  featureFlagBulkWriteCommand\n  featureFlagCMKRotation\n  featureFlagChangeStreamOptimizedUpdateLookup\n  featureFlagChangeStreamPreciseShardTargeting\n  featureFlagChangeStreamReaderV2\n  featureFlagCheckInvalidDatabaseInGlobalCatalog\n  featureFlagCheckRangeDeletionsWithMissingShardKeyIndex\n  featureFlagCheckVersioningCorrectness\n  featureFlagClusterFsyncLock\n  featureFlagClusterWideToaster\n  featureFlagClusteredCollectionOplogApplyFastPath\n  featureFlagClusteredConfigTransactions\n  featureFlagCollStatsMetricsFiltering\n  featureFlagCompactOptions\n  featureFlagConcurrencyInChunkMigration\n  featureFlagConfigDebugDumpSupported\n  featureFlagConstraintValidationLevel\n  featureFlagContainerWrites\n  featureFlagContinuousInternodeValidationPerDocument\n  featureFlagContinuousInternodeValidationPerDocumentDurability\n  featureFlagConvertBinDataVectors\n  featureFlagConvertObjectToBinData\n  featureFlagCostBasedRanker\n  featureFlagCreateDatabaseDDLCoordinator\n  featureFlagCreateSupportsStorageTierOptions\n  featureFlagCreateViewlessTimeseriesCollections\n  featureFlagCurrentDate\n  featureFlagCursorBasedTop\n  featureFlagDSCLinearizableReadConcern\n  featureFlagDatabaseDualCatalogCache\n  featureFlagDedicatedPortForPriorityOperations\n  featureFlagDisableTransactionUpdateCoalescing\n  featureFlagDisallowFindAndModifyImageCollection\n  featureFlagDistinguishMetadataInconsistencyFromConflictingOperation\n  featureFlagDropIndexesDDLCoordinator\n  featureFlagDualCatalogCache\n  featureFlagESEKeystoreV2\n  featureFlagEgressGrpcForSearch\n  featureFlagElegantStepDownForDisagg\n  featureFlagEnableReplicasetTransitionToCSRS\n  featureFlagEnableTestingAggregateRewriteRules\n  featureFlagEndOfTransactionChangeEvent\n  featureFlagErrorAndLogValidationAction\n  featureFlagExecutionControlRemoteSpecification\n  featureFlagExposeArrayIndexInMapFilterReduce\n  featureFlagExposeClientIpInAuditLogs\n  featureFlagExpressionMemoryTracking\n  featureFlagExtendedAutoSpilling\n  featureFlagExtensionStubParsers\n  featureFlagExtensionsAPI\n  featureFlagExtensionsApiSignatureValidation\n  featureFlagExtensionsInsideHybridSearch\n  featureFlagExtensionsOptimizations\n  featureFlagExternalClientOnRouter\n  featureFlagExtractFieldPathsSbeStage\n  featureFlagFixedBucketingCatalog\n  featureFlagFixedBucketingOptimizations\n  featureFlagFork\n  featureFlagFryer\n  featureFlagGRPC\n  featureFlagGaplessFTDC\n  featureFlagGetExecutorDeferredEngineChoice\n  featureFlagHashedShardKeyIndexOptionalUponShardingCollection\n  featureFlagImprovedDepsAnalysis\n  featureFlagInDevelopmentForTest\n  featureFlagIncludeDeltaHeaderForPhylog\n  featureFlagIncludeMetricsObjectOption\n  featureFlagIngressRateLimiting\n  featureFlagIntentRegistration\n  featureFlagInternalWritesAreReplicatedTransactionally\n  featureFlagKEKPushMode\n  featureFlagKillOpErrorCodeOverride\n  featureFlagLargeBatchedOperations\n  featureFlagListIndexesAlwaysIncludesSimpleCollation\n  featureFlagLogicalSizeTracking\n  featureFlagLookupEncryptionSchemasFLE\n  featureFlagLookupWithPipelinesInSbe\n  featureFlagMandatoryAuthzChecks\n  featureFlagMarkTimeseriesEventsInOplog\n  featureFlagMaxKeyDetection\n  featureFlagMaxKeyOrphanGuard\n  featureFlagMergeStageInsertWithUpdateBackup\n  featureFlagMetricsFiltering\n  featureFlagMongodProxyProtocolSupport\n  featureFlagMongotIndexedViews\n  featureFlagMoveCollection\n  featureFlagMqlJsEngineGap\n  featureFlagMultiPlanLimiter\n  featureFlagOperationFCVOnly\n  featureFlagOplogVisibility\n  featureFlagOriginalQueryShapeHash\n  featureFlagOtelMetrics\n  featureFlagOtelTraceSampling\n  featureFlagPQSBackfill\n  featureFlagParallelCollectionValidation\n  featureFlagPathArrayness\n  featureFlagPauseMigrationsDuringMultiUpdatesAvailable\n  featureFlagPerformDeepCopyOfCollections\n  featureFlagPersistRecipientPlacementInfoInMigrationRecoveryDoc\n  featureFlagPersistentStats\n  featureFlagPqsMaxTimeMS\n  featureFlagPqsQueryKnobs\n  featureFlagPreparedTransactionsPreciseCheckpoints\n  featureFlagPreventDirectShardDDLsDuringPromotion\n  featureFlagPrimaryDrivenIndexBuilds\n  featureFlagQEPrefixSuffixSearch\n  featureFlagQESubstringSearch\n  featureFlagQETextSearchPreview\n  featureFlagQueryMemoryTracking\n  featureFlagQueryStats\n  featureFlagQueryStatsCBRMetrics\n  featureFlagQueryStatsCountDistinct\n  featureFlagQueryStatsDelete\n  featureFlagQueryStatsForInternalClients\n  featureFlagQueryStatsInsert\n  featureFlagQueryStatsMetricsSubsections\n  featureFlagQueryStatsUpdateCommand\n  featureFlagRankFusionBasic\n  featureFlagRankFusionFull\n  featureFlagRateLimitIngressConnectionEstablishment\n  featureFlagRawDataCrudOperations\n  featureFlagRearchitectUserAcquisition\n  featureFlagRecordDelinquentMetrics\n  featureFlagRecordIdsReplicated\n  featureFlagReduceMajorityWriteLatency\n  featureFlagRelaxedMode\n  featureFlagReleaseForTest\n  featureFlagRemoveLegacyTimeseriesBucketingParametersHaveChanged\n  featureFlagReplSetGetStatusMetricsFiltering\n  featureFlagReplicateLocalCatalogIdentifiers\n  featureFlagReplicateMultikeynessInTransactions\n  featureFlagReplicateOFCVInOplog\n  featureFlagReplicatedFastCount\n  featureFlagReplicationUsageOfPriorityPort\n  featureFlagRequireTenantID\n  featureFlagReshardingAbortUnpreparedTransactionsUponPreparingToBlockWrites\n  featureFlagReshardingCloneNoRefresh\n  featureFlagReshardingForTimeseries\n  featureFlagReshardingInitNoRefresh\n  featureFlagReshardingNoRefreshApplyingAndBlockingWrites\n  featureFlagReshardingNumSamplesPerChunk\n  featureFlagReshardingRegistry\n  featureFlagReshardingRemainingTimeEstimateBasedOnMovingAverage\n  featureFlagReshardingSkipBuildingIndexesIfApplicable\n  featureFlagReshardingSkipCloningAndApplyingIfApplicable\n  featureFlagReshardingSkipCloningIfApplicable\n  featureFlagReshardingStoreOplogFetcherProgress\n  featureFlagReshardingVerification\n  featureFlagResumablePrimaryDrivenIndexBuilds\n  featureFlagSbeAccumulators\n  featureFlagSbeBlockHashAgg\n  featureFlagSbeEqLookupUnwindDynamicIndexedLoopJoin\n  featureFlagSbeEqLookupUnwindHashJoin\n  featureFlagSbeEqLookupUnwindIndexedLoopJoin\n  featureFlagSbeEqLookupUnwindLocalCollscan\n  featureFlagSbeEqLookupUnwindLocalComplexDataAccessPlans\n  featureFlagSbeEqLookupUnwindLocalIxscanFetch\n  featureFlagSbeEqLookupUnwindNestedLoopJoin\n  featureFlagSbeFull\n  featureFlagSbeNonLeadingMatch\n  featureFlagSbeTransformStages\n  featureFlagSbeUpgradeBinaryTrees\n  featureFlagSearchBatchSizeTuning\n  featureFlagSearchExplainExecutionStats\n  featureFlagSearchExtension\n  featureFlagSearchHybridScoringFull\n  featureFlagSearchInSbe\n  featureFlagSearchOptimizedIdLookup\n  featureFlagSecondaryIndexChecksInDbCheck\n  featureFlagSecurityToken\n  featureFlagSerializeForTest\n  featureFlagServerStatusMetricsFiltering\n  featureFlagSetFcvDryRunMode\n  featureFlagShardFilteringDistinctScan\n  featureFlagShardedAggregationCatalogCacheGossiping\n  featureFlagSizeBasedOplogTruncationForDisagg\n  featureFlagSnapshotFCVInDDLCoordinators\n  featureFlagSpoon\n  featureFlagStreams\n  featureFlagStrictExpireAfterSecondsTypeChecking\n  featureFlagStrictlyEnforceOperationFCVOnlyFCVGatedFeatureFlags\n  featureFlagSymmetricFCV\n  featureFlagTLSConnectionHandoff\n  featureFlagTargetedMirrorReads\n  featureFlagTerminateSecondaryReadsUponRangeDeletion\n  featureFlagTestIFR\n  featureFlagTestNonIFR\n  featureFlagTimeSeriesInSbe\n  featureFlagTimeseriesDeletesSupport\n  featureFlagTimeseriesUpdatesSupport\n  featureFlagToaster\n  featureFlagTopNBottomNExpressions\n  featureFlagTracing\n  featureFlagTransitionToCatalogShard\n  featureFlagUUIDExpression\n  featureFlagUnifiedWriteExecutor\n  featureFlagUniqueShardIdentifiers\n  featureFlagUnshardCollection\n  featureFlagUpdateDocumentShardKeyUsingTransactionApi\n  featureFlagUpgradingToDowngrading\n  featureFlagUseInternalAuthzInsteadOfLDAP\n  featureFlagUseReplicatedTruncatesForDeletions\n  featureFlagUseTopologyChangeCoordinators\n  featureFlagVectorSearchExtension\n  featureFlagVectorSimilarityExpressions\n  fileBasedInitialSyncExtendCursorTimeoutMS\n  fileBasedInitialSyncMaxCyclesWithoutProgress\n  fileBasedInitialSyncMaxLagSec\n  findChunksOnConfigTimeoutMS\n  findShardsOnConfigTimeoutMS\n  flowControlDecayConstant\n  flowControlFudgeFactor\n  flowControlMaxSamples\n  flowControlMinTicketsPerSecond\n  flowControlPollIntervalMs\n  flowControlRateLimiterBurstCapacitySecs\n  flowControlRateLimiterMaxQueueDepth\n  flowControlSamplePeriod\n  flowControlScaleMinTicketsByLocksPerOp\n  flowControlTargetLagSeconds\n  flowControlThresholdLagPercentage\n  flowControlTicketAdderConstant\n  flowControlTicketMultiplierConstant\n  flowControlUseRateLimiter\n  flowControlWarnThresholdSeconds\n  forceUnconditionalInvalidateCollectionMetadata\n  globalConnPoolIdleTimeoutMinutes\n  grpcKeepAliveTimeMs\n  grpcKeepAliveTimeoutMs\n  healthMonitoringIntensities\n  healthMonitoringIntervals\n  heapProfilingEnabled\n  heapProfilingMaxObjects\n  heapProfilingSampleIntervalBytes\n  heartBeatFrequencyMs\n  honorSystemUmask\n  httpVerboseLogging\n  indexBuildMinAvailableDiskSpaceMB\n  indexBuildSpillingMinAvailableDiskSpaceBytes\n  indexMaxNumGeneratedKeysPerDocument\n  ingressAdmissionControlEnabled\n  ingressAdmissionControllerMaxQueueDepth\n  ingressAdmissionControllerTicketPoolSize\n  ingressConnectionEstablishmentBurstCapacitySecs\n  ingressConnectionEstablishmentMaxQueueDepth\n  ingressConnectionEstablishmentRateLimiterBypass\n  ingressConnectionEstablishmentRateLimiterEnabled\n  ingressConnectionEstablishmentRatePerSec\n  ingressRequestAdmissionBurstCapacitySecs\n  ingressRequestAdmissionMaxQueueDepth\n  ingressRequestAdmissionRatePerSec\n  ingressRequestRateLimiterAllowRetries\n  ingressRequestRateLimiterApplicationExemptions\n  ingressRequestRateLimiterEnabled\n  ingressRequestRateLimiterExemptions\n  initialSyncIndexBuildMemoryMaxMB\n  initialSyncIndexBuildMemoryMinMB\n  initialSyncIndexBuildMemoryPercentage\n  initialSyncMethod\n  initialSyncOplogBuffer\n  initialSyncOplogBufferPeekCacheSize\n  initialSyncOplogFetcherBatchSize\n  initialSyncSourceReadPreference\n  initialSyncTransientErrorRetryPeriodSeconds\n  internalChangeStreamRespectsReadPreference\n  internalChangeStreamUpdateLookupMaxBatchSize\n  internalChangeStreamUpdateLookupMaxInputBytes\n  internalChangeStreamUpdateLookupMaxOutputBytes\n  internalChangeStreamUseTenantIdForTesting\n  internalCountScanStageMaxMemoryBytes\n  internalDocumentSourceBucketAutoMaxMemoryBytes\n  internalDocumentSourceCursorBatchSizeBytes\n  internalDocumentSourceCursorInitialBatchSize\n  internalDocumentSourceDensifyMaxMemoryBytes\n  internalDocumentSourceGraphLookupMaxMemoryBytes\n  internalDocumentSourceGroupMaxMemoryBytes\n  internalDocumentSourceLookupCacheSizeBytes\n  internalDocumentSourceSetWindowFieldsMaxMemoryBytes\n  internalEnableDependencyGraphValidation\n  internalEnableJoinEnumerationHJOrderPruning\n  internalEnableJoinOptimization\n  internalEnableJoinOptimizationUseIndexUniqueness\n  internalEnableJoinPlanCache\n  internalEnablePathArrayness\n  internalEnablePipelineOptimizationAdditionalTestingRules\n  internalGeoNearQuery2DMaxCoveringCells\n  internalGeoPredicateQuery2DMaxCoveringCells\n  internalGraphLookupStageIntermediateDocumentMaxSizeBytes\n  internalIndexBuildBulkLoadYieldIterations\n  internalIndexScanStageMaxMemoryBytes\n  internalInferSingleTablePredicates\n  internalInsertMaxBatchSize\n  internalJoinEnumerateCollScanPlans\n  internalJoinMethod\n  internalJoinOptimizationSamplingCEMethod\n  internalJoinPlanSamplingSize\n  internalJoinPlanTreeShape\n  internalJoinReorderMode\n  internalLookupStageIntermediateDocumentMaxSizeBytes\n  internalMaxAllPlansEnumerationSubsetLevel\n  internalMaxEdgesInJoinGraph\n  internalMaxGroupAccumulatorsInSbe\n  internalMaxNodesInJoinGraph\n  internalMaxNumberNodesConsideredForImplicitEdges\n  internalMaxSubPipelineViewDepth\n  internalMeasureQueryExecutionTimeInNanoseconds\n  internalMergeSortStageMaxMemoryBytes\n  internalMinAllPlansEnumerationSubsetLevel\n  internalNearStageMaxMemoryBytes\n  internalOperationResponseMaxMS\n  internalOrStageMaxMemoryBytes\n  internalPartialFilterExpressionMaxDepth\n  internalPipelineLengthLimit\n  internalProfilingMaxAbandonedWritesPerSecondPerDb\n  internalProhibitShardOperationRetry\n  internalQueryAggMulticastMaxConcurrency\n  internalQueryAggMulticastTimeoutMS\n  internalQueryAllowForcedPlanByHash\n  internalQueryAlwaysMergeOnPrimaryShard\n  internalQueryAppendIdToSetWindowFieldsSort\n  internalQueryAutoParameterizationMaxParameterCount\n  internalQueryBitTestPositionsLogThreshold\n  internalQueryCBRCEMode\n  internalQueryCacheDisableInactiveEntries\n  internalQueryCacheEvictionRatio\n  internalQueryCacheMaxEntriesPerCollection\n  internalQueryCacheMaxSizeBytesBeforeStripDebugInfo\n  internalQueryCacheSize\n  internalQueryCacheWorksGrowthCoefficient\n  internalQueryCheckRegexMatchUTF8Boundary\n  internalQueryCollectOptimizerMetrics\n  internalQueryCollectionMaxDataSizeBytesToChooseHashJoin\n  internalQueryCollectionMaxNoOfDocumentsToChooseHashJoin\n  internalQueryCollectionMaxStorageSizeBytesToChooseHashJoin\n  internalQueryConcurrentMultiPlanningThreshold\n  internalQueryDefaultDOP\n  internalQueryDesugarWhereToFunction\n  internalQueryDisableExchange\n  internalQueryDisableExclusionProjectionFastPath\n  internalQueryDisableLookupExecutionUsingHashJoin\n  internalQueryDisablePlanCache\n  internalQueryDisableSingleFieldExpressExecutor\n  internalQueryDoNotOpenContainedOrsInSimplifier\n  internalQueryDocumentSourceWriterBatchExtraReservedBytes\n  internalQueryEnableAggressiveSpillsInGroup\n  internalQueryEnableBooleanExpressionsSimplifier\n  internalQueryEnableCSTParser\n  internalQueryEnablePlanShapeAnalysis\n  internalQueryEnableWriteConflictBackoffWithoutTicket\n  internalQueryEnumerationMaxIntersectPerAnd\n  internalQueryEnumerationMaxOrSolutions\n  internalQueryEnumerationPreferLockstepOrEnumeration\n  internalQueryExecYieldIterations\n  internalQueryExecYieldPeriodMS\n  internalQueryExplainJoinCostComponents\n  internalQueryExplainSizeThresholdBytes\n  internalQueryExpressionInterruptIterations\n  internalQueryExpressionInterruptPeriodMS\n  internalQueryExtraPredicateForReversedIn\n  internalQueryFLEAlwaysUseEncryptedCollScanMode\n  internalQueryFLERewriteMemoryLimit\n  internalQueryFacetBufferSizeBytes\n  internalQueryFacetMaxOutputDocSizeBytes\n  internalQueryFindCommandBatchSize\n  internalQueryForceIntersectionPlans\n  internalQueryFrameworkControl\n  internalQueryGetMoreMaxCursorPinRetryAttempts\n  internalQueryGlobalProfilingFilter\n  internalQueryGlobalProfilingLockDeadlineMs\n  internalQueryIgnoreUnknownJSONSchemaKeywords\n  internalQueryJavaScriptFnTimeoutMillis\n  internalQueryJavaScriptHeapSizeLimitMB\n  internalQueryLegacyDottedPathNullSemantics\n  internalQueryMaxAddToSetBytes\n  internalQueryMaxAllowedDensifyDocs\n  internalQueryMaxBitTestIntermediatePositions\n  internalQueryMaxBlockingSortMemoryUsageBytes\n  internalQueryMaxConcatArraysBytes\n  internalQueryMaxConcurrentMultiPlanJobsPerCacheKey\n  internalQueryMaxDocValidationErrorConsideredValues\n  internalQueryMaxJsEmitBytes\n  internalQueryMaxMapReduceExpressionBytes\n  internalQueryMaxMemoryIntensiveExpressions\n  internalQueryMaxMemoryUsageBytesPerOperation\n  internalQueryMaxNumPrimeImplicants\n  internalQueryMaxPercentileAccumulatorBytes\n  internalQueryMaxPipelineRewrites\n  internalQueryMaxPushBytes\n  internalQueryMaxRangeBytes\n  internalQueryMaxScansToExplode\n  internalQueryMaxSetUnionBytes\n  internalQueryMaxSingleExpressionMemoryUsageBytes\n  internalQueryMaxSizeFactorToSimplify\n  internalQueryMaxSpoolDiskUsageBytes\n  internalQueryMaxSpoolMemoryUsageBytes\n  internalQueryMaxWriteToCurOpMemoryUsageBytes\n  internalQueryMaxWriteToServerStatusMemoryUsageBytes\n  internalQueryMaximumNumberOfMintermsInSimplifier\n  internalQueryMaximumNumberOfUniquePredicatesToSimplify\n  internalQueryMergeMaxInsertErrorRate\n  internalQueryMergeMinInsertAttempts\n  internalQueryMinRequiredImprovementRatioForCostBasedRankerChoice\n  internalQueryMixedPlanRankingStrategy\n  internalQueryNumChunksForChunkBasedSampling\n  internalQueryNumWorksPerPlanForMPEstimation\n  internalQueryPercentileExprSelectToSortThreshold\n  internalQueryPermitMatchSwappingForComplexRenames\n  internalQueryPlanEvaluationCollFraction\n  internalQueryPlanEvaluationMaxResults\n  internalQueryPlanEvaluationWorks\n  internalQueryPlanOrChildrenIndependently\n  internalQueryPlanRanker\n  internalQueryPlanTieBreakingWithIndexHeuristics\n  internalQueryPlanTotalEvaluationCollFraction\n  internalQueryPlannerEnableHashIntersection\n  internalQueryPlannerEnableIndexIntersection\n  internalQueryPlannerEnableIndexPruning\n  internalQueryPlannerEnableSortIndexIntersection\n  internalQueryPlannerGenerateCoveredWholeIndexScans\n  internalQueryPlannerIgnoreIndexWithCollationForRegex\n  internalQueryPlannerMaxIndexedSolutions\n  internalQueryPlannerPushdownFilterToIxscanForSort\n  internalQueryPlannerUseMultiplannerForSingleSolutions\n  internalQueryProhibitBlockingMergeOnMongoS\n  internalQueryProhibitMergingOnMongoS\n  internalQueryRegexHeapLimitKB\n  internalQueryRegexMatchLimit\n  internalQueryReuseCursorForExpressPathUpdates\n  internalQueryS2GeoCoarsestLevel\n  internalQueryS2GeoFinestLevel\n  internalQueryS2GeoMaxCells\n  internalQuerySBEPlanEvaluationMaxMemoryBytes\n  internalQuerySamplingBySequentialScan\n  internalQuerySamplingByStrides\n  internalQuerySamplingCEMethod\n  internalQuerySettingsBackfillDelaySeconds\n  internalQuerySettingsBackfillMemoryLimitBytes\n  internalQuerySettingsDisableBackfill\n  internalQuerySlotBasedExecutionDisableGroupPushdown\n  internalQuerySlotBasedExecutionDisableLookupPushdown\n  internalQuerySlotBasedExecutionDisableLookupUnwindPushdown\n  internalQuerySlotBasedExecutionDisableTimeSeriesPushdown\n  internalQuerySlotBasedExecutionHashAggApproxMemoryUseInBytesBeforeSpill\n  internalQuerySlotBasedExecutionHashAggIncreasedSpilling\n  internalQuerySlotBasedExecutionHashAggMemoryCheckPerAdvanceAtLeast\n  internalQuerySlotBasedExecutionHashAggMemoryCheckPerAdvanceAtMost\n  internalQuerySlotBasedExecutionHashAggMemoryUseCheckMargin\n  internalQuerySlotBasedExecutionHashJoinApproxMemoryUseInBytesBeforeSpill\n  internalQuerySlotBasedExecutionHashLookupApproxMemoryUseInBytesBeforeSpill\n  internalQuerySlotBasedExecutionMaxStaticIndexScanIntervals\n  internalQuerySlotBasedExecutionWindowBufferMemorySamplingAtLeast\n  internalQuerySlotBasedExecutionWindowStateMemorySamplingAtLeast\n  internalQuerySpillingMaxWaitTimeout\n  internalQuerySpillingMinAvailableDiskSpaceBytes\n  internalQueryStatsCacheSize\n  internalQueryStatsErrorsAreCommandFatal\n  internalQueryStatsRateLimit\n  internalQueryStatsSampleRate\n  internalQueryStatsWriteCmdSampleRate\n  internalQueryTdigestDelta\n  internalQueryTopNAccumulatorBytes\n  internalQueryTransformHoistMaximumPaths\n  internalQueryTransformHoistPolicy\n  internalQueryWriteConflictBackoffMaxReleaseTicketCycles\n  internalQueryWriteConflictRetryLimitMax\n  internalQueryWriteConflictRetryLimitMin\n  internalQueryWriteConflictRetryLimitWaitersThreshold\n  internalRandomJoinOrderSeed\n  internalReduceAccumulatedValueDepthCheckInterval\n  internalRoaringBitmapsBatchSize\n  internalRoaringBitmapsMinimalDensity\n  internalRoaringBitmapsThreshold\n  internalSamplingSizeOverride\n  internalSearchIdLookupMaxBatchSize\n  internalSearchIdLookupMaxInputBytes\n  internalSearchIdLookupMaxOutputBytes\n  internalSlotBasedExecutionAndHashStageMaxMemoryBytes\n  internalSlotBasedExecutionMergeJoinStageMaxMemoryBytes\n  internalSlotBasedExecutionUniqueStageMaxMemoryBytes\n  internalTextOrStageMaxMemoryBytes\n  internalUpdateStageMaxMemoryBytes\n  internalValidateFeaturesAsMaster\n  internalValidateFeaturesAsPrimary\n  javascriptProtection\n  joinIngressSessionsOnShutdown\n  journalCommitInterval\n  jsHeapLimitMB\n  jsUseLegacyMemoryTracking\n  loadBalancerPort\n  loadRoutingTableOnStartup\n  localLogicalSessionTimeoutMinutes\n  localThresholdMs\n  lockCodeSegmentsInMemory\n  logComponentVerbosity\n  logLevel\n  logicalSessionCacheJobTimeoutEnabled\n  logicalSessionRefreshMillis\n  maxAcceptableLogicalClockDriftSecs\n  maxBSONDepth\n  maxCatchUpPercentageBeforeBlockingWrites\n  maxEstimatedScanBytes\n  maxEstimatedScanBytesDryRun\n  maxIncomingConnectionsOverride\n  maxIndexBuildDrainBatchSize\n  maxIndexBuildDrainMemoryUsageMegabytes\n  maxIndexBuildMemoryUsageMegabytes\n  maxIteratorsMemoryUsagePercentage\n  maxKeyOrphanScanThrottleMillis\n  maxLogSizeKB\n  maxNumActiveUserIndexBuilds\n  maxNumStaleVersionRetries\n  maxNumSyncSourceChangesPerHour\n  maxNumberOfBatchedOperationsInSingleOplogEntry\n  maxNumberOfInsertsBatchInsertsForRenameAcrossDatabases\n  maxOplogTruncationPointsAfterStartup\n  maxOplogTruncationPointsDuringStartup\n  maxRoundsWithoutProgressParameter\n  maxSessions\n  maxShardMetadataDiskRecoveryAttempts\n  maxShardStaleMetadataRetryAttempts\n  maxSizeOfBatchedInsertsForRenameAcrossDatabasesBytes\n  maxSizeOfBatchedOperationsInSingleOplogEntryBytes\n  maxSyncSourceLagSecs\n  maxTimeMSForHedgedReads\n  maxTimeMsLocalBufferTimeMillis\n  maxValidateMBperSec\n  maxValidateMemoryUsageMB\n  messageSizeErrorRateSec\n  metadataRefreshInTransactionMaxWaitBehindCritSecMS\n  metadataRefreshInTransactionMaxWaitMS\n  migrateCloneInsertionBatchDelayMS\n  migrateCloneInsertionBatchSize\n  migrationLockAcquisitionMaxWaitMS\n  migrationRecipientPITHistoryToPreserveInSecs\n  minAllocationToShardsPollPeriodSecs\n  minOplogTruncationPoints\n  minWaitForStreamingHelloMillis\n  minimalWriteConflictRetryCountForStateDump\n  mongosShutdownTimeoutMillisForSignaledShutdown\n  mongotConnectionPoolMaxSize\n  mongotConnectionPoolMinSize\n  mongotHost\n  mrEnableSingleReduceOptimization\n  multitenancySupport\n  notablescan\n  numInitialSyncConnectAttempts\n  numInitialSyncOplogFindAttempts\n  ocspCacheSize\n  ocspEnabled\n  ocspStaplingRefreshPeriodSecs\n  ocspValidationRefreshPeriodSecs\n  openTelemetryExportIntervalMillis\n  openTelemetryExportTimeoutMillis\n  openTelemetryExternalTracing\n  openTelemetryMetricsCompression\n  openTelemetryMetricsDirectory\n  openTelemetryMetricsHttpEndpoint\n  openTelemetryMetricsHttpExportHeaders\n  openTelemetryPrometheusFileExportMaxConsecutiveFailures\n  openTelemetryPrometheusMetricsDirectory\n  openTelemetryPrometheusMetricsPath\n  openTelemetryTracingBatchExportIntervalMillis\n  openTelemetryTracingCompression\n  openTelemetryTracingHttpExportHeaders\n  openTelemetryTracingMaxBatchSize\n  openTelemetryTracingMaxQueueSize\n  openTelemetryTracingResourceAttributes\n  openTelemetryTracingSampling\n  opensslCipherConfig\n  opensslCipherSuiteConfig\n  opensslDiffieHellmanParameters\n  opensslPrimaryDRBGReseedMaxRequests\n  opensslPrimaryDRBGReseedMaxTime\n  opentelemetryHttpEndpoint\n  opentelemetryTraceDirectory\n  operationMemoryPoolBlockInitialSizeKB\n  operationMemoryPoolBlockMaxSizeKB\n  oplogApplicationEnforcesSteadyStateConstraints\n  oplogBatchDelayMillis\n  oplogFetcherInitialSyncMaxFetcherRestarts\n  oplogFetcherSteadyStateMaxFetcherRestarts\n  oplogFetcherUsesExhaust\n  oplogInitialFindMaxSeconds\n  oplogNetworkTimeoutBufferSeconds\n  oplogRetriedFindMaxSeconds\n  oplogSamplingAsyncEnabled\n  oplogSamplingAsyncYieldIntervalMs\n  oplogSamplingLogIntervalSeconds\n  oplogTruncationCheckPeriodSeconds\n  oplogTruncationPointSizeMB\n  opportunisticSecondaryTargeting\n  orphanCleanupDelaySecs\n  overdueInterruptCheckIntervalMillis\n  overdueInterruptCheckSamplingRate\n  overloadAwareServerSelectionEnabled\n  performTimeseriesCompressionIntermediateDataIntegrityCheckOnInsert\n  performTimeseriesCompressionIntermediateDataIntegrityCheckOnInsertFrequency\n  performTimeseriesCompressionIntermediateDataIntegrityCheckOnReopening\n  periodicNoopIntervalSecs\n  persistedChunkCacheUpdateMaxBatchSize\n  pessimisticConnectivityCheckForAcceptedConnections\n  pinTaskExecCursorConns\n  planCacheSize\n  preAuthMaximumMessageSizeBytes\n  preImagesCollectionTruncateMarkersMinBytes\n  primaryDrivenIndexBuildIndexInsertionBatchBytes\n  primaryDrivenIndexBuildIndexInsertionBatchSize\n  primaryDrivenIndexBuildIndexTableCleanupBatchBytes\n  primaryDrivenIndexBuildLoadResumeStateWriteIntervalKeys\n  primaryDrivenIndexBuildPrefetching\n  primaryDrivenIndexBuildSorterInsertionBatchBytes\n  primaryDrivenIndexBuildSorterInsertionBatchSize\n  probabilityTriggerShardFilteringRecoveryDuringCheckMetadataConsistency\n  procFileSizeLimit\n  processUmask\n  progressMonitor\n  proxyProtocolMaximumPendingConnections\n  proxyProtocolMaximumWaitBackoffMillis\n  proxyProtocolTimeoutSecs\n  proxyUnixSocketCheckPermissions\n  proxyUnixSocketMaximumHeaderSize\n  queryAnalysisQueryStatsSmoothingFactor\n  queryAnalysisSampleExpirationSecs\n  queryAnalysisSamplerBurstMultiplier\n  queryAnalysisSamplerConfigurationRefreshSecs\n  queryAnalysisSamplerInActiveThresholdSecs\n  queryAnalysisWriterIntervalSecs\n  queryAnalysisWriterMaxBatchSize\n  queryAnalysisWriterMaxMemoryUsageBytes\n  queryAnalysisWriterMaxThreadPoolSize\n  queryAnalysisWriterMinThreadPoolSize\n  queryMemoryLoadSheddingHighMarkPercent\n  queryMemoryLoadSheddingLowMarkPercent\n  queryMemoryLoadSheddingSizeReferenceBytes\n  queryMemoryRssMonitorIntervalMillis\n  quiet\n  ramLogMaxLines\n  ramLogMaxSizeBytes\n  rangeDeleterBatchDelayMS\n  rangeDeleterBatchSize\n  reachableConfigReplicasRequiredByHealthMonitoring\n  readHedgingMode\n  receiveChunkWaitForRangeDeleterTimeoutMS\n  recoverFromOplogAsStandalone\n  recoverToOplogTimestamp\n  redactEncryptedFields\n  replBatchLimitBytes\n  replBatchLimitOperations\n  replElectionTimeoutOffsetLimitFraction\n  replicaSetMonitorProtocol\n  replicatedFastCountMaxOplogScanLagSecs\n  requireApiVersion\n  resumableIndexBuildMajorityOpTimeTimeoutMillis\n  rewriteStateChangeErrors\n  roleGraphInvalidationIsFatal\n  rollbackRemoteOplogQueryBatchSize\n  routingTableCacheChunkBucketSize\n  samplingConfidenceInterval\n  samplingMarginOfError\n  saslHostName\n  saslServiceName\n  saslauthdPath\n  scramIterationCount\n  scramSHA256IterationCount\n  scriptingEngineInterruptIntervalMS\n  searchIndexManagementHostAndPort\n  searchTLSMode\n  sessionCatalogPartitions\n  sessionMaxBatchSize\n  sessionWriteConcernTimeoutSystemMillis\n  shardRetryTokenBucketCapacity\n  shardRetryTokenReturnRate\n  shardsvrMergeAllChunksMaxConflictRetries\n  shardsvrMergeChunksMaxConflictRetries\n  shardsvrSplitChunkMaxConflictRetries\n  signalHandlerUsesDiagnosticLogging\n  skipApplyingDbCheckBatchOnSecondary\n  skipAuthenticationToMongot\n  skipAuthenticationToSearchIndexManagementServer\n  skipDroppingHashedShardKeyIndex\n  skipOplogSampling\n  skipRangeDeletionForMaxKeyChunks\n  skipShardingConfigurationChecks\n  slowConnectionThresholdMillis\n  slowServiceOnStepDownThresholdMS\n  slowServiceOnStepUpBeginThresholdMS\n  slowServiceOnStepUpCompleteThresholdMS\n  slowTotalOnStepUpBeginThresholdMS\n  slowTotalOnStepUpCompleteThresholdMS\n  spTestNeedsFeatureFlagBlender\n  spTestNeedsFeatureFlagToaster\n  spTestNeedsLatestFCV\n  spillPath\n  spillTableInsertBatchSizeBytes\n  spillWiredTigerServerStatusVerbosity\n  sslMode\n  sslWithholdClientCertificate\n  startupAuthSchemaValidation\n  startupRecoveryForRestore\n  storageEngineConcurrencyAdjustmentAlgorithm\n  storageEngineConcurrencyAdjustmentIntervalMillis\n  storageEngineConcurrentReadTransactions\n  storageEngineConcurrentWriteTransactions\n  storageEngineReadMaxQueueDepth\n  storageEngineWriteMaxQueueDepth\n  storageGlobalParams.directoryperdb\n  supportArbitraryClusterKeyIndex\n  suppressNoTLSPeerCertificateWarning\n  syncSourceResolverFindFetcherTimeoutMillis\n  syncdelay\n  takeUnstableCheckpointOnShutdown\n  taskExecutorPoolSize\n  tcmallocAggressiveMemoryDecommit\n  tcmallocEnableBackgroundThread\n  tcmallocMaxPerCPUCacheSize\n  tcmallocMaxTotalThreadCacheBytes\n  tcmallocReleaseRate\n  tcpFastOpenClient\n  tcpFastOpenQueueSize\n  tcpFastOpenServer\n  temporarilyUnavailableBackoffBaseMs\n  temporarilyUnavailableMaxRetries\n  terminateSecondaryReadsOnOrphanCleanup\n  testMongosOnlyRuntimeParameter\n  testOnlyValidatedTenancyScopeKey\n  testingDiagnosticsEnabled\n  throughputProbingConcurrencyAdjustmentIntervalMillis\n  throughputProbingConcurrencyMovingAverageWeight\n  throughputProbingInitialConcurrency\n  throughputProbingMaxConcurrency\n  throughputProbingMinConcurrency\n  throughputProbingReadWriteRatio\n  throughputProbingStallDetectionTimeoutMs\n  throughputProbingStepMultiple\n  throwLoggingEnabled\n  throwLoggingExceptionName\n  timeseriesBucketMaxCount\n  timeseriesBucketMaxSize\n  timeseriesBucketMinCount\n  timeseriesBucketMinSize\n  timeseriesDisableStrictBucketValidator\n  timeseriesIdleBucketExpiryMaxCountPerAttempt\n  timeseriesIdleBucketExpiryMemoryUsageThreshold\n  timeseriesInsertMaxRetriesOnDuplicates\n  timeseriesLargeMeasurementThreshold\n  timeseriesLessStrictBucketValidator\n  timeseriesMaxRetriesForWriteConflictsOnReopening\n  timeseriesSideBucketCatalogMemoryUsageThreshold\n  timeseriesValidateCompressedBuckets\n  tlsCATrusts\n  tlsClusterAuthX509Override\n  tlsMode\n  tlsOCSPSlowResponderWarningSecs\n  tlsOCSPStaplingTimeoutSecs\n  tlsOCSPVerifyTimeoutSecs\n  tlsUseSystemCA\n  tlsWithholdClientCertificate\n  tlsX509ClusterAuthDNOverride\n  tlsX509ExpirationWarningThresholdDays\n  traceExceptions\n  traceWriteConflictExceptions\n  trafficRecordingDirectory\n  unsupportedDangerousTestingFLEDiagnosticsEnabled\n  unsupportedSyncSource\n  upsertMaxRetryAttemptsOnDuplicateKeyError\n  useBatchedDeletesForRangeDeletion\n  useGrpcForSearch\n  useInternalAuthzForX509\n  useReadOnceCursorsForIndexBuilds\n  useSlowCollectionTruncateMarkerScanning\n  userCacheInvalidationIntervalSecs\n  validateCollectionName\n  validateDbName\n  warmMinConnectionsInShardingTaskExecutorPoolOnStartup\n  warmMinConnectionsInShardingTaskExecutorPoolOnStartupWaitMS\n  wasmtimeStoreMemoryLimitMB\n  wiredTigerConcurrentReadTransactions\n  wiredTigerConcurrentWriteTransactions\n  writeConflictRetryCountForDumpState\n  writeConflictRetryLimit\n  writePeriodicNoops\n  writeThrottlerBurstCapacitySecs\n  writeThrottlerEnabled\n  writeThrottlerMaxCostPerOp\n  writeThrottlerMaxQueueDepth\n  writeThrottlerTargetRatePerSec\n{ getParameter:'*' } or { getParameter:{allParameters: true} } to get everything\n";

/// The `listCommands` help of `listSearchIndexes`.
pub const HELP_LIST_SEARCH_INDEXES: &str =
    "Command to list search indexes. Only supported with Atlas.";

/// The command that measures the recall of a vector index (026 FR-098), an extension.
pub const SEARCH_INDEX_RECALL: &str = "searchIndexRecall";

/// The `listCommands` help of [`SEARCH_INDEX_RECALL`].
pub const HELP_SEARCH_INDEX_RECALL: &str =
    "Command to measure the recall of a vector search index against its exact search.";

/// The `listCommands` help of `mapReduce`.
pub const HELP_MAP_REDUCE: &str =
    "Runs the mapReduce command. See http://dochub.mongodb.org/core/mapreduce for details.";

/// The `listCommands` help of `profile`.
pub const HELP_PROFILE: &str = "controls the behaviour of the performance profiler, the fraction of eligible operations which are sampled for logging/profiling, and the threshold duration at which ops become eligible. See http://docs.mongodb.org/manual/reference/command/profile";

/// The `listCommands` help of `replSetFreeze`.
pub const HELP_REPL_SET_FREEZE: &str = "{ replSetFreeze : <seconds> }\n'freeze' state of member to the extent we can do that.  What this really means is that\nthis node will not attempt to become primary until the time period specified expires.\nYou can call again with {replSetFreeze:0} to unfreeze sooner.\nA process restart unfreezes the member also.\nhttp://dochub.mongodb.org/core/replicasetcommands";

/// The `listCommands` help of `replSetGetConfig`.
pub const HELP_REPL_SET_GET_CONFIG: &str = "Returns the current replica set configuration{ replSetGetConfig : 1 }\nhttp://dochub.mongodb.org/core/replicasetcommands";

/// The `listCommands` help of `replSetGetStatus`.
pub const HELP_REPL_SET_GET_STATUS: &str = "Not supported through mongos";

/// The `listCommands` help of `replSetInitiate`.
pub const HELP_REPL_SET_INITIATE: &str =
    "Initiate/christen a replica set.\nhttp://dochub.mongodb.org/core/replicasetcommands";

/// The `listCommands` help of `replSetReconfig`.
pub const HELP_REPL_SET_RECONFIG: &str = "Adjust configuration of a replica set\n{ replSetReconfig : config_object }\nhttp://dochub.mongodb.org/core/replicasetcommands";

/// The `listCommands` help of `replSetStepDown`.
pub const HELP_REPL_SET_STEP_DOWN: &str = "{ replSetStepDown : <seconds> }\nStep down as primary.  Will not try to reelect self for the specified time period (1 minute if no numeric secs value specified, or secs is 0).\n(If another member with same priority takes over in the meantime, it will stay primary.)\nhttp://dochub.mongodb.org/core/replicasetcommands";

/// The `listCommands` help of `setFeatureCompatibilityVersion`.
pub const HELP_SET_FEATURE_COMPATIBILITY_VERSION: &str = "Set the featureCompatibilityVersion used by this cluster. If set to '8.0', then features introduced in versions greater than '8.0' will be disabled If set to '8.3', then features introduced in '9.0' will be disabled. If set to '9.0', then '9.0' features are enabled, and all nodes in the cluster must be binary version 9.0. See https://docs.mongodb.com/master/release-notes/8.0-compatibility/#feature-compatibility.";

/// The `listCommands` help of `setParameter`.
pub const HELP_SET_PARAMETER: &str = "set administrative option(s)\n{ setParameter:1, <param>:<value> }\nsupported:\n  AbortExpiredTransactionsSessionCheckoutTimeout\n  CachePressureAbortCheckoutTimeoutMilliseconds\n  CachePressureAbortSessionKillLimitPerBatch\n  KeysRotationIntervalSec\n  KillSessionsMaxConcurrency\n  KillSessionsPerHostTimeoutMS\n  ShardingTaskExecutorPoolHostTimeoutMS\n  ShardingTaskExecutorPoolMaxConnecting\n  ShardingTaskExecutorPoolMaxQueueDepth\n  ShardingTaskExecutorPoolMaxSize\n  ShardingTaskExecutorPoolMaxSizeForConfigServers\n  ShardingTaskExecutorPoolMinSize\n  ShardingTaskExecutorPoolMinSizeForConfigServers\n  ShardingTaskExecutorPoolRefreshRequirementMS\n  ShardingTaskExecutorPoolRefreshTimeoutMS\n  ShardingTaskExecutorPoolReplicaSetMatching\n  TransactionRecordMinimumLifetimeMinutes\n  abortStreamingHelloWithSmallTimeout\n  acceptApiVersion2\n  activeFaultDurationSecs\n  allowDirectSystemBucketsAccess\n  allowDiskUseByDefault\n  allowDocumentsGreaterThanMaxUserSize\n  allowEmptyOplogBatchesToPropagateCommitPoint\n  allowMigrationsToDropRecipientPITHistory\n  allowMultipleArbiters\n  allowRolesFromX509Certificates\n  allowUnsafeUntimestampedWrites\n  analyzeShardKeyCharacteristicsDefaultSampleSize\n  analyzeShardKeyMonotonicityCorrelationCoefficientThreshold\n  analyzeShardKeyNumMostCommonValues\n  analyzeShardKeyNumRanges\n  analyzeShardKeyNumSamplesPerRange\n  analyzeShardKeySplitPointExpirationSecs\n  authSchemaVersion\n  authenticationMechanisms\n  authorizationManagerCacheSize\n  automationServiceDescriptor\n  awsEC2InstanceMetadataUrl\n  awsECSInstanceMetadataUrl\n  backtraceLogFile\n  batchUserMultiDeletes\n  batchedDeletesTargetBatchDocs\n  batchedDeletesTargetBatchTimeMS\n  batchedDeletesTargetStagedDocBytes\n  bgSyncOplogFetcherBatchSize\n  bsonMaxExpandedMemUsage\n  bsonTestValidationVersion\n  buildInfoAuthMode\n  bulkWriteMaxRepliesSize\n  bypassRankFusionFCVGate\n  cachePressureEvictionStallDetectionWindowSeconds\n  cachePressureEvictionStallThresholdProportion\n  cachePressureExponentiallyDecayingMovingAverageAlphaValue\n  capMemoryConsumptionForPreAuthBuffers\n  catalogCacheCollectionMaxEntries\n  catalogCacheDatabaseMaxEntries\n  changeCollectionExpiredDocumentsRemoverJobSleepSeconds\n  changeStreamPreImagesSamplePointsPerUUID\n  changeStreamsEmitFromMigrate\n  changeSyncSourceThresholdMillis\n  chunkMigrationConcurrency\n  chunkMigrationFetcherMaxBufferedSizeBytesPerThread\n  chunkMigrationWaitForReclaimedPreparedTxnsMaxWaitMS\n  clearCollectionShardingRuntimesOnRecovery\n  clientCursorMonitorFrequencySecs\n  clientMetadataUpdateDocumentMaxByteLength\n  clientMetadataUpdateLogPerConnectionThrottlingSecs\n  clientMetadataUpdateLogRatePerSec\n  clientSourceAuthenticationRestrictionMode\n  clusterAuthMode\n  clusterIpSourceAllowlist\n  clusterServerParameterRefreshIntervalSecs\n  collectionBulkLoaderBatchSizeInBytes\n  collectionClonerBatchSize\n  collectionClonerUsesExhaust\n  collectionSamplingLogIntervalSeconds\n  collectionValidateOptions\n  configReplicasProbedByHealthMonitoring\n  connPoolMaxConnsPerHost\n  connPoolMaxInUseConnsPerHost\n  connectTimeoutMs\n  cursorTimeoutMillis\n  dbCheckMaxConsecutiveIdenticalIndexKeysPerSnapshot\n  dbCheckMaxInternalRetries\n  dbCheckMaxTotalIndexKeysPerSnapshot\n  dbCheckSecondaryBatchMaxTimeMs\n  defaultClientBaseBackoffMillis\n  defaultClientMaxBackoffMillis\n  defaultClientMaxRetryAttempts\n  defaultConfigCommandTimeoutMS\n  defaultFindReplicaSetHostTimeoutMS\n  defaultStartupFCV\n  delinquentAcquisitionIntervalMillis\n  diagnosticDataCollectionDirectoryPath\n  diagnosticDataCollectionDirectorySizeMB\n  diagnosticDataCollectionDiscardLargeSamples\n  diagnosticDataCollectionEnableLatencyHistograms\n  diagnosticDataCollectionEnableLockContentionMetrics\n  diagnosticDataCollectionEnabled\n  diagnosticDataCollectionFileSizeMB\n  diagnosticDataCollectionMaxThreads\n  diagnosticDataCollectionMetadataCaptureFrequency\n  diagnosticDataCollectionMinThreads\n  diagnosticDataCollectionPeriodMillis\n  diagnosticDataCollectionSampleTimeoutMillis\n  diagnosticDataCollectionSamplesPerChunk\n  diagnosticDataCollectionSamplesPerInterimUpdate\n  diagnosticDataCollectionVerboseTCMalloc\n  directConnectionChecksWithSingleShard\n  disableExpiredChangeCollectionRemover\n  disableExpiredPreImagesRemover\n  disableLogicalSessionCacheRefresh\n  disableNonSSLConnectionLogging\n  disableNonTLSConnectionLogging\n  disableReplicationUsageOfPriorityPort\n  disableResumableRangeDeleter\n  disableSplitHorizonIPCheck\n  disableTransitionFromLastLTSToLastContinuousWithUserData\n  disabledSecureAllocatorDomains\n  durableRecoveryForCollectionCatalogEntryChance\n  egressResponseRateLimiterBurstCapacitySecs\n  egressResponseRateLimiterEnabled\n  egressResponseRateLimiterMaxQueueDepth\n  egressResponseRateLimiterRatePerSec\n  enableAccessToUserRoles\n  enableAutoCompaction\n  enableBackgroundCleanupOfShardCatalog\n  enableCompoundWildcardIndexLog\n  enableComputeMode\n  enableDefaultWriteConcernUpdatesForInitiate\n  enableDetailedConnectionHealthMetricLogLines\n  enableDiagnosticLogging\n  enableDirectShardDDLOperations\n  enableExternalScripting\n  enableFinerGrainedCatalogCacheRefresh\n  enableFlowControl\n  enableIncomparableShardVersionRouterBounce\n  enableIndexBuildCommitQuorum\n  enableInternalAuthzFallback\n  enableLocalhostAuthBypass\n  enableMaxKeyDetection\n  enableOverrideClusterChainingSetting\n  enableQueryKilledByRangeDeletionLog\n  enableReconfigRollbackCommittedWritesCheck\n  enableSearchMeta\n  enableTestCommands\n  enableTimeoutOfInactiveSessionCursors\n  enforceUserClusterSeparation\n  executionControlApplicationDeprioritizationExemptions\n  executionControlBackgroundTasksDeprioritization\n  executionControlConcurrencyAdjustmentAlgorithm\n  executionControlConcurrentReadLowPriorityTransactions\n  executionControlConcurrentReadTransactions\n  executionControlConcurrentWriteLowPriorityTransactions\n  executionControlConcurrentWriteTransactions\n  executionControlDeprioritizationGate\n  executionControlHeuristicDeprioritization\n  executionControlHeuristicNumAdmissionsDeprioritizeThreshold\n  executionControlReadLowPriorityMaxQueueDepth\n  executionControlReadMaxQueueDepth\n  executionControlWriteLowPriorityMaxQueueDepth\n  executionControlWriteMaxQueueDepth\n  expiredChangeStreamPreImageRemovalJobSleepSecs\n  externalClientBaseBackoffMS\n  externalPipeDir\n  fassertOnLockTimeoutForStepUpDown\n  featureCompatibilityVersion\n  featureFlag2dsphereIndexVersion4\n  featureFlagAccuratePercentiles\n  featureFlagAddTransactionRuntimeContextAsAGenericArgument\n  featureFlagAggMongosToRouter\n  featureFlagAggOutTimeseries\n  featureFlagAllBinariesSupportRawDataOperations\n  featureFlagAllMongodsAreSharded\n  featureFlagAllowAdditionalParticipants\n  featureFlagAllowMergeOnNullishValues\n  featureFlagAllowUserFacingQuerySettings\n  featureFlagAlwaysCreateConfigTransactionsPartialIndexOnStepUp\n  featureFlagAssignUUIDToShard\n  featureFlagAuthoritativeShardsCRUD\n  featureFlagAuthoritativeShardsDDL\n  featureFlagAutoCompact\n  featureFlagBalancerWindowDOW\n  featureFlagBanEncryptionOptionsInCollectionCreation\n  featureFlagBatchedContainerWrites\n  featureFlagBinDataConvert\n  featureFlagBinDataConvertNumeric\n  featureFlagBlender\n  featureFlagBlockDirectSystemBucketsAccess\n  featureFlagBlockReplicaSetWrites\n  featureFlagBulkWriteCommand\n  featureFlagCMKRotation\n  featureFlagChangeStreamOptimizedUpdateLookup\n  featureFlagChangeStreamPreciseShardTargeting\n  featureFlagChangeStreamReaderV2\n  featureFlagCheckInvalidDatabaseInGlobalCatalog\n  featureFlagCheckRangeDeletionsWithMissingShardKeyIndex\n  featureFlagCheckVersioningCorrectness\n  featureFlagClusterFsyncLock\n  featureFlagClusterWideToaster\n  featureFlagClusteredCollectionOplogApplyFastPath\n  featureFlagClusteredConfigTransactions\n  featureFlagCollStatsMetricsFiltering\n  featureFlagCompactOptions\n  featureFlagConcurrencyInChunkMigration\n  featureFlagConfigDebugDumpSupported\n  featureFlagConstraintValidationLevel\n  featureFlagContainerWrites\n  featureFlagContinuousInternodeValidationPerDocument\n  featureFlagContinuousInternodeValidationPerDocumentDurability\n  featureFlagConvertBinDataVectors\n  featureFlagConvertObjectToBinData\n  featureFlagCostBasedRanker\n  featureFlagCreateDatabaseDDLCoordinator\n  featureFlagCreateSupportsStorageTierOptions\n  featureFlagCreateViewlessTimeseriesCollections\n  featureFlagCurrentDate\n  featureFlagCursorBasedTop\n  featureFlagDSCLinearizableReadConcern\n  featureFlagDatabaseDualCatalogCache\n  featureFlagDedicatedPortForPriorityOperations\n  featureFlagDisableTransactionUpdateCoalescing\n  featureFlagDisallowFindAndModifyImageCollection\n  featureFlagDistinguishMetadataInconsistencyFromConflictingOperation\n  featureFlagDropIndexesDDLCoordinator\n  featureFlagDualCatalogCache\n  featureFlagESEKeystoreV2\n  featureFlagEgressGrpcForSearch\n  featureFlagElegantStepDownForDisagg\n  featureFlagEnableReplicasetTransitionToCSRS\n  featureFlagEnableTestingAggregateRewriteRules\n  featureFlagEndOfTransactionChangeEvent\n  featureFlagErrorAndLogValidationAction\n  featureFlagExecutionControlRemoteSpecification\n  featureFlagExposeArrayIndexInMapFilterReduce\n  featureFlagExposeClientIpInAuditLogs\n  featureFlagExpressionMemoryTracking\n  featureFlagExtendedAutoSpilling\n  featureFlagExtensionStubParsers\n  featureFlagExtensionsAPI\n  featureFlagExtensionsApiSignatureValidation\n  featureFlagExtensionsInsideHybridSearch\n  featureFlagExtensionsOptimizations\n  featureFlagExternalClientOnRouter\n  featureFlagExtractFieldPathsSbeStage\n  featureFlagFixedBucketingCatalog\n  featureFlagFixedBucketingOptimizations\n  featureFlagFork\n  featureFlagFryer\n  featureFlagGRPC\n  featureFlagGaplessFTDC\n  featureFlagGetExecutorDeferredEngineChoice\n  featureFlagHashedShardKeyIndexOptionalUponShardingCollection\n  featureFlagImprovedDepsAnalysis\n  featureFlagInDevelopmentForTest\n  featureFlagIncludeDeltaHeaderForPhylog\n  featureFlagIncludeMetricsObjectOption\n  featureFlagIngressRateLimiting\n  featureFlagIntentRegistration\n  featureFlagInternalWritesAreReplicatedTransactionally\n  featureFlagKEKPushMode\n  featureFlagKillOpErrorCodeOverride\n  featureFlagLargeBatchedOperations\n  featureFlagListIndexesAlwaysIncludesSimpleCollation\n  featureFlagLogicalSizeTracking\n  featureFlagLookupEncryptionSchemasFLE\n  featureFlagLookupWithPipelinesInSbe\n  featureFlagMandatoryAuthzChecks\n  featureFlagMarkTimeseriesEventsInOplog\n  featureFlagMaxKeyDetection\n  featureFlagMaxKeyOrphanGuard\n  featureFlagMergeStageInsertWithUpdateBackup\n  featureFlagMetricsFiltering\n  featureFlagMongodProxyProtocolSupport\n  featureFlagMongotIndexedViews\n  featureFlagMoveCollection\n  featureFlagMqlJsEngineGap\n  featureFlagMultiPlanLimiter\n  featureFlagOperationFCVOnly\n  featureFlagOplogVisibility\n  featureFlagOriginalQueryShapeHash\n  featureFlagOtelMetrics\n  featureFlagOtelTraceSampling\n  featureFlagPQSBackfill\n  featureFlagParallelCollectionValidation\n  featureFlagPathArrayness\n  featureFlagPauseMigrationsDuringMultiUpdatesAvailable\n  featureFlagPerformDeepCopyOfCollections\n  featureFlagPersistRecipientPlacementInfoInMigrationRecoveryDoc\n  featureFlagPersistentStats\n  featureFlagPqsMaxTimeMS\n  featureFlagPqsQueryKnobs\n  featureFlagPreparedTransactionsPreciseCheckpoints\n  featureFlagPreventDirectShardDDLsDuringPromotion\n  featureFlagPrimaryDrivenIndexBuilds\n  featureFlagQEPrefixSuffixSearch\n  featureFlagQESubstringSearch\n  featureFlagQETextSearchPreview\n  featureFlagQueryMemoryTracking\n  featureFlagQueryStats\n  featureFlagQueryStatsCBRMetrics\n  featureFlagQueryStatsCountDistinct\n  featureFlagQueryStatsDelete\n  featureFlagQueryStatsForInternalClients\n  featureFlagQueryStatsInsert\n  featureFlagQueryStatsMetricsSubsections\n  featureFlagQueryStatsUpdateCommand\n  featureFlagRankFusionBasic\n  featureFlagRankFusionFull\n  featureFlagRateLimitIngressConnectionEstablishment\n  featureFlagRawDataCrudOperations\n  featureFlagRearchitectUserAcquisition\n  featureFlagRecordDelinquentMetrics\n  featureFlagRecordIdsReplicated\n  featureFlagReduceMajorityWriteLatency\n  featureFlagRelaxedMode\n  featureFlagReleaseForTest\n  featureFlagRemoveLegacyTimeseriesBucketingParametersHaveChanged\n  featureFlagReplSetGetStatusMetricsFiltering\n  featureFlagReplicateLocalCatalogIdentifiers\n  featureFlagReplicateMultikeynessInTransactions\n  featureFlagReplicateOFCVInOplog\n  featureFlagReplicatedFastCount\n  featureFlagReplicationUsageOfPriorityPort\n  featureFlagRequireTenantID\n  featureFlagReshardingAbortUnpreparedTransactionsUponPreparingToBlockWrites\n  featureFlagReshardingCloneNoRefresh\n  featureFlagReshardingForTimeseries\n  featureFlagReshardingInitNoRefresh\n  featureFlagReshardingNoRefreshApplyingAndBlockingWrites\n  featureFlagReshardingNumSamplesPerChunk\n  featureFlagReshardingRegistry\n  featureFlagReshardingRemainingTimeEstimateBasedOnMovingAverage\n  featureFlagReshardingSkipBuildingIndexesIfApplicable\n  featureFlagReshardingSkipCloningAndApplyingIfApplicable\n  featureFlagReshardingSkipCloningIfApplicable\n  featureFlagReshardingStoreOplogFetcherProgress\n  featureFlagReshardingVerification\n  featureFlagResumablePrimaryDrivenIndexBuilds\n  featureFlagSbeAccumulators\n  featureFlagSbeBlockHashAgg\n  featureFlagSbeEqLookupUnwindDynamicIndexedLoopJoin\n  featureFlagSbeEqLookupUnwindHashJoin\n  featureFlagSbeEqLookupUnwindIndexedLoopJoin\n  featureFlagSbeEqLookupUnwindLocalCollscan\n  featureFlagSbeEqLookupUnwindLocalComplexDataAccessPlans\n  featureFlagSbeEqLookupUnwindLocalIxscanFetch\n  featureFlagSbeEqLookupUnwindNestedLoopJoin\n  featureFlagSbeFull\n  featureFlagSbeNonLeadingMatch\n  featureFlagSbeTransformStages\n  featureFlagSbeUpgradeBinaryTrees\n  featureFlagSearchBatchSizeTuning\n  featureFlagSearchExplainExecutionStats\n  featureFlagSearchExtension\n  featureFlagSearchHybridScoringFull\n  featureFlagSearchInSbe\n  featureFlagSearchOptimizedIdLookup\n  featureFlagSecondaryIndexChecksInDbCheck\n  featureFlagSecurityToken\n  featureFlagSerializeForTest\n  featureFlagServerStatusMetricsFiltering\n  featureFlagSetFcvDryRunMode\n  featureFlagShardFilteringDistinctScan\n  featureFlagShardedAggregationCatalogCacheGossiping\n  featureFlagSizeBasedOplogTruncationForDisagg\n  featureFlagSnapshotFCVInDDLCoordinators\n  featureFlagSpoon\n  featureFlagStreams\n  featureFlagStrictExpireAfterSecondsTypeChecking\n  featureFlagStrictlyEnforceOperationFCVOnlyFCVGatedFeatureFlags\n  featureFlagSymmetricFCV\n  featureFlagTLSConnectionHandoff\n  featureFlagTargetedMirrorReads\n  featureFlagTerminateSecondaryReadsUponRangeDeletion\n  featureFlagTestIFR\n  featureFlagTestNonIFR\n  featureFlagTimeSeriesInSbe\n  featureFlagTimeseriesDeletesSupport\n  featureFlagTimeseriesUpdatesSupport\n  featureFlagToaster\n  featureFlagTopNBottomNExpressions\n  featureFlagTracing\n  featureFlagTransitionToCatalogShard\n  featureFlagUUIDExpression\n  featureFlagUnifiedWriteExecutor\n  featureFlagUniqueShardIdentifiers\n  featureFlagUnshardCollection\n  featureFlagUpdateDocumentShardKeyUsingTransactionApi\n  featureFlagUpgradingToDowngrading\n  featureFlagUseInternalAuthzInsteadOfLDAP\n  featureFlagUseReplicatedTruncatesForDeletions\n  featureFlagUseTopologyChangeCoordinators\n  featureFlagVectorSearchExtension\n  featureFlagVectorSimilarityExpressions\n  fileBasedInitialSyncExtendCursorTimeoutMS\n  fileBasedInitialSyncMaxCyclesWithoutProgress\n  fileBasedInitialSyncMaxLagSec\n  findChunksOnConfigTimeoutMS\n  findShardsOnConfigTimeoutMS\n  flowControlDecayConstant\n  flowControlFudgeFactor\n  flowControlMaxSamples\n  flowControlMinTicketsPerSecond\n  flowControlPollIntervalMs\n  flowControlRateLimiterBurstCapacitySecs\n  flowControlRateLimiterMaxQueueDepth\n  flowControlSamplePeriod\n  flowControlScaleMinTicketsByLocksPerOp\n  flowControlTargetLagSeconds\n  flowControlThresholdLagPercentage\n  flowControlTicketAdderConstant\n  flowControlTicketMultiplierConstant\n  flowControlUseRateLimiter\n  flowControlWarnThresholdSeconds\n  forceUnconditionalInvalidateCollectionMetadata\n  globalConnPoolIdleTimeoutMinutes\n  grpcKeepAliveTimeMs\n  grpcKeepAliveTimeoutMs\n  healthMonitoringIntensities\n  healthMonitoringIntervals\n  heapProfilingEnabled\n  heapProfilingMaxObjects\n  heapProfilingSampleIntervalBytes\n  heartBeatFrequencyMs\n  honorSystemUmask\n  httpVerboseLogging\n  indexBuildMinAvailableDiskSpaceMB\n  indexBuildSpillingMinAvailableDiskSpaceBytes\n  indexMaxNumGeneratedKeysPerDocument\n  ingressAdmissionControlEnabled\n  ingressAdmissionControllerMaxQueueDepth\n  ingressAdmissionControllerTicketPoolSize\n  ingressConnectionEstablishmentBurstCapacitySecs\n  ingressConnectionEstablishmentMaxQueueDepth\n  ingressConnectionEstablishmentRateLimiterBypass\n  ingressConnectionEstablishmentRateLimiterEnabled\n  ingressConnectionEstablishmentRatePerSec\n  ingressRequestAdmissionBurstCapacitySecs\n  ingressRequestAdmissionMaxQueueDepth\n  ingressRequestAdmissionRatePerSec\n  ingressRequestRateLimiterAllowRetries\n  ingressRequestRateLimiterApplicationExemptions\n  ingressRequestRateLimiterEnabled\n  ingressRequestRateLimiterExemptions\n  initialSyncIndexBuildMemoryMaxMB\n  initialSyncIndexBuildMemoryMinMB\n  initialSyncIndexBuildMemoryPercentage\n  initialSyncMethod\n  initialSyncOplogBuffer\n  initialSyncOplogBufferPeekCacheSize\n  initialSyncOplogFetcherBatchSize\n  initialSyncSourceReadPreference\n  initialSyncTransientErrorRetryPeriodSeconds\n  internalChangeStreamRespectsReadPreference\n  internalChangeStreamUpdateLookupMaxBatchSize\n  internalChangeStreamUpdateLookupMaxInputBytes\n  internalChangeStreamUpdateLookupMaxOutputBytes\n  internalChangeStreamUseTenantIdForTesting\n  internalCountScanStageMaxMemoryBytes\n  internalDocumentSourceBucketAutoMaxMemoryBytes\n  internalDocumentSourceCursorBatchSizeBytes\n  internalDocumentSourceCursorInitialBatchSize\n  internalDocumentSourceDensifyMaxMemoryBytes\n  internalDocumentSourceGraphLookupMaxMemoryBytes\n  internalDocumentSourceGroupMaxMemoryBytes\n  internalDocumentSourceLookupCacheSizeBytes\n  internalDocumentSourceSetWindowFieldsMaxMemoryBytes\n  internalEnableDependencyGraphValidation\n  internalEnableJoinEnumerationHJOrderPruning\n  internalEnableJoinOptimization\n  internalEnableJoinOptimizationUseIndexUniqueness\n  internalEnableJoinPlanCache\n  internalEnablePathArrayness\n  internalEnablePipelineOptimizationAdditionalTestingRules\n  internalGeoNearQuery2DMaxCoveringCells\n  internalGeoPredicateQuery2DMaxCoveringCells\n  internalGraphLookupStageIntermediateDocumentMaxSizeBytes\n  internalIndexBuildBulkLoadYieldIterations\n  internalIndexScanStageMaxMemoryBytes\n  internalInferSingleTablePredicates\n  internalInsertMaxBatchSize\n  internalJoinEnumerateCollScanPlans\n  internalJoinMethod\n  internalJoinOptimizationSamplingCEMethod\n  internalJoinPlanSamplingSize\n  internalJoinPlanTreeShape\n  internalJoinReorderMode\n  internalLookupStageIntermediateDocumentMaxSizeBytes\n  internalMaxAllPlansEnumerationSubsetLevel\n  internalMaxEdgesInJoinGraph\n  internalMaxGroupAccumulatorsInSbe\n  internalMaxNodesInJoinGraph\n  internalMaxNumberNodesConsideredForImplicitEdges\n  internalMaxSubPipelineViewDepth\n  internalMeasureQueryExecutionTimeInNanoseconds\n  internalMergeSortStageMaxMemoryBytes\n  internalMinAllPlansEnumerationSubsetLevel\n  internalNearStageMaxMemoryBytes\n  internalOperationResponseMaxMS\n  internalOrStageMaxMemoryBytes\n  internalPartialFilterExpressionMaxDepth\n  internalPipelineLengthLimit\n  internalProfilingMaxAbandonedWritesPerSecondPerDb\n  internalProhibitShardOperationRetry\n  internalQueryAggMulticastMaxConcurrency\n  internalQueryAggMulticastTimeoutMS\n  internalQueryAllowForcedPlanByHash\n  internalQueryAlwaysMergeOnPrimaryShard\n  internalQueryAppendIdToSetWindowFieldsSort\n  internalQueryAutoParameterizationMaxParameterCount\n  internalQueryBitTestPositionsLogThreshold\n  internalQueryCBRCEMode\n  internalQueryCacheDisableInactiveEntries\n  internalQueryCacheEvictionRatio\n  internalQueryCacheMaxEntriesPerCollection\n  internalQueryCacheMaxSizeBytesBeforeStripDebugInfo\n  internalQueryCacheSize\n  internalQueryCacheWorksGrowthCoefficient\n  internalQueryCheckRegexMatchUTF8Boundary\n  internalQueryCollectOptimizerMetrics\n  internalQueryCollectionMaxDataSizeBytesToChooseHashJoin\n  internalQueryCollectionMaxNoOfDocumentsToChooseHashJoin\n  internalQueryCollectionMaxStorageSizeBytesToChooseHashJoin\n  internalQueryConcurrentMultiPlanningThreshold\n  internalQueryDefaultDOP\n  internalQueryDesugarWhereToFunction\n  internalQueryDisableExchange\n  internalQueryDisableExclusionProjectionFastPath\n  internalQueryDisableLookupExecutionUsingHashJoin\n  internalQueryDisablePlanCache\n  internalQueryDisableSingleFieldExpressExecutor\n  internalQueryDoNotOpenContainedOrsInSimplifier\n  internalQueryDocumentSourceWriterBatchExtraReservedBytes\n  internalQueryEnableAggressiveSpillsInGroup\n  internalQueryEnableBooleanExpressionsSimplifier\n  internalQueryEnableCSTParser\n  internalQueryEnablePlanShapeAnalysis\n  internalQueryEnableWriteConflictBackoffWithoutTicket\n  internalQueryEnumerationMaxIntersectPerAnd\n  internalQueryEnumerationMaxOrSolutions\n  internalQueryEnumerationPreferLockstepOrEnumeration\n  internalQueryExecYieldIterations\n  internalQueryExecYieldPeriodMS\n  internalQueryExplainJoinCostComponents\n  internalQueryExplainSizeThresholdBytes\n  internalQueryExpressionInterruptIterations\n  internalQueryExpressionInterruptPeriodMS\n  internalQueryExtraPredicateForReversedIn\n  internalQueryFLEAlwaysUseEncryptedCollScanMode\n  internalQueryFLERewriteMemoryLimit\n  internalQueryFacetBufferSizeBytes\n  internalQueryFacetMaxOutputDocSizeBytes\n  internalQueryFindCommandBatchSize\n  internalQueryForceIntersectionPlans\n  internalQueryFrameworkControl\n  internalQueryGetMoreMaxCursorPinRetryAttempts\n  internalQueryGlobalProfilingFilter\n  internalQueryGlobalProfilingLockDeadlineMs\n  internalQueryIgnoreUnknownJSONSchemaKeywords\n  internalQueryJavaScriptFnTimeoutMillis\n  internalQueryJavaScriptHeapSizeLimitMB\n  internalQueryLegacyDottedPathNullSemantics\n  internalQueryMaxAddToSetBytes\n  internalQueryMaxAllowedDensifyDocs\n  internalQueryMaxBitTestIntermediatePositions\n  internalQueryMaxBlockingSortMemoryUsageBytes\n  internalQueryMaxConcatArraysBytes\n  internalQueryMaxConcurrentMultiPlanJobsPerCacheKey\n  internalQueryMaxDocValidationErrorConsideredValues\n  internalQueryMaxJsEmitBytes\n  internalQueryMaxMapReduceExpressionBytes\n  internalQueryMaxMemoryIntensiveExpressions\n  internalQueryMaxMemoryUsageBytesPerOperation\n  internalQueryMaxNumPrimeImplicants\n  internalQueryMaxPercentileAccumulatorBytes\n  internalQueryMaxPipelineRewrites\n  internalQueryMaxPushBytes\n  internalQueryMaxRangeBytes\n  internalQueryMaxScansToExplode\n  internalQueryMaxSetUnionBytes\n  internalQueryMaxSingleExpressionMemoryUsageBytes\n  internalQueryMaxSizeFactorToSimplify\n  internalQueryMaxSpoolDiskUsageBytes\n  internalQueryMaxSpoolMemoryUsageBytes\n  internalQueryMaxWriteToCurOpMemoryUsageBytes\n  internalQueryMaxWriteToServerStatusMemoryUsageBytes\n  internalQueryMaximumNumberOfMintermsInSimplifier\n  internalQueryMaximumNumberOfUniquePredicatesToSimplify\n  internalQueryMergeMaxInsertErrorRate\n  internalQueryMergeMinInsertAttempts\n  internalQueryMinRequiredImprovementRatioForCostBasedRankerChoice\n  internalQueryMixedPlanRankingStrategy\n  internalQueryNumChunksForChunkBasedSampling\n  internalQueryNumWorksPerPlanForMPEstimation\n  internalQueryPercentileExprSelectToSortThreshold\n  internalQueryPermitMatchSwappingForComplexRenames\n  internalQueryPlanEvaluationCollFraction\n  internalQueryPlanEvaluationMaxResults\n  internalQueryPlanEvaluationWorks\n  internalQueryPlanOrChildrenIndependently\n  internalQueryPlanRanker\n  internalQueryPlanTieBreakingWithIndexHeuristics\n  internalQueryPlanTotalEvaluationCollFraction\n  internalQueryPlannerEnableHashIntersection\n  internalQueryPlannerEnableIndexIntersection\n  internalQueryPlannerEnableIndexPruning\n  internalQueryPlannerEnableSortIndexIntersection\n  internalQueryPlannerGenerateCoveredWholeIndexScans\n  internalQueryPlannerIgnoreIndexWithCollationForRegex\n  internalQueryPlannerMaxIndexedSolutions\n  internalQueryPlannerPushdownFilterToIxscanForSort\n  internalQueryPlannerUseMultiplannerForSingleSolutions\n  internalQueryProhibitBlockingMergeOnMongoS\n  internalQueryProhibitMergingOnMongoS\n  internalQueryRegexHeapLimitKB\n  internalQueryRegexMatchLimit\n  internalQueryReuseCursorForExpressPathUpdates\n  internalQueryS2GeoCoarsestLevel\n  internalQueryS2GeoFinestLevel\n  internalQueryS2GeoMaxCells\n  internalQuerySBEPlanEvaluationMaxMemoryBytes\n  internalQuerySamplingBySequentialScan\n  internalQuerySamplingByStrides\n  internalQuerySamplingCEMethod\n  internalQuerySettingsBackfillDelaySeconds\n  internalQuerySettingsBackfillMemoryLimitBytes\n  internalQuerySettingsDisableBackfill\n  internalQuerySlotBasedExecutionDisableGroupPushdown\n  internalQuerySlotBasedExecutionDisableLookupPushdown\n  internalQuerySlotBasedExecutionDisableLookupUnwindPushdown\n  internalQuerySlotBasedExecutionDisableTimeSeriesPushdown\n  internalQuerySlotBasedExecutionHashAggApproxMemoryUseInBytesBeforeSpill\n  internalQuerySlotBasedExecutionHashAggIncreasedSpilling\n  internalQuerySlotBasedExecutionHashAggMemoryCheckPerAdvanceAtLeast\n  internalQuerySlotBasedExecutionHashAggMemoryCheckPerAdvanceAtMost\n  internalQuerySlotBasedExecutionHashAggMemoryUseCheckMargin\n  internalQuerySlotBasedExecutionHashJoinApproxMemoryUseInBytesBeforeSpill\n  internalQuerySlotBasedExecutionHashLookupApproxMemoryUseInBytesBeforeSpill\n  internalQuerySlotBasedExecutionMaxStaticIndexScanIntervals\n  internalQuerySlotBasedExecutionWindowBufferMemorySamplingAtLeast\n  internalQuerySlotBasedExecutionWindowStateMemorySamplingAtLeast\n  internalQuerySpillingMaxWaitTimeout\n  internalQuerySpillingMinAvailableDiskSpaceBytes\n  internalQueryStatsCacheSize\n  internalQueryStatsErrorsAreCommandFatal\n  internalQueryStatsRateLimit\n  internalQueryStatsSampleRate\n  internalQueryStatsWriteCmdSampleRate\n  internalQueryTdigestDelta\n  internalQueryTopNAccumulatorBytes\n  internalQueryTransformHoistMaximumPaths\n  internalQueryTransformHoistPolicy\n  internalQueryWriteConflictBackoffMaxReleaseTicketCycles\n  internalQueryWriteConflictRetryLimitMax\n  internalQueryWriteConflictRetryLimitMin\n  internalQueryWriteConflictRetryLimitWaitersThreshold\n  internalRandomJoinOrderSeed\n  internalReduceAccumulatedValueDepthCheckInterval\n  internalRoaringBitmapsBatchSize\n  internalRoaringBitmapsMinimalDensity\n  internalRoaringBitmapsThreshold\n  internalSamplingSizeOverride\n  internalSearchIdLookupMaxBatchSize\n  internalSearchIdLookupMaxInputBytes\n  internalSearchIdLookupMaxOutputBytes\n  internalSlotBasedExecutionAndHashStageMaxMemoryBytes\n  internalSlotBasedExecutionMergeJoinStageMaxMemoryBytes\n  internalSlotBasedExecutionUniqueStageMaxMemoryBytes\n  internalTextOrStageMaxMemoryBytes\n  internalUpdateStageMaxMemoryBytes\n  internalValidateFeaturesAsMaster\n  internalValidateFeaturesAsPrimary\n  javascriptProtection\n  joinIngressSessionsOnShutdown\n  journalCommitInterval\n  jsHeapLimitMB\n  jsUseLegacyMemoryTracking\n  loadBalancerPort\n  loadRoutingTableOnStartup\n  localLogicalSessionTimeoutMinutes\n  localThresholdMs\n  lockCodeSegmentsInMemory\n  logComponentVerbosity\n  logLevel\n  logicalSessionCacheJobTimeoutEnabled\n  logicalSessionRefreshMillis\n  maxAcceptableLogicalClockDriftSecs\n  maxBSONDepth\n  maxCatchUpPercentageBeforeBlockingWrites\n  maxEstimatedScanBytes\n  maxEstimatedScanBytesDryRun\n  maxIncomingConnectionsOverride\n  maxIndexBuildDrainBatchSize\n  maxIndexBuildDrainMemoryUsageMegabytes\n  maxIndexBuildMemoryUsageMegabytes\n  maxIteratorsMemoryUsagePercentage\n  maxKeyOrphanScanThrottleMillis\n  maxLogSizeKB\n  maxNumActiveUserIndexBuilds\n  maxNumStaleVersionRetries\n  maxNumSyncSourceChangesPerHour\n  maxNumberOfBatchedOperationsInSingleOplogEntry\n  maxNumberOfInsertsBatchInsertsForRenameAcrossDatabases\n  maxOplogTruncationPointsAfterStartup\n  maxOplogTruncationPointsDuringStartup\n  maxRoundsWithoutProgressParameter\n  maxSessions\n  maxShardMetadataDiskRecoveryAttempts\n  maxShardStaleMetadataRetryAttempts\n  maxSizeOfBatchedInsertsForRenameAcrossDatabasesBytes\n  maxSizeOfBatchedOperationsInSingleOplogEntryBytes\n  maxSyncSourceLagSecs\n  maxTimeMSForHedgedReads\n  maxTimeMsLocalBufferTimeMillis\n  maxValidateMBperSec\n  maxValidateMemoryUsageMB\n  messageSizeErrorRateSec\n  metadataRefreshInTransactionMaxWaitBehindCritSecMS\n  metadataRefreshInTransactionMaxWaitMS\n  migrateCloneInsertionBatchDelayMS\n  migrateCloneInsertionBatchSize\n  migrationLockAcquisitionMaxWaitMS\n  migrationRecipientPITHistoryToPreserveInSecs\n  minAllocationToShardsPollPeriodSecs\n  minOplogTruncationPoints\n  minWaitForStreamingHelloMillis\n  minimalWriteConflictRetryCountForStateDump\n  mongosShutdownTimeoutMillisForSignaledShutdown\n  mongotConnectionPoolMaxSize\n  mongotConnectionPoolMinSize\n  mongotHost\n  mrEnableSingleReduceOptimization\n  multitenancySupport\n  notablescan\n  numInitialSyncConnectAttempts\n  numInitialSyncOplogFindAttempts\n  ocspCacheSize\n  ocspEnabled\n  ocspStaplingRefreshPeriodSecs\n  ocspValidationRefreshPeriodSecs\n  openTelemetryExportIntervalMillis\n  openTelemetryExportTimeoutMillis\n  openTelemetryExternalTracing\n  openTelemetryMetricsCompression\n  openTelemetryMetricsDirectory\n  openTelemetryMetricsHttpEndpoint\n  openTelemetryMetricsHttpExportHeaders\n  openTelemetryPrometheusFileExportMaxConsecutiveFailures\n  openTelemetryPrometheusMetricsDirectory\n  openTelemetryPrometheusMetricsPath\n  openTelemetryTracingBatchExportIntervalMillis\n  openTelemetryTracingCompression\n  openTelemetryTracingHttpExportHeaders\n  openTelemetryTracingMaxBatchSize\n  openTelemetryTracingMaxQueueSize\n  openTelemetryTracingResourceAttributes\n  openTelemetryTracingSampling\n  opensslCipherConfig\n  opensslCipherSuiteConfig\n  opensslDiffieHellmanParameters\n  opensslPrimaryDRBGReseedMaxRequests\n  opensslPrimaryDRBGReseedMaxTime\n  opentelemetryHttpEndpoint\n  opentelemetryTraceDirectory\n  operationMemoryPoolBlockInitialSizeKB\n  operationMemoryPoolBlockMaxSizeKB\n  oplogApplicationEnforcesSteadyStateConstraints\n  oplogBatchDelayMillis\n  oplogFetcherInitialSyncMaxFetcherRestarts\n  oplogFetcherSteadyStateMaxFetcherRestarts\n  oplogFetcherUsesExhaust\n  oplogInitialFindMaxSeconds\n  oplogNetworkTimeoutBufferSeconds\n  oplogRetriedFindMaxSeconds\n  oplogSamplingAsyncEnabled\n  oplogSamplingAsyncYieldIntervalMs\n  oplogSamplingLogIntervalSeconds\n  oplogTruncationCheckPeriodSeconds\n  oplogTruncationPointSizeMB\n  opportunisticSecondaryTargeting\n  orphanCleanupDelaySecs\n  overdueInterruptCheckIntervalMillis\n  overdueInterruptCheckSamplingRate\n  overloadAwareServerSelectionEnabled\n  performTimeseriesCompressionIntermediateDataIntegrityCheckOnInsert\n  performTimeseriesCompressionIntermediateDataIntegrityCheckOnInsertFrequency\n  performTimeseriesCompressionIntermediateDataIntegrityCheckOnReopening\n  periodicNoopIntervalSecs\n  persistedChunkCacheUpdateMaxBatchSize\n  pessimisticConnectivityCheckForAcceptedConnections\n  pinTaskExecCursorConns\n  planCacheSize\n  preAuthMaximumMessageSizeBytes\n  preImagesCollectionTruncateMarkersMinBytes\n  primaryDrivenIndexBuildIndexInsertionBatchBytes\n  primaryDrivenIndexBuildIndexInsertionBatchSize\n  primaryDrivenIndexBuildIndexTableCleanupBatchBytes\n  primaryDrivenIndexBuildLoadResumeStateWriteIntervalKeys\n  primaryDrivenIndexBuildPrefetching\n  primaryDrivenIndexBuildSorterInsertionBatchBytes\n  primaryDrivenIndexBuildSorterInsertionBatchSize\n  probabilityTriggerShardFilteringRecoveryDuringCheckMetadataConsistency\n  procFileSizeLimit\n  processUmask\n  progressMonitor\n  proxyProtocolMaximumPendingConnections\n  proxyProtocolMaximumWaitBackoffMillis\n  proxyProtocolTimeoutSecs\n  proxyUnixSocketCheckPermissions\n  proxyUnixSocketMaximumHeaderSize\n  queryAnalysisQueryStatsSmoothingFactor\n  queryAnalysisSampleExpirationSecs\n  queryAnalysisSamplerBurstMultiplier\n  queryAnalysisSamplerConfigurationRefreshSecs\n  queryAnalysisSamplerInActiveThresholdSecs\n  queryAnalysisWriterIntervalSecs\n  queryAnalysisWriterMaxBatchSize\n  queryAnalysisWriterMaxMemoryUsageBytes\n  queryAnalysisWriterMaxThreadPoolSize\n  queryAnalysisWriterMinThreadPoolSize\n  queryMemoryLoadSheddingHighMarkPercent\n  queryMemoryLoadSheddingLowMarkPercent\n  queryMemoryLoadSheddingSizeReferenceBytes\n  queryMemoryRssMonitorIntervalMillis\n  quiet\n  ramLogMaxLines\n  ramLogMaxSizeBytes\n  rangeDeleterBatchDelayMS\n  rangeDeleterBatchSize\n  reachableConfigReplicasRequiredByHealthMonitoring\n  readHedgingMode\n  receiveChunkWaitForRangeDeleterTimeoutMS\n  recoverFromOplogAsStandalone\n  recoverToOplogTimestamp\n  redactEncryptedFields\n  replBatchLimitBytes\n  replBatchLimitOperations\n  replElectionTimeoutOffsetLimitFraction\n  replicaSetMonitorProtocol\n  replicatedFastCountMaxOplogScanLagSecs\n  requireApiVersion\n  resumableIndexBuildMajorityOpTimeTimeoutMillis\n  rewriteStateChangeErrors\n  roleGraphInvalidationIsFatal\n  rollbackRemoteOplogQueryBatchSize\n  routingTableCacheChunkBucketSize\n  samplingConfidenceInterval\n  samplingMarginOfError\n  saslHostName\n  saslServiceName\n  saslauthdPath\n  scramIterationCount\n  scramSHA256IterationCount\n  scriptingEngineInterruptIntervalMS\n  searchIndexManagementHostAndPort\n  searchTLSMode\n  sessionCatalogPartitions\n  sessionMaxBatchSize\n  sessionWriteConcernTimeoutSystemMillis\n  shardRetryTokenBucketCapacity\n  shardRetryTokenReturnRate\n  shardsvrMergeAllChunksMaxConflictRetries\n  shardsvrMergeChunksMaxConflictRetries\n  shardsvrSplitChunkMaxConflictRetries\n  signalHandlerUsesDiagnosticLogging\n  skipApplyingDbCheckBatchOnSecondary\n  skipAuthenticationToMongot\n  skipAuthenticationToSearchIndexManagementServer\n  skipDroppingHashedShardKeyIndex\n  skipOplogSampling\n  skipRangeDeletionForMaxKeyChunks\n  skipShardingConfigurationChecks\n  slowConnectionThresholdMillis\n  slowServiceOnStepDownThresholdMS\n  slowServiceOnStepUpBeginThresholdMS\n  slowServiceOnStepUpCompleteThresholdMS\n  slowTotalOnStepUpBeginThresholdMS\n  slowTotalOnStepUpCompleteThresholdMS\n  spTestNeedsFeatureFlagBlender\n  spTestNeedsFeatureFlagToaster\n  spTestNeedsLatestFCV\n  spillPath\n  spillTableInsertBatchSizeBytes\n  spillWiredTigerServerStatusVerbosity\n  sslMode\n  sslWithholdClientCertificate\n  startupAuthSchemaValidation\n  startupRecoveryForRestore\n  storageEngineConcurrencyAdjustmentAlgorithm\n  storageEngineConcurrencyAdjustmentIntervalMillis\n  storageEngineConcurrentReadTransactions\n  storageEngineConcurrentWriteTransactions\n  storageEngineReadMaxQueueDepth\n  storageEngineWriteMaxQueueDepth\n  storageGlobalParams.directoryperdb\n  supportArbitraryClusterKeyIndex\n  suppressNoTLSPeerCertificateWarning\n  syncSourceResolverFindFetcherTimeoutMillis\n  syncdelay\n  takeUnstableCheckpointOnShutdown\n  taskExecutorPoolSize\n  tcmallocAggressiveMemoryDecommit\n  tcmallocEnableBackgroundThread\n  tcmallocMaxPerCPUCacheSize\n  tcmallocMaxTotalThreadCacheBytes\n  tcmallocReleaseRate\n  tcpFastOpenClient\n  tcpFastOpenQueueSize\n  tcpFastOpenServer\n  temporarilyUnavailableBackoffBaseMs\n  temporarilyUnavailableMaxRetries\n  terminateSecondaryReadsOnOrphanCleanup\n  testMongosOnlyRuntimeParameter\n  testOnlyValidatedTenancyScopeKey\n  testingDiagnosticsEnabled\n  throughputProbingConcurrencyAdjustmentIntervalMillis\n  throughputProbingConcurrencyMovingAverageWeight\n  throughputProbingInitialConcurrency\n  throughputProbingMaxConcurrency\n  throughputProbingMinConcurrency\n  throughputProbingReadWriteRatio\n  throughputProbingStallDetectionTimeoutMs\n  throughputProbingStepMultiple\n  throwLoggingEnabled\n  throwLoggingExceptionName\n  timeseriesBucketMaxCount\n  timeseriesBucketMaxSize\n  timeseriesBucketMinCount\n  timeseriesBucketMinSize\n  timeseriesDisableStrictBucketValidator\n  timeseriesIdleBucketExpiryMaxCountPerAttempt\n  timeseriesIdleBucketExpiryMemoryUsageThreshold\n  timeseriesInsertMaxRetriesOnDuplicates\n  timeseriesLargeMeasurementThreshold\n  timeseriesLessStrictBucketValidator\n  timeseriesMaxRetriesForWriteConflictsOnReopening\n  timeseriesSideBucketCatalogMemoryUsageThreshold\n  timeseriesValidateCompressedBuckets\n  tlsCATrusts\n  tlsClusterAuthX509Override\n  tlsMode\n  tlsOCSPSlowResponderWarningSecs\n  tlsOCSPStaplingTimeoutSecs\n  tlsOCSPVerifyTimeoutSecs\n  tlsUseSystemCA\n  tlsWithholdClientCertificate\n  tlsX509ClusterAuthDNOverride\n  tlsX509ExpirationWarningThresholdDays\n  traceExceptions\n  traceWriteConflictExceptions\n  trafficRecordingDirectory\n  unsupportedDangerousTestingFLEDiagnosticsEnabled\n  unsupportedSyncSource\n  upsertMaxRetryAttemptsOnDuplicateKeyError\n  useBatchedDeletesForRangeDeletion\n  useGrpcForSearch\n  useInternalAuthzForX509\n  useReadOnceCursorsForIndexBuilds\n  useSlowCollectionTruncateMarkerScanning\n  userCacheInvalidationIntervalSecs\n  validateCollectionName\n  validateDbName\n  warmMinConnectionsInShardingTaskExecutorPoolOnStartup\n  warmMinConnectionsInShardingTaskExecutorPoolOnStartupWaitMS\n  wasmtimeStoreMemoryLimitMB\n  wiredTigerConcurrentReadTransactions\n  wiredTigerConcurrentWriteTransactions\n  writeConflictRetryCountForDumpState\n  writeConflictRetryLimit\n  writePeriodicNoops\n  writeThrottlerBurstCapacitySecs\n  writeThrottlerEnabled\n  writeThrottlerMaxCostPerOp\n  writeThrottlerMaxQueueDepth\n  writeThrottlerTargetRatePerSec\n";

/// The `listCommands` help of `shutdown`.
pub const HELP_SHUTDOWN: &str = "Shuts down the mongos. Must be run against the admin database and either (1) run from localhost or (2) run while authenticated with the shutdown privilege. Spends 'timeoutSecs' in quiesce mode, where the mongos continues to allow operations to run, but directs clients to route new operations to other mongos nodes.";

/// The `listCommands` help of `updateSearchIndex`.
pub const HELP_UPDATE_SEARCH_INDEX: &str =
    "Command to update a search index. Only supported with Atlas.";

/// The start of the link that the error of an unknown feature compatibility version gives, before the
/// last long-term support version.
pub const DOC_FCV_RELEASE_NOTES: &str = "https://docs.mongodb.com/master/release-notes/";

/// The `advice` of `validate` when it finds a corrupt index.
pub const ADVICE_CORRUPT_NAMESPACE: &str = "A corrupt namespace has been detected. See http://dochub.mongodb.org/core/data-recovery for recovery steps.";

/// The middle part of the text whose hex MD5 digest SCRAM-SHA-1 derives from: `user:<this>:password`.
pub const SCRAM_SHA1_DIGEST_MIDDLE: &str = "mongo";

/// The name of the protocol the BI port speaks (025 contracts/bi-wire.md): the tools read it at the start of what
/// `version()` answers.
pub const SQL_WIRE_PROTOCOL: &str = "PostgreSQL";

/// The `IntervalStyle` the BI port reports (025 contracts/bi-wire.md): the protocol's own name for the style in
/// which the node writes intervals (`2 mons`, `-1 years`), which the connectors read with `SHOW`.
pub const SQL_WIRE_INTERVAL_STYLE: &str = "postgres";

/// The database the tools of the BI protocol (025 FR-069) connect to when the user names none: the node takes it as
/// no default database (`contracts/bi-wire.md`).
pub const SQL_WIRE_DEFAULT_DATABASE: &str = "postgres";

/// The ALPN protocol of the BI port (025 contracts/bi-wire.md): the clients that start TLS at once, without asking
/// for it first (direct TLS), offer it, and the port takes only them.
pub const SQL_WIRE_ALPN: &str = "postgresql";

/// The SQL function that casts a value to the column type its second argument names (`'Int64'`), as statements and
/// the test files of the SQL write it (025 FR-005). Its function in the code is `cast_by_type_name`.
pub const SQL_FN_CAST_BY_TYPE_NAME: &str = "arrow_cast";

/// The prefix of the names of the embedding models of the closed list (026 FR-008, `contracts/model-catalog.md`): only
/// they take it, and a model loaded or declared by a provider with it is refused.
pub const MODEL_PREFIX: &str = "teseladb/";

/// The alias of the default embedding model, today [`MODEL_STATIC_MULTILINGUAL_1`].
pub const MODEL_DEFAULT: &str = "teseladb/default";

/// The name the catalog lists the model `asked` under: [`MODEL_DEFAULT`] names [`MODEL_STATIC_MULTILINGUAL_1`], any
/// other name is its own.
#[must_use]
pub fn catalog_model_name(asked: &str) -> &str {
    match asked {
        MODEL_DEFAULT => MODEL_STATIC_MULTILINGUAL_1,
        other => other,
    }
}

/// The static multilingual model the binary carries (tier 1).
pub const MODEL_STATIC_MULTILINGUAL_1: &str = "teseladb/static-multilingual-1";

/// The static English model (tier 1).
pub const MODEL_STATIC_EN_1: &str = "teseladb/static-en-1";

/// The first English encoder (tier 2).
pub const MODEL_ENCODER_EN_1: &str = "teseladb/encoder-en-1";

/// The second English encoder (tier 2).
pub const MODEL_ENCODER_EN_2: &str = "teseladb/encoder-en-2";

/// The multilingual encoder (tier 2).
pub const MODEL_ENCODER_MULTILINGUAL_1: &str = "teseladb/encoder-multilingual-1";

/// The English cross-encoder that reranks (tier 2).
pub const MODEL_CROSS_ENCODER_EN_1: &str = "teseladb/cross-encoder-en-1";

/// The multilingual cross-encoder that reranks (tier 2).
pub const MODEL_CROSS_ENCODER_MULTILINGUAL_1: &str = "teseladb/cross-encoder-multilingual-1";

/// The English sparse model, with its table of query weights (tier 2).
pub const MODEL_SPARSE_EN_1: &str = "teseladb/sparse-en-1";

/// The multilingual sparse model, with its table of query weights (tier 2).
pub const MODEL_SPARSE_MULTILINGUAL_1: &str = "teseladb/sparse-multilingual-1";

/// The closed list in the order of `contracts/model-catalog.md`, without the [`MODEL_DEFAULT`] alias.
pub const CATALOG_MODELS: [&str; 9] = [
    MODEL_STATIC_MULTILINGUAL_1,
    MODEL_STATIC_EN_1,
    MODEL_ENCODER_EN_1,
    MODEL_ENCODER_EN_2,
    MODEL_ENCODER_MULTILINGUAL_1,
    MODEL_CROSS_ENCODER_EN_1,
    MODEL_CROSS_ENCODER_MULTILINGUAL_1,
    MODEL_SPARSE_EN_1,
    MODEL_SPARSE_MULTILINGUAL_1,
];

/// The licences a loaded model's file may carry (constitution 4.4.0, principle V; 026 FR-014): any other one is
/// refused when the last portion of `loadEmbeddingModel` arrives.
pub const MODEL_LICENSES: [&str; 4] = ["MIT", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause"];

/// The `api` of a provider whose API embeds with a mode (`query` or `document`) and reranks
/// (`contracts/provider.md`), as `setEmbeddingProvider` takes it.
pub const PROVIDER_API_WITH_RERANK: &str = "voyage";

/// The `api` of a provider whose API only embeds, without mode or rerank (`contracts/provider.md`).
pub const PROVIDER_API_PLAIN: &str = "openai";

/// The model a vector index's `text` field embeds with when it names none, as the reference search server reports it
/// in its error.
pub const SEARCH_DEFAULT_EMBEDDING_MODEL: &str = "voyage-3-large";

/// The provider's models the reference MCP server's search tools accept (`reference_tools.json`): the fourth
/// generation.
pub const PROVIDER_MODEL_GEN4: &str = "voyage-4";

/// The large model of the fourth generation.
pub const PROVIDER_MODEL_GEN4_LARGE: &str = "voyage-4-large";

/// The light model of the fourth generation.
pub const PROVIDER_MODEL_GEN4_LITE: &str = "voyage-4-lite";

/// The code model of the third generation.
pub const PROVIDER_MODEL_CODE_GEN3: &str = "voyage-code-3";

/// The operator domain a graph file leaves empty for the standard one (026 FR-129, `contracts/graph-runtime.md`).
pub const ONNX_DOMAIN_DEFAULT: &str = "";

/// The standard operator domain of the format.
pub const ONNX_DOMAIN_STANDARD: &str = "ai.onnx";

/// The format's domain of classical machine learning, which the graph runtime refuses whole.
pub const ONNX_DOMAIN_ML: &str = "ai.onnx.ml";

/// The domain of the original runtime's own operators, the ones its graph optimizers and quantizer write.
pub const ONNX_DOMAIN_CONTRIB: &str = "com.microsoft";

/// The operator domains the graph runtime names, in the order of the contract; any other one is refused.
pub const ONNX_DOMAINS: [&str; 3] = [ONNX_DOMAIN_STANDARD, ONNX_DOMAIN_ML, ONNX_DOMAIN_CONTRIB];

/// Whether `domain` is the standard one, written out or left empty.
#[must_use]
pub fn onnx_domain_is_standard(domain: &str) -> bool {
    domain == ONNX_DOMAIN_DEFAULT || domain == ONNX_DOMAIN_STANDARD
}

/// Every constant with its name, for [`expand`].
pub const ALL: &[(&str, &str)] = &[
    ("ROUTER", ROUTER),
    ("PARAM_PROHIBIT_BLOCKING_MERGE_ON_ROUTER", PARAM_PROHIBIT_BLOCKING_MERGE_ON_ROUTER),
    ("SASL_X509", SASL_X509),
    ("SASL_AWS", SASL_AWS),
    ("SASL_OIDC", SASL_OIDC),
    ("AWS_HEADER_SERVER_NONCE", AWS_HEADER_SERVER_NONCE),
    ("AWS_HEADER_CHANNEL_BINDING", AWS_HEADER_CHANNEL_BINDING),
    ("AWS_SIGNED_SERVER_NONCE", AWS_SIGNED_SERVER_NONCE),
    ("AWS_SIGNED_CHANNEL_BINDING", AWS_SIGNED_CHANNEL_BINDING),
    ("ANALYZER_PREFIX", ANALYZER_PREFIX),
    ("ANALYZER_STANDARD", ANALYZER_STANDARD),
    ("ANALYZER_SIMPLE", ANALYZER_SIMPLE),
    ("ANALYZER_WHITESPACE", ANALYZER_WHITESPACE),
    ("ANALYZER_KEYWORD", ANALYZER_KEYWORD),
    ("ANALYZER_MORFOLOGIK", ANALYZER_MORFOLOGIK),
    ("ANALYZER_ENGLISH", ANALYZER_ENGLISH),
    ("ANALYZER_SPANISH", ANALYZER_SPANISH),
    ("ANALYZER_CJK", ANALYZER_CJK),
    ("ANALYZER_RESERVED_PREFIX", ANALYZER_RESERVED_PREFIX),
    ("AUTOMATON_CLASS", AUTOMATON_CLASS),
    ("STORAGE_ENGINE", STORAGE_ENGINE),
    ("OPTION_BLOCK_COMPRESSOR", OPTION_BLOCK_COMPRESSOR),
    ("CONFIG_BLOCK_COMPRESSOR", CONFIG_BLOCK_COMPRESSOR),
    ("FIELD_ROUTER_VERSION", FIELD_ROUTER_VERSION),
    ("FIELD_FROM_ROUTER", FIELD_FROM_ROUTER),
    ("AUDIT_SCHEMA_NATIVE", AUDIT_SCHEMA_NATIVE),
    ("AUDIT_SCHEMA_ERROR", AUDIT_SCHEMA_ERROR),
    ("OCSF_PRODUCT", OCSF_PRODUCT),
    ("MCP_TOOL_LOGS", MCP_TOOL_LOGS),
    ("MCP_RESOURCE_DEBUG", MCP_RESOURCE_DEBUG),
    ("MCP_RESOURCE_DEBUG_NAME", MCP_RESOURCE_DEBUG_NAME),
    ("STAGE_INTERNAL_SEARCH_REMOTE", STAGE_INTERNAL_SEARCH_REMOTE),
    ("ERR_SEARCH_NOT_CONFIGURED", ERR_SEARCH_NOT_CONFIGURED),
    ("ERR_NEAR_NOT_ALLOWED", ERR_NEAR_NOT_ALLOWED),
    ("INDEX_BUILD_DESC_PREFIX", INDEX_BUILD_DESC_PREFIX),
    ("GEO_CRS_STRICT_WINDING", GEO_CRS_STRICT_WINDING),
    ("JS_ELEMENT_ERROR", JS_ELEMENT_ERROR),
    ("ERR_REPLSET_STATUS_THROUGH_ROUTER", ERR_REPLSET_STATUS_THROUGH_ROUTER),
    ("ERR_SPLIT_VECTOR_ACROSS_DBS", ERR_SPLIT_VECTOR_ACROSS_DBS),
    ("ERR_LOCAL_THROUGH_ROUTER", ERR_LOCAL_THROUGH_ROUTER),
    ("ERR_SEARCH_VIEW_INCOMPATIBLE", ERR_SEARCH_VIEW_INCOMPATIBLE),
    ("ERR_SNAPSHOT_TIMESTAMP_IN_CAUSAL_SESSION", ERR_SNAPSHOT_TIMESTAMP_IN_CAUSAL_SESSION),
    ("ERR_COUNT_IN_TRANSACTION", ERR_COUNT_IN_TRANSACTION),
    ("ERR_IS_TIMESERIES_NAMESPACE_ON_ROUTER", ERR_IS_TIMESERIES_NAMESPACE_ON_ROUTER),
    ("DOC_VERSIONED_API", DOC_VERSIONED_API),
    ("DOC_LEGACY_OPCODES", DOC_LEGACY_OPCODES),
    ("DOC_FSYNC", DOC_FSYNC),
    ("KERBEROS_SERVICE", KERBEROS_SERVICE),
    ("HELP_AGGREGATE", HELP_AGGREGATE),
    ("HELP_CREATE_SEARCH_INDEXES", HELP_CREATE_SEARCH_INDEXES),
    ("HELP_DROP_SEARCH_INDEX", HELP_DROP_SEARCH_INDEX),
    ("HELP_GET_CLUSTER_PARAMETER", HELP_GET_CLUSTER_PARAMETER),
    ("HELP_GET_PARAMETER", HELP_GET_PARAMETER),
    ("HELP_LIST_SEARCH_INDEXES", HELP_LIST_SEARCH_INDEXES),
    ("SEARCH_INDEX_RECALL", SEARCH_INDEX_RECALL),
    ("HELP_SEARCH_INDEX_RECALL", HELP_SEARCH_INDEX_RECALL),
    ("HELP_MAP_REDUCE", HELP_MAP_REDUCE),
    ("HELP_PROFILE", HELP_PROFILE),
    ("HELP_REPL_SET_FREEZE", HELP_REPL_SET_FREEZE),
    ("HELP_REPL_SET_GET_CONFIG", HELP_REPL_SET_GET_CONFIG),
    ("HELP_REPL_SET_GET_STATUS", HELP_REPL_SET_GET_STATUS),
    ("HELP_REPL_SET_INITIATE", HELP_REPL_SET_INITIATE),
    ("HELP_REPL_SET_RECONFIG", HELP_REPL_SET_RECONFIG),
    ("HELP_REPL_SET_STEP_DOWN", HELP_REPL_SET_STEP_DOWN),
    ("HELP_SET_FEATURE_COMPATIBILITY_VERSION", HELP_SET_FEATURE_COMPATIBILITY_VERSION),
    ("HELP_SET_PARAMETER", HELP_SET_PARAMETER),
    ("HELP_SHUTDOWN", HELP_SHUTDOWN),
    ("HELP_UPDATE_SEARCH_INDEX", HELP_UPDATE_SEARCH_INDEX),
    ("DOC_FCV_RELEASE_NOTES", DOC_FCV_RELEASE_NOTES),
    ("ADVICE_CORRUPT_NAMESPACE", ADVICE_CORRUPT_NAMESPACE),
    ("SCRAM_SHA1_DIGEST_MIDDLE", SCRAM_SHA1_DIGEST_MIDDLE),
    ("SQL_WIRE_PROTOCOL", SQL_WIRE_PROTOCOL),
    ("SQL_WIRE_INTERVAL_STYLE", SQL_WIRE_INTERVAL_STYLE),
    ("SQL_WIRE_DEFAULT_DATABASE", SQL_WIRE_DEFAULT_DATABASE),
    ("SQL_WIRE_ALPN", SQL_WIRE_ALPN),
    ("SQL_FN_CAST_BY_TYPE_NAME", SQL_FN_CAST_BY_TYPE_NAME),
    ("PROVIDER_API_WITH_RERANK", PROVIDER_API_WITH_RERANK),
    ("PROVIDER_API_PLAIN", PROVIDER_API_PLAIN),
    ("SEARCH_DEFAULT_EMBEDDING_MODEL", SEARCH_DEFAULT_EMBEDDING_MODEL),
    ("PROVIDER_MODEL_GEN4", PROVIDER_MODEL_GEN4),
    ("PROVIDER_MODEL_GEN4_LARGE", PROVIDER_MODEL_GEN4_LARGE),
    ("PROVIDER_MODEL_GEN4_LITE", PROVIDER_MODEL_GEN4_LITE),
    ("PROVIDER_MODEL_CODE_GEN3", PROVIDER_MODEL_CODE_GEN3),
    ("ONNX_DOMAIN_STANDARD", ONNX_DOMAIN_STANDARD),
    ("ONNX_DOMAIN_ML", ONNX_DOMAIN_ML),
    ("ONNX_DOMAIN_CONTRIB", ONNX_DOMAIN_CONTRIB),
    ("STAGE_RERANK", STAGE_RERANK),
    ("RERANK_NUM_DOCS", RERANK_NUM_DOCS),
    ("RERANK_EXPLAIN", RERANK_EXPLAIN),
];

/// A mark `${name:X}` whose `X` is not a constant of this crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownName(pub String);

impl std::fmt::Display for UnknownName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unknown name mark ${{name:{}}}", self.0)
    }
}

impl std::error::Error for UnknownName {}

/// The opening of a mark.
const OPEN: &str = "${name:";

/// `text` with every mark `${name:X}` replaced by the constant `X`: test data and data files keep the marks, so that
/// only this crate holds the literals.
///
/// # Errors
///
/// [`UnknownName`] for a mark that names no constant.
pub fn expand(text: &str) -> Result<String, UnknownName> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(OPEN) {
        let after = &rest[at + OPEN.len()..];
        let Some(end) = after.find('}') else { break };
        let name = &after[..end];
        let value = ALL
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| *v)
            .ok_or_else(|| UnknownName(name.to_owned()))?;
        out.push_str(&rest[..at]);
        out.push_str(value);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// [`expand`] for text that lives as long as the program, such as `include_str!` of test data: the same text when it
/// has no marks, and otherwise the expanded copy, kept for the rest of the run.
///
/// # Panics
///
/// On a mark that names no constant, which is a defect of the data.
#[must_use]
pub fn expand_static(text: &'static str) -> &'static str {
    if !text.contains(OPEN) {
        return text;
    }
    match expand(text) {
        Ok(expanded) => Box::leak(expanded.into_boxed_str()),
        Err(e) => panic!("{e}"),
    }
}
