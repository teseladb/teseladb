== 8804614977282464226
ALTER COLLATION "en_US" REFRESH VERSION;
== -3110201829448704570
ALTER COLLATION test0 RENAME TO test11;
== -4902436532451499247
ALTER COLLATION test11 OWNER TO nonsense;
== 4188566338436043404
ALTER FUNCTION functest_B_3(int) COST 100;
== 4586582398896690678
ALTER FUNCTION functest_C_1(int) IMMUTABLE;
== -3136352964165540932
ALTER FUNCTION functest_E_1(int) LEAKPROOF;
== -8394972874950683104
ALTER FUNCTION functest_E_1(int) NOT LEAKPROOF;
== 2237838551204514503
ALTER FUNCTION functest_E_2(int) STABLE;
== -2242232538195779151
ALTER FUNCTION functest_F_2(int) STRICT;
== -4662902161656444558
ALTER FUNCTION functest_F_3(int) CALLED ON NULL INPUT;
== 5756177851969488762
ALTER FUNCTION my_int_eq(int, int) SUPPORT test_support_func;
== -2001865821169829048
ALTER FUNCTION ptest1(text) VOLATILE;
== -4012300883662215539
ALTER INDEX attmp_idx ALTER COLUMN 2 SET STATISTICS -1;
== -6894912721257677459
ALTER INDEX t_a_idx ATTACH PARTITION tp_pkey;
== 7667129606937749447
ALTER OPERATOR & (bit, bit) SET ("Restrict" = _int_contsel, "Join" = _int_contjoinsel);
== 1308872845822784724
ALTER OPERATOR === (boolean, boolean) SET (JOIN = NONE);
== -3747546409690054575
ALTER OPERATOR === (boolean, boolean) SET (RESTRICT = NONE, JOIN = NONE);
== -7814290406337628097
ALTER OPERATOR @!=(boolean, real) SET (COMMUTATOR = @=@);
== 5716816138510270321
ALTER OPERATOR @+@(int4, int4) SET SCHEMA alt_nsp2;
== -255883217757013702
ALTER OPERATOR @-@(int4, int4) SET SCHEMA alt_nsp2;
== 8953231183420012014
ALTER OPERATOR FAMILY alt_opf13 USING hash ADD FUNCTION 1 fn_opf13(int4);
== -2072094988641959322
ALTER OPERATOR FAMILY alt_opf4 USING btree ADD OPERATOR 1 < ;
== -1190277467601837919
ALTER OPERATOR FAMILY alt_opf4 USING btree ADD STORAGE invalid_storage;
== 1561955492445223181
ALTER OPERATOR FAMILY alt_opf9 USING gist ADD OPERATOR 1 < (int4, int4) FOR ORDER BY float_ops;
== -8164775256611668586
ALTER POLICY p1 ON document USING (true);
== -2730579966328978293
ALTER POLICY p1 ON t1 RENAME TO p1;
== 2992879389253635140
ALTER POLICY p2 ON s2 USING (x in (select a from s1 where b like '%d2%'));
== -2315624566414426735
ALTER RULE "_RETURN" ON rule_v1 RENAME TO abc;
== -8656175097277236269
ALTER SCHEMA testns OWNER TO regress_schemauser2;
== 506543127061309367
ALTER SEQUENCE itest6_a_seq OWNED BY NONE;
== -2765922787103923939
ALTER SEQUENCE sequence_test10 AS smallint MINVALUE -20000;
== 6807408766350258526
ALTER SEQUENCE sequence_test2 RESTART WITH 24
  INCREMENT BY 4 MAXVALUE 36 MINVALUE 5 CYCLE;
== -4631987472130136564
ALTER SEQUENCE sequence_test2 RESTART WITH 24
  NO CYCLE;
== 2406600709522271897
ALTER SEQUENCE sequence_test2 START WITH 1;
== 7964359450041142836
ALTER SEQUENCE serialTest1 CYCLE;
== 3199691980494036276
ALTER SEQUENCE ss1 OWNED BY deptest2.f1;
== -4161232308026538335
ALTER STATISTICS IF EXISTS ab1_a_b_stats SET STATISTICS 0;
== 4715981918312873846
ALTER TABLE FKTABLE ADD CONSTRAINT fk_con FOREIGN KEY(ftest1, ftest2) REFERENCES PKTABLE NOT VALID NOT ENFORCED;
== -8131816573341033543
ALTER TABLE FKTABLE ADD CONSTRAINT fkdd FOREIGN KEY(ftest1) REFERENCES pktable
  ON DELETE CASCADE ON UPDATE NO ACTION DEFERRABLE INITIALLY DEFERRED;
== 3587637055735992207
ALTER TABLE FKTABLE ADD CONSTRAINT fknd FOREIGN KEY(ftest1) REFERENCES pktable
  ON DELETE CASCADE ON UPDATE NO ACTION NOT DEFERRABLE;
== 6642055055966041704
ALTER TABLE FKTABLE ALTER CONSTRAINT fk_con NOT ENFORCED NOT DEFERRABLE;
== 694525818576943963
ALTER TABLE FKTABLE ALTER CONSTRAINT fkdi2 DEFERRABLE INITIALLY IMMEDIATE;
== 5780643463189468764
ALTER TABLE IF EXISTS tt8 ADD CHECK (f BETWEEN 0 AND 10);
== -3518272555075880141
ALTER TABLE T ADD COLUMN c1 TIMESTAMP DEFAULT now();
== 3650356080979644932
ALTER TABLE T ADD COLUMN c_bigint BIGINT NOT NULL DEFAULT -1;
== 6784763261033924214
ALTER TABLE T ADD COLUMN c_interval INTERVAL DEFAULT '1 day',
              ALTER COLUMN c_time SET DEFAULT '23:59:59';
== 2991613504116848595
ALTER TABLE T ADD COLUMN c_num NUMERIC DEFAULT 1.00000000001,
              ALTER COLUMN c_big SET DEFAULT -9999999999999999;
== 2449366145055431473
ALTER TABLE T ADD COLUMN c_small SMALLINT DEFAULT -5,
              ADD COLUMN c_small_null SMALLINT,
              ALTER COLUMN c_array
                  SET DEFAULT '{"This", "is", "no", "fantasy"}';
== -6790089651755116714
ALTER TABLE T ADD COLUMN c_time TIME DEFAULT '12:00:00',
              ALTER COLUMN c_num SET DEFAULT 2.000000000000002;
== 7837203724684402635
ALTER TABLE a_star* ADD COLUMN a text;
== 4616159135326882065
ALTER TABLE a_star* RENAME COLUMN a TO aa;
== 5932732158581374618
ALTER TABLE ab1 ALTER a SET STATISTICS 0;
== 7614206309127290985
ALTER TABLE alter_table_under_transition_tables
  ALTER COLUMN name TYPE int USING name::integer;
== 6323903653965787425
ALTER TABLE atnotnull1
  ADD COLUMN a INT,
  ALTER a SET NOT NULL;
== 5454204009037951812
ALTER TABLE attdrop_test ALTER COLUMN key SET (n_distinct = 100);
== 6870220740417213416
ALTER TABLE attmp ADD COLUMN s path;
== -2864829517067821067
ALTER TABLE attmp ADD COLUMN w interval;
== 6379276332230505692
ALTER TABLE attmp SET UNLOGGED;
== 718195836172439658
ALTER TABLE attmp3 add constraint attmpconstr foreign key (a) references attmp2 match full NOT VALID;
== -6301095526930284097
ALTER TABLE attmp3 add constraint attmpconstr foreign key(a) references attmp2(b) match full;
== 4164718017470733168
ALTER TABLE attmp7 ADD CONSTRAINT identity CHECK (b = boo(b));
== -1718135766144949198
ALTER TABLE b1 ENABLE ROW LEVEL SECURITY;
== 2614154514184735930
ALTER TABLE circles ADD EXCLUDE USING gist
  (c1 WITH &&, (c2::circle) WITH &&);
== -1917296746265170664
ALTER TABLE clstr_tst CLUSTER ON clstr_tst_b_c;
== -5799429142373519639
ALTER TABLE clstr_tst SET WITHOUT CLUSTER;
== -6308455499972987654
ALTER TABLE cmdata2 ALTER COLUMN f1 SET COMPRESSION default;
== 5260414991448562204
ALTER TABLE cmdata2 ALTER COLUMN f1 TYPE int USING f1::integer;
== -1829372833933625859
ALTER TABLE cmpart2 ALTER COLUMN f1 SET COMPRESSION lz4;
== 332755092965853792
ALTER TABLE comment ENABLE ROW LEVEL SECURITY;
== -5688300790270102470
ALTER TABLE ctlt2 ALTER COLUMN c SET STORAGE EXTERNAL;
== 5118483110987390575
ALTER TABLE cwi_test ADD PRIMARY KEY USING INDEX cwi_a_nnd;
== -7636820052532107773
ALTER TABLE document ADD COLUMN dnotes text DEFAULT '';
== 5541035347676470591
ALTER TABLE document ENABLE ROW LEVEL SECURITY;
== -6791369508498187226
ALTER TABLE errtst_child_fastdef ADD COLUMN data int NOT NULL DEFAULT 0;
== 4857237714428266242
ALTER TABLE errtst_child_fastdef ADD CONSTRAINT errtest_child_fastdef_data_check CHECK (data < 10);
== 7509172952277317442
ALTER TABLE fail_part ALTER b TYPE char (2) COLLATE "POSIX";
== 8465016422470177002
ALTER TABLE fd_pt1 ALTER COLUMN c8 SET DATA TYPE text;
== 2909471405832841802
ALTER TABLE fd_pt1 ALTER COLUMN c8 TYPE char(10) USING '0';
== -5548437600439660464
ALTER TABLE fd_pt1 RENAME CONSTRAINT fd_pt1chk3 TO f2_check;
== 1311508810384225217
ALTER TABLE fd_pt2_1 ADD c4 char;
== -2398259288693114176
ALTER TABLE fk ADD FOREIGN KEY (a) REFERENCES pk ON UPDATE CASCADE ON DELETE CASCADE;
== -1316957200134882635
ALTER TABLE fk ADD FOREIGN KEY (a) REFERENCES pk ON UPDATE SET DEFAULT ON DELETE SET DEFAULT;
== -8290789030551200920
ALTER TABLE fk_partitioned_fk ADD FOREIGN KEY (a, b)
  REFERENCES fk_notpartitioned_pk
  ON DELETE SET NULL (a);
== -6297864984952336910
ALTER TABLE fk_partitioned_fk ADD FOREIGN KEY (a, b)
  REFERENCES fk_notpartitioned_pk MATCH SIMPLE
  ON DELETE SET NULL ON UPDATE SET NULL;
== 4626208650480278721
ALTER TABLE gtest20d ALTER COLUMN b SET EXPRESSION AS (a * 2::bigint);
== -3405635078970208482
ALTER TABLE gtest21d ADD COLUMN b INT GENERATED ALWAYS AS (a * 10) VIRTUAL NOT NULL;
== 6320084536159045617
ALTER TABLE gtest29 ALTER COLUMN a DROP EXPRESSION IF EXISTS;
== -4121702618358261321
ALTER TABLE gtest29 ALTER COLUMN a DROP EXPRESSION;
== 5851513637058350634
ALTER TABLE gtestnn_parent ALTER COLUMN f3 SET EXPRESSION AS (nullif(f1, 2) + nullif(f2, 11));
== -3875919156539647534
ALTER TABLE has_volatile ADD col3 timestamptz DEFAULT current_timestamp;
== 5502977609584533191
ALTER TABLE has_volatile ADD col4 int DEFAULT (random() * 10000)::int;
== -1342839345707571288
ALTER TABLE has_volatile ADD col7 int GENERATED ALWAYS AS (55) stored;
== 9017612977278324595
ALTER TABLE heaptable SET ACCESS METHOD DEFAULT, SET ACCESS METHOD heap2;
== 3977290695159454202
ALTER TABLE inhta ADD COLUMN i int, ADD COLUMN j bigint DEFAULT 1;
== 7038857048439619642
ALTER TABLE itest18 SET LOGGED;
== -2919047595994046531
ALTER TABLE itest18 SET UNLOGGED, ALTER COLUMN a ADD GENERATED ALWAYS AS IDENTITY;
== 8217920282131380763
ALTER TABLE itest3
  ADD COLUMN c int GENERATED BY DEFAULT AS IDENTITY,
  ALTER COLUMN c SET GENERATED ALWAYS;
== 6026315866682643311
ALTER TABLE itest4 ALTER COLUMN a DROP IDENTITY IF EXISTS;
== 5579324776140956683
ALTER TABLE itest6 ALTER COLUMN a SET GENERATED BY DEFAULT SET INCREMENT BY 2 SET START WITH 100 RESTART;
== 4815535262872039459
ALTER TABLE itest8
  ADD COLUMN f3 int NOT NULL,
  ALTER COLUMN f3 ADD GENERATED ALWAYS AS IDENTITY,
  ALTER COLUMN f3 SET GENERATED BY DEFAULT SET INCREMENT 10;
== 81499312470360943
ALTER TABLE lt1 ADD PRIMARY KEY (a);
== -4346509580687915592
ALTER TABLE m ADD UNIQUE (k);
== -778546184203326086
ALTER TABLE no_index_cleanup SET (vacuum_index_cleanup = off,
    toast.vacuum_index_cleanup = yes);
== 7362345604930426136
ALTER TABLE notnull_tbl1 ADD CONSTRAINT nn1 NOT NULL a NOT VALID NO INHERIT;
== 6755807770459761320
ALTER TABLE notnull_tbl1 ADD NOT NULL a NOT VALID,
	ADD NOT NULL b NOT VALID;
== -5515745823155058083
ALTER TABLE persons ADD COLUMN comment text;
== -1823324881084945472
ALTER TABLE persons ALTER COLUMN name TYPE varchar;
== -4160701115571315566
ALTER TABLE pk5 DROP COLUMN b, DROP COLUMN c;
== 1913918427611668610
ALTER TABLE pp_nn_1 VALIDATE CONSTRAINT nn1;
== -7382805342976845925
ALTER TABLE r1 ADD c int GENERATED ALWAYS AS (a * 100) VIRTUAL;
== -4164590330307477692
ALTER TABLE r1 FORCE ROW LEVEL SECURITY;
== 3142780215762616379
ALTER TABLE r1 NO FORCE ROW LEVEL SECURITY;
== -3724906676047145388
ALTER TABLE r2 DISABLE ROW LEVEL SECURITY;
== 3404157392581064028
ALTER TABLE ref ADD FOREIGN KEY(f1,f2) REFERENCES pt;
== -1706795133564489981
ALTER TABLE ref ALTER CONSTRAINT ref_f1_f2_fkey
  DEFERRABLE INITIALLY DEFERRED;
== 3241680955000045931
ALTER TABLE regular_table DETACH PARTITION any_name FINALIZE;
== 5040504058712575419
ALTER TABLE rf_tbl_abcd_pk REPLICA IDENTITY NOTHING;
== 1584754354325685513
ALTER TABLE ruletest1 DISABLE RULE rule1;
== 422860070118443497
ALTER TABLE ruletest1 ENABLE REPLICA RULE rule1;
== 5280332099740308690
ALTER TABLE ruletest1 ENABLE RULE rule1;
== 16805926882408083
ALTER TABLE source OWNER TO regress_merge_privs;
== 7108183653897058835
ALTER TABLE sts_sch1.tbl ALTER COLUMN a TYPE SMALLINT;
== -8506599740172863067
ALTER TABLE t2 ADD COLUMN c domain3 default left(random()::text,3);
== -5488599613738309106
ALTER TABLE target ADD PRIMARY KEY (tid);
== 338547298912427173
ALTER TABLE target OWNER TO regress_merge_privs;
== 1025121923773177916
ALTER TABLE tbl ALTER c1 TYPE bigint;
== -1436432592009324350
ALTER TABLE temporal_fk_rng2rng
  ADD CONSTRAINT temporal_fk_rng2rng_fk
  FOREIGN KEY (parent_id, PERIOD valid_at)
  REFERENCES temporal_rng
  ON UPDATE NO ACTION;
== -3325412288798090035
ALTER TABLE temporal_rng3 ADD CONSTRAINT temporal_rng3_uq UNIQUE (id, valid_at WITHOUT OVERLAPS);
== -1873457934576964894
ALTER TABLE test_add_column
	ADD IF NOT EXISTS c6 integer;
== 2313264613862567985
ALTER TABLE test_add_column
	DROP IF EXISTS c6;
== 2478493894840818819
ALTER TABLE test_replica_identity REPLICA IDENTITY DEFAULT;
== -831250220683467360
ALTER TABLE testpub_tbl6 REPLICA IDENTITY FULL;
== 3076305351335318082
ALTER TABLE trgfire ENABLE TRIGGER tg;
== 1446529245321917696
ALTER TABLE tt7 DROP q;
== -7191058864463219426
ALTER TABLE tt7 NOT OF;
== 5149430018200632770
ALTER TABLE vtype
      ALTER b TYPE text USING b::text,
      ALTER c TYPE text USING c::text;
