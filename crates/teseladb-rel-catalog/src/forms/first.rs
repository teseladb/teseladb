//! Written by `scripts/gen-rel-forms.py`: do not edit.

use super::*;

form!(PgProc, pg_proc, PROCEDURE_RELATION_ID, {
    oid: Oid,
    proname: String,
    pronamespace: Oid,
    proowner: Oid,
    prolang: Oid,
    procost: f32,
    prorows: f32,
    provariadic: Oid,
    prosupport: Oid,
    prokind: u8,
    prosecdef: bool,
    proleakproof: bool,
    proisstrict: bool,
    proretset: bool,
    provolatile: u8,
    proparallel: u8,
    pronargs: i16,
    pronargdefaults: i16,
    prorettype: Oid,
    proargtypes: Vector<Oid>,
    proallargtypes: Option<Vec<Oid>>,
    proargmodes: Option<Vec<u8>>,
    proargnames: Option<Vec<String>>,
    proargdefaults: Option<String>,
    protrftypes: Option<Vec<Oid>>,
    prosrc: String,
    probin: Option<String>,
    prosqlbody: Option<String>,
    proconfig: Option<Vec<String>>,
    proacl: Option<Datum>,
});

form!(PgType, pg_type, TYPE_RELATION_ID, {
    oid: Oid,
    typname: String,
    typnamespace: Oid,
    typowner: Oid,
    typlen: i16,
    typbyval: bool,
    typtype: u8,
    typcategory: u8,
    typispreferred: bool,
    typisdefined: bool,
    typdelim: u8,
    typrelid: Oid,
    typsubscript: Oid,
    typelem: Oid,
    typarray: Oid,
    typinput: Oid,
    typoutput: Oid,
    typreceive: Oid,
    typsend: Oid,
    typmodin: Oid,
    typmodout: Oid,
    typanalyze: Oid,
    typalign: u8,
    typstorage: u8,
    typnotnull: bool,
    typbasetype: Oid,
    typtypmod: i32,
    typndims: i32,
    typcollation: Oid,
    typdefaultbin: Option<String>,
    typdefault: Option<String>,
    typacl: Option<Datum>,
});

form!(PgAttribute, pg_attribute, ATTRIBUTE_RELATION_ID, {
    attrelid: Oid,
    attname: String,
    atttypid: Oid,
    attlen: i16,
    attnum: i16,
    atttypmod: i32,
    attndims: i16,
    attbyval: bool,
    attalign: u8,
    attstorage: u8,
    attcompression: u8,
    attnotnull: bool,
    atthasdef: bool,
    atthasmissing: bool,
    attidentity: u8,
    attgenerated: u8,
    attisdropped: bool,
    attislocal: bool,
    attinhcount: i16,
    attcollation: Oid,
    attstattarget: Option<i16>,
    attacl: Option<Datum>,
    attoptions: Option<Vec<String>>,
    attfdwoptions: Option<Vec<String>>,
    attmissingval: Option<Datum>,
});

form!(PgClass, pg_class, RELATION_RELATION_ID, {
    oid: Oid,
    relname: String,
    relnamespace: Oid,
    reltype: Oid,
    reloftype: Oid,
    relowner: Oid,
    relam: Oid,
    relfilenode: Oid,
    reltablespace: Oid,
    relpages: i32,
    reltuples: f32,
    relallvisible: i32,
    relallfrozen: i32,
    reltoastrelid: Oid,
    relhasindex: bool,
    relisshared: bool,
    relpersistence: u8,
    relkind: u8,
    relnatts: i16,
    relchecks: i16,
    relhasrules: bool,
    relhastriggers: bool,
    relhassubclass: bool,
    relrowsecurity: bool,
    relforcerowsecurity: bool,
    relispopulated: bool,
    relreplident: u8,
    relispartition: bool,
    relrewrite: Oid,
    relfrozenxid: Oid,
    relminmxid: Oid,
    relacl: Option<Datum>,
    reloptions: Option<Vec<String>>,
    relpartbound: Option<String>,
});

