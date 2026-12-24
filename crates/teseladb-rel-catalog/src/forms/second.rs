//! Written by `scripts/gen-rel-forms.py`: do not edit.

use super::*;

form!(PgShdescription, pg_shdescription, SHARED_DESCRIPTION_RELATION_ID, {
    objoid: Oid,
    classoid: Oid,
    description: String,
});

form!(PgTsConfig, pg_ts_config, TSCONFIG_RELATION_ID, {
    oid: Oid,
    cfgname: String,
    cfgnamespace: Oid,
    cfgowner: Oid,
    cfgparser: Oid,
});

form!(PgTsConfigMap, pg_ts_config_map, TSCONFIG_MAP_RELATION_ID, {
    mapcfg: Oid,
    maptokentype: i32,
    mapseqno: i32,
    mapdict: Oid,
});

form!(PgTsDict, pg_ts_dict, TSDICTIONARY_RELATION_ID, {
    oid: Oid,
    dictname: String,
    dictnamespace: Oid,
    dictowner: Oid,
    dicttemplate: Oid,
    dictinitoption: Option<String>,
});

form!(PgTsParser, pg_ts_parser, TSPARSER_RELATION_ID, {
    oid: Oid,
    prsname: String,
    prsnamespace: Oid,
    prsstart: Oid,
    prstoken: Oid,
    prsend: Oid,
    prsheadline: Oid,
    prslextype: Oid,
});

form!(PgTsTemplate, pg_ts_template, TSTEMPLATE_RELATION_ID, {
    oid: Oid,
    tmplname: String,
    tmplnamespace: Oid,
    tmplinit: Oid,
    tmpllexize: Oid,
});

form!(PgExtension, pg_extension, EXTENSION_RELATION_ID, {
    oid: Oid,
    extname: String,
    extowner: Oid,
    extnamespace: Oid,
    extrelocatable: bool,
    extversion: String,
    extconfig: Option<Vec<Oid>>,
    extcondition: Option<Vec<String>>,
});

form!(PgForeignDataWrapper, pg_foreign_data_wrapper, FOREIGN_DATA_WRAPPER_RELATION_ID, {
    oid: Oid,
    fdwname: String,
    fdwowner: Oid,
    fdwhandler: Oid,
    fdwvalidator: Oid,
    fdwconnection: Oid,
    fdwacl: Option<Datum>,
    fdwoptions: Option<Vec<String>>,
});

form!(PgForeignServer, pg_foreign_server, FOREIGN_SERVER_RELATION_ID, {
    oid: Oid,
    srvname: String,
    srvowner: Oid,
    srvfdw: Oid,
    srvtype: Option<String>,
    srvversion: Option<String>,
    srvacl: Option<Datum>,
    srvoptions: Option<Vec<String>>,
});

form!(PgUserMapping, pg_user_mapping, USER_MAPPING_RELATION_ID, {
    oid: Oid,
    umuser: Oid,
    umserver: Oid,
    umoptions: Option<Vec<String>>,
});

form!(PgForeignTable, pg_foreign_table, FOREIGN_TABLE_RELATION_ID, {
    ftrelid: Oid,
    ftserver: Oid,
    ftoptions: Option<Vec<String>>,
});

form!(PgPolicy, pg_policy, POLICY_RELATION_ID, {
    oid: Oid,
    polname: String,
    polrelid: Oid,
    polcmd: u8,
    polpermissive: bool,
    polroles: Vec<Oid>,
    polqual: Option<String>,
    polwithcheck: Option<String>,
});

form!(PgReplicationOrigin, pg_replication_origin, REPLICATION_ORIGIN_RELATION_ID, {
    roident: Oid,
    roname: String,
});

form!(PgDefaultAcl, pg_default_acl, DEFAULT_ACL_RELATION_ID, {
    oid: Oid,
    defaclrole: Oid,
    defaclnamespace: Oid,
    defaclobjtype: u8,
    defaclacl: Option<Datum>,
});

form!(PgInitPrivs, pg_init_privs, INIT_PRIVS_RELATION_ID, {
    objoid: Oid,
    classoid: Oid,
    objsubid: i32,
    privtype: u8,
    initprivs: Option<Datum>,
});