== 7688984161119038608
ALTER TABLE vtype ADD COLUMN b DOUBLE PRECISION DEFAULT 0.2;
== 7821735616922115676
ALTER TABLE vtype ADD COLUMN c BOOLEAN DEFAULT true;
== 2835857119802728297
ALTER TABLE vtype2 ADD COLUMN b varchar(10) DEFAULT 'xxx';
== 3007175713984010763
ALTER TABLE vtype2 ALTER COLUMN b TYPE varchar(20) USING b::varchar(20);
== 4406798712050326298
ALTER TYPE atcomp ALTER ATTRIBUTE a TYPE bigint CASCADE;
== -8752196476255065227
ALTER TYPE bogus RENAME VALUE 'good' to 'bad';
== -8611568298178507856
ALTER TYPE myvarchar SET (
    send = myvarcharsend,
    receive = myvarcharrecv,
    typmod_in = varchartypmodin,
    typmod_out = varchartypmodout,
    -- these are bogus, but it's safe as long as we don't use the type:
    analyze = ts_typanalyze,
    subscript = raw_array_subscript_handler
);
== 8365334983756212829
ALTER TYPE myvarchar SET (storage = plain);
== 944716343909001983
ALTER TYPE planets ADD VALUE 'pluto' AFTER 'zeus';
== -3067486905899787115
ALTER TYPE planets ADD VALUE IF NOT EXISTS 'pluto';
== -419178096033309487
ALTER TYPE test_type DROP ATTRIBUTE IF EXISTS c;
== 1788319747262599354
ALTER TYPE test_type RENAME ATTRIBUTE a TO aa;
== -7303222323622099438
ALTER TYPE test_type2 ADD ATTRIBUTE c text CASCADE;
== -6374808675656714638
ALTER TYPE test_type2 ALTER ATTRIBUTE b TYPE varchar CASCADE;
== 6725623583239093191
ALTER VIEW rw_view1 SET (check_option=local);
== 9187221886305745376
ALTER VIEW rw_view2 RESET (check_option);
== 4825177138992490169
ALTER VIEW rw_view2 SET (check_option=cascaded);
== 3033838324414212747
COMMENT ON COLUMN ctlt1.a IS 'A';
== 1880874775198620039
COMMENT ON CONSTRAINT constrname ON FKTABLE IS NULL;
== -7214037617236664769
COMMENT ON FUNCTION tg_hub_adjustslots(bpchar, integer, integer) IS NULL;
== 4678712495418248998
COMMENT ON INDEX six IS '';
== -8416235248836244447
COMMENT ON RULE rtest_v1_del ON rtest_v1 IS NULL;
== 5899141492041665189
COMMENT ON TABLE attmp IS NULL;
== 4045595080825864181
COMMENT ON TRIGGER no_such_trigger ON main_table IS 'wrong';
== 8726389794702343846
COMMENT ON TYPE bad IS 'bad comment';
== 968879849664021978
COMMENT ON VIEW toyemp IS NULL;
== -4341602698660039510
CREATE AGGREGATE mysum (int)
(
	stype = int,
	sfunc = int4pl,
	parallel = pear
);
== -2184667322256611217
CREATE AGGREGATE newcnt ("any") (
   sfunc = int8inc_any, stype = int8,
   support = int8inc_support,
   initcond = '0'
);
== -6396118339625124427
CREATE AGGREGATE schema_two.newton
  (BASETYPE = int, SFUNC = schema_two.add, STYPE = int);
== -368371130574031555
CREATE CAST (int4 AS casttesttype) WITH INOUT;
== 7118628551551506046
CREATE CAST (ri_ioint AS int4) WITH INOUT AS IMPLICIT;
== 9076759156427247503
CREATE CAST (text AS casttesttype) WITHOUT FUNCTION AS IMPLICIT;
== 7061583566284119173
CREATE COLLATION IF NOT EXISTS test0 FROM "C";
== -3655601729381204058
CREATE COLLATION coll_dup_chk (FROM = "C", VERSION = "1");
== 4692762708123639782
CREATE COLLATION coll_dup_chk (VERSION = '1', VERSION = "NONSENSE", LOCALE = '');
== 486956187473876231
CREATE CONVERSION myconv FOR 'LATIN1' TO 'UTF8' FROM iso8859_1_to_utf8;
== -7649339534364212608
CREATE DOMAIN atdomain AS atcomp DEFAULT NULL;
== 6482216203279516945
CREATE DOMAIN atdomain AS atcomp DEFAULT ROW(333)::atcomp;
== 4542937416368029520
CREATE DOMAIN domain4 AS text[]
  DEFAULT ('{"This", "is", "' || foo(4) || '","the", "real", "world"}')::TEXT[];
== -7315928667892505737
CREATE DOMAIN gtestdomainnn AS int CHECK (VALUE IS NOT NULL);
== -695093938473608647
CREATE DOMAIN int4_d as integer check (value <> 10);
== 5747754693415527530
CREATE DOMAIN jd1 AS json CHECK ((VALUE ->'a')::text <> '3');
== 4012837189891519868
CREATE DOMAIN jd2 AS jsonb CHECK ((VALUE ->'a') = '1'::jsonb);
== -5524520012429726833
CREATE DOMAIN jd3 AS text CHECK (VALUE <> 'a');
== -3319999409926949294
CREATE DOMAIN jd5 AS date CHECK (VALUE <> NULL);
== -7890390633626348317
CREATE DOMAIN priv_testdomain5a AS test8a CHECK ((VALUE).a > 0 AND ('(0,1)'::priv_testtype1).a >= 0);
== -3908617417429746232
CREATE DOMAIN queryfuncs_int AS int CHECK (1 / coalesce(VALUE, 0) = 0);
== -510479834287648639
CREATE DOMAIN rgb AS rainbow CHECK (VALUE IN ('red', 'green', 'blue'));
== -7943383488052768941
CREATE DOMAIN rta_dom AS boolean CHECK (rta_func());
== -363318397631194103
CREATE DOMAIN sqljson_char2 AS char(2) CHECK (VALUE NOT IN ('12'));
== 236759249527125299
CREATE DOMAIN testdomain_i AS int COLLATE "POSIX";
== -8663623418993521422
CREATE FUNCTION alter_op_test_fn(boolean, boolean)
RETURNS boolean AS $$ SELECT NULL::BOOLEAN; $$ LANGUAGE sql IMMUTABLE;
== 2666497006340506430
CREATE FUNCTION alter_table_under_transition_tables_upd_func()
  RETURNS TRIGGER
  LANGUAGE plpgsql
AS $$
BEGIN
  RAISE WARNING 'old table = %, new table = %',
                  (SELECT string_agg(id || '=' || name, ',') FROM d),
                  (SELECT string_agg(id || '=' || name, ',') FROM i);
  RAISE NOTICE 'one = %', (SELECT 1 FROM alter_table_under_transition_tables LIMIT 1);
  RETURN NULL;
END;
$$;
== -1844139028643235566
CREATE FUNCTION atfunc(int) RETURNS atcomp IMMUTABLE LANGUAGE plpgsql AS $$BEGIN RETURN ROW($1); END$$;
== -9159927597503675168
CREATE FUNCTION bar_int4_text(int4) RETURNS text LANGUAGE SQL AS
$$ SELECT ('bar'::text || $1::text); $$;
== -4690244387487844185
CREATE FUNCTION boo(int) RETURNS int IMMUTABLE STRICT LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE 'boo: %', $1; RETURN $1; END; $$;
== 3791441692924285966
CREATE FUNCTION comp() RETURNS TEXT
AS $$
BEGIN
  RETURN (SELECT CASE
               WHEN m.id = c.relfilenode THEN 'Unchanged'
               ELSE 'Rewritten'
               END
           FROM m, pg_class AS c, pg_namespace AS s
           WHERE c.relname = 't'
               AND c.relnamespace = s.oid
               AND s.nspname = 'fast_default');
END;
$$ LANGUAGE 'plpgsql';
== -2937139714049747371
CREATE FUNCTION create_and_insert() RETURNS VOID LANGUAGE sql AS $$
  create table ddl_test (f1 int);
  insert into ddl_test values (1.2);
$$;
== 6641776448385201404
CREATE FUNCTION dogrant_ok() RETURNS void LANGUAGE sql SECURITY DEFINER AS
	'GRANT regress_priv_group2 TO regress_priv_user5';
== 4002126604609469889
CREATE FUNCTION eatarray(x real[]) RETURNS real[]
LANGUAGE plpgsql STRICT IMMUTABLE AS $$
BEGIN
    x[1] := x[1] + 1;
    RETURN x;
END;
$$;
== 7197205415729541005
CREATE FUNCTION f_leak (text)
       RETURNS bool LANGUAGE 'plpgsql' COST 0.0000001
       AS 'BEGIN RAISE NOTICE ''f_leak => %'', $1; RETURN true; END';
== 5732063864834815525
CREATE FUNCTION fk_self_ref_before_del() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.id = 2 THEN
        GRANT SELECT ON fk_self_ref TO PUBLIC;
        REVOKE SELECT ON fk_self_ref FROM PUBLIC;
        DELETE FROM fk_self_ref WHERE parent_id = OLD.id;
    ELSIF OLD.id = 4 AND current_setting('fk_self_ref.fail', true) = 'on' THEN
        RAISE EXCEPTION 'fk_self_ref: deleting %', OLD.id;
    END IF;
    RETURN OLD;
END$$;
== 3289367567538261357
CREATE FUNCTION float8mi_int(float8, float8) RETURNS int AS
$$ SELECT CAST($1 - $2 AS INT); $$
LANGUAGE SQL;
== 2822516542368470891
CREATE FUNCTION fn_opf14 (int4) RETURNS BIGINT AS 'SELECT NULL::BIGINT;' LANGUAGE SQL;
== -4505771828972026024
CREATE FUNCTION foo_f() RETURNS SETOF foo AS
  $$ SELECT * FROM foo OFFSET 0 $$ LANGUAGE sql STABLE;
== 8721145420132606214
CREATE FUNCTION fp_cid_eq(int, int) RETURNS bool LANGUAGE plpgsql AS $$
BEGIN
    UPDATE fp_pk_cid SET v = v + 1 WHERE id OPERATOR(pg_catalog.=) $1;
    RETURN $1 OPERATOR(pg_catalog.=) $2;
END$$;
== 5077733063140117585
CREATE FUNCTION fp_vcast(fp_vch) RETURNS int LANGUAGE plpgsql AS $$
BEGIN
    IF $1.v = 1 THEN
        INSERT INTO fp_reentry_fk VALUES (row(2)::fp_vch);
    END IF;
    RETURN $1.v;
END$$;
== 2981828743493355627
CREATE FUNCTION func() RETURNS VOID AS
$$ ALTER SUBSCRIPTION regress_testsub SET PUBLICATION mypub WITH (refresh = true) $$ LANGUAGE SQL;
== 4821037778210039771
CREATE FUNCTION functest_B_2(int) RETURNS bool LANGUAGE 'sql'
       IMMUTABLE AS 'SELECT $1 > 0';
== -3004626791344547165
CREATE FUNCTION functest_B_4(int) RETURNS bool LANGUAGE 'sql'
       VOLATILE AS 'SELECT $1 < 0';
== -6245587069531580604
CREATE FUNCTION functest_C_2(int) RETURNS bool LANGUAGE 'sql'
       SECURITY DEFINER AS 'SELECT $1 = 0';
== -5640938896001853904
CREATE FUNCTION functest_C_3(int) RETURNS bool LANGUAGE 'sql'
       SECURITY INVOKER AS 'SELECT $1 < 0';
== 9009514306692803324
CREATE FUNCTION functest_E_2(int) RETURNS bool LANGUAGE 'sql'
       LEAKPROOF AS 'SELECT $1 > 100';
== 5488366370776039741
CREATE FUNCTION functest_F_2(int) RETURNS bool LANGUAGE 'sql'
       CALLED ON NULL INPUT AS 'SELECT $1 = 50';
== 7711690647616581902
CREATE FUNCTION functest_F_3(int) RETURNS bool LANGUAGE 'sql'
       RETURNS NULL ON NULL INPUT AS 'SELECT $1 < 50';
== 5401559517910186133
CREATE FUNCTION functest_F_4(int) RETURNS bool LANGUAGE 'sql'
       STRICT AS 'SELECT $1 = 50';
== 7930432164030274601
CREATE FUNCTION functest_S_14() RETURNS bigint
    RETURN (SELECT count(*) FROM functestv3);
== 4058156547301894802
CREATE FUNCTION functest_S_2(a text[]) RETURNS int
    RETURN a[1]::int;
== 6116493960078297992
CREATE FUNCTION functest_S_3() RETURNS boolean
    RETURN false;
== -2514010167982467659
CREATE FUNCTION functest_S_xx(x date) RETURNS boolean
    LANGUAGE SQL
    RETURN x > 1;
== 7088630705114449127
CREATE FUNCTION functest_S_xxx(x int) RETURNS int
    LANGUAGE SQL
    AS $$ SELECT x * 2 $$
    RETURN x * 3;
== 6132656151816490927
CREATE FUNCTION gf1(a int) RETURNS int AS $$ SELECT a * 3 $$ IMMUTABLE LANGUAGE SQL;
== 7278892814258973120
CREATE FUNCTION hobbies_by_name(hobbies_r.name%TYPE)
   RETURNS hobbies_r.person%TYPE
   AS 'select person from hobbies_r where name = $1'
   LANGUAGE SQL;
== -442332775993411950
CREATE FUNCTION joinview_upd_trig_fn() RETURNS trigger
LANGUAGE plpgsql AS
$$
BEGIN
  RAISE NOTICE 'UPDATE: % -> %', old, new;
  UPDATE foo SET f1 = new.f1, f3 = new.f3, f4 = new.f4 * 10
    FROM joinme WHERE f2 = f2j AND f2 = old.f2
    RETURNING new.f1, new.f4 INTO new.f1, new.f4;  -- should fail
  RETURN NEW;
END;
$$;
== 3745538815460439716
CREATE FUNCTION json_object_inline_test(text) RETURNS text
LANGUAGE sql IMMUTABLE AS $$ SELECT $1 || '!' $$;
== 5694645124345584093
CREATE FUNCTION ks_test_uniform_random()
RETURNS boolean AS
$$
DECLARE
  n int := 1000;        -- Number of samples
  c float8 := 1.94947;  -- Critical value for 99.9% confidence
  ok boolean;
BEGIN
  ok := (
    WITH samples AS (
      SELECT random() r FROM generate_series(1, n) ORDER BY 1
    ), indexed_samples AS (
      SELECT (row_number() OVER())-1.0 i, r FROM samples
    )
    SELECT max(abs(i/n-r)) < c / sqrt(n) FROM indexed_samples
  );
  RETURN ok;
END
$$
LANGUAGE plpgsql;
== 747121439772899782
CREATE FUNCTION logging_sfunc_nonstrict(text, anyelement) RETURNS text AS
$$ SELECT COALESCE($1, '') || '*' || quote_nullable($2) $$
LANGUAGE SQL IMMUTABLE;
== 5322532078354384965
CREATE FUNCTION lookup_eq(a int, b int) RETURNS bool
LANGUAGE plpgsql STABLE AS $$
BEGIN
    RETURN a = b AND EXISTS (SELECT 1 FROM lookup_rows AS r WHERE r.v = a);
END;
$$;
== -4402723612803132921
CREATE FUNCTION make_record(n int)
  RETURNS RECORD LANGUAGE plpgsql PARALLEL SAFE AS
$$
BEGIN
  RETURN CASE n
           WHEN 1 THEN ROW(1)
           WHEN 2 THEN ROW(1, 2)
           WHEN 3 THEN ROW(1, 2, 3)
           WHEN 4 THEN ROW(1, 2, 3, 4)
           ELSE ROW(1, 2, 3, 4, 5)
         END;
END;
$$;
== 3473189815296794459
CREATE FUNCTION make_type_unversioned(p_rt regtype)
  RETURNS void
  LANGUAGE plpgsql
  STRICT
  AS $$
DECLARE
   p_rc regclass;
BEGIN
   SELECT typrelid INTO STRICT p_rc FROM pg_type WHERE typtype = 'c' AND oid = p_rt;

   -- assume that there are no column options here, simplifies the code
   UPDATE pg_catalog.pg_attribute SET attoptions = NULL WHERE attrelid = p_rc;
END;
$$;
== -394373632556518591
CREATE FUNCTION merge_func (p_id integer, p_bal integer)
RETURNS INTEGER
LANGUAGE plpgsql
AS $$
DECLARE
 result integer;
BEGIN
MERGE INTO target t
USING (SELECT p_id AS sid) AS s
ON t.tid = s.sid
WHEN MATCHED THEN
	UPDATE SET balance = t.balance - p_bal;
IF FOUND THEN
	GET DIAGNOSTICS result := ROW_COUNT;
END IF;
RETURN result;
END;
$$;
== 4978669083729470897
CREATE FUNCTION merge_func() RETURNS integer LANGUAGE plpgsql AS $$
DECLARE
  result integer;
BEGIN
MERGE INTO pa_target t
  USING pa_source s
  ON t.tid = s.sid
  WHEN MATCHED THEN
    UPDATE SET tid = tid + 1, balance = balance + delta, val = val || ' updated by merge'
  WHEN NOT MATCHED THEN
    INSERT VALUES (sid, delta, 'inserted by merge')
  WHEN NOT MATCHED BY SOURCE THEN
    UPDATE SET tid = 1, val = val || ' not matched by source';
IF FOUND THEN
  GET DIAGNOSTICS result := ROW_COUNT;
END IF;
RETURN result;
END;
$$;
== -7421755635639165200
CREATE FUNCTION merge_into_sq_target(sid int, balance int, delta int,
                                     OUT action text, OUT tid int, OUT new_balance int)
LANGUAGE sql AS
$$
    MERGE INTO sq_target t
    USING (VALUES ($1, $2, $3)) AS v(sid, balance, delta)
    ON tid = v.sid
    WHEN MATCHED AND tid >= 2 THEN
        UPDATE SET balance = t.balance + v.delta
    WHEN NOT MATCHED THEN
        INSERT (balance, tid) VALUES (v.balance + v.delta, v.sid)
    WHEN MATCHED AND tid < 2 THEN
        DELETE
    RETURNING merge_action(), t.*;
$$;
== -5755946452238706212
CREATE FUNCTION merge_sq_source_into_sq_target()
RETURNS TABLE (action text, tid int, balance int)
LANGUAGE sql AS
$$
    MERGE INTO sq_target t
    USING sq_source s
    ON tid = sid
    WHEN MATCHED AND tid >= 2 THEN
        UPDATE SET balance = t.balance + delta
    WHEN NOT MATCHED THEN
        INSERT (balance, tid) VALUES (balance + delta, sid)
    WHEN MATCHED AND tid < 2 THEN
        DELETE
    RETURNING merge_action(), t.*;