form!(PgAttrdef, pg_attrdef, ATTR_DEFAULT_RELATION_ID, {
    oid: Oid,
    adrelid: Oid,
    adnum: i16,
    adbin: String,
});

form!(PgConstraint, pg_constraint, CONSTRAINT_RELATION_ID, {
    oid: Oid,
    conname: String,
    connamespace: Oid,
    contype: u8,
    condeferrable: bool,
    condeferred: bool,
    conenforced: bool,
    convalidated: bool,
    conrelid: Oid,
    contypid: Oid,
    conindid: Oid,
    conparentid: Oid,
    confrelid: Oid,
    confupdtype: u8,
    confdeltype: u8,
    confmatchtype: u8,
    conislocal: bool,
    coninhcount: i16,
    connoinherit: bool,
    conperiod: bool,
    conkey: Option<Vec<i16>>,
    confkey: Option<Vec<i16>>,
    conpfeqop: Option<Vec<Oid>>,
    conppeqop: Option<Vec<Oid>>,
    conffeqop: Option<Vec<Oid>>,
    confdelsetcols: Option<Vec<i16>>,
    conexclop: Option<Vec<Oid>>,
    conbin: Option<String>,
});

form!(PgInherits, pg_inherits, INHERITS_RELATION_ID, {
    inhrelid: Oid,
    inhparent: Oid,
    inhseqno: i32,
    inhdetachpending: bool,
});

form!(PgIndex, pg_index, INDEX_RELATION_ID, {
    indexrelid: Oid,
    indrelid: Oid,
    indnatts: i16,
    indnkeyatts: i16,
    indisunique: bool,
    indnullsnotdistinct: bool,
    indisprimary: bool,
    indisexclusion: bool,
    indimmediate: bool,
    indisclustered: bool,
    indisvalid: bool,
    indcheckxmin: bool,
    indisready: bool,
    indislive: bool,
    indisreplident: bool,
    indkey: Vector<i16>,
    indcollation: Vector<Oid>,
    indclass: Vector<Oid>,
    indoption: Vector<i16>,
    indexprs: Option<String>,
    indpred: Option<String>,
});

form!(PgOperator, pg_operator, OPERATOR_RELATION_ID, {
    oid: Oid,
    oprname: String,
    oprnamespace: Oid,
    oprowner: Oid,
    oprkind: u8,
    oprcanmerge: bool,
    oprcanhash: bool,
    oprleft: Oid,
    oprright: Oid,
    oprresult: Oid,
    oprcom: Oid,
    oprnegate: Oid,
    oprcode: Oid,
    oprrest: Oid,
    oprjoin: Oid,
});

form!(PgOpfamily, pg_opfamily, OPERATOR_FAMILY_RELATION_ID, {
    oid: Oid,
    opfmethod: Oid,
    opfname: String,
    opfnamespace: Oid,
    opfowner: Oid,
});

form!(PgOpclass, pg_opclass, OPERATOR_CLASS_RELATION_ID, {
    oid: Oid,
    opcmethod: Oid,
    opcname: String,
    opcnamespace: Oid,
    opcowner: Oid,
    opcfamily: Oid,
    opcintype: Oid,
    opcdefault: bool,
    opckeytype: Oid,
});

form!(PgAm, pg_am, ACCESS_METHOD_RELATION_ID, {
    oid: Oid,
    amname: String,
    amhandler: Oid,
    amtype: u8,
});

form!(PgAmop, pg_amop, ACCESS_METHOD_OPERATOR_RELATION_ID, {
    oid: Oid,
    amopfamily: Oid,
    amoplefttype: Oid,
    amoprighttype: Oid,
    amopstrategy: i16,
    amoppurpose: u8,
    amopopr: Oid,
    amopmethod: Oid,
    amopsortfamily: Oid,
});

form!(PgAmproc, pg_amproc, ACCESS_METHOD_PROCEDURE_RELATION_ID, {
    oid: Oid,
    amprocfamily: Oid,
    amproclefttype: Oid,
    amprocrighttype: Oid,
    amprocnum: i16,
    amproc: Oid,
});