form!(PgSeclabel, pg_seclabel, SEC_LABEL_RELATION_ID, {
    objoid: Oid,
    classoid: Oid,
    objsubid: i32,
    provider: String,
    label: String,
});

form!(PgShseclabel, pg_shseclabel, SHARED_SEC_LABEL_RELATION_ID, {
    objoid: Oid,
    classoid: Oid,
    provider: String,
    label: String,
});

form!(PgCollation, pg_collation, COLLATION_RELATION_ID, {
    oid: Oid,
    collname: String,
    collnamespace: Oid,
    collowner: Oid,
    collprovider: u8,
    collisdeterministic: bool,
    collencoding: i32,
    collcollate: Option<String>,
    collctype: Option<String>,
    colllocale: Option<String>,
    collicurules: Option<String>,
    collversion: Option<String>,
});

form!(PgParameterAcl, pg_parameter_acl, PARAMETER_ACL_RELATION_ID, {
    oid: Oid,
    parname: String,
    paracl: Option<Datum>,
});

form!(PgPartitionedTable, pg_partitioned_table, PARTITIONED_RELATION_ID, {
    partrelid: Oid,
    partstrat: u8,
    partnatts: i16,
    partdefid: Oid,
    partattrs: Vector<i16>,
    partclass: Vector<Oid>,
    partcollation: Vector<Oid>,
    partexprs: Option<String>,
});

form!(PgRange, pg_range, RANGE_RELATION_ID, {
    rngtypid: Oid,
    rngsubtype: Oid,
    rngmultitypid: Oid,
    rngcollation: Oid,
    rngsubopc: Oid,
    rngconstruct2: Oid,
    rngconstruct3: Oid,
    rngmltconstruct0: Oid,
    rngmltconstruct1: Oid,
    rngmltconstruct2: Oid,
    rngcanonical: Oid,
    rngsubdiff: Oid,
});

form!(PgTransform, pg_transform, TRANSFORM_RELATION_ID, {
    oid: Oid,
    trftype: Oid,
    trflang: Oid,
    trffromsql: Oid,
    trftosql: Oid,
});

form!(PgSequence, pg_sequence, SEQUENCE_RELATION_ID, {
    seqrelid: Oid,
    seqtypid: Oid,
    seqstart: i64,
    seqincrement: i64,
    seqmax: i64,
    seqmin: i64,
    seqcache: i64,
    seqcycle: bool,
});

form!(PgPublication, pg_publication, PUBLICATION_RELATION_ID, {
    oid: Oid,
    pubname: String,
    pubowner: Oid,
    puballtables: bool,
    puballsequences: bool,
    pubinsert: bool,
    pubupdate: bool,
    pubdelete: bool,
    pubtruncate: bool,
    pubviaroot: bool,
    pubgencols: u8,
});

form!(PgPublicationNamespace, pg_publication_namespace, PUBLICATION_NAMESPACE_RELATION_ID, {
    oid: Oid,
    pnpubid: Oid,
    pnnspid: Oid,
});

form!(PgPublicationRel, pg_publication_rel, PUBLICATION_REL_RELATION_ID, {
    oid: Oid,
    prpubid: Oid,
    prrelid: Oid,
    prexcept: bool,
    prqual: Option<String>,
    prattrs: Option<Vector<i16>>,
});

form!(PgSubscription, pg_subscription, SUBSCRIPTION_RELATION_ID, {
    oid: Oid,
    subdbid: Oid,
    subskiplsn: i64,
    subname: String,
    subowner: Oid,
    subenabled: bool,
    subbinary: bool,
    substream: u8,
    subtwophasestate: u8,
    subdisableonerr: bool,
    subpasswordrequired: bool,
    subrunasowner: bool,
    subfailover: bool,
    subretaindeadtuples: bool,
    submaxretention: i32,
    subretentionactive: bool,
    subserver: Oid,
    subconninfo: Option<String>,
    subslotname: Option<String>,
    subsynccommit: String,
    subwalrcvtimeout: String,
    subpublications: Vec<String>,
    suborigin: Option<String>,
});

form!(PgSubscriptionRel, pg_subscription_rel, SUBSCRIPTION_REL_RELATION_ID, {
    srsubid: Oid,
    srrelid: Oid,
    srsubstate: u8,
    srsublsn: Option<i64>,
});