$$;
== 4239804609398741637
CREATE FUNCTION my_cmp (int4, int4)
RETURNS int LANGUAGE sql AS
$$
	SELECT
		CASE WHEN $1 < $2 THEN -1
				WHEN $1 > $2 THEN  1
				ELSE 0
		END;
$$;
== -216333417140202646
CREATE FUNCTION my_int4_sort(int4,int4) RETURNS int LANGUAGE sql
  AS $$ SELECT CASE WHEN $1 = $2 THEN 0 WHEN $1 > $2 THEN 1 ELSE -1 END; $$;
== 5722218648725725241
CREATE FUNCTION mylt_noninline (text, text) RETURNS boolean LANGUAGE sql
    AS $$ select $1 < $2 limit 1 $$;
== -4045691810349929895
CREATE FUNCTION nonsimple_expr_test() RETURNS text[] AS $$
DECLARE
  arr text[];
  lr text;
  i integer;
BEGIN
  arr := array[array['foo','bar'], array['baz', 'quux']];
  lr := 'fool';
  i := 1;
  -- use sub-SELECTs to make expressions non-simple
  arr[(SELECT i)][(SELECT i+1)] := (SELECT lr);
  RETURN arr;
END;
$$ LANGUAGE plpgsql;
== 8843635111605348128
CREATE FUNCTION on_login_proc() RETURNS event_trigger AS $$
BEGIN
  INSERT INTO user_logins (who) VALUES (SESSION_USER);
  RAISE NOTICE 'You are welcome!';
END;
$$ LANGUAGE plpgsql;
== 6054708764730326623
CREATE FUNCTION part_hashint4_error(value int4, seed int8) RETURNS int8
LANGUAGE SQL STRICT IMMUTABLE PARALLEL SAFE AS
$$ SELECT value + seed + random()::int/0 $$;
== -8349948698793661179
CREATE FUNCTION pg_temp.f(group_size BIGINT) RETURNS SETOF integer[]
AS $$
    SELECT array_agg(s) OVER w
      FROM generate_series(1,5) s
    WINDOW w AS (ORDER BY s ROWS BETWEEN CURRENT ROW AND GROUP_SIZE FOLLOWING)
$$ LANGUAGE SQL STABLE;
== -4463434148137276125
CREATE FUNCTION pg_temp.volatile_null(i int) RETURNS int
LANGUAGE sql VOLATILE AS
$$
  SELECT CASE WHEN nextval('null_treatment_seq') % 2 = 0 THEN i ELSE NULL END;
$$;
== -7781154081346597648
CREATE FUNCTION public.sql_func_with_transform(int) RETURNS int LANGUAGE sql
AS 'select $1 + 1'
TRANSFORM FOR TYPE int;
== 589960360234360596
CREATE FUNCTION reraise_test() RETURNS void AS $$
BEGIN
   BEGIN
       RAISE syntax_error;
   EXCEPTION
       WHEN syntax_error THEN
           BEGIN
               raise notice 'exception % thrown in inner block, reraising', sqlerrm;
               RAISE;
           EXCEPTION
               WHEN OTHERS THEN
                   raise notice 'RIGHT - exception % caught in inner block', sqlerrm;
           END;
   END;
EXCEPTION
   WHEN OTHERS THEN
       raise notice 'WRONG - exception % caught in outer block', sqlerrm;
END;
$$ LANGUAGE plpgsql;
== -4805937835621608849
CREATE FUNCTION rta_func() RETURNS SETOF rta_type LANGUAGE plpgsql AS $$
BEGIN
  RETURN NEXT ROW(1, '\x4649584d45'::bytea)::rta_type;
END;
$$;
== -1126793482202976996
CREATE FUNCTION rta_func() RETURNS int LANGUAGE plpgsql AS $$
BEGIN
  ALTER TYPE rta_type ALTER ATTRIBUTE b TYPE text;
  RETURN 1;
END;
$$;
== -8116999020012006093
CREATE FUNCTION rta_func() RETURNS rta_type LANGUAGE plpgsql AS $$
DECLARE
  r rta_type;
BEGIN
  SELECT '\x4649584d45'::bytea INTO r.b;
  ALTER TYPE rta_type ALTER ATTRIBUTE b TYPE text;
  RETURN r;
END;
$$;
== -2307043078608143635
CREATE FUNCTION rta_func(n int) RETURNS json LANGUAGE plpgsql AS $$
BEGIN
  IF n = 2 THEN
    ALTER TYPE rta_type ALTER ATTRIBUTE b TYPE text;
  END IF;
  RETURN '{"b": "\\x4649584d45"}'::json;
END;
$$;
== 3063305611237129048
CREATE FUNCTION rwagg_finalfunc(x anyarray) RETURNS anyarray
LANGUAGE plpgsql STRICT IMMUTABLE AS $$
DECLARE
    res x%TYPE;
BEGIN
    -- assignment is essential for this test, it expands the array to R/W
    res := array_fill(x[1], ARRAY[4]);
    RETURN res;
END;
$$;
== -2838394886932533573
CREATE FUNCTION snoop(anyelement)
RETURNS boolean AS
$$
BEGIN
  RAISE NOTICE 'snooped value: %', $1;
  RETURN true;
END;
$$
LANGUAGE plpgsql COST 0.000001;
== 2289582279763599676
CREATE FUNCTION sro_ifun(int) RETURNS int AS $$
BEGIN
	-- Below we set the table's owner to regress_sro_user
	ASSERT current_user = 'regress_sro_user',
		format('sro_ifun(%s) called by %s', $1, current_user);
	RETURN $1;
END;
$$ LANGUAGE plpgsql IMMUTABLE;
== 6002969323586947827
CREATE FUNCTION stats_import.drop_during_import_ext(uuid) RETURNS boolean
  LANGUAGE plpgsql AS $$
BEGIN
  DROP STATISTICS stats_import.test_reentrant_stat2;
  RETURN true;
END;
$$;
== -5544319933811042077
CREATE FUNCTION sum_int_randrestart_minvfunc(int4, int4) RETURNS int4 AS
$$ SELECT CASE WHEN random() < 0.2 THEN NULL ELSE $1 - $2 END $$
LANGUAGE SQL STRICT;
== 2988174379009456320
CREATE FUNCTION test_memoize_bytehash(text) RETURNS int
  AS $$ SELECT hashtext($1 COLLATE "C") $$
  LANGUAGE sql IMMUTABLE STRICT;
== -4885730084781528201
CREATE FUNCTION testpub_rf_func1(integer, integer) RETURNS boolean AS $$ SELECT hashint4($1) > $2 $$ LANGUAGE SQL;
== 8386131352600502706
CREATE FUNCTION testpub_rf_func2() RETURNS integer IMMUTABLE AS $$ BEGIN RETURN 123; END; $$ LANGUAGE plpgsql;
== 1921182873112398338
CREATE FUNCTION trignulldiff_return_parent() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  -- Returns a row of the parent type (which is not NOT NULL), even when
  -- invoked on the child table. This verifies we handle that difference
  -- correctly.
  RETURN ROW(NEW.key, NEW.childnotnull, NEW.parentnotnull)::trignulldiff_parent;
END $$;
== -818108698613711595
CREATE FUNCTION truncate_in_subxact() RETURNS VOID AS
$$
BEGIN
	TRUNCATE vistest;
EXCEPTION
  WHEN OTHERS THEN
	INSERT INTO vistest VALUES ('subxact failure');
END;
$$ language plpgsql;
== 8067948101157066921
CREATE FUNCTION unbounded(x int) RETURNS int LANGUAGE SQL IMMUTABLE RETURN x;
== -4998812736948312514
CREATE FUNCTION unbounded_syntax_test1b(x int) RETURNS TABLE (a int, b int, c int)
LANGUAGE SQL
AS $$
  SELECT sum(unique1) over (rows between x preceding and x following),
         unique1, four
  FROM tenk1 WHERE unique1 < 10;
$$;
== 4343172915444681289
CREATE FUNCTION unbounded_syntax_test2b(unbounded int) RETURNS TABLE (a int, b int, c int)
LANGUAGE SQL
AS $$
  SELECT sum(unique1) over (rows between unbounded preceding and unbounded following),
         unique1, four
  FROM tenk1 WHERE unique1 < 10;
$$;
== -777613308567939211
CREATE FUNCTION update_using_indirect()
        RETURNS trigger
        LANGUAGE plpgsql AS $$
BEGIN
    NEW := make_tuple_indirect(NEW);
    RETURN NEW;
END$$;
== 4300027497432026536
CREATE INDEX ON test_jsonb_mutability (JSON_QUERY(js, '$.datetime() ? (@ == $x)' PASSING '12:34'::time AS x));
== -4619898882476286650
CREATE INDEX ON test_jsonb_mutability (JSON_VALUE(js, '$' DEFAULT random()::int ON ERROR));
== -8454990502922052583
CREATE INDEX foocover ON foo (f1) INCLUDE (f2,f3);
== -4566481234804532852
CREATE INDEX fooi ON foo (f1 DESC);
== 7457228612478832830
CREATE INDEX fooindex ON foo (f1 desc, f2 asc, f3 nulls first, f4 nulls last);
== -4476627147240940802
CREATE INDEX iprt1_e_p1_ab2 on prt1_e_p1(((a+b)/2));
== -5835810233411476227
CREATE INDEX rix ON road USING btree (name text_ops);
== 740044095372254004
CREATE OPERATOR !+! (PROCEDURE = int4pl, LEFTARG = priv_testdomain1, RIGHTARG = priv_testdomain1);
== -3798877620834278360
CREATE OPERATOR !=- (
   rightarg = int8,
   procedure = factorial
);
== 4031778997063677274
CREATE OPERATOR ## (
   leftarg = path,
   rightarg = path,
   function = path_inter,
   commutator = ##
);
== -45128684911680583
CREATE OPERATOR #%# (
   leftarg = int8,		-- fail, postfix is no longer supported
   procedure = factorial
);
== 8417955939005005654
CREATE OPERATOR #*# (
   leftarg = SETOF int8,
   procedure = factorial
);
== 5570966698831083692
CREATE OPERATOR #@%# (
   rightarg = int8
);
== -4502009163472484015
CREATE OPERATOR <% (
   leftarg = point,
   rightarg = widget,
   procedure = pt_in_widget,
   commutator = >% ,
   negator = >=%
);
== -5293800306883864919
CREATE OPERATOR <<< (procedure = op_leak, leftarg = int, rightarg = int,
                     restrict = scalarltsel);
== 5885791737781357557
CREATE OPERATOR === (
    leftarg = integer,
    rightarg = integer,
    procedure = int4eq,
    negator = <<
);
== -2337576321350351757
CREATE OPERATOR === (
    leftarg = integer,
    rightarg = integer,
    procedure = int4eq,
    negator = <>
);
== 1670218629921846023
CREATE OPERATOR === (
    leftarg = integer,
    rightarg = integer,
    procedure = int4eq,
    negator = ===!!!
);
== 6752807399849398740
CREATE OPERATOR =~= (LEFTARG = int, RIGHTARG = int, FUNCTION = fp_cid_eq);
== 8290889076053002644
CREATE OPERATOR >>> (procedure = leak2, leftarg = integer, rightarg = integer,
                     restrict = scalargtsel);
== -1248714874346766188
CREATE OPERATOR ?= (
    PROCEDURE = int4eq_unsafe,
    LEFTARG = int4,
    RIGHTARG = int4
);
== -4059481285032348785
CREATE OPERATOR @= (
    LEFTARG = real,
    RIGHTARG = boolean,
    PROCEDURE = alter_op_test_fn_real_bool
);
== 3919075512803429996
CREATE OPERATOR CLASS alt_opc1 FOR TYPE uuid USING hash AS STORAGE uuid;
== -2396274832626321607
CREATE OPERATOR CLASS evttrigopclass FOR TYPE int USING btree AS STORAGE int;
== 4692593961368401128
CREATE OPERATOR CLASS lookup_ops FOR TYPE int USING btree AS
    OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 ===, OPERATOR 4 >=, OPERATOR 5 >,
    FUNCTION 1 btint4cmp(int, int);
== -1049797301718925054
CREATE OPERATOR CLASS part_test_int4_ops_bad FOR TYPE int4 USING hash AS
  FUNCTION 2 part_hashint4_error(int4, int8);
== 7811093314643050288
CREATE OPERATOR CLASS ri_i4a_ops FOR TYPE int4[] USING btree AS
    OPERATOR 1 ri_cast.<<<, OPERATOR 2 ri_cast.<<=, OPERATOR 3 ri_cast.===,
    OPERATOR 4 ri_cast.>>=, OPERATOR 5 ri_cast.>>>,
    FUNCTION 1 ri_i4a_cmp(int4[], int4[]);
== -5895184924919180868
CREATE OPERATOR ri_cast.>>= (LEFTARG = int4[], RIGHTARG = int4[], FUNCTION = ri_i4a_ge);
== -17936531026043149
CREATE OPERATOR schema_op1.#*# (
   rightarg = int8,
   procedure = factorial
);
== 3147764727802374014
CREATE OPERATOR |> (
        PROCEDURE = int8gt,
        LEFTARG = bigint,
        RIGHTARG = bigint,
        NEGATOR = <|,
        COMMUTATOR = <|
);
== -7712021329516886789
CREATE OPERATOR |@| (PROCEDURE = unnest, RIGHTARG = ANYARRAY);
== 6939578198274930484
CREATE OR REPLACE AGGREGATE myavg (order by numeric)
(
	stype = numeric,
	sfunc = numeric_add
);
== 5215616848731195647
CREATE OR REPLACE FUNCTION event_trigger_report_dropped()
 RETURNS event_trigger
 LANGUAGE plpgsql
AS $$
DECLARE r record;
BEGIN
    FOR r IN SELECT * from pg_event_trigger_dropped_objects()
    LOOP
    IF NOT r.normal AND NOT r.original THEN
        CONTINUE;
    END IF;
    RAISE NOTICE 'NORMAL: orig=% normal=% istemp=% type=% identity=% schema=% name=% addr=% args=%',
        r.original, r.normal, r.is_temporary, r.object_type,
        r.object_identity, r.schema_name, r.object_name,
        r.address_names, r.address_args;
    END LOOP;
END; $$;
== -1798965839503637945
CREATE OR REPLACE FUNCTION f_leak(text) RETURNS bool
    COST 0.0000001 LANGUAGE plpgsql
    AS 'BEGIN RAISE NOTICE ''f_leak => %'', $1; RETURN true; END';
== -1461576272280461116
CREATE OR REPLACE FUNCTION functest1(a int) RETURNS int LANGUAGE SQL WINDOW AS 'SELECT $1';
== 4013330692501406748
CREATE OR REPLACE FUNCTION get_from_partitioned_table(partitioned_table.a%type)
RETURNS partitioned_table AS $$
DECLARE
    a_val partitioned_table.a%TYPE;
    result partitioned_table%ROWTYPE;
BEGIN
    a_val := $1;
    SELECT * INTO result FROM partitioned_table WHERE a = a_val;
    RETURN result;
END; $$ LANGUAGE plpgsql;
== -6910860963855211406
CREATE OR REPLACE FUNCTION joinview_upd_trig_fn() RETURNS trigger
LANGUAGE plpgsql AS
$$
BEGIN
  RAISE NOTICE 'UPDATE: % -> %', old, new;
  UPDATE foo SET f1 = new.f1, f3 = new.f3, f4 = new.f4 * 10
    FROM joinme WHERE f2 = f2j AND f2 = old.f2
    RETURNING WITH (new AS n) new.f1, n.f4 INTO new.f1, new.f4;  -- now ok
  RETURN NEW;
END;
$$;
== -1663908421675110876
CREATE OR REPLACE FUNCTION leakproof(anyelement)
RETURNS boolean AS
$$
BEGIN
  RETURN true;
END;
$$
LANGUAGE plpgsql STRICT IMMUTABLE LEAKPROOF;
== -1272866305577125261
CREATE OR REPLACE FUNCTION list_partitioned_table()
RETURNS SETOF public.partitioned_table.a%TYPE AS $$
DECLARE
    row public.partitioned_table%ROWTYPE;
    a_val public.partitioned_table.a%TYPE;
BEGIN
    FOR row IN SELECT * FROM public.partitioned_table ORDER BY a LOOP
        a_val := row.a;
        RETURN NEXT a_val;
    END LOOP;
    RETURN;
END; $$ LANGUAGE plpgsql;
== -8900614139333464860
CREATE OR REPLACE FUNCTION mytrigger() RETURNS trigger LANGUAGE plpgsql as $$
begin
	if row(old.*) is distinct from row(new.*) then
		raise notice 'row % changed', new.f1;
	else
		raise notice 'row % not changed', new.f1;
	end if;
	return new;
end$$;
== -4496252964836971181
CREATE OR REPLACE FUNCTION rngfunc(in f1 int, out f2 int) RETURNS float
AS 'select $1+1' LANGUAGE sql;
== -4547869761438837577
CREATE OR REPLACE FUNCTION schema_two.add(int, int) RETURNS int LANGUAGE plpgsql
  CALLED ON NULL INPUT
  AS $$ BEGIN RETURN coalesce($1,0) + coalesce($2,0); END; $$;
== 3566632421593947413
CREATE OR REPLACE FUNCTION terminate_nothrow(pid int) RETURNS bool
	LANGUAGE plpgsql SECURITY DEFINER SET client_min_messages = error AS $$
BEGIN
	RETURN pg_terminate_backend($1);
EXCEPTION WHEN OTHERS THEN
	RETURN false;
END$$;
== 9176671721301013859
CREATE OR REPLACE FUNCTION undroppable() RETURNS event_trigger
LANGUAGE plpgsql AS $$
DECLARE
	obj record;