form!(PgLanguage, pg_language, LANGUAGE_RELATION_ID, {
    oid: Oid,
    lanname: String,
    lanowner: Oid,
    lanispl: bool,
    lanpltrusted: bool,
    lanplcallfoid: Oid,
    laninline: Oid,
    lanvalidator: Oid,
    lanacl: Option<Datum>,
});

form!(PgLargeobjectMetadata, pg_largeobject_metadata, LARGE_OBJECT_METADATA_RELATION_ID, {
    oid: Oid,
    lomowner: Oid,
    lomacl: Option<Datum>,
});

form!(PgLargeobject, pg_largeobject, LARGE_OBJECT_RELATION_ID, {
    loid: Oid,
    pageno: i32,
    data: Option<Datum>,
});

form!(PgAggregate, pg_aggregate, AGGREGATE_RELATION_ID, {
    aggfnoid: Oid,
    aggkind: u8,
    aggnumdirectargs: i16,
    aggtransfn: Oid,
    aggfinalfn: Oid,
    aggcombinefn: Oid,
    aggserialfn: Oid,
    aggdeserialfn: Oid,
    aggmtransfn: Oid,
    aggminvtransfn: Oid,
    aggmfinalfn: Oid,
    aggfinalextra: bool,
    aggmfinalextra: bool,
    aggfinalmodify: u8,
    aggmfinalmodify: u8,
    aggsortop: Oid,
    aggtranstype: Oid,
    aggtransspace: i32,
    aggmtranstype: Oid,
    aggmtransspace: i32,
    agginitval: Option<String>,
    aggminitval: Option<String>,
});

form!(PgStatistic, pg_statistic, STATISTIC_RELATION_ID, {
    starelid: Oid,
    staattnum: i16,
    stainherit: bool,
    stanullfrac: f32,
    stawidth: i32,
    stadistinct: f32,
    stakind1: i16,
    stakind2: i16,
    stakind3: i16,
    stakind4: i16,
    stakind5: i16,
    staop1: Oid,
    staop2: Oid,
    staop3: Oid,
    staop4: Oid,
    staop5: Oid,
    stacoll1: Oid,
    stacoll2: Oid,
    stacoll3: Oid,
    stacoll4: Oid,
    stacoll5: Oid,
    stanumbers1: Option<Vec<f32>>,
    stanumbers2: Option<Vec<f32>>,
    stanumbers3: Option<Vec<f32>>,
    stanumbers4: Option<Vec<f32>>,
    stanumbers5: Option<Vec<f32>>,
    stavalues1: Option<Datum>,
    stavalues2: Option<Datum>,
    stavalues3: Option<Datum>,
    stavalues4: Option<Datum>,
    stavalues5: Option<Datum>,
});

form!(PgStatisticExt, pg_statistic_ext, STATISTIC_EXT_RELATION_ID, {
    oid: Oid,
    stxrelid: Oid,
    stxname: String,
    stxnamespace: Oid,
    stxowner: Oid,
    stxkeys: Vector<i16>,
    stxstattarget: Option<i16>,
    stxkind: Vec<u8>,
    stxexprs: Option<String>,
});

form!(PgStatisticExtData, pg_statistic_ext_data, STATISTIC_EXT_DATA_RELATION_ID, {
    stxoid: Oid,
    stxdinherit: bool,
    stxdndistinct: Option<Datum>,
    stxddependencies: Option<Datum>,
    stxdmcv: Option<Datum>,
    stxdexpr: Option<Datum>,
});

form!(PgRewrite, pg_rewrite, REWRITE_RELATION_ID, {
    oid: Oid,
    rulename: String,
    ev_class: Oid,
    ev_type: u8,
    ev_enabled: u8,
    is_instead: bool,
    ev_qual: String,
    ev_action: String,
});

form!(PgTrigger, pg_trigger, TRIGGER_RELATION_ID, {
    oid: Oid,
    tgrelid: Oid,
    tgparentid: Oid,
    tgname: String,
    tgfoid: Oid,
    tgtype: i16,
    tgenabled: u8,
    tgisinternal: bool,
    tgconstrrelid: Oid,
    tgconstrindid: Oid,
    tgconstraint: Oid,
    tgdeferrable: bool,
    tginitdeferred: bool,
    tgnargs: i16,
    tgattr: Vector<i16>,
    tgargs: Option<Datum>,
    tgqual: Option<String>,
    tgoldtable: Option<String>,
    tgnewtable: Option<String>,
});