BEGIN
	PERFORM 1 FROM pg_tables WHERE tablename = 'undroppable_objs';
	IF NOT FOUND THEN
		RAISE NOTICE 'table undroppable_objs not found, skipping';
		RETURN;
	END IF;
	FOR obj IN
		SELECT * FROM pg_event_trigger_dropped_objects() JOIN
			undroppable_objs USING (object_type, object_identity)
	LOOP
		RAISE EXCEPTION 'object % of type % cannot be dropped',
			obj.object_identity, obj.object_type;
	END LOOP;
END;
$$;
== 8181617640747087981
CREATE OR REPLACE PROCEDURE functest1(a int) LANGUAGE SQL AS 'SELECT $1';
== 3172028685584088511
CREATE OR REPLACE RULE voo_d AS ON DELETE TO voo DO INSTEAD
  DELETE FROM foo WHERE f1 = old.f1
  RETURNING f1, f2;
== -7574217178009150226
CREATE OR REPLACE RULE y_rule AS ON INSERT TO y
  DO INSTEAD (NOTIFY foo; NOTIFY bar);
== 3624675165726416543
CREATE OR REPLACE RULE y_rule AS ON INSERT TO y DO ALSO NOTIFY foo;
== -2540591762705708939
CREATE OR REPLACE RULE y_rule AS ON INSERT TO y DO INSTEAD NOTIFY foo;
== -6089838072458557063
CREATE OR REPLACE TEMP VIEW v_window AS
	SELECT i, sum(i) over (order by i groups between 1 preceding and 1 following) as sum_rows FROM generate_series(1, 10) i;
== -5538015921080649472
CREATE OR REPLACE TEMP VIEW v_window AS
	SELECT i, sum(i) over (order by i rows between 1 preceding and 1 following
	exclude current row) as sum_rows FROM generate_series(1, 10) i;
== -7233581778427652092
CREATE OR REPLACE TEMP VIEW v_window AS
	SELECT i, sum(i) over (order by i rows between 1 preceding and 1 following
	exclude group) as sum_rows FROM generate_series(1, 10) i;
== -7859901927342054656
CREATE OR REPLACE TEMP VIEW v_window AS
	SELECT i, sum(i) over (order by i rows between 1 preceding and 1 following
	exclude no others) as sum_rows FROM generate_series(1, 10) i;
== -370320622317170732
CREATE OR REPLACE TEMP VIEW v_window AS
	SELECT i, sum(i) over (order by i rows between 1 preceding and 1 following
	exclude ties) as sum_rows FROM generate_series(1, 10) i;
== 1351031411518070575
CREATE OR REPLACE VIEW json_array_subquery_view AS
SELECT JSON_ARRAY(SELECT i FROM (VALUES (1), (2), (NULL), (4)) foo(i) ORDER BY i LIMIT 3 RETURNING jsonb);
== 838200536595349495
CREATE OR REPLACE VIEW viewtest AS
	SELECT 1, * FROM viewtest_tbl;
== -2398785766869236545
CREATE OR REPLACE VIEW viewtest AS
	SELECT a, b, c, d FROM viewtest_tbl WHERE a > 5 ORDER BY b DESC;
== 7038809520436364809
CREATE POLICY p1 ON y1 FOR ALL USING (a % 2 = 0);
== -3636120888334312024
CREATE POLICY p2 ON category
    USING (CASE WHEN current_user = 'regress_rls_bob' THEN cid IN (11, 33)
           WHEN current_user = 'regress_rls_carol' THEN cid IN (22, 44)
           ELSE false END);
== 7459499242522680541
CREATE POLICY p2 ON r1 FOR INSERT WITH CHECK (true);
== 5426745433139761317
CREATE POLICY p2 ON rls_tbl FOR SELECT USING (c1 <= 3);
== -6195124544601933085
CREATE POLICY p2 ON t2 FOR ALL TO PUBLIC USING (a % 2 = 1);
== 3549269960635469203
CREATE POLICY p3_update_novels ON document FOR UPDATE
  USING (cid = (SELECT cid from category WHERE cname = 'novel') AND dlevel = 1)
  WITH CHECK (dauthor = current_user);
== 7140884130082713401
CREATE POLICY p4 ON r2 FOR DELETE USING (false);
== -9044464708021369544
CREATE PROCEDURE ptest10(OUT a int, IN b int, IN c int)
LANGUAGE SQL AS $$ SELECT b - c $$;
== -7973397468672589188
CREATE PROCEDURE ptest11(a OUT int, VARIADIC b int[]) LANGUAGE SQL
  AS $$ SELECT b[1] + b[2] $$;
== 1138736013371135491
CREATE PROCEDURE ptest3(y text)
LANGUAGE SQL
AS $$
CALL ptest1(y);
CALL ptest1($1);
$$;
== -5268725826276400726
CREATE PROCEDURE ptest4a(INOUT a int, INOUT b int)
LANGUAGE SQL
AS $$
SELECT 1, 2;
$$;
== -7631705239453586519
CREATE PROCEDURE ptest4c(INOUT comp int8_tbl)
LANGUAGE SQL
AS $$
SELECT ROW(1, 2);
$$;
== 2208638935819661870
CREATE PROCEDURE ptest8(x text)
BEGIN ATOMIC
END;
== 365882918033110245
CREATE PROCEDURE ptest9(OUT a int)
LANGUAGE SQL
AS $$
INSERT INTO cp_test VALUES (1, 'a');
SELECT 1;
$$;
== 2563387247848898049
CREATE RULE base_tbl_del_rule AS ON DELETE TO base_tbl
  DO INSTEAD
    UPDATE base_tbl SET deleted = true WHERE id = old.id;
== -5536169673463616929
CREATE RULE base_tbl_ins_rule AS ON INSERT TO base_tbl
  WHERE EXISTS (SELECT 1 FROM base_tbl t WHERE t.id = new.id)
  DO INSTEAD
    UPDATE base_tbl SET data = new.data, deleted = false WHERE id = new.id;
== -2820371077079520802
CREATE RULE hat_confsel AS ON INSERT TO hats
    DO INSTEAD
    INSERT INTO hat_data VALUES (
           NEW.hat_name,
           NEW.hat_color)
        ON CONFLICT (hat_name)
        DO SELECT FOR UPDATE
           WHERE excluded.hat_color <>  'forbidden' AND hat_data.* != excluded.*
        RETURNING *;
== -4625805103049156306
CREATE RULE hat_nosert AS ON INSERT TO hats
    DO INSTEAD
    INSERT INTO hat_data VALUES (
           NEW.hat_name,
           NEW.hat_color)
        ON CONFLICT (hat_name COLLATE "C" bpchar_pattern_ops) WHERE hat_color = 'green'
        DO NOTHING
        RETURNING *;
== -8694188565212984640
CREATE RULE hat_nosert_all AS ON INSERT TO hats
    DO INSTEAD
    INSERT INTO hat_data VALUES (
           NEW.hat_name,
           NEW.hat_color)
        ON CONFLICT
        DO NOTHING
        RETURNING *;
== -2754515165288457381
CREATE RULE hat_upsert AS ON INSERT TO hats
    DO INSTEAD
    INSERT INTO hat_data VALUES (
           NEW.hat_name,
           NEW.hat_color)
        ON CONFLICT (hat_name)
        DO UPDATE
           SET hat_name = hat_data.hat_name, hat_color = excluded.hat_color
           WHERE excluded.hat_color <>  'forbidden' AND hat_data.* != excluded.*
        RETURNING *;
== -3551829406258025708
CREATE RULE id_alw3_ins AS ON INSERT TO id_alw3 DO INSTEAD
  WITH t1 AS (INSERT INTO id_alw1 DEFAULT VALUES RETURNING i)
    INSERT INTO id_alw2_view DEFAULT VALUES RETURNING i;
== 4205771323539354945
CREATE RULE r2 AS ON UPDATE TO x DO INSTEAD
    WITH t AS (SELECT OLD.*) UPDATE y SET a = t.n FROM t;
== 1726244785752367709
CREATE RULE rw_view1_del_rule AS ON DELETE TO rw_view1
  DO INSTEAD DELETE FROM base_tbl WHERE a=OLD.a RETURNING OLD.*;
== 3958579118934004394
CREATE RULE test_rule_exists AS ON INSERT TO test_exists
    DO INSTEAD
    INSERT INTO test_exists VALUES (NEW.a, NEW.b || NEW.a::text);
== -5330688828616669260
CREATE SCHEMA AUTHORIZATION CURRENT_ROLE
  CREATE SEQUENCE schema_not_existing.seq;
== -5946584381706295563
CREATE SCHEMA audit_tbls authorization regress_evt_user;
== -7311627152950520325
CREATE SEQUENCE sequence_test10 AS integer MINVALUE -100000 START 1;
== 217578854821606328
CREATE SEQUENCE sequence_test12 AS smallint INCREMENT -1;
== -8225666557241672525
CREATE SEQUENCE sequence_test14 AS smallint MAXVALUE 32767 INCREMENT -1;
== -5814181479203031746
CREATE SEQUENCE sequence_test7 AS bigint;
== 4059840577976776161
CREATE SEQUENCE sequence_test8 AS integer MAXVALUE 100000;
== -4116413525229293654
CREATE SEQUENCE sequence_test9 AS integer INCREMENT BY -1;
== -8566159425636334974
CREATE SEQUENCE sequence_testx INCREMENT BY -1 START 10;
== -4746079138439567047
CREATE SEQUENCE sequence_testx INCREMENT BY 1 MAXVALUE -20;
== -6551371291589984666
CREATE SEQUENCE sequence_testx INCREMENT BY 1 START -10;
== -8270411178629066464
CREATE SEQUENCE test_seq1 CACHE 10;
== 11324226219223413
CREATE STATISTICS ab1_exprstat_6 ON
  (case a when 1 then true else false end), b FROM ab1;
== -4561844827376608345
CREATE STATISTICS stats_import.test_stat_mcv (mcv)
  ON name, comp
  FROM stats_import.test;
== -7722059312567566031
CREATE STATISTICS tst ON (array[NULL::pg_statistic]) FROM ext_stats_test;
== -1804242352096388768
CREATE STATISTICS tst ON (array[row(x, y)]) FROM ext_stats_test;
== 3463223103719671849
CREATE STATISTICS tst ON a FROM JSON_TABLE(jsonb '123', '$' COLUMNS (item int));
== -1095761312184341846
CREATE STATISTICS tst ON a FROM XMLTABLE('foo' PASSING 'bar' COLUMNS a text);
== -730920824524659170
CREATE STATISTICS tst ON a FROM foo NATURAL JOIN bar;
== -7061009024099538447
CREATE STATISTICS tst on (tableoid::int+1) from ext_stats_test;
== 2572486062266267427
CREATE TABLE ATACC1 (TEST INT
	CHECK (TEST > 0) NO INHERIT);
== 714651182878304632
CREATE TABLE ATACC1 (a int, NOT NULL a NO INHERIT);
== -2567325665107971396
CREATE TABLE BIT_TABLE(b BIT(11));
== 6790683241329298500
CREATE TABLE FKTABLE ( ftest1 int CONSTRAINT fktable_ftest1_fkey REFERENCES PKTABLE MATCH FULL ON DELETE CASCADE ON UPDATE CASCADE NOT ENFORCED,
					   ftest2 int );
== -7900928595861910923
CREATE TABLE FKTABLE ( ftest1 int REFERENCES PKTABLE MATCH FULL, ftest2 int );
== -7150547132559974768
CREATE TABLE FKTABLE (ftest1 numeric REFERENCES pktable);
== 4771150010776556413
CREATE TABLE INSERT_TBL (x INT DEFAULT nextval('insert_seq'),
	y TEXT DEFAULT '-NULL-',
	z INT DEFAULT -1 * currval('insert_seq'),
	CONSTRAINT INSERT_TBL_CON CHECK (x >= 3 AND y <> 'check failed' AND x < 8),
	CHECK (x + z = 0) ENFORCED, /* no change it is a default */
	CONSTRAINT NE_INSERT_TBL_CON CHECK (x + z = 1) NOT ENFORCED);
== 2365643653218191873
CREATE TABLE INTERVAL_TBL (f1 interval);
== -4077237379968621829
CREATE TABLE PATH_TBL (f1 path);
== 425798620042802567
CREATE TABLE PKTABLE (ptest1 numeric PRIMARY KEY);
== -3463491006870162419
CREATE TABLE SYS_COL_CHECK_TBL (city text, state text, is_capital bool,
                  altitude int,
				  CHECK (NOT (is_capital AND ctid::text = 'sys_col_check_tbl')));
== 1759849970091491330
CREATE TABLE T(pk INT NOT NULL PRIMARY KEY);
== -573798709382237001
CREATE TABLE TIMESTAMPTZ_TBL (d1 timestamp(2) with time zone);
== 6855004692472401029
CREATE TABLE TIMETZ_TBL (f1 time(2) with time zone);
== 5064272463142220426
CREATE TABLE UNIQUE_EN_TBL(i int UNIQUE ENFORCED);
== -3013882927342299878
CREATE TABLE UNIQUE_NOTEN_TBL(i int UNIQUE NOT ENFORCED);
== 2019727561419064166
CREATE TABLE UNIQUE_TBL (i int UNIQUE NULLS NOT DISTINCT, t text);
== -17124370001037130
CREATE TABLE VARBIT_TABLE(v BIT VARYING(11));
== 990860627326694728
CREATE TABLE a_star (
	class		char,
	a 			int4
);
== 6134768113821106972
CREATE TABLE ab1 (a INTEGER, b INTEGER, c TIMESTAMP, d TIMESTAMPTZ);
== -386540003457475877
CREATE TABLE arrtest (
	a 			int2[],
	b 			int4[][][],
	c 			name[],
	d			text[][],
	e 			float8[],
	f			char(5)[],
	g			varchar(5)[]
);
== 3481764978116524474
CREATE TABLE brintest_bloom (byteacol bytea,
	charcol "char",
	namecol name,
	int8col bigint,
	int2col smallint,
	int4col integer,
	textcol text,
	oidcol oid,
	float4col real,
	float8col double precision,
	macaddrcol macaddr,
	inetcol inet,
	cidrcol cidr,
	bpcharcol character,
	datecol date,
	timecol time without time zone,
	timestampcol timestamp without time zone,
	timestamptzcol timestamp with time zone,
	intervalcol interval,
	timetzcol time with time zone,
	numericcol numeric,
	uuidcol uuid,
	lsncol pg_lsn
) WITH (fillfactor=10);
== -4277629652953049257
CREATE TABLE city (
	name		name,
	location 	box,
	budget 		city_budget
);
== -8629960402044312261
CREATE TABLE cmdata(f1 text COMPRESSION pglz);
== 5543838058262015577
CREATE TABLE cmdata2 (LIKE cmdata_lz4 INCLUDING COMPRESSION);
== 4546438487477291845
CREATE TABLE cmdata2 (f1 int COMPRESSION pglz);
== -5941034169933947814
CREATE TABLE comment_test_child (
  id text CONSTRAINT comment_test_child_fk REFERENCES comment_test);
== 17268508927259800
CREATE TABLE ctl_stats3_child (LIKE ctl_stats3_parent INCLUDING STATISTICS);
== -7634714714442468419
CREATE TABLE ctl_table(a int PRIMARY KEY,
  b varchar COMPRESSION pglz,
  c int GENERATED ALWAYS AS (a * 2) STORED,
  d bigint GENERATED ALWAYS AS IDENTITY,
  e int DEFAULT 1);
== -1884065609630327960
CREATE TABLE ctlt1 (LIKE ctlt1 INCLUDING ALL);
== 8676574132852115676
CREATE TABLE ctlt1 (a text CHECK (length(a) > 2) ENFORCED PRIMARY KEY,
	b text CHECK (length(b) > 100) NOT ENFORCED);
== 7841695038201781135
CREATE TABLE ctlt12_comments (LIKE ctlt1 INCLUDING COMMENTS, LIKE ctlt2 INCLUDING COMMENTS);
== -6918719018216073154
CREATE TABLE ctlt12_storage (LIKE ctlt1 INCLUDING STORAGE, LIKE ctlt2 INCLUDING STORAGE);
== 9050259612459166032
CREATE TABLE ctlt13_like (LIKE ctlt3 INCLUDING CONSTRAINTS INCLUDING INDEXES INCLUDING COMMENTS INCLUDING STORAGE) INHERITS (ctlt1);
== 6588229846520536527
CREATE TABLE cursor (a int);
== 3391965319637344312
CREATE TABLE deferred_excl (
  f1 int,
  f2 int,
  CONSTRAINT deferred_excl_con EXCLUDE (f1 WITH =) INITIALLY DEFERRED
);
== 7088567778050822020
CREATE TABLE document (
    did         int primary key,
    cid         int references category(cid),
    dlevel      int not null,
    dauthor     name,
    dtitle      text
);
== 5603769400941015737
CREATE TABLE eager_agg_s2 (b int4, c double precision);
== -5261265511563740661
CREATE TABLE emp1 (id SERIAL PRIMARY KEY NOT NULL, code int);
== -5667230558146092229
CREATE TABLE encoding_tests (encoding text, description text, input bytea);
== -4554417101726667789
CREATE TABLE fk (a int REFERENCES pk DEFERRABLE INITIALLY IMMEDIATE);
== 8834017696353531840
CREATE TABLE fk_partitioned_fk_5 (a int, b int,
	FOREIGN KEY (a, b) REFERENCES fk_notpartitioned_pk(a, b) ON UPDATE CASCADE ON DELETE CASCADE DEFERRABLE,
	FOREIGN KEY (a, b) REFERENCES fk_notpartitioned_pk(a, b) MATCH FULL ON UPDATE CASCADE ON DELETE CASCADE)
  PARTITION BY RANGE (a);
== 1013224107286418734
CREATE TABLE follower (a int REFERENCES leader ON DELETE CASCADE, b int);
== -4502397392523927636
CREATE TABLE gtest20 (a int PRIMARY KEY, b int GENERATED ALWAYS AS (a * 2) STORED CHECK (b < 50));
== -595713224778904176
CREATE TABLE gtest20 (a int PRIMARY KEY, b int GENERATED ALWAYS AS (a * 2) VIRTUAL CHECK (b < 50));
== -4981567357747555545
CREATE TABLE gtest22a (a int PRIMARY KEY, b int GENERATED ALWAYS AS (a / 2) STORED UNIQUE);
== 6307057429727819127
CREATE TABLE gtest22a (a int PRIMARY KEY, b int GENERATED ALWAYS AS (a / 2) VIRTUAL UNIQUE);
== 2059315761028964055
CREATE TABLE gtest23b (a int PRIMARY KEY, b int GENERATED ALWAYS AS (a * 2) STORED REFERENCES gtest23a (x));
== -3392403240579279364
CREATE TABLE gtest23b (a int PRIMARY KEY, b int GENERATED ALWAYS AS (a * 2) VIRTUAL REFERENCES gtest23a (x));
== 4882572986300507638
CREATE TABLE gtest24xxx (a gtestdomain1, b gtestdomain1, c int GENERATED ALWAYS AS (greatest(a, b)) VIRTUAL);
== 2435376061066561111
CREATE TABLE gtest28b (LIKE gtest28a INCLUDING GENERATED);
== -358897327257237281
CREATE TABLE gtest3a (a text, b text GENERATED ALWAYS AS (a || '+' || a) STORED);
== -4539405155044429232
CREATE TABLE gtest_err_1 (a int PRIMARY KEY, b int GENERATED ALWAYS AS (a * 2) STORED GENERATED ALWAYS AS (a * 3) STORED);
== -4423157008474781159
CREATE TABLE gtest_err_1 (a int PRIMARY KEY, b int GENERATED ALWAYS AS (a * 2) VIRTUAL GENERATED ALWAYS AS (a * 3) VIRTUAL);
== -774648367606178632
CREATE TABLE gtest_err_4 (a int PRIMARY KEY, b double precision GENERATED ALWAYS AS (random()) STORED);
== 6132085751098138299
CREATE TABLE gtest_varlena (a varchar, b varchar GENERATED ALWAYS AS (a) STORED);
== 2082813723875677912
CREATE TABLE gtestxx_4 (b int GENERATED ALWAYS AS (a * 2) VIRTUAL, a int NOT NULL);
== 2130242870445011472
CREATE TABLE inhf (LIKE inhx INCLUDING DEFAULTS INCLUDING CONSTRAINTS);
== 2457849090381011696
CREATE TABLE inhg (x text, LIKE inhx INCLUDING CONSTRAINTS, y text);
== 1662221498622851916
CREATE TABLE inhg (x text, LIKE inhx INCLUDING INDEXES, y text);
== 2967772848778803605
CREATE TABLE inhz (x text REFERENCES inhz, LIKE inhx INCLUDING INDEXES);
== 5868949699612956699
CREATE TABLE itest12 OF itest_type (f1 WITH OPTIONS GENERATED ALWAYS AS IDENTITY);
== 4715522261632089140
CREATE TABLE itest15 (id integer GENERATED ALWAYS AS IDENTITY NOT NULL);
== 5224769128373290265
CREATE TABLE itest15 (id integer GENERATED ALWAYS AS IDENTITY NULL);
== 872058463520438340
CREATE TABLE itest15 (id integer NULL GENERATED ALWAYS AS IDENTITY);
== -5818136003655466711
CREATE TABLE itest3 (a smallint generated by default as identity (start with 7 increment by 5), b text);
== -4767074031677833117
CREATE TABLE itest_err_2 (a int generated always as identity generated by default as identity);
== 2875312908079775646
CREATE TABLE itest_err_3 (a int default 5 generated by default as identity);
== 8341075732599159571
CREATE TABLE itest_err_4 (a serial generated by default as identity);
== 959816352681123732
CREATE TABLE notnull_tbl1 (a INTEGER NOT NULL NOT NULL);
== -6793854462970286759
CREATE TABLE notnull_tbl2 (a INTEGER CONSTRAINT blah NOT NULL, b INTEGER CONSTRAINT blah NOT NULL);
== 2203927192588665667
CREATE TABLE notnull_tbl4 (a INTEGER PRIMARY KEY INITIALLY DEFERRED);
== 7143990056583344517
CREATE TABLE p1 PARTITION OF pt FOR VALUES WITH (modulus 4, remainder 0);
== 8569682187711755138
CREATE TABLE part4 PARTITION OF pa_target DEFAULT
  WITH (autovacuum_enabled=off);
== 1124656390809637713
CREATE TABLE part_p1 PARTITION OF part FOR VALUES IN (-2,-1,0,1,2);
== 5154417573154605013
CREATE TABLE part_p2 PARTITION OF part DEFAULT PARTITION BY RANGE(a);
== 6907245305492610659
CREATE TABLE partitioned (
	a int
) PARTITION BY LIST ((a LIKE (SELECT 1)));
== 793027138094484824
CREATE TABLE partitioned (
	a int,
	b int
) PARTITION BY RANGE ((avg(a) OVER (PARTITION BY b)));
== 4577102454045634468
CREATE TABLE person (
	name 		text,
	age			int4,
	location 	point
);
== -4442614333636282286
CREATE TABLE persons2 OF person_type (
    id WITH OPTIONS PRIMARY KEY,
    UNIQUE (name)
);
== -7190670141804697514
CREATE TABLE persons3 OF person_type (
    PRIMARY KEY (id),
    name NOT NULL DEFAULT ''
);
== 4442549386711471886
CREATE TABLE persons3 OF person_type (
    PRIMARY KEY (id),
    name WITH OPTIONS DEFAULT ''
);
== 487748865439002764
CREATE TABLE personsx OF person_type (myname WITH OPTIONS NOT NULL);
== -4924702031754262685
CREATE TABLE pitest1_p1_like (LIKE pitest1_p1 INCLUDING IDENTITY);
== -5776214356271244903
CREATE TABLE pub_test.testpub_addpk (id int not null, data int);
== 8689155973332455158
CREATE TABLE ref (ab int, cd int);
== 8953619545030057523
CREATE TABLE ref1 PARTITION OF ref FOR VALUES IN (1);
== 3342882015674839006
CREATE TABLE ri_fk_arr (a int2[] REFERENCES ri_pk_arr (k));
== -6171154378863524349
CREATE TABLE rowold_tbl (key text, c rowold_comp);
== -1700215268025271496
CREATE TABLE some_t (some_col boolean NOT NULL);
== 9135403077707266729
CREATE TABLE source (sid integer, delta integer) -- no index
  WITH (autovacuum_enabled=off);
== -8751129504303798817
CREATE TABLE stats_ext_tbl (id INT PRIMARY KEY GENERATED BY DEFAULT AS IDENTITY, col TEXT);
== -636313984511878231
CREATE TABLE t1 (a int, b float, c text);
== -1645070554515327075
CREATE TABLE t2 (num2 int, value text);
== 2312766684407810095
CREATE TABLE target (tid integer, balance integer)
  WITH (autovacuum_enabled=off);
== 6257670562114212516
CREATE TABLE temptest(col int) ON COMMIT DELETE ROWS;
== -3892014759500365486
CREATE TABLE test12 (c int DEFAULT 0 CHECK (c > 0 AND '(0,1)'::priv_testtype1 IS NOT NULL));
== -1058673705274477328
CREATE TABLE test15 (LIKE test13 INCLUDING DEFAULTS);
== -6830879497981636390
CREATE TABLE test22a (a int, b text[] COLLATE case_sensitive) PARTITION BY HASH (b);
== 6775133309347540707
CREATE TABLE test_chunk_id (a TEXT, b TEXT STORAGE EXTERNAL);
== -4526027620320649879
CREATE TABLE test_ex_constraints (
    c circle,
    EXCLUDE USING gist (c WITH &&)
);
== 6872578919475771809
CREATE TABLE test_inh_check (a float check (a > 10.2), b float);
== -8979466108793806590
CREATE TABLE testpub_gencol (a INT, b INT GENERATED ALWAYS AS (a + 1) STORED NOT NULL);
== -9188791110694493372
CREATE TABLE testpub_tbl5d (a int PRIMARY KEY DEFERRABLE);
== 4565745105185895597
CREATE TABLE transition_table_status
(
      level int NOT NULL,
      node_no int NOT NULL,
      status int,
       PRIMARY KEY (level, node_no)
) WITHOUT OIDS;
== 1325779973743698802
CREATE TABLE tt3 (y numeric(8,2), x int);
== -9222528850704190904
CREATE TABLE ttable1 OF nothing;
== 533521294864661512
CREATE TABLE uaccount (
    pguser      name primary key,
    seclv       int
);
== -7338727239040804647
CREATE TABLE unique_tbl (i int UNIQUE DEFERRABLE, t text);
== 472159308924546858
CREATE TABLE unknowntab (
	u unknown    -- fail
);
== -6832243263234034567
CREATE TABLE view_base_table (key int PRIMARY KEY, data varchar(20));
== -8412296911009692477
CREATE TABLE withoid() WITH (oids = true);
== -7924511039744775561
CREATE TABLE withoid() WITH (oids);
== -2346838305133406731
CREATE TABLE xmldata(data xml);
== 1883420386087718683
CREATE TABLE xmltest2(x xml, _path text);
== -4264790406017025811
CREATE TEMP TABLE CHAR_TBL(f1 char);
== -2713136764798558304
CREATE TEMP TABLE arraggtest ( f1 INT[], f2 TEXT[][], f3 FLOAT[]);
== 8535650298456001959
CREATE TEMP TABLE arrtest2 (i integer ARRAY[4], f float8[], n numeric[], t text[], d timestamp[]);
== -7725384676954852960
CREATE TEMP TABLE concur_temp (f1 int, f2 text)
  ON COMMIT PRESERVE ROWS;
== -2292028129254316583
CREATE TEMP TABLE fktable (
        x1      INT4 REFERENCES pktable(id1),
        x2      VARCHAR(4) REFERENCES pktable(id2),
        x3      REAL REFERENCES pktable(id3),
        x4      TEXT,
        x5      INT2
);
== 2672725831678860371
CREATE TEMP TABLE foo (serial_num int, name text, type text);
== -7283736945089343081
CREATE TEMP TABLE mvtest_temp_t (id int NOT NULL, type text NOT NULL, amt numeric NOT NULL);
== 1474564521443439554
CREATE TEMP TABLE pktable (
        id1     INT4 PRIMARY KEY,
        id2     VARCHAR(4) UNIQUE,
        id3     REAL UNIQUE,
        UNIQUE(id1, id2, id3)
);
== -8677445880962905377
CREATE TEMP TABLE t2 (ab text primary key);
== -7849582430903989856
CREATE TEMP TABLE tasks (
  id INT PRIMARY KEY,
  owner INT REFERENCES users ON UPDATE CASCADE ON DELETE SET NULL,
  worker INT REFERENCES users ON UPDATE CASCADE ON DELETE SET NULL,
  checked_by INT REFERENCES users ON UPDATE CASCADE ON DELETE SET NULL
);
== -6280701603960860822
CREATE TEMP TABLE temptest(col int) ON COMMIT DROP;
== 5878600515907086229
CREATE TEMP TABLE users (
  id INT PRIMARY KEY,
  name VARCHAR NOT NULL
);
== -1682089240334670586
CREATE TEMP VIEW joinview AS
  SELECT foo.*, other FROM foo JOIN joinme ON (f2 = f2j);
== 503454402892819946
CREATE TEMP VIEW v_window AS
	SELECT i, min(i) over (order by i range between '1 day' preceding and '10 days' following) as min_i
  FROM generate_series(now(), now()+'100 days'::interval, '1 hour') i;
== -3068282264287773577
CREATE TEMPORARY SEQUENCE seq1_temp;
== -5316975063508724231
CREATE TEMPORARY TABLE test_temp(a int not null unique, b TEXT not null, cnt int not null);
== 1142707801654230141
CREATE TEMPORARY VIEW vsubdepartment AS
	WITH RECURSIVE subdepartment AS
	(
		 -- non recursive term
		SELECT * FROM department WHERE name = 'A'
		UNION ALL
		-- recursive term
		SELECT d.* FROM department AS d, subdepartment AS sd
			WHERE d.parent_department = sd.id
	)
	SELECT * FROM subdepartment;
== -8052238693773358883
CREATE TYPE int42 (
   internallength = 4,
   input = int42_in,
   output = int42_out,
   alignment = int4,
   default = 42,
   passedbyvalue
);
== -6210715845377923443
CREATE TYPE myvarchar (
    input = myvarcharin,
    output = myvarcharout,
    alignment = integer,
    storage = main
);
== 7877220052657756157
CREATE TYPE sqljsonb_rec AS (a int, t text, js json, jb jsonb, jsa json[]);
== 4548560176267876146
CREATE TYPE widget (
   internallength = 24,
   input = widget_in,
   output = widget_out,
   typmod_in = numerictypmodin,
   typmod_out = numerictypmodout,
   alignment = double
);
== 5707045380574346949
CREATE UNIQUE INDEX concur_exprs_index_pred ON concur_exprs_tab (c1)
  WHERE (c1::text > 500000000::text COLLATE "C");
== 512512590867069714
CREATE UNIQUE INDEX mvtest_tm_type ON mvtest_tm (type);
== -1403779021541943834
CREATE UNIQUE INDEX onek_nulltest ON onek_with_null (unique2 desc nulls last,unique1);
== 2842419337049099455
CREATE UNIQUE INDEX unique_idx1 ON unique_tbl (i) NULLS DISTINCT;
== -4876454677560903812
CREATE UNLOGGED SEQUENCE sequence_test_unlogged;
== -2438597424606124670
CREATE VIEW collate_on_int AS
SELECT c1+1 AS c1p FROM
  (SELECT ('4' COLLATE "C")::INT AS c1) ss;
== -4821290623759433999
CREATE VIEW domain_isjson AS
WITH cte(a) AS (VALUES('{"a": 1, "a": 2}'))
SELECT	a::jd1 IS JSON WITH UNIQUE KEYS as jd1,
		a::jd3 IS JSON WITH UNIQUE KEYS as jd3,
		a::jd4 IS JSON WITH UNIQUE KEYS as jd4
FROM cte;
== -6705814434125788669
CREATE VIEW is_json_view AS
SELECT '1' IS JSON AS "any", ('1' || i) IS JSON SCALAR AS "scalar", '[]' IS NOT JSON ARRAY AS "array", '{}' IS JSON OBJECT WITH UNIQUE AS "object" FROM generate_series(1, 3) i;
== -3924178637293328165
CREATE VIEW json_array_subquery_view AS
SELECT * FROM (VALUES (1), (2), (NULL), (4)) t1(a)
WHERE JSON_ARRAY(
    SELECT b FROM (VALUES (1), (2), (3)) t2(b) WHERE b = t1.a
    RETURNING jsonb
) = '[]'::jsonb;
== -509249443179010203
CREATE VIEW json_arrayagg_view AS
SELECT JSON_ARRAYAGG(('111' || i)::bytea FORMAT JSON NULL ON NULL RETURNING text) FILTER (WHERE i > 3)
FROM generate_series(1,5) i;
== 6083334034098896656
CREATE VIEW json_object_view AS
SELECT JSON_OBJECT('foo' : '1' FORMAT JSON, 'bar' : 'baz' RETURNING json);
== 8840005977761367070
CREATE VIEW json_objectagg_view AS
SELECT JSON_OBJECTAGG(i: ('111' || i)::bytea FORMAT JSON WITH UNIQUE RETURNING text) FILTER (WHERE i > 3)
FROM generate_series(1,5) i;
== -7145859866847304042
CREATE VIEW jsonb_table_view2 AS
SELECT * FROM
	JSON_TABLE(
		jsonb 'null', 'lax $[*]' PASSING 1 + 2 AS a, json '"foo"' AS "b c"
		COLUMNS (
			"int" int PATH '$',
			"text" text PATH '$',
			"char(4)" char(4) PATH '$',
			"bool" bool PATH '$',
			"numeric" numeric PATH '$',
			"domain" jsonb_test_domain PATH '$'));
== -5133313418862361936
CREATE VIEW jsonb_table_view3 AS
SELECT * FROM
	JSON_TABLE(
		jsonb 'null', 'lax $[*]' PASSING 1 + 2 AS a, json '"foo"' AS "b c"
		COLUMNS (
			js json PATH '$',
			jb jsonb PATH '$',
			jst text    FORMAT JSON  PATH '$',
			jsc char(4) FORMAT JSON  PATH '$',
			jsv varchar(4) FORMAT JSON  PATH '$'));
== -4329064607399840573
CREATE VIEW jsonb_table_view5 AS
SELECT * FROM
	JSON_TABLE(
		jsonb 'null', 'lax $[*]' PASSING 1 + 2 AS a, json '"foo"' AS "b c"
		COLUMNS (
			exists1 bool EXISTS PATH '$.aaa',
			exists2 int EXISTS PATH '$.aaa' TRUE ON ERROR,
			exists3 text EXISTS PATH 'strict $.aaa' UNKNOWN ON ERROR));
== -4091771096807291425
CREATE VIEW jsonb_table_view6 AS
SELECT * FROM
	JSON_TABLE(
		jsonb 'null', 'lax $[*]' PASSING 1 + 2 AS a, json '"foo"' AS "b c"
		COLUMNS (
			js2 json PATH '$',
			jsb2w jsonb PATH '$' WITH WRAPPER,
			jsb2q jsonb PATH '$' OMIT QUOTES,
			ia int[] PATH '$',
			ta text[] PATH '$',
			jba jsonb[] PATH '$'));
== -2006181250982489426
CREATE VIEW jsonb_table_view_nested AS
SELECT * FROM
	JSON_TABLE(
		jsonb 'null', 'lax $[*]' PASSING 1 + 2 AS a, json '"foo"' AS "b c"
		COLUMNS (
			id FOR ORDINALITY,
			NESTED PATH '$[1]' AS p1 COLUMNS (
				a1 int,
				NESTED PATH '$[*]' AS "p1 1" COLUMNS (
					a11 text
				),
				b1 text
			),
			NESTED PATH '$[2]' AS p2 COLUMNS (
				NESTED PATH '$[*]' AS "p2:1" COLUMNS (
					a21 text
				),
				NESTED PATH '$[*]' AS p22 COLUMNS (
					a22 text
				)
			)
		)
	);