form!(PgEventTrigger, pg_event_trigger, EVENT_TRIGGER_RELATION_ID, {
    oid: Oid,
    evtname: String,
    evtevent: String,
    evtowner: Oid,
    evtfoid: Oid,
    evtenabled: u8,
    evttags: Option<Vec<String>>,
});

form!(PgDescription, pg_description, DESCRIPTION_RELATION_ID, {
    objoid: Oid,
    classoid: Oid,
    objsubid: i32,
    description: String,
});

form!(PgCast, pg_cast, CAST_RELATION_ID, {
    oid: Oid,
    castsource: Oid,
    casttarget: Oid,
    castfunc: Oid,
    castcontext: u8,
    castmethod: u8,
});

form!(PgEnum, pg_enum, ENUM_RELATION_ID, {
    oid: Oid,
    enumtypid: Oid,
    enumsortorder: f32,
    enumlabel: String,
});

form!(PgNamespace, pg_namespace, NAMESPACE_RELATION_ID, {
    oid: Oid,
    nspname: String,
    nspowner: Oid,
    nspacl: Option<Datum>,
});

form!(PgConversion, pg_conversion, CONVERSION_RELATION_ID, {
    oid: Oid,
    conname: String,
    connamespace: Oid,
    conowner: Oid,
    conforencoding: i32,
    contoencoding: i32,
    conproc: Oid,
    condefault: bool,
});

form!(PgDepend, pg_depend, DEPEND_RELATION_ID, {
    classid: Oid,
    objid: Oid,
    objsubid: i32,
    refclassid: Oid,
    refobjid: Oid,
    refobjsubid: i32,
    deptype: u8,
});

form!(PgDatabase, pg_database, DATABASE_RELATION_ID, {
    oid: Oid,
    datname: String,
    datdba: Oid,
    encoding: i32,
    datlocprovider: u8,
    datistemplate: bool,
    datallowconn: bool,
    dathasloginevt: bool,
    datconnlimit: i32,
    datfrozenxid: Oid,
    datminmxid: Oid,
    dattablespace: Oid,
    datcollate: String,
    datctype: String,
    datlocale: Option<String>,
    daticurules: Option<String>,
    datcollversion: Option<String>,
    datacl: Option<Datum>,
});

form!(PgDbRoleSetting, pg_db_role_setting, DB_ROLE_SETTING_RELATION_ID, {
    setdatabase: Oid,
    setrole: Oid,
    setconfig: Option<Vec<String>>,
});

form!(PgTablespace, pg_tablespace, TABLE_SPACE_RELATION_ID, {
    oid: Oid,
    spcname: String,
    spcowner: Oid,
    spcacl: Option<Datum>,
    spcoptions: Option<Vec<String>>,
});

form!(PgAuthid, pg_authid, AUTH_ID_RELATION_ID, {
    oid: Oid,
    rolname: String,
    rolsuper: bool,
    rolinherit: bool,
    rolcreaterole: bool,
    rolcreatedb: bool,
    rolcanlogin: bool,
    rolreplication: bool,
    rolbypassrls: bool,
    rolconnlimit: i32,
    rolpassword: Option<String>,
    rolvaliduntil: Option<i64>,
});

form!(PgAuthMembers, pg_auth_members, AUTH_MEM_RELATION_ID, {
    oid: Oid,
    roleid: Oid,
    member: Oid,
    grantor: Oid,
    admin_option: bool,
    inherit_option: bool,
    set_option: bool,
});

form!(PgShdepend, pg_shdepend, SHARED_DEPEND_RELATION_ID, {
    dbid: Oid,
    classid: Oid,
    objid: Oid,
    objsubid: i32,
    refclassid: Oid,
    refobjid: Oid,
    deptype: u8,
});