== -6710461346373855313
CREATE VIEW jsonb_table_view_passing_sublink AS
SELECT *
FROM JSON_TABLE(
	jsonb '[1,2,3]',
	'$[*] ? (@ < $x)'
		PASSING (SELECT 3) AS x
		COLUMNS (a int PATH '$', b bool EXISTS PATH '$ ? (@ == $x - 1)')
	) jt;
== -6095220078817122212
CREATE VIEW key_dependent_view_no_cols AS
   SELECT FROM view_base_table GROUP BY key HAVING length(data) > 0;
== -8881948858188158510
CREATE VIEW orders_view AS
SELECT *,
(SELECT CASE
   WHEN ord.approver_ref=1 THEN '---' ELSE 'Approved'
 END) AS "Approved",
(SELECT CASE
 WHEN ord.ordercanceled
 THEN 'Canceled'
 ELSE
  (SELECT CASE
		WHEN ord.po_ref=1
		THEN
		 (SELECT CASE
				WHEN ord.approver_ref=1
				THEN '---'
				ELSE 'Approved'
			END)
		ELSE 'PO'
	END)
END) AS "Status",
(CASE
 WHEN ord.ordercanceled
 THEN 'Canceled'
 ELSE
  (CASE
		WHEN ord.po_ref=1
		THEN
		 (CASE
				WHEN ord.approver_ref=1
				THEN '---'
				ELSE 'Approved'
			END)
		ELSE 'PO'
	END)
END) AS "Status_OK"
FROM orderstest ord;
== -2751116763434661530
CREATE VIEW planets_view AS
SELECT name,
       orbit,
       lag(orbit) OVER w AS lag,
       lag(orbit) RESPECT NULLS OVER w AS lag_respect,
       lag(orbit) IGNORE NULLS OVER w AS lag_ignore
FROM planets
WINDOW w AS (ORDER BY name)
;
== -1271075916369475795
CREATE VIEW rw_view1 AS
  SELECT *, 'Const1' AS c1 FROM base_tbl WHERE a>0 OFFSET 0;
== -3312614310352362835
CREATE VIEW rw_view2 AS
  SELECT * FROM rw_view1 WHERE a > 0 WITH LOCAL CHECK OPTION;
== 3159963759077120959
CREATE VIEW shoelace_obsolete AS
	SELECT * FROM shoelace WHERE NOT EXISTS
	    (SELECT shoename FROM shoe WHERE slcolor = sl_color);
== 2047410974581897333
CREATE VIEW stats_import.pg_stats_ext_flat_t AS
  SELECT inherited, n_distinct, dependencies, most_common_vals,
         most_common_freqs, most_common_base_freqs
  FROM pg_stats_ext
  WHERE FALSE;
== 1301293445007922765
CREATE VIEW street AS
   SELECT r.name, r.thepath, c.cname AS cname
   FROM ONLY road r, real_city c
   WHERE c.outline ?# r.thepath;
== -677711873330022946
CREATE VIEW timestamp_local_view AS
  SELECT CAST('1978-07-07 19:38 America/New_York' AS TIMESTAMP WITH TIME ZONE) AT LOCAL AS ttz_at_local,
         timezone(CAST('1978-07-07 19:38 America/New_York' AS TIMESTAMP WITH TIME ZONE)) AS ttz_func,
         TIMESTAMP '1978-07-07 19:38' AT LOCAL AS t_at_local,
         timezone(TIMESTAMP '1978-07-07 19:38') AS t_func;
== 4008099862197063345
CREATE VIEW timetz_local_view AS
  SELECT f1 AS dat,
       timezone(f1) AS dat_func,
       f1 AT LOCAL AS dat_at_local,
       f1 AT TIME ZONE current_setting('TimeZone') AS dat_at_tz,
       f1 AT TIME ZONE INTERVAL '00:00' AS dat_at_int
  FROM TIMETZ_TBL
  ORDER BY f1;
== 8980519985720128502
CREATE VIEW toyemp AS
   SELECT name, age, location, 12*salary AS annualsal
   FROM emp;
== 4208792254975676927
CREATE VIEW unspecified_types AS
  SELECT 42 as i, 42.5 as num, 'foo' as u, 'foo'::unknown as u2, null as n;
== -4421909570342794667
CREATE VIEW vac_option_tab_counts AS
  SELECT CASE WHEN c.relname IS NULL
    THEN 'main' ELSE 'toast' END as rel,
  s.vacuum_count
  FROM pg_stat_all_tables s
  LEFT JOIN pg_class c ON s.relid = c.reltoastrelid
  WHERE c.relname = 'vac_option_tab' OR s.relname = 'vac_option_tab'
  ORDER BY rel;
== 378323764198370471
CREATE domain test_domain_exists as int not null check (value > 0);
== -6974209735976182298
DROP AGGREGATE IF EXISTS foo(no_such_type);
== 6281377355042461273
DROP CAST IF EXISTS (text AS text);
== 1463430663246249677
DROP DOMAIN IF EXISTS no_such_schema.foo;
== 914316633206212701
DROP FUNCTION IF EXISTS rowfunc();
== -5271784862795689767
DROP FUNCTION castfunc(int) CASCADE;
== -6649178526769478627
DROP FUNCTION rngfuncr(in f2 int, out f1 int, out text);
== -6601687150185552255
DROP FUNCTION set(name);
== -193851538970718592
DROP FUNCTION unbounded;
== -7302698118851618335
DROP INDEX IF EXISTS test_index_exists;
== -3819507220488404403
DROP OPERATOR !==(bigint, bigint);
== 4613536185625287558
DROP OPERATOR ###### (int4, NONE);
== -6478490901035014733
DROP OPERATOR =#>(integer, integer);
== -65826940171723737
DROP OPERATOR @=@ (real, boolean);
== -3944139481845457882
DROP OPERATOR CLASS IF EXISTS test_operator_class USING btree;
== -5220895198068491906
DROP OPERATOR FAMILY IF EXISTS test_operator_family USING btree;
== -66452092141443939
DROP OPERATOR IF EXISTS # (NONE, no_such_schema.no_such_type);
== -1993107982983726277
DROP OPERATOR IF EXISTS + (no_such_type, no_such_type);
== 6575809593853649890
DROP OPERATOR IF EXISTS @#@ (int, int);
== -2749104365815579099
DROP OPERATOR IF EXISTS no_such_schema.+ (int, int);
== 1114190558793899774
DROP POLICY p1 ON document;
== -5083106291228790140
DROP POLICY p1 ON r2;
== 7093601822793789560
DROP RULE IF EXISTS foo ON no_such_schema.bar;
== -5203354567183176982
DROP SCHEMA IF EXISTS test_schema_exists;
== 615307209767692431
DROP SEQUENCE IF EXISTS no_such_schema.foo;
== -4009849420205474169
DROP TABLE IF EXISTS source;
== 2800271230513594075
DROP TABLE IF EXISTS target;
== 3138213446146074380
DROP TABLE cursor;
== -4153942288478190931
DROP TABLE pt, ref;
== -7619362614184807862
DROP TABLE source, source2;
== -3932367713294723837
DROP TABLE target, target2;
== 5942434127848986389
DROP TRIGGER IF EXISTS foo ON no_such_schema.bar;
== 2756102133940516415
DROP TYPE IF EXISTS rowold_comp;
== -5199989264338230494
DROP VIEW IF EXISTS test_view_exists;
== 1347470734822227126
GRANT ALL ON deptest1 TO regress_dep_user1 WITH GRANT OPTION;
== 11765452799797013
GRANT ALL ON document TO public;
== 5971842612845866476
GRANT DELETE ON atest3 TO GROUP regress_priv_group2;
== 3916894412647511023
GRANT INSERT ON atest2 TO regress_priv_user4 GRANTED BY CURRENT_USER;
== -176296965693717099
GRANT INSERT ON target TO regress_merge_no_privs;
== -6815007511352044959
GRANT INSERT, DELETE ON base_tbl TO regress_view_user2;
== 3926769817395937087
GRANT REFERENCES ON fk_collation_pk TO regress_fk_collation;
== -9086450548449680808
GRANT REFERENCES, SELECT ON fp_pk_alter TO regress_fk_fastpath_role;
== -4460701095583854459
GRANT SELECT ON pg_proc TO CURRENT_USER;
== 8574415070535805254
GRANT SELECT, INSERT, UPDATE, DELETE, TRUNCATE ON rls_test_tgt TO public;
== 3255729968393522311
GRANT SELECT, UPDATE ON rls_test_src TO public;
== 358987715370948752
GRANT TRUNCATE ON atest2 TO regress_priv_user5 GRANTED BY CURRENT_ROLE;
== -1746350287932051445
GRANT UPDATE ON seq3 TO regress_seq_user;
== -8333307629424007706
GRANT USAGE ON seq3 TO regress_seq_user;
== 7313119189497226862
RESET TIME ZONE;
== 56891286248847617
RESET geqo;
== -2895635694858394634
REVOKE ALL PRIVILEGES ON tenant_table FROM PUBLIC;
== -4890793890818994865
REVOKE DELETE ON datdba_only FROM pg_database_owner;
== 8577712173022946143
REVOKE GRANT OPTION FOR SELECT ON atest4 FROM regress_priv_user2 CASCADE;
== -906558151255149133
REVOKE INSERT ON lock_table FROM regress_locktable_user;
== 3258033677319480835
REVOKE MAINTAIN ON lock_table FROM regress_locktable_user;
== -1322816154478972364
REVOKE SELECT ON deptest FROM GROUP regress_dep_group;
== -2855324599370286180
REVOKE SELECT, INSERT, UPDATE, DELETE, TRUNCATE, REFERENCES, MAINTAIN ON deptest FROM regress_dep_user;
== -6033870288451867055
REVOKE TRIGGER ON deptest FROM regress_dep_user;
== 4318514015739640583
REVOKE TRUNCATE ON lock_table FROM regress_locktable_user;
== 6179696464639048596
REVOKE UPDATE ON base_tbl FROM regress_view_user1;
== 7101546485165082678
SET LOCAL TIME ZONE -8;
== -4747289390373485764
SET LOCAL TIME ZONE 10.5;
== -1850056605558418714
SET LOCAL stats_fetch_consistency = cache;
== -1850056605558418714
SET LOCAL stats_fetch_consistency = snapshot;
== -3603323995656417296
SET TIME ZONE '+2';
== -5708945837749868025
SET XML OPTION CONTENT;
== 136856230672804977
SET XML OPTION DOCUMENT;
== -257771199768819544
SET bytea_output TO escape;
== -8370928913120278298
SET client_min_messages = ERROR;
== -5383264066751658117
SET default_text_search_config=simple;
== 1710991506487893162
SET default_transaction_isolation = serializable;
== -9111108561833808770
SET enable_hashagg TO false;
== 5862507580868734837
SET enable_seqscan TO true;
== 2242362584967090372
SET enable_sort TO off;
== 4334172717689147919
SET extra_float_digits TO -3;
== 5668971080520550785
SET geqo = on;
== 1540209626591821371
SET row_security TO ON;
== -9030246273484541376
SET work_mem TO DEFAULT;
== 2171296598836024947
SET xmloption TO CONTENT;
== 2171296598836024947
SET xmloption TO DOCUMENT;
== 1804945145475142056
SHOW TIME ZONE;
== -8592140168759720003
SHOW custom.my_guc;
== -6469317121221756309
TRUNCATE ONLY trunc_fb, ONLY trunc_fa;
== 6752855891675510362
TRUNCATE TABLE y;
== -7105285658545260538
TRUNCATE truncate_a RESTART IDENTITY;
== -200362050376828921
alter aggregate my_rank(VARIADIC "any" ORDER BY VARIADIC "any")
  rename to test_rank;
== 7941657825600767562
alter domain con drop constraint if exists nonexistent;
== 7816223536131087583
alter domain dcomptypea add constraint c1 check (value[1].r <= value[1].i);
== 7436308435297545392
alter domain dcomptypea add constraint c2 check (value[1].r > value[1].i);
== -337149824099753793
alter domain ddef1 drop default;
== 8687477531511311425
alter function myfunc(int) reset all;
== -3462242041587314666
alter function non_strict(text) returns null on null input;
== -2439489611145938706
alter function whoami() owner to regress_fn_owner;
== -3442410802997514809
alter function whoami() security definer;
== -5778639442597294601
alter function whoami() security invoker;
== -4706168304871863878
alter operator alter1.=(alter1.ctype, alter1.ctype) set schema alter2;
== 3359823294335621145
alter operator family fam using btree add operator 3 =#=(integer,bigint);
== -1422978694982157687
alter operator family fam using btree drop operator 3(integer,bigint);
== -7007766350203615484
alter table anothertab alter column atcol1 type boolean
        using case when atcol1 % 2 = 0 then true else false end;
== 6625706864204482637
alter table anothertab alter column atcol2 type text
      using case when atcol2 is true then 'IT WAS TRUE'
                 when atcol2 is false then 'IT WAS FALSE'
                 else 'IT WAS NULL!' end;
== 4589462031710274166
alter table at_partitioned alter column b type numeric using b::numeric;
== 4054793576806538048
alter table atacc1 SET WITHOUT OIDS;
== 3295029498530776731
alter table atacc1 add column test2 int default 0 primary key;
== 5740106092778066730
alter table atacc1 add constraint atacc1_constr_or check(test_a is not null or test_b < 10);
== -7127098034743936790
alter table atacc1 alter column test type integer using 0;
== 8524386899730895217
alter table atacc1 drop column value;
== -6430035981695839506
alter table attbl replica identity using index pk_attbl;
== -5970559996824618567
alter table c1 drop column name;
== -5826840067503456256
alter table cnn_uq add unique using index cnn_uq_idx;
== -3907120222289597011
alter table dropColumnExists drop column if exists non_existing;
== -5245545801270946250
alter table gtest32 alter column e type bigint using b;
== 4823495843835713705
alter table idxpart add exclude USING GIST (a with -|-);
== -7783324175344817095
alter table inh_nn1 alter constraint foo inherit;
== 1866212664026869070
alter table inh_nn4 inherit inh_nn2, inherit inh_nn1, inherit inh_nn3;
== -8666453674506036590
alter table nv_parent add check (d between '2001-01-01'::date and '2099-12-31'::date) not valid;
== -7097061492440586902
alter table only p1 drop column f1;
== -7416962944709389562
alter table p1_c1 add constraint inh_check_constraint9 check (f1 < 10) not valid enforced;
== 3045505068164801196
alter table parent disable trigger all;
== -424350457468782830
alter table parent disable trigger tg;
== 2480621521149953540
alter table parent enable always trigger tg;
== -2402042957002093022
alter table parted_ch alter constraint cc enforced;
== 2191664617509340873
alter table renameColumn add column y int check (x > 0) not enforced enforced;
== 1574204680548654696
alter table rewriteme alter column bar type timestamp;
== -3010035318218603173
alter table simple set (parallel_workers = 2);
== 8134418906822830501
alter table target alter column tid drop not null;
== 267527611028090575
alter table target drop CONSTRAINT target_pkey;
== -732021775185937594
alter table test_storage alter a set storage default;
== 6793446184949896191
alter table trigtest add column d integer default 42 not null;
== -7916019725586652206
alter table tt3 rename c to d;
== 4310713223849679102
alter trigger b on middle rename to c;
== -3812757417254784550
alter type insenum add value 'i1' before 'L2';
== -8874648712285852490
comment on domain domaindroptest is 'About to drop this..';
== 6816759301503137619
create cast (int4 as myint) without function;
== -1504609392438385049
create cast (integer as date) with function sql_to_date(integer) as assignment;
== -46526301501416373
create domain d_fail as int4 constraint cc check (values > 1) deferrable;
== 7034339328848816238
create domain d_fail as int4 not null default 3 default 3;
== -127798178858098950
create domain d_fail as int4 not null null;
== 686226761392912740
create domain d_fail as int4 unique;
== 5285586890197982793
create domain dcheck   varchar(15) NOT NULL CHECK (VALUE = 'a' OR VALUE = 'c' OR VALUE = 'd');
== -3310618284113035808
create domain dtop dinter check (substring(VALUE, 2, 1) = '1');
== -1452726550996851191
create domain insert_nnarray as int[]
  check (value[1] is not null and value[2] is not null);
== -2445020166713869462
create domain insert_pos_ints as int[] check (value[1] > 0);
== -5895001257904990988
create domain insert_test_domain as insert_test_type
  check ((value).if2[1] is not null);
== -1575433323248265566
create domain mynums as numeric(4,2)[1];
== -5037338246111248932
create domain orderedarray as int[2]
  constraint sorted check (value[1] < value[2]);
== 7194988697790378348
create domain posint2 as posint check (value % 2 = 0);
== 5224004694105872286
create domain vc4 as varchar(4);
== 5642968134723622802
create domain weirdfloat float8 check((1 / value) < 10);
== 3231961630542873365
create function anyctest(anycompatible, anycompatible)
returns anycompatible as $$
  select greatest($1, $2)
$$ language sql;
== -3740298798365370904
create function anyctest(anycompatible, anycompatiblearray)
returns anycompatiblearray as $$
  select array[$1] || $2
$$ language sql;
== 8883399281859948340
create function at_tab1_eq(at_tab1, at_tab1)
returns bool immutable
language sql as $$ select true $$;
== 3000057346182738059
create function atref_func(p attbl) returns text immutable
  language sql AS $$select p::text;$$;
== 775969394140584034
create function cache_test(int) returns int as $$
declare total int;
begin
	create temp table t1(f1 int);
	insert into t1 values($1);
	insert into t1 values(11);
	insert into t1 values(12);
	insert into t1 values(13);
	select sum(f1) into total from t1;
	drop table t1;
	return total;
end
$$ language plpgsql;
== 291086689816513551
create function convslot_trig1()
returns trigger
language plpgsql
AS $$
begin
raise notice 'trigger = %, old_table = %',
          TG_NAME,
          (select string_agg(old_table::text, ', ' order by col1) from old_table);
return null;
end; $$;
== -2664401831388851860
create function dfunc(a int = 1, b int) returns int as $$
  select $1 + $2;
$$ language sql;
== -5418264611686083248
create function dfunc(a varchar = 'def a', out _a varchar, c numeric = NULL, out _c numeric)
returns record as $$
  select $1, $2;
$$ language sql;
== 41397324327391242
create function dfunc(a varchar, b numeric, c date = current_date)
  returns table (a varchar, b numeric, c date) as $$
  select $1, $2, $3;
$$ language sql;
== 6808478153068563695
create function error1(text) returns text language sql as
$$ SELECT relname::text FROM pg_class c WHERE c.oid = $1::regclass $$;
== -4833010733553241394
create function excpt_test4() returns text as $$
begin
	begin perform 1/0;
	exception when others then return sqlerrm; end;
end; $$ language plpgsql;
== 4979165186398778653
create function expensivefunc(int) returns int
language plpgsql immutable strict cost 10000
as $$begin return $1; end$$;
== 2339651355071036258
create function explain_parallel_sort_stats() returns setof text
language plpgsql as
$$
declare ln text;
begin
    for ln in
        explain (analyze, timing off, summary off, costs off, buffers off)
          select * from
          (select ten from tenk1 where ten < 100 order by ten) ss
          right join (values (1),(2),(3)) v(x) on true
    loop
        ln := regexp_replace(ln, 'Memory: \S*',  'Memory: xxx');
        return next ln;
    end loop;
end;
$$;
== 215448064549515868
create function explain_sq_limit() returns setof text language plpgsql as
$$
declare ln text;
begin
    for ln in
        explain (analyze, summary off, timing off, costs off, buffers off)
        select * from (select pk,c2 from sq_limit order by c1,pk) as x limit 3
    loop
        ln := regexp_replace(ln, 'Memory: \S*',  'Memory: xxx');
        return next ln;
    end loop;
end;
$$;
== 5746455764791810785
create function extractq2_2(t int8_tbl) returns table(ret1 int8) as $$
  select extractq2(t) offset 0
$$ language sql immutable;
== -1704158234983580479
create function f1(in i int, out j int) returns setof int as $$
begin
  j := i+1;
  return next;
  j := i+2;
  return next;
  return;
end$$ language plpgsql;
== -3583523000660798055
create function f1(x anyelement) returns anyarray as $$
begin
  return array[x + 1, x + 2];
end$$ language plpgsql;
== -6346504476985028620
create function fipshash(bytea)
    returns text
    strict immutable parallel safe leakproof
    return substr(encode(sha256($1), 'hex'), 1, 32);
== -8036706300745993584
create function foreach_test(anyarray)
returns void as $$
declare x int;
begin
  foreach x in array $1
  loop
    raise notice '%', x;
  end loop;
  end;
$$ language plpgsql;
== -3011981491232023103
create function inner_func(int)
returns int as $$
declare _context text;
begin
  get diagnostics _context = pg_context;
  raise notice '***%***', _context;
  -- lets do it again, just for fun..
  get diagnostics _context = pg_context;
  raise notice '***%***', _context;
  raise notice 'lets make sure we didnt break anything';
  return 2 * $1;
end;
$$ language plpgsql;
== 4817769259344421324
create function insert_tt(text) returns int as
$$ insert into tt(data) values($1) returning f1 $$
language sql;
== -2779467311222280466
create function inverse(int) returns float8 as
$$
begin
  analyze revalidate_bug;
  return 1::float8/$1;
exception
  when division_by_zero then return 0;
end$$ language plpgsql volatile;
== 2688696578441842155
create function longname(fullname) returns text language sql
as $$select $1.first || ' ' || $1.last$$;
== 5756896557830352039
create function multi_datum_use(p1 int) returns bool as $$
declare
  x int;
  y int;
begin
  select into x,y unique1/p1, unique1/$1 from tenk1 group by unique1/p1;
  return x = y;
end$$ language plpgsql;
== 4353341902037249512
create function myinteq(myint, myint) returns bool as $$
begin
  if $1 is null and $2 is null then
    return true;
  else
    return $1::int = $2::int;
  end if;
end;
$$ language plpgsql immutable;
== -844488603314679662
create function myinthash(myint) returns integer strict immutable language
  internal as 'hashint4';
== -9025539852710272974
create function myintne(myint, myint) returns bool as $$
begin
  return not myinteq($1, $2);
end;
$$ language plpgsql immutable;
== -7385371880428268030
create function namedparmcursor_test8() returns int4 as $$
declare
  c1 cursor (p1 int, p2 int) for
    select count(*) from tenk1 where thousand = p1 and tenthous = p2;
  n int4;
begin
  open c1 (77 -- test
  , 42);
  fetch c1 into n;
  return n;
end $$ language plpgsql;
== 4982830248928735785
create function non_strict(text) returns text as
    'select coalesce($1, ''got passed a null'');'
    language sql called on null input;
== 7388805525075639608
create function noticetrigger() returns trigger as $$
begin
  raise notice 'noticetrigger % %', new.f1, new.data;
  return null;
end $$ language plpgsql;
== 335206038058685676
create function parallel_safe_volatile(a int) returns int as
  $$ begin return a; end; $$ parallel safe volatile language plpgsql;
== -9179264259970258458
create function parent_upd_func()
  returns trigger language plpgsql as
$$
begin
  if old.val1 <> new.val1 then
    new.val2 = new.val1;
    delete from child where child.aid = new.aid and child.val1 = new.val1;
  end if;
  return new;
end;
$$;
== -2900395075867391114
create function pl_qual_names (param1 int) returns void as $$
<<outerblock>>
declare
  param1 int := 1;
begin
  <<innerblock>>
  declare
    param1 int := 2;
  begin
    raise notice 'param1 = %', param1;
    raise notice 'pl_qual_names.param1 = %', pl_qual_names.param1;
    raise notice 'outerblock.param1 = %', outerblock.param1;
    raise notice 'innerblock.param1 = %', innerblock.param1;
  end;
end;
$$ language plpgsql;
== 2343530365882483287
create function raise_exprs() returns void as $$
declare
    a integer[] = '{10,20,30}';
    c varchar = 'xyz';
    i integer;
begin
    i := 2;
    raise notice '%; %; %; %; %; %', a, a[i], c, (select c || 'abc'), row(10,'aaa',NULL,30), NULL;
end;$$ language plpgsql;
== 2954677459080881985
create function recurse(float8) returns float8 as
$$
begin
  if ($1 > 0) then
    return sql_recurse($1 - 1);
  else
    return $1;
  end if;
end;
$$ language plpgsql;
== -8965529495367104943
create function report_guc(text) returns text as
$$ select current_setting($1) $$ language sql
set work_mem = '1MB';
== -5318774721724523490
create function ret_query1(out int, out int) returns setof record as $$
begin
    $1 := -1;
    $2 := -2;
    return next;
    return query select x + 1, x * 10 from generate_series(0, 10) s (x);
    return next;
end;
$$ language plpgsql;
== -4939881881846899930
create function returns_rw_array(int) returns int[]
language plpgsql as $$
  declare r int[];
  begin r := array[$1, $1]; return r; end;
$$ stable;
== 8471489339657846333
create function sp_test_func() returns setof text as
$$ select 'foo'::varchar union all select 'bar'::varchar $$
language sql stable;
== -3955342611536874498
create function sql_if(bool, anyelement, anyelement) returns anyelement as $$
select case when $1 then $2 else $3 end $$ language sql;
== 2649930442630441530
create function sql_recurse(float8) returns float8 as
$$ select recurse($1) limit 1; $$ language sql;
== -8292902448738455048
create function stacked_diagnostics_test() returns void as $$
declare _sqlstate text;
        _message text;
        _context text;
begin
  perform zero_divide();
exception when others then
  get stacked diagnostics
        _sqlstate = returned_sqlstate,
        _message = message_text,
        _context = pg_exception_context;
  raise notice 'sqlstate: %, message: %, context: [%]',
    _sqlstate, _message, replace(_context, E'\n', ' <- ');
end;
$$ language plpgsql;
== -1452147391695260287
create function test_strict(text) returns text as
    'select coalesce($1, ''got passed a null'');'
    language sql returns null on null input;
== -99691823646040881
create function tg_pslot_biu() returns trigger as $proc$
declare
    pfrec	record;
    ps          alias for new;
begin
    select into pfrec * from PField where name = ps.pfname;
    if not found then
        raise exception $$Patchfield "%" does not exist$$, ps.pfname;
    end if;
    return ps;
end;
$proc$ language plpgsql;
== 8094144059280944840
create function unreserved_test() returns int as $$
declare
  forward int := 21;
begin
  forward := forward * 2;
  return forward;
end
$$ language plpgsql;
== 4709969040869358549
create function upsert_before_func()
  returns trigger language plpgsql as
$$
begin
  if (TG_OP = 'UPDATE') then
    raise warning 'before update (old): %', old.*::text;
    raise warning 'before update (new): %', new.*::text;
  elsif (TG_OP = 'INSERT') then
    raise warning 'before insert (new): %', new.*::text;
    if new.key % 2 = 0 then
      new.key := new.key + 1;
      new.color := new.color || ' trig modified';
      raise warning 'before insert (new, modified): %', new.*::text;
    end if;
  end if;
  return new;
end;
$$;
== -5123532741888481204
create function whoami() returns trigger language plpgsql
as $$
begin
  raise notice 'I am %', current_user;
  return null;
end;
$$;
== 8341310806827528636
create function xleast(x numeric, variadic arr numeric[])
  returns numeric as $$
  select least(x, min(arr[i])) from generate_subscripts(arr, 1) g(i);
$$ language sql;
== 4659406607468512444
create function xtrig()
  returns trigger language plpgsql
as $$
  declare
    r record;
  begin
    for r in select * from old loop
      raise info 'a=%, b=%', r.a, r.b;
    end loop;
    return NULL;
  end;
$$;
== 6012187281809587988
create index gist_pointidx2 on gist_point_tbl using gist(p) with (buffering = on, fillfactor=50);
== 3639507538951708416
create index on btree_bpchar(f1 bpchar_ops) WITH (deduplicate_items=on);
== -6332155508734397195
create index on only idxpart ((a/b));
== -5910192024591414036
create index on permtest_parent (left(c, 3));
== -1911429245601865196
create operator =#= (leftarg=integer, rightarg=bigint, function=int48eq);
== 3577979733617021985
create operator class alter1.ctype_hash_ops default for type alter1.ctype using hash as
  operator 1 alter1.=(alter1.ctype, alter1.ctype);
== -6134629452234750172
create operator class int_ops for type integer using btree family fam as
  operator 1 <(integer,integer), operator 2 <=(integer,integer),
  operator 3 =(integer,integer), operator 4 >=(integer,integer),
  operator 5 >(integer,integer), function 1 btint4cmp(integer,integer);
== 537506314895781245
create operator pg_temp.@@ (leftarg = int4, rightarg = int4, procedure = int4mi);
== 8255493335330009354
create operator ||
  (function = xmlconcat2, leftarg=xml, rightarg=xml);
== 8831370026712718189
create or replace function array_elem_check(numeric) returns numeric as $$
declare
  x mynums;
begin
  x[1] := $1;
  return x[1];
end$$ language plpgsql;
== 5038757214568680913
create or replace function compos() returns setof compostype as $$
begin
  for i in 1..3
  loop
    return next (1, 'hello'::varchar);
  end loop;
  return next null::compostype;
  return next (2, 'goodbye')::compostype;
end;
$$ language plpgsql;
== -2315135195146823217
create or replace function conflict_test() returns setof int8_tbl as $$
#variable_conflict use_column
declare r record;
  q1 bigint := 42;
begin
  for r in select q1,q2 from int8_tbl loop
    return next r;
  end loop;
end;
$$ language plpgsql;
== -6616890167812952933
create or replace function dfunc(a variadic int[] default array[]::int[]) returns int as
$$ select array_upper($1, 1) $$ language sql;
== -3591179032346008694
create or replace function f1(inout i int) as $$
begin
  i := i+1;
end$$ language plpgsql;
== 1322949731938062630
create or replace function find_hash(node json)
returns json language plpgsql
as
$$
declare
  x json;
  child json;
begin
  if node->>'Node Type' = 'Hash' then
    return node;
  else
    for child in select json_array_elements(node->'Plans')
    loop
      x := find_hash(child);
      if x is not null then
        return x;
      end if;
    end loop;
    return null;
  end if;
end;
$$;
== -2271338550423146502
create or replace function forc01() returns void as $$
declare
  c refcursor := 'fooled_ya';
  r record;
begin
  open c for select * from forc_test;
  loop
    fetch c into r;
    exit when not found;
    raise notice '%, %', r.i, r.j;
    update forc_test set i = i * 100, j = r.j * 2 where current of c;
  end loop;
end;
$$ language plpgsql;
== 6737803595856643836
create or replace function max_xacttest() returns smallint language sql as
'select max(a) from xacttest' stable;
== 2174926014378694686
create or replace function myfunc(int) returns text as $$
begin
  set work_mem = '2MB';
  return current_setting('work_mem');
end $$
language plpgsql
set work_mem = '1MB';
== 6064427137964701014
create or replace function myinteq(myint, myint) returns bool as $$
begin
  if $1 is null and $2 is null then
    return false;
  else
    return coalesce($1::int,0) = coalesce($2::int, 0);
  end if;
end;
$$ language plpgsql immutable;
== 5090814886823595890
create or replace function parent_del_func()
  returns trigger language plpgsql as
$$
begin
  delete from child where aid = old.aid;
  if found then
    delete from parent where aid = old.aid;
    return null; -- cancel outer deletion
  end if;
  return old;
end;
$$;
== -7147586024132612169
create or replace function parted_trigfunc() returns trigger language plpgsql as $$
begin
  new.a = new.a + new.b;
  return new;
end;
$$;
== 3770774624403193621
create or replace function pleast(variadic numeric[])
returns numeric as $$
declare aux numeric = $1[array_lower($1,1)];
begin
  for i in array_lower($1,1)+1..array_upper($1,1) loop
    if $1[i] < aux then aux := $1[i]; end if;
  end loop;
  return aux;
end;
$$ language plpgsql immutable strict;
== 3921602643270396844
create or replace function raise_test() returns void as $$
begin
  raise notice '% % %', 1, 2, 3
     using errcode = '55001', detail = 'some detail info', hint = 'some hint';
  raise '% % %', 1, 2, 3
     using errcode = 'division_by_zero', detail = 'some detail info';
end;
$$ language plpgsql;
== -6638239689739157525
create or replace function raise_test() returns void as $$
begin
  raise notice 'some message' using message = 'custom' || ' message', errcode = '22012';
end;
$$ language plpgsql;
== -3869174177861605248
create or replace function rls_f() returns setof rls_t
  stable language sql
  as $$ select exists(select * from rls_t)::text $$;
== 2131239097089654170
create or replace function rls_f() returns setof rls_t
  stable language sql
  as $$ with cte as (select * from rls_t) select * from cte $$;
== 7655083122454014223
create or replace function rngfuncbar(out integer, out numeric) as
$$ select (1, 2) $$ language sql;
== -8013652843234077654
create or replace function sc_test() returns setof integer as $$
declare
  c cursor for select * from generate_series(1, 10);
  x integer;
begin
  open c;
  loop
      move relative 2 in c;
      if not found then
          exit;
      end if;
      fetch next from c into x;
      if found then
          return next x;
      end if;
  end loop;
  close c;
end;
$$ language plpgsql;
== -5132261357796219814
create or replace function sc_test() returns setof integer as $$
declare
  c cursor for select * from generate_series(1, 10);
  x integer;
begin
  open c;
  move forward all in c;
  fetch backward from c into x;
  if found then
    return next x;
  end if;
  close c;
end;
$$ language plpgsql;
== -8650727943056380742
create or replace function sc_test() returns setof integer as $$
declare
  c no scroll cursor for select f1 from int4_tbl;
  x integer;
begin
  open c;
  fetch last from c into x;
  while found loop
    return next x;
    fetch prior from c into x;
  end loop;
  close c;
end;
$$ language plpgsql;
== -3058758571901415350
create or replace function sc_test() returns setof integer as $$
declare
  c refcursor;
  x integer;
begin
  open c scroll for select f1 from int4_tbl;
  fetch last from c into x;
  while found loop
    return next x;
    fetch prior from c into x;
  end loop;
  close c;
end;
$$ language plpgsql;
== 1810969938850434784
create or replace function shadowtest()
	returns void as $$
declare
f1 int;
begin
	declare
	f1 int;
	begin
	end;
end$$ language plpgsql;
== 9042562396448175167
create or replace function shadowtest()
	returns void as $$
declare
f1 int;
c1 cursor (f1 int) for select 1;
begin
end$$ language plpgsql;
== 6232232852509846473
create or replace function stricttest() returns void as $$
-- override the global
#print_strict_params off
declare
x record;
p1 int := 2;
p3 text := 'foo';
begin
  -- too many rows
  select * from foo where f1 > p1 or f1::text = p3  into strict x;
  raise notice 'x.f1 = %, x.f2 = %', x.f1, x.f2;
end$$ language plpgsql;
== -4435045983343477851
create or replace function stricttest() returns void as $$
-- override the global
#print_strict_params on
declare
x record;
p1 int := 2;
p3 text := 'foo';
begin
  -- too many rows
  select * from foo where f1 > p1 or f1::text = p3  into strict x;
  raise notice 'x.f1 = %, x.f2 = %', x.f1, x.f2;
end$$ language plpgsql;
== 2093867300892664236
create or replace function stricttest() returns void as $$
declare
x record;
p1 int := 2;
p3 text := $a$'Valame Dios!' dijo Sancho; 'no le dije yo a vuestra merced que mirase bien lo que hacia?'$a$;
begin
  -- no rows
  select * from foo where f1 = p1 and f1::text = p3 into strict x;
  raise notice 'x.f1 = %, x.f2 = %', x.f1, x.f2;
end$$ language plpgsql;
== 8377281812728336982
create or replace function stricttest() returns void as $$
declare x record;
begin
  -- should work
  insert into foo values(5,6) returning * into x;
  raise notice 'x.f1 = %, x.f2 = %', x.f1, x.f2;
end$$ language plpgsql;
== 5346885061994631313
create or replace function stricttest() returns void as $$
declare x record;
begin
  -- should work
  select * from foo where f1 = 3 into strict x;
  raise notice 'x.f1 = %, x.f2 = %', x.f1, x.f2;
end$$ language plpgsql;
== 6547302761984618806
create or replace function testrngfunc() returns setof rngfunc_type as $$
  select 1, 2 union select 3, 4 order by 1;
$$ language sql immutable;
== -9081758445937260045
create or replace function trigger_notice() returns trigger as $$
  begin
    raise notice 'trigger % on % % % for %', TG_NAME, TG_TABLE_NAME, TG_WHEN, TG_OP, TG_LEVEL;
    if TG_LEVEL = 'ROW' then
      if TG_OP = 'DELETE' then
        return OLD;
      else
        return NEW;
      end if;
    end if;
    return null;
  end;
  $$ language plpgsql;
== 6308421633060485670
create or replace function trigger_notice() returns trigger as $$
  declare
    arg1 text = TG_ARGV[0];
    arg2 integer = TG_ARGV[1];
  begin
    raise notice 'trigger % on % % % for % args % %',
		TG_NAME, TG_TABLE_NAME, TG_WHEN, TG_OP, TG_LEVEL, arg1, arg2;
    return null;
  end;
  $$ language plpgsql;
== -2564389626812253922
create or replace function unnest1(anyarray)
returns setof anyelement as $$
select $1[s] from generate_subscripts($1,1) g(s);
$$ language sql immutable;
== -5122812676591425083
create or replace function unreserved_test() returns int as $$
declare
  comment int := 21;
begin
  comment := comment * 2;
  comment on function unreserved_test() is 'this is a test';
  return comment;
end
$$ language plpgsql;
== -8632769485340889844
create or replace function unreserved_test() returns int as $$
declare
  return int := 42;
begin
  return := return + 1;
  return return;
end
$$ language plpgsql;
== 1891099993751306303
create or replace function vari(variadic int[])
returns void as $$
begin
  for i in array_lower($1,1)..array_upper($1,1) loop
    raise notice '%', $1[i];
  end loop; end;
$$ language plpgsql;
== 4754808283629476545
create or replace rule r1 as on update to rules_base do instead
  select * from rules_base where f1 = 11 for update of old;
== 6776850202521838929
create or replace view agg_view1 as
  select aggfns(a,b,c order by c using ~<~)
    from (values (1,3,'foo'),(0,null,null),(2,2,'bar'),(3,1,'baz')) v(a,b,c);
== -2269685272551993523
create or replace view agg_view1 as
  select aggfns(distinct a,b,c order by a,c using ~<~,b)
    from (values (1,3,'foo'),(0,null,null),(2,2,'bar'),(3,1,'baz')) v(a,b,c),
         generate_series(1,2) i;
== 6022687455345462111
create or replace view check_constraint_status as
select  conname, conrelid::regclass, conenforced, convalidated
from    pg_constraint
where   conrelid::regclass::text ~* '^parted_ch' and contype = 'c'
order by conname, conrelid::regclass::text collate "C";
== -318703939988815871
create or replace view my_locks as
select case when c.relname like 'pg_toast%' then 'pg_toast' else c.relname end, max(mode::lockmodes) as max_lockmode
from pg_locks l join pg_class c on l.relation = c.oid
where virtualtransaction = (
        select virtualtransaction
        from pg_locks
        where transactionid = pg_current_xact_id()::xid)
and locktype = 'relation'
and relnamespace != (select oid from pg_namespace where nspname = 'pg_catalog')
and c.relname = 'my_locks'
group by c.relname;
== -7169461615205302141
create policy p1 on ec1 using (f1 < '5'::int8alias1);
== 1893928299264623670
create rule "_RETURN" as on select to rules_fooview do instead
  select 1 as x, 'aaa'::text as y;
== 7212814428834139056
create rule qqq as on delete to copydml_test do instead (insert into copydml_test default values; insert into copydml_test default values);
== 616693654824820098
create rule qqq as on delete to copydml_test where old.t <> 'f' do instead insert into copydml_test default values;
== -6364086216175416348
create rule qqq as on insert to copydml_test do also delete from copydml_test;
== -5852110116664882195
create rule r1 as on delete to t1 do delete from t2 where t2.b = old.a;
== -6864247889744702542
create rule r1 as on update to rules_base do instead
  select * from rules_base where f1 = 1 for update;
== 8376964446990074910
create rule r1 as on update to rules_src do also
  insert into rules_log values(old.*, 'old', default), (new.*, 'new', default);
== -4763432597417654414
create rule r2 as on update to rules_src do also
  values(old.*, 'old'), (new.*, 'new');
== -3321269771890207930
create rule r4 as on delete to rules_src do notify rules_src_deletion;
== -2944900026812427348
create rule r5 as on insert to rules_src do instead insert into rules_log AS trgt SELECT NEW.* RETURNING trgt.f1, trgt.f2;
== -653261106579343047
create rule r6 as on update to rules_src do instead UPDATE rules_log AS trgt SET tag = 'updated' WHERE trgt.f1 = new.f1;
== 1770044126613124999
create rule rrule as
  on update to vview do instead
(
  insert into cchild (pid, descrip)
    select old.pid, new.descrip where old.descrip isnull;
  update cchild set descrip = new.descrip where cchild.pid = old.pid;
);
== 2460451043792245675
create rule rtest_emp_del as on delete to rtest_emp do
	insert into rtest_emplog values (old.ename, current_user,
			'fired', '0.00', old.salary);
== 1893703992868997525
create rule rtest_nothn_r1 as on insert to rtest_nothn1
	where new.a >= 10 and new.a < 20 do instead nothing;
== 8165114681149567885
create rule rtest_pers_upd as on update to rtest_person do also
	update rtest_admin set pname = new.pname where pname = old.pname;
== -3575036723347534395
create rule rtest_sys_del as on delete to rtest_system do also (
	delete from rtest_interface where sysname = old.sysname;
	delete from rtest_admin where sysname = old.sysname;
	);
== 727550262036058021
create rule rtest_sys_upd as on update to rtest_system do also (
	update rtest_interface set sysname = new.sysname
		where sysname = old.sysname;
	update rtest_admin set sysname = new.sysname
		where sysname = old.sysname
	);
== 8781616911925141632
create rule rtest_t5_ins as on insert to rtest_t5
		where new.a > 15 do
	insert into rtest_t7 values (new.a, new.b);
== 1535700417787609976
create rule rule_and_refint_t3_ins as on insert to rule_and_refint_t3
	where (exists (select 1 from rule_and_refint_t3
			where (((rule_and_refint_t3.id3a = new.id3a)
			and (rule_and_refint_t3.id3b = new.id3b))
			and (rule_and_refint_t3.id3c = new.id3c))))
	do instead update rule_and_refint_t3 set data = new.data
	where (((rule_and_refint_t3.id3a = new.id3a)
	and (rule_and_refint_t3.id3b = new.id3b))
	and (rule_and_refint_t3.id3c = new.id3c));
== 9200163945085377185
create rule shipped_view_update as on update to shipped_view do instead
    update shipped set partnum = new.partnum, value = new.value
        where ttype = new.ttype and ordnum = new.ordnum;
== 2749979381509899474
create rule t1_upd_1 as on update to t1
	where old.a >= 0 and old.a < 10
	do instead
	update t1_1 set a = new.a where a = old.a;
== -6697824849775530939
create rule update_id_ordered as on update to id_ordered
	do instead update id set name = new.name where id = old.id;
== -7950280741341405065
create rule updlog as on update to tt15v do also
  insert into tt15v_log values(old, new, row(old,old) < row(new,new));
== 2456909159973519745
create schema fkpart0
  create table pkey (a int primary key)
  create table fk_part (a int) partition by list (a)
  create table fk_part_1 partition of fk_part
      (foreign key (a) references fkpart0.pkey) for values in (1)
  create table fk_part_23 partition of fk_part
      (foreign key (a) references fkpart0.pkey) for values in (2, 3)
      partition by list (a)
  create table fk_part_23_2 partition of fk_part_23 for values in (2);
== -8644792138584194625
create statistics (mcv) ON (a+b), (a-b) FROM stts_t1;
== -5401576346300470014
create statistics on b, c from stts_t2;
== -5202819102900506473
create table Hub (
    name	char(14),
    comment	text,
    nslots	integer
);
== 2062437460498850768
create table bool_rp_true_1k partition of bool_rp for values from (true,0) to (true,1000);
== -7570900391105102509
create table child (a double precision, b decimal(10,4)) inherits (parent);
== 4782472582780949147
create table cold(k bigint references p(k));
== -5589455426079048946
create table inh_child (f1 int not null no inherit, f2 int);
== 3584394354308593786
create table inh_lp (a int, value int);
== 5013497676283788294
create table inh_nn1 (f1 int check(f1 > 5) primary key references inh_nn1, f2 int not null);
== -4503816509994435714
create table lparted_by_int2 (a smallint) partition by list (a);
== -7991460616556761262
create table mc2pinf1 partition of mc2pinf for values from (0, 0) to (maxvalue, maxvalue);
== -2218820528862172410
create table mc2pinf2 partition of mc2pinf for values from (minvalue, minvalue) to (0, 0);
== 5573984480752203129
create table notnull_tbl1 (a int primary key constraint foo not null);
== 2066271156310398234
create table notnull_tbl4 (a int not null constraint foo not null);
== -9212639304453411008
create table notnull_tbl_fail (a int not null no inherit primary key);
== 5670691243329318130
create table notnull_tbl_fail (a serial constraint foo not null no inherit constraint foo not null);
== -8389936455924281072
create table nulltest
           ( col1 dnotnull
           , col2 dnotnull NULL  -- NOT NULL in the domain cannot be overridden
           , col3 dnull    NOT NULL
           , col4 dnull
           , col5 dcheck CHECK (col5 IN ('c', 'd'))
           );
== -6417313275009011651
create table nv_parent (d date, check (false) no inherit not valid);
== -5655354455744627635
create table p1_c2(constraint f1_pos CHECK (f1 > 0)) inherits (p1);
== 3315753292707865197
create table parted_boolean_greater partition of parted_boolean_col
  for values in ('foo' > 'bar');
== -437560941840366940
create table parted_boolean_less partition of parted_boolean_col
  for values in ('foo' < 'bar');
== 9126783758154267053
create table rtest_emplog (ename char(20), who name, action char(10), newsal numeric, oldsal numeric);
== -2472209579507520411
create table syscolconflicttest(key int4, data text);
== -2535007450324337659
create table test_part_coll_cast2 partition of test_part_coll_posix for values from (name 's') to ('z');
== 2272202515150384352
create table test_storage (a text, c text storage plain);
== 6100228448543907062
create table test_storage_failed (a text, b int storage extended);
== 1326852823870054615
create table trig_table (fk int references refd_table initially deferred);
== 4636877263286335215
create table trigtest (
  a integer,
  b bool default true not null,
  c text default 'xyzzy' not null);
== -3183174508096520979
create table volatile_partbound_test1 partition of volatile_partbound_test for values from (minvalue) to (current_timestamp);
== -5957963921247438444
create temp sequence seq;
== -2206154667869399062
create temp table a (
     code char not null,
     constraint a_pk primary key (code)
);
== -73326734539572594
create temp table arr_tbl (f1 int[] unique);
== -8800847111348075412
create temp table cc (f1 int references pp on update no action on delete no action);
== 4178765313615955275
create temp table cc (f1 int references pp on update restrict on delete restrict);
== -8726655896513522618
create temp table copy_default (
	id integer primary key,
	text_value text not null default 'test',
	ts_value timestamp without time zone not null default '2022-07-05'
);
== 8269708736560778171
create temp table datetimes(
    id int,
    f_time time,
    f_timetz timetz,
    f_interval interval,
    f_timestamptz timestamptz,
    f_timestamp timestamp
);
== -2783612023595122324
create temp table defc (f1 int default 0
                        references defp on delete set default);
== 8373493638885495666
create temp table fullname (first text, last text);
== 4077754342150335154
create temp table graph( f int, t int, label text );
== 2535786596247161309
create temp table items (id text, owner text);
== -8636649050899644435
create temp table parts (
    partnum     text,
    cost        float8
);
== -5119649798642813222
create temp table t1_1 (check (a >= 0 and a < 10)) inherits (t1);
== -632658540232084942
create temp table t2 (a integer primary key, b integer references t1);
== -2899925981653852640
create temp table tt(f1 serial, data text);
== 5408126117889657989
create temp table uniquetbl (f1 text unique);
== 708470217779156961
create temp view usersview as
SELECT * FROM ROWS FROM(get_users(), generate_series(10,11)) WITH ORDINALITY;
== 884012808881839994
create temp view v1 as
select f1::int from t1 left join t2 using (f1) group by f1;
== 4360345047599333623
create temp view v_cycle1 as
with recursive search_graph(f, t, label) as (
	select * from graph g
	union all
	select g.*
	from graph g, search_graph sg
	where g.f = sg.t
) cycle f, t set is_cycle using path
select f, t, label from search_graph;
== 4787776245677980026
create temp view v_search as
with recursive search_graph(f, t, label) as (
	select * from graph0 g
	union all
	select g.*
	from graph0 g, search_graph sg
	where g.f = sg.t
) search depth first by f, t set seq
select f, t, label from search_graph;
== 4683938296898864010
create temporary view vw_rngfunc as
  select * from rows from(getrngfunc9(1),
                      getrngfunc7(1) AS (rngfuncid int, rngfuncsubid int, rngfuncname text),
                      getrngfunc1(1))
                with ordinality as t1(a,b,c,d,e,f,g,n);
== 2695007034644819413
create type insenum as enum ('L1', 'L2');
== -4126386102851782860
create type myint (input = myintin, output = myintout, like = int4);
== 2213112303106576087
create type textrange1 as range(subtype=text, collation="C");
== 2454470923493204324
create unique index insertconflicti1 on insertconflict(coalesce(a, 0));
== -7391572791735839767
create unique index insertconflicti2 on insertconflict(b)
  where coalesce(a, 1) > 0;
== 2135566916187252298
create unique index part_comp_key_index on insertconflicttest(key, fruit) where key < 5;
== -1215633786985791964
create unique index t2_z_uidx on t2(z) nulls not distinct;
== 8362799145158406044
create unlogged table gist_tbl (b box);
== 2241288902103072574
create view aggordview1 as
select ten,
       percentile_disc(0.5) within group (order by thousand) as p50,
       percentile_disc(0.5) within group (order by thousand) filter (where hundred=1) as px,
       rank(5,'AZZZZ',50) within group (order by hundred, string4 desc, hundred)
  from tenk1
 group by ten order by ten;
== 5030134953874409767
create view bpchar_view as
  select
    f1, f1::character(14) as f114, f1::bpchar as f1n,
    f2, f2::character(14) as f214, f2::bpchar as f2n
  from bpchar_tbl;
== 1756553236466104569
create view insertconflictv as
  select * from insertconflict with cascaded check option;
== -2891954374147975069
create view rule_v1 as values(1,2);
== -2149852880316429305
create view tt19v as
select 'foo'::text = any(array['abc','def','foo']::text[]) c1,
       'foo'::text = any((select array['abc','def','foo']::text[])::text[]) c2;
== 3550326743426219605
create view tt20v as
select * from
  coalesce(1,2) as c,
  collation for ('x'::text) col,
  current_date as d,
  localtimestamp(3) as t,
  cast(1+2 as int4) as i4,
  cast(1+2 as int8) as i8,
  cast('foo' is normalized as boolean) as isn;
== 8863177293616732604
create view tt21v as
select * from tt5 natural inner join tt6;
== 4290747014428783837
create view tt22v as
select * from tt5 natural left join tt6;
== -6893221345665488285
create view tt261v as
select x is document as c1,
       (x || x) is document as c2,
       f = (x is document) as c3
from (values(false,null::xml)) v(f,x);
== -4152672594086207108
create view tt26v as
select x + y + z as c1,
       (x * y) + z as c2,
       x + (y * z) as c3,
       (x + y) * z as c4,
       x * (y + z) as c5,
       x + (y + z) as c6,
       x + (y # z) as c7,
       (x > y) AND (y > z OR x > z) as c8,
       (x > y) OR (y > z AND NOT (x > z)) as c9,
       (x,y) <> ALL (values(1,2),(3,4)) as c10,
       (x,y) <= ANY (values(1,2),(3,4)) as c11,
       (x>0 OR y>0) IN (SELECT false) AS c12,
       (x < y) <> ALL (SELECT false) AS c13,
       true = (y = ANY (SELECT 1)) AS c14
from (values(1,2,3)) v(x,y,z);
== 2363806802803020116
create view view_of_joins as
select * from
  (select * from (tbl1 cross join tbl2) same) ss,
  (tbl3 cross join tbl4) same;
== -3030515245127021215
create view vv4 as
select * from (values(1,2,3,4,5,6,7)) v(a,b,c,x,e,f,g)
union all
select * from
  tt7 full join tt8 using (x),
  tt7 tt7x full join tt8 tt8x using (x) full join tt8 tt8y using (x);
== 470335964668184393
drop domain ddef1 restrict;
== -3333796124234815067
drop function dfunc(varchar, numeric);
== -7844031769811805560
set jit = off;
== 7448066314368899624
set local timezone = 'UTC';
== -204193760712275402
set time zone default;
== -3931178515167673200
set work_mem to 64;